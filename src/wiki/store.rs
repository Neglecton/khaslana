//! Code Wiki 独立 SQLite 存储层。
//!
//! 每仓库独立数据库文件：`<数据目录>/code-wiki/<repo_key>/wiki.db`，与主库
//! `klado.sqlite3` 隔离且不往用户 Git 工作区写入任何文件。
//!
//! 关键防回归守卫：
//! 1. 每次打开连接必启用 WAL、`PRAGMA foreign_keys = ON` 与 `busy_timeout = 10000`；
//! 2. 打开已有库时校验 `wiki_state.repo_path` 与当前规范化路径一致，阻止 32 位 `repo_key` 哈希碰撞串库；
//! 3. 崩溃残留 `generating` 状态自愈仅在「本进程无活跃任务且拿到跨进程文件锁」时执行；
//! 4. 单页正文、引文、依赖倒排表与 FTS5 索引在同一事务内原子提交。

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};

use crate::types::domain_ui_resources;
use crate::types::Result;

use super::{
    InvalidCitation, VerifiedCitation, WikiDepKind, WikiPageDep, WikiPageKind, WikiPageRecord,
    WikiPageStatus, WikiStateRecord, WikiSymbolNoteRecord, normalize_repo_path_key,
    now_unix_millis, wiki_error,
};

/// 当前 Wiki SQLite schema 版本号（存在 `PRAGMA user_version`）。
pub const WIKI_SCHEMA_VERSION: u32 = 2;

/// Wiki 章节全文搜索命中结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WikiPageSearchHit {
    pub slug: String,
    pub title: String,
    pub summary: String,
    pub status: WikiPageStatus,
}

/// 计算指定仓库的 Wiki 数据库路径（不创建目录）。
pub fn wiki_db_path(data_dir: &Path, repo_path: &Path) -> PathBuf {
    let key = crate::ai::review_store::repo_key(&repo_path.to_string_lossy());
    data_dir.join("code-wiki").join(key).join("wiki.db")
}

/// 写任务在打开数据库前获取并持有到关闭连接。与按 db_path 加锁的旧调用共用同一文件，不能嵌套获取。
pub fn acquire_wiki_write_lock(data_dir: &Path, repo_path: &Path) -> Result<File> {
    acquire_wiki_process_lock(&wiki_db_path(data_dir, repo_path))
}

fn identity_error() -> crate::types::GitError {
    wiki_error(domain_ui_resources::WIKI_DB_REPO_MISMATCH, &[])
}

fn map_file_err(err: std::io::Error) -> crate::types::GitError {
    wiki_error(domain_ui_resources::WIKI_DB_QUERY_FAILED, &[("error", &err.to_string())])
}

/// 限定数据根下的目录和文件类型，包括 Windows 目录联接。不存在与无法检查必须分开处理。
fn check_entry(path: &Path, directory: bool) -> Result<bool> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(map_file_err(err)),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(identity_error());
        }
    }
    if meta.is_symlink() || (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(identity_error());
    }
    Ok(true)
}

fn check_wiki_dirs(db_path: &Path) -> Result<()> {
    if let Some(parent) = db_path.parent() {
        if let Some(root) = parent.parent() && root.ends_with("code-wiki") {
            check_entry(root, true)?;
        }
        check_entry(parent, true)?;
    }
    Ok(())
}

/// 永久保留 `wiki.db.lock` 和它所在的目录，清库时也不能替换锁文件或提前释放句柄。
pub fn acquire_wiki_process_lock(db_path: &Path) -> Result<File> {
    check_wiki_dirs(db_path)?;
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| {
            wiki_error(
                domain_ui_resources::WIKI_DIR_CREATE_FAILED,
                &[("error", &err.to_string())],
            )
        })?;
    }
    let mut lock_name = db_path.file_name().unwrap_or_default().to_os_string();
    lock_name.push(".lock");
    let lock_path = db_path.with_file_name(lock_name);
    check_entry(&lock_path, false)?;
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|err| {
            wiki_error(
                domain_ui_resources::WIKI_LOCK_OPEN_FAILED,
                &[("error", &err.to_string())],
            )
        })?;
    file.try_lock().map_err(|err| match err {
        std::fs::TryLockError::WouldBlock => {
            wiki_error(domain_ui_resources::WIKI_LOCK_BUSY, &[])
        }
        std::fs::TryLockError::Error(io_err) => wiki_error(
            domain_ui_resources::WIKI_LOCK_OPEN_FAILED,
            &[("error", &io_err.to_string())],
        ),
    })?;
    Ok(file)
}

/// 独立仓库 Wiki 存储句柄。
pub struct WikiStore {
    conn: Connection,
    db_path: PathBuf,
    expected_repo_key_path: String,
}

impl WikiStore {
    /// 打开或创建指定仓库的 `wiki.db`，并校验仓库路径防止 32 位哈希碰撞。
    pub fn open(data_dir: &Path, repo_path: &Path) -> Result<Self> {
        let db_path = wiki_db_path(data_dir, repo_path);
        check_wiki_dirs(&db_path)?;
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                wiki_error(
                    domain_ui_resources::WIKI_DIR_CREATE_FAILED,
                    &[("error", &err.to_string())],
                )
            })?;
        }
        Self::open_at_path(&db_path, repo_path)
    }

    /// 仅在 `wiki.db` 已存在时打开（不创建幽灵目录/文件），适用于导航过期提示点检查。
    pub fn open_if_exists(data_dir: &Path, repo_path: &Path) -> Result<Option<Self>> {
        let db_path = wiki_db_path(data_dir, repo_path);
        check_wiki_dirs(&db_path)?;
        if !check_entry(&db_path, false)? {
            return Ok(None);
        }
        // 即使检查后被清库，也不能由只读业务重新创建空库。
        Self::open_database(&db_path, repo_path, OpenFlags::SQLITE_OPEN_READ_WRITE).map(Some)
    }

    /// 指定精确文件路径打开（单测与内部调用共用）。
    pub fn open_at_path(db_path: &Path, repo_path: &Path) -> Result<Self> {
        check_wiki_dirs(db_path)?;
        check_entry(db_path, false)?;
        Self::open_database(
            db_path,
            repo_path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )
    }

    fn open_database(db_path: &Path, repo_path: &Path, flags: OpenFlags) -> Result<Self> {
        let conn = Connection::open_with_flags(db_path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)
            .map_err(|err| {
                wiki_error(
                    domain_ui_resources::WIKI_DB_OPEN_FAILED,
                    &[("error", &err.to_string())],
                )
            })?;

        // 连接级强约束：WAL + 外键级联 + 10 秒忙等待。
        conn.pragma_update(None, "journal_mode", "WAL").ok();
        conn.pragma_update(None, "synchronous", "NORMAL").ok();
        conn.pragma_update(None, "foreign_keys", "ON").map_err(|err| {
            wiki_error(
                domain_ui_resources::WIKI_DB_OPEN_FAILED,
                &[("error", &err.to_string())],
            )
        })?;
        conn.busy_timeout(std::time::Duration::from_secs(10)).ok();

        let store = Self {
            conn,
            db_path: db_path.to_path_buf(),
            expected_repo_key_path: normalize_repo_path_key(repo_path),
        };
        store.ensure_schema(repo_path)?;
        verify_repo_identity(&store.conn, &store.expected_repo_key_path, false)?;
        Ok(store)
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// 同一数据库内跨连接、跨进程可比的提交版本。一次事务可能递增多次，回滚不改变版本。
    pub fn data_version(&self) -> Result<u64> {
        self.conn
            .query_row("SELECT data_version FROM wiki_meta WHERE id = 1", [], |row| {
                row.get::<_, i64>(0).map(|version| version as u64)
            })
            .map_err(map_db_err)
    }

    /// 只在首次创建或升级时进入写事务，等待并行迁移完成后再检查一次版本。
    fn ensure_schema(&self, repo_path: &Path) -> Result<()> {
        if schema_version(&self.conn)? >= WIKI_SCHEMA_VERSION {
            return Ok(());
        }
        let tx = rusqlite::Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(map_db_err)?;
        let version = schema_version(&tx)?;
        if version >= WIKI_SCHEMA_VERSION {
            return tx.commit().map_err(map_db_err);
        }
        if version == 0 {
            tx.execute_batch(
                r#"
                    CREATE TABLE IF NOT EXISTS wiki_state (
                        id                 INTEGER PRIMARY KEY CHECK (id = 1),
                        repo_path          TEXT NOT NULL,
                        branch_name        TEXT NOT NULL,
                        outline_commit_oid TEXT NOT NULL,
                        language           TEXT NOT NULL,
                        ai_authorized      INTEGER NOT NULL DEFAULT 0,
                        model              TEXT NOT NULL DEFAULT '',
                        glossary_summary   TEXT NOT NULL DEFAULT '',
                        cluster_json       TEXT NOT NULL DEFAULT '{}',
                        outline_json       TEXT NOT NULL DEFAULT '{}',
                        updated_at_millis  INTEGER NOT NULL
                    );

                    CREATE TABLE IF NOT EXISTS wiki_pages (
                        slug                    TEXT PRIMARY KEY,
                        parent_slug             TEXT,
                        order_index             INTEGER NOT NULL,
                        title                   TEXT NOT NULL,
                        kind                    TEXT NOT NULL,
                        summary                 TEXT NOT NULL DEFAULT '',
                        cluster_ids_json        TEXT NOT NULL DEFAULT '[]',
                        owned_files_json        TEXT NOT NULL DEFAULT '[]',
                        focus_symbols_json      TEXT NOT NULL DEFAULT '[]',
                        status                  TEXT NOT NULL,
                        base_commit_oid         TEXT NOT NULL DEFAULT '',
                        language                TEXT NOT NULL DEFAULT '',
                        model                   TEXT NOT NULL DEFAULT '',
                        prompt_version          INTEGER NOT NULL DEFAULT 1,
                        markdown                TEXT NOT NULL DEFAULT '',
                        verified_citations_json TEXT NOT NULL DEFAULT '[]',
                        invalid_citations_json  TEXT NOT NULL DEFAULT '[]',
                        error_message           TEXT NOT NULL DEFAULT '',
                        generated_at_millis     INTEGER NOT NULL DEFAULT 0,
                        updated_at_millis       INTEGER NOT NULL
                    );

                    CREATE TABLE IF NOT EXISTS wiki_page_deps (
                        page_slug  TEXT NOT NULL REFERENCES wiki_pages(slug) ON DELETE CASCADE,
                        dep_kind   TEXT NOT NULL,
                        dep_key    TEXT NOT NULL,
                        file_path  TEXT NOT NULL DEFAULT '',
                        start_line INTEGER NOT NULL DEFAULT 0,
                        end_line   INTEGER NOT NULL DEFAULT 0,
                        blob_oid   TEXT NOT NULL DEFAULT '',
                        PRIMARY KEY (page_slug, dep_kind, dep_key, start_line, end_line)
                    );

                    CREATE INDEX IF NOT EXISTS idx_wiki_deps_lookup
                        ON wiki_page_deps (dep_kind, dep_key);
                    CREATE INDEX IF NOT EXISTS idx_wiki_deps_file
                        ON wiki_page_deps (file_path);

                    CREATE TABLE IF NOT EXISTS wiki_symbol_notes (
                        qualified_name          TEXT PRIMARY KEY,
                        symbol_name             TEXT NOT NULL,
                        symbol_kind             TEXT NOT NULL,
                        file_path               TEXT NOT NULL,
                        start_line              INTEGER NOT NULL DEFAULT 0,
                        end_line                INTEGER NOT NULL DEFAULT 0,
                        blob_oid                TEXT NOT NULL DEFAULT '',
                        module_slug             TEXT NOT NULL DEFAULT '',
                        base_commit_oid         TEXT NOT NULL DEFAULT '',
                        language                TEXT NOT NULL DEFAULT '',
                        model                   TEXT NOT NULL DEFAULT '',
                        prompt_version          INTEGER NOT NULL DEFAULT 1,
                        status                  TEXT NOT NULL,
                        markdown                TEXT NOT NULL DEFAULT '',
                        verified_citations_json TEXT NOT NULL DEFAULT '[]',
                        invalid_citations_json  TEXT NOT NULL DEFAULT '[]',
                        error_message           TEXT NOT NULL DEFAULT '',
                        generated_at_millis     INTEGER NOT NULL DEFAULT 0,
                        updated_at_millis       INTEGER NOT NULL
                    );

                    CREATE VIRTUAL TABLE IF NOT EXISTS wiki_pages_fts USING fts5(
                        slug UNINDEXED,
                        title,
                        summary,
                        markdown,
                        tokenize='unicode61 remove_diacritics 2'
                    );
                "#,
            )
            .map_err(map_db_err)?;
        }

        // 旧版首次生成符号笔记可能没有写入 wiki_state。只绑定已核对的仓库，不补写 AI 授权。
        if !verify_repo_identity(&tx, &self.expected_repo_key_path, false)? {
            verify_unbound_data(&tx, repo_path)?;
        }
        tx.execute_batch(
            "CREATE TABLE wiki_meta (
                id INTEGER PRIMARY KEY CHECK (id = 1),
                repo_path TEXT NOT NULL,
                data_version INTEGER NOT NULL
             );",
        )
        .map_err(map_db_err)?;
        // 重建同路径数据库时避免复用旧版本，保留整数高位供后续递增。
        tx.execute(
            "INSERT INTO wiki_meta (id, repo_path, data_version)
             VALUES (1, ?1, 1 + (random() & 0x3fffffffffffffff))",
            params![self.expected_repo_key_path],
        )
        .map_err(map_db_err)?;
        // PRAGMA data_version 只能在同一连接内比较。持久触发器也覆盖旧写者、级联删除和自愈。
        for table in ["wiki_state", "wiki_pages", "wiki_page_deps", "wiki_symbol_notes"] {
            for action in ["INSERT", "UPDATE", "DELETE"] {
                tx.execute_batch(&format!(
                    "CREATE TRIGGER {table}_version_{action} AFTER {action} ON {table}
                     BEGIN UPDATE wiki_meta SET data_version = data_version + 1 WHERE id = 1; END;"
                ))
                .map_err(map_db_err)?;
            }
        }
        tx.pragma_update(None, "user_version", WIKI_SCHEMA_VERSION).map_err(map_db_err)?;
        tx.commit().map_err(map_db_err)
    }

    /// 读取当前仓库的 `wiki_state`。
    pub fn load_state(&self) -> Result<Option<WikiStateRecord>> {
        self.conn
            .query_row(
                "SELECT repo_path, branch_name, outline_commit_oid, language, ai_authorized,
                        model, glossary_summary, cluster_json, outline_json, updated_at_millis
                 FROM wiki_state WHERE id = 1",
                [],
                |row| {
                    Ok(WikiStateRecord {
                        repo_path: row.get(0)?,
                        branch_name: row.get(1)?,
                        outline_commit_oid: row.get(2)?,
                        language: row.get(3)?,
                        ai_authorized: row.get::<_, i64>(4)? != 0,
                        model: row.get(5)?,
                        glossary_summary: row.get(6)?,
                        cluster_json: row.get(7)?,
                        outline_json: row.get(8)?,
                        updated_at_millis: row.get::<_, i64>(9)? as u64,
                    })
                },
            )
            .optional()
            .map_err(map_db_err)
    }

    /// 写入或更新 `wiki_state`（单行 UPSERT）。
    pub fn save_state(&self, state: &WikiStateRecord) -> Result<()> {
        let tx = self.conn.unchecked_transaction().map_err(map_db_err)?;
        Self::write_state(&tx, &self.expected_repo_key_path, state)?;
        tx.commit().map_err(map_db_err)
    }

    fn write_state(conn: &Connection, expected: &str, state: &WikiStateRecord) -> Result<()> {
        if normalize_repo_path_key(Path::new(&state.repo_path)) != expected {
            return Err(identity_error());
        }
        verify_repo_identity(conn, expected, false)?;
        conn
            .execute(
                "INSERT INTO wiki_state (
                    id, repo_path, branch_name, outline_commit_oid, language, ai_authorized,
                    model, glossary_summary, cluster_json, outline_json, updated_at_millis
                 ) VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT(id) DO UPDATE SET
                    repo_path = excluded.repo_path,
                    branch_name = excluded.branch_name,
                    outline_commit_oid = excluded.outline_commit_oid,
                    language = excluded.language,
                    ai_authorized = excluded.ai_authorized,
                    model = excluded.model,
                    glossary_summary = excluded.glossary_summary,
                    cluster_json = excluded.cluster_json,
                    outline_json = excluded.outline_json,
                    updated_at_millis = excluded.updated_at_millis",
                params![
                    state.repo_path,
                    state.branch_name,
                    state.outline_commit_oid,
                    state.language,
                    i64::from(state.ai_authorized),
                    state.model,
                    state.glossary_summary,
                    state.cluster_json,
                    state.outline_json,
                    state.updated_at_millis as i64,
                ],
            )
            .map_err(map_db_err)?;
        Ok(())
    }

    /// 崩溃残留 `generating` 状态安全自愈。
    ///
    /// 仅当 `has_active_job_in_process == false` 且能非阻塞获取跨进程写锁时才执行复位：
    /// 有旧正文（非空）的恢复为 `ready`，无旧正文的页面恢复为 `pending`（符号笔记恢复为 `failed`）。
    /// 返回本次自愈的记录总数。
    pub fn recover_interrupted_generating(&mut self, has_active_job_in_process: bool) -> Result<usize> {
        if has_active_job_in_process {
            return Ok(0);
        }
        // 非阻塞获取进程锁失败表示另一进程正在写入，不能误重置状态。
        let Ok(_proc_lock) = acquire_wiki_process_lock(&self.db_path) else {
            return Ok(0);
        };
        let now = now_unix_millis() as i64;
        let tx = self.conn.transaction().map_err(map_db_err)?;
        let pages_ready = tx
            .execute(
                "UPDATE wiki_pages
                 SET status = 'ready', updated_at_millis = ?1
                 WHERE status = 'generating' AND trim(markdown) != ''",
                params![now],
            )
            .map_err(map_db_err)?;
        let pages_pending = tx
            .execute(
                "UPDATE wiki_pages
                 SET status = 'pending', updated_at_millis = ?1
                 WHERE status = 'generating' AND trim(markdown) = ''",
                params![now],
            )
            .map_err(map_db_err)?;
        let sym_ready = tx
            .execute(
                "UPDATE wiki_symbol_notes
                 SET status = 'ready', updated_at_millis = ?1
                 WHERE status = 'generating' AND trim(markdown) != ''",
                params![now],
            )
            .map_err(map_db_err)?;
        let sym_failed = tx
            .execute(
                "UPDATE wiki_symbol_notes
                 SET status = 'failed', updated_at_millis = ?1
                 WHERE status = 'generating' AND trim(markdown) = ''",
                params![now],
            )
            .map_err(map_db_err)?;
        tx.commit().map_err(map_db_err)?;
        Ok(pages_ready + pages_pending + sym_ready + sym_failed)
    }

    /// 重新规划大纲时，在单事务内替换全部 `wiki_pages`、初始 `owned_file` 依赖及 FTS5 索引。
    pub fn replace_outline_pages(
        &mut self,
        state: &WikiStateRecord,
        pages: &[WikiPageRecord],
        initial_deps: &[WikiPageDep],
    ) -> Result<()> {
        let tx = self.conn.transaction().map_err(map_db_err)?;
        Self::write_state(&tx, &self.expected_repo_key_path, state)?;

        // 外键 ON DELETE CASCADE 会同步清除旧 `wiki_page_deps`。
        tx.execute("DELETE FROM wiki_pages", []).map_err(map_db_err)?;
        tx.execute("DELETE FROM wiki_pages_fts", [])
            .map_err(map_db_err)?;

        for page in pages {
            insert_page_row(&tx, page)?;
            insert_page_fts(&tx, page)?;
        }
        for dep in initial_deps {
            insert_dep_row(&tx, dep)?;
        }

        tx.commit().map_err(map_db_err)?;
        Ok(())
    }

    /// 单事务保存页面生成结果（更新页面正文、引文、依赖倒排表与 FTS5 索引）。
    pub fn save_page_result(&mut self, page: &WikiPageRecord, deps: &[WikiPageDep]) -> Result<()> {
        let tx = self.conn.transaction().map_err(map_db_err)?;
        tx.execute(
            "INSERT INTO wiki_pages (
                slug, parent_slug, order_index, title, kind, summary,
                cluster_ids_json, owned_files_json, focus_symbols_json,
                status, base_commit_oid, language, model, prompt_version,
                markdown, verified_citations_json, invalid_citations_json,
                error_message, generated_at_millis, updated_at_millis
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)
             ON CONFLICT(slug) DO UPDATE SET
                parent_slug = excluded.parent_slug,
                order_index = excluded.order_index,
                title = excluded.title,
                kind = excluded.kind,
                summary = excluded.summary,
                cluster_ids_json = excluded.cluster_ids_json,
                owned_files_json = excluded.owned_files_json,
                focus_symbols_json = excluded.focus_symbols_json,
                status = excluded.status,
                base_commit_oid = excluded.base_commit_oid,
                language = excluded.language,
                model = excluded.model,
                prompt_version = excluded.prompt_version,
                markdown = excluded.markdown,
                verified_citations_json = excluded.verified_citations_json,
                invalid_citations_json = excluded.invalid_citations_json,
                error_message = excluded.error_message,
                generated_at_millis = excluded.generated_at_millis,
                updated_at_millis = excluded.updated_at_millis",
            params![
                page.slug,
                page.parent_slug,
                page.order_index as i64,
                page.title,
                page.kind.as_str(),
                page.summary,
                serde_json::to_string(&page.cluster_ids).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&page.owned_files).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&page.focus_symbols).unwrap_or_else(|_| "[]".into()),
                page.status.as_str(),
                page.base_commit_oid,
                page.language,
                page.model,
                i64::from(page.prompt_version),
                page.markdown,
                serde_json::to_string(&page.verified_citations).unwrap_or_else(|_| "[]".into()),
                serde_json::to_string(&page.invalid_citations).unwrap_or_else(|_| "[]".into()),
                page.error_message,
                page.generated_at_millis as i64,
                page.updated_at_millis as i64,
            ],
        )
        .map_err(map_db_err)?;

        tx.execute(
            "DELETE FROM wiki_page_deps WHERE page_slug = ?1",
            params![page.slug],
        )
        .map_err(map_db_err)?;
        for dep in deps {
            insert_dep_row(&tx, dep)?;
        }

        tx.execute(
            "DELETE FROM wiki_pages_fts WHERE slug = ?1",
            params![page.slug],
        )
        .map_err(map_db_err)?;
        insert_page_fts(&tx, page)?;

        tx.commit().map_err(map_db_err)?;
        Ok(())
    }

    /// 仅更新页面状态与错误信息（保留已有正文与引文，便于重生成期间继续展示旧正文）。
    pub fn update_page_status(
        &self,
        slug: &str,
        status: WikiPageStatus,
        error_message: &str,
    ) -> Result<()> {
        self.conn
            .execute(
                "UPDATE wiki_pages
                 SET status = ?1, error_message = ?2, updated_at_millis = ?3
                 WHERE slug = ?4",
                params![
                    status.as_str(),
                    error_message,
                    now_unix_millis() as i64,
                    slug
                ],
            )
            .map_err(map_db_err)?;
        Ok(())
    }

    /// 按顺序加载全部 Wiki 页面。
    pub fn load_pages(&self) -> Result<Vec<WikiPageRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT slug, parent_slug, order_index, title, kind, summary,
                        cluster_ids_json, owned_files_json, focus_symbols_json,
                        status, base_commit_oid, language, model, prompt_version,
                        markdown, verified_citations_json, invalid_citations_json,
                        error_message, generated_at_millis, updated_at_millis
                 FROM wiki_pages
                 ORDER BY order_index ASC, slug ASC",
            )
            .map_err(map_db_err)?;
        let rows = stmt
            .query_map([], |row| {
                let cluster_ids: Vec<String> =
                    serde_json::from_str(&row.get::<_, String>(6)?).unwrap_or_default();
                let owned_files: Vec<String> =
                    serde_json::from_str(&row.get::<_, String>(7)?).unwrap_or_default();
                let focus_symbols: Vec<String> =
                    serde_json::from_str(&row.get::<_, String>(8)?).unwrap_or_default();
                let verified_citations: Vec<VerifiedCitation> =
                    serde_json::from_str(&row.get::<_, String>(15)?).unwrap_or_default();
                let invalid_citations: Vec<InvalidCitation> =
                    serde_json::from_str(&row.get::<_, String>(16)?).unwrap_or_default();
                Ok(WikiPageRecord {
                    slug: row.get(0)?,
                    parent_slug: row.get(1)?,
                    order_index: row.get::<_, i64>(2)?.max(0) as usize,
                    title: row.get(3)?,
                    kind: WikiPageKind::from_str_lossy(&row.get::<_, String>(4)?),
                    summary: row.get(5)?,
                    cluster_ids,
                    owned_files,
                    focus_symbols,
                    status: WikiPageStatus::from_str_lossy(&row.get::<_, String>(9)?),
                    base_commit_oid: row.get(10)?,
                    language: row.get(11)?,
                    model: row.get(12)?,
                    prompt_version: row.get::<_, i64>(13)?.max(1) as u32,
                    markdown: row.get(14)?,
                    verified_citations,
                    invalid_citations,
                    error_message: row.get(17)?,
                    generated_at_millis: row.get::<_, i64>(18)?.max(0) as u64,
                    updated_at_millis: row.get::<_, i64>(19)?.max(0) as u64,
                })
            })
            .map_err(map_db_err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_db_err)
    }

    /// 加载全部页面的依赖倒排项，按 `page_slug` 分组。
    pub fn load_all_deps(&self) -> Result<HashMap<String, Vec<WikiPageDep>>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT page_slug, dep_kind, dep_key, file_path, start_line, end_line, blob_oid
                 FROM wiki_page_deps
                 ORDER BY page_slug ASC, dep_kind ASC, dep_key ASC, start_line ASC",
            )
            .map_err(map_db_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(WikiPageDep {
                    page_slug: row.get(0)?,
                    dep_kind: WikiDepKind::from_str_lossy(&row.get::<_, String>(1)?),
                    dep_key: row.get(2)?,
                    file_path: row.get(3)?,
                    start_line: row.get::<_, i64>(4)?.max(0) as u32,
                    end_line: row.get::<_, i64>(5)?.max(0) as u32,
                    blob_oid: row.get(6)?,
                })
            })
            .map_err(map_db_err)?;

        let mut grouped: HashMap<String, Vec<WikiPageDep>> = HashMap::new();
        for dep in rows {
            let dep = dep.map_err(map_db_err)?;
            grouped.entry(dep.page_slug.clone()).or_default().push(dep);
        }
        Ok(grouped)
    }

    /// 按符号限定名或文件路径反查关联的模块页 slug（优先符号精确命中，其次文件归属）。
    pub fn find_module_slug_for_symbol_or_file(
        &self,
        qualified_name: &str,
        file_path: &str,
    ) -> Result<Option<String>> {
        if !qualified_name.is_empty() {
            let hit: Option<String> = self
                .conn
                .query_row(
                    "SELECT d.page_slug
                     FROM wiki_page_deps d
                     JOIN wiki_pages p ON p.slug = d.page_slug
                     WHERE d.dep_kind = 'cited_symbol' AND d.dep_key = ?1
                     ORDER BY CASE WHEN p.kind = 'module' THEN 0 ELSE 1 END, p.order_index ASC
                     LIMIT 1",
                    params![qualified_name],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_db_err)?;
            if hit.is_some() {
                return Ok(hit);
            }
        }
        if !file_path.is_empty() {
            let hit: Option<String> = self
                .conn
                .query_row(
                    "SELECT d.page_slug
                     FROM wiki_page_deps d
                     JOIN wiki_pages p ON p.slug = d.page_slug
                     WHERE d.file_path = ?1
                     ORDER BY CASE WHEN p.kind = 'module' THEN 0 ELSE 1 END,
                              CASE WHEN d.dep_kind = 'owned_file' THEN 0 ELSE 1 END,
                              p.order_index ASC
                     LIMIT 1",
                    params![file_path],
                    |row| row.get(0),
                )
                .optional()
                .map_err(map_db_err)?;
            if hit.is_some() {
                return Ok(hit);
            }
        }
        Ok(None)
    }

    /// 保存或更新单符号 AI 深度解读缓存。
    pub fn save_symbol_note(&self, note: &WikiSymbolNoteRecord) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO wiki_symbol_notes (
                    qualified_name, symbol_name, symbol_kind, file_path,
                    start_line, end_line, blob_oid, module_slug,
                    base_commit_oid, language, model, prompt_version,
                    status, markdown, verified_citations_json, invalid_citations_json,
                    error_message, generated_at_millis, updated_at_millis
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
                 ON CONFLICT(qualified_name) DO UPDATE SET
                    symbol_name = excluded.symbol_name,
                    symbol_kind = excluded.symbol_kind,
                    file_path = excluded.file_path,
                    start_line = excluded.start_line,
                    end_line = excluded.end_line,
                    blob_oid = excluded.blob_oid,
                    module_slug = excluded.module_slug,
                    base_commit_oid = excluded.base_commit_oid,
                    language = excluded.language,
                    model = excluded.model,
                    prompt_version = excluded.prompt_version,
                    status = excluded.status,
                    markdown = excluded.markdown,
                    verified_citations_json = excluded.verified_citations_json,
                    invalid_citations_json = excluded.invalid_citations_json,
                    error_message = excluded.error_message,
                    generated_at_millis = excluded.generated_at_millis,
                    updated_at_millis = excluded.updated_at_millis",
                params![
                    note.qualified_name,
                    note.symbol_name,
                    note.symbol_kind,
                    note.file_path,
                    i64::from(note.start_line),
                    i64::from(note.end_line),
                    note.blob_oid,
                    note.module_slug,
                    note.base_commit_oid,
                    note.language,
                    note.model,
                    i64::from(note.prompt_version),
                    note.status.as_str(),
                    note.markdown,
                    serde_json::to_string(&note.verified_citations).unwrap_or_else(|_| "[]".into()),
                    serde_json::to_string(&note.invalid_citations).unwrap_or_else(|_| "[]".into()),
                    note.error_message,
                    note.generated_at_millis as i64,
                    note.updated_at_millis as i64,
                ],
            )
            .map_err(map_db_err)?;
        Ok(())
    }

    /// 读取指定符号的 AI 深度解读缓存。
    pub fn load_symbol_note(&self, qualified_name: &str) -> Result<Option<WikiSymbolNoteRecord>> {
        self.conn
            .query_row(
                "SELECT qualified_name, symbol_name, symbol_kind, file_path,
                        start_line, end_line, blob_oid, module_slug,
                        base_commit_oid, language, model, prompt_version,
                        status, markdown, verified_citations_json, invalid_citations_json,
                        error_message, generated_at_millis, updated_at_millis
                 FROM wiki_symbol_notes WHERE qualified_name = ?1",
                params![qualified_name],
                |row| {
                    let verified_citations: Vec<VerifiedCitation> =
                        serde_json::from_str(&row.get::<_, String>(14)?).unwrap_or_default();
                    let invalid_citations: Vec<InvalidCitation> =
                        serde_json::from_str(&row.get::<_, String>(15)?).unwrap_or_default();
                    Ok(WikiSymbolNoteRecord {
                        qualified_name: row.get(0)?,
                        symbol_name: row.get(1)?,
                        symbol_kind: row.get(2)?,
                        file_path: row.get(3)?,
                        start_line: row.get::<_, i64>(4)?.max(0) as u32,
                        end_line: row.get::<_, i64>(5)?.max(0) as u32,
                        blob_oid: row.get(6)?,
                        module_slug: row.get(7)?,
                        base_commit_oid: row.get(8)?,
                        language: row.get(9)?,
                        model: row.get(10)?,
                        prompt_version: row.get::<_, i64>(11)?.max(1) as u32,
                        status: WikiPageStatus::from_str_lossy(&row.get::<_, String>(12)?),
                        markdown: row.get(13)?,
                        verified_citations,
                        invalid_citations,
                        error_message: row.get(16)?,
                        generated_at_millis: row.get::<_, i64>(17)?.max(0) as u64,
                        updated_at_millis: row.get::<_, i64>(18)?.max(0) as u64,
                    })
                },
            )
            .optional()
            .map_err(map_db_err)
    }

    /// 返回当前已缓存 AI 深度解读的符号限定名集合（供左侧符号树显示 `AI` 微标）。
    pub fn list_ready_symbol_note_names(&self) -> Result<HashSet<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT qualified_name FROM wiki_symbol_notes WHERE status = 'ready'")
            .map_err(map_db_err)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(map_db_err)?;
        let mut names = HashSet::new();
        for row in rows {
            names.insert(row.map_err(map_db_err)?);
        }
        Ok(names)
    }

    /// 加载全部已就绪且正文非空的单符号 AI 深度解读（供整站导出 Markdown 使用）。
    pub fn load_ready_symbol_notes(&self) -> Result<Vec<WikiSymbolNoteRecord>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT qualified_name, symbol_name, symbol_kind, file_path,
                        start_line, end_line, blob_oid, module_slug,
                        base_commit_oid, language, model, prompt_version,
                        status, markdown, verified_citations_json, invalid_citations_json,
                        error_message, generated_at_millis, updated_at_millis
                 FROM wiki_symbol_notes
                 WHERE status = 'ready' AND trim(markdown) != ''
                 ORDER BY file_path ASC, start_line ASC, qualified_name ASC",
            )
            .map_err(map_db_err)?;
        let rows = stmt
            .query_map([], |row| {
                let verified_citations: Vec<VerifiedCitation> =
                    serde_json::from_str(&row.get::<_, String>(14)?).unwrap_or_default();
                let invalid_citations: Vec<InvalidCitation> =
                    serde_json::from_str(&row.get::<_, String>(15)?).unwrap_or_default();
                Ok(WikiSymbolNoteRecord {
                    qualified_name: row.get(0)?,
                    symbol_name: row.get(1)?,
                    symbol_kind: row.get(2)?,
                    file_path: row.get(3)?,
                    start_line: row.get::<_, i64>(4)?.max(0) as u32,
                    end_line: row.get::<_, i64>(5)?.max(0) as u32,
                    blob_oid: row.get(6)?,
                    module_slug: row.get(7)?,
                    base_commit_oid: row.get(8)?,
                    language: row.get(9)?,
                    model: row.get(10)?,
                    prompt_version: row.get::<_, i64>(11)?.max(1) as u32,
                    status: WikiPageStatus::from_str_lossy(&row.get::<_, String>(12)?),
                    markdown: row.get(13)?,
                    verified_citations,
                    invalid_citations,
                    error_message: row.get(16)?,
                    generated_at_millis: row.get::<_, i64>(17)?.max(0) as u64,
                    updated_at_millis: row.get::<_, i64>(18)?.max(0) as u64,
                })
            })
            .map_err(map_db_err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_db_err)
    }

    /// 轻量读取全部 Wiki 页面目录摘要（不含正文），供仓库刚打开时预载进全局 `Ctrl+P` 搜索。
    pub fn load_page_catalog(&self) -> Result<Vec<WikiPageSearchHit>> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT slug, title, summary, status FROM wiki_pages
                 ORDER BY order_index ASC, slug ASC",
            )
            .map_err(map_db_err)?;
        let rows = stmt
            .query_map([], |row| {
                Ok(WikiPageSearchHit {
                    slug: row.get(0)?,
                    title: row.get(1)?,
                    summary: row.get(2)?,
                    status: WikiPageStatus::from_str_lossy(&row.get::<_, String>(3)?),
                })
            })
            .map_err(map_db_err)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(map_db_err)
    }

    /// 全文检索 Wiki 章节（标题 + 摘要 + 正文）；当 FTS 查询语法特殊或中文短词未命中时自动回退 LIKE 匹配。
    pub fn search_pages(&self, query: &str, limit: usize) -> Result<Vec<WikiPageSearchHit>> {
        let trimmed = query.trim();
        let limit = limit.clamp(1, 50);
        if trimmed.is_empty() {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT slug, title, summary, status FROM wiki_pages
                     ORDER BY order_index ASC LIMIT ?1",
                )
                .map_err(map_db_err)?;
            let rows = stmt
                .query_map(params![limit as i64], |row| {
                    Ok(WikiPageSearchHit {
                        slug: row.get(0)?,
                        title: row.get(1)?,
                        summary: row.get(2)?,
                        status: WikiPageStatus::from_str_lossy(&row.get::<_, String>(3)?),
                    })
                })
                .map_err(map_db_err)?;
            return rows.collect::<rusqlite::Result<Vec<_>>>().map_err(map_db_err);
        }

        // 先尝试安全转义的 FTS5 检索（每词包双引号避免 `-` / `:` 等触发 FTS 语法错误）。
        let fts_expr = trimmed
            .split_whitespace()
            .filter(|token| !token.is_empty())
            .map(|token| format!("\"{}\"*", token.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" ");

        let mut hits = Vec::new();
        let mut seen = HashSet::new();
        if !fts_expr.is_empty() {
            if let Ok(mut stmt) = self.conn.prepare(
                "SELECT p.slug, p.title, p.summary, p.status
                 FROM wiki_pages_fts f
                 JOIN wiki_pages p ON p.slug = f.slug
                 WHERE wiki_pages_fts MATCH ?1
                 ORDER BY bm25(wiki_pages_fts, 4.0, 2.0, 1.0), p.order_index ASC
                 LIMIT ?2",
            ) {
                if let Ok(rows) = stmt.query_map(params![fts_expr, limit as i64], |row| {
                    Ok(WikiPageSearchHit {
                        slug: row.get(0)?,
                        title: row.get(1)?,
                        summary: row.get(2)?,
                        status: WikiPageStatus::from_str_lossy(&row.get::<_, String>(3)?),
                    })
                }) {
                    for row in rows.flatten() {
                        if seen.insert(row.slug.clone()) {
                            hits.push(row);
                        }
                    }
                }
            }
        }

        // 中文连续词在 unicode61 下可能不被拆词，补充转义 LIKE 通配符的大小写不敏感子串回退匹配。
        if hits.len() < limit {
            let pattern = format!("%{}%", escape_sql_like(&trimmed.to_lowercase()));
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT slug, title, summary, status FROM wiki_pages
                     WHERE lower(title) LIKE ?1 ESCAPE '\\'
                        OR lower(summary) LIKE ?1 ESCAPE '\\'
                        OR lower(markdown) LIKE ?1 ESCAPE '\\'
                     ORDER BY order_index ASC LIMIT ?2",
                )
                .map_err(map_db_err)?;
            let rows = stmt
                .query_map(params![pattern, limit as i64], |row| {
                    Ok(WikiPageSearchHit {
                        slug: row.get(0)?,
                        title: row.get(1)?,
                        summary: row.get(2)?,
                        status: WikiPageStatus::from_str_lossy(&row.get::<_, String>(3)?),
                    })
                })
                .map_err(map_db_err)?;
            for row in rows {
                let row = row.map_err(map_db_err)?;
                if seen.insert(row.slug.clone()) {
                    hits.push(row);
                    if hits.len() >= limit {
                        break;
                    }
                }
            }
        }
        Ok(hits)
    }

    /// 收集当前仓库受快照 GC 保护的提交 OID 集合。
    ///
    /// 按设计规范：仅保护 `wiki_state.outline_commit_oid` 与 `wiki_pages.base_commit_oid`，
    /// 绝不因零散的 `wiki_symbol_notes` 钉死历史快照。
    pub fn protected_snapshot_commits(&self) -> Result<HashSet<String>> {
        let mut protected = HashSet::new();
        if let Some(state) = self.load_state()?
            && !state.outline_commit_oid.is_empty()
        {
            protected.insert(state.outline_commit_oid);
        }
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT base_commit_oid FROM wiki_pages WHERE base_commit_oid != ''")
            .map_err(map_db_err)?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(map_db_err)?;
        for oid in rows {
            protected.insert(oid.map_err(map_db_err)?);
        }
        Ok(protected)
    }
}

fn schema_version(conn: &Connection) -> Result<u32> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0)).map_err(map_db_err)
}

/// 仅兼容旧版缺状态的纯符号库，页面没有同等可靠的文件依据，不能猜测归属。
fn verify_unbound_data(conn: &Connection, repo_path: &Path) -> Result<()> {
    let has_pages: bool = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM wiki_pages)", [], |row| row.get(0))
        .map_err(map_db_err)?;
    if has_pages {
        return Err(identity_error());
    }
    let mut stmt = conn
        .prepare("SELECT DISTINCT base_commit_oid, file_path, blob_oid FROM wiki_symbol_notes")
        .map_err(map_db_err)?;
    let mut rows = stmt.query([]).map_err(map_db_err)?;
    let Some(mut row) = rows.next().map_err(map_db_err)? else {
        return Ok(());
    };
    let repo = crate::GitService::open_repository(repo_path).map_err(|_| identity_error())?;
    loop {
        let commit: String = row.get(0).map_err(map_db_err)?;
        let path: String = row.get(1).map_err(map_db_err)?;
        let blob: String = row.get(2).map_err(map_db_err)?;
        let oid = crate::git::object_id::full_oid(repo.object_format(), &commit)
            .map_err(|_| identity_error())?;
        let entry = repo
            .find_commit(oid)
            .and_then(|commit| commit.tree())
            .and_then(|tree| tree.get_path(Path::new(&path)))
            .map_err(|_| identity_error())?;
        if entry.kind() != Some(git2::ObjectType::Blob) || entry.id().to_string() != blob {
            return Err(identity_error());
        }
        let Some(next) = rows.next().map_err(map_db_err)? else {
            return Ok(());
        };
        row = next;
    }
}

/// 返回是否存在匹配的业务状态；v2 另在元数据中固定身份，覆盖首个状态写入前的窗口。
fn verify_repo_identity(conn: &Connection, expected: &str, clearing: bool) -> Result<bool> {
    let version = schema_version(conn)?;
    if expected.is_empty() || (clearing && !(1..=WIKI_SCHEMA_VERSION).contains(&version)) {
        return Err(identity_error());
    }
    let stored: Option<String> = conn
        .query_row("SELECT repo_path FROM wiki_state WHERE id = 1", [], |row| row.get(0))
        .optional()
        .map_err(map_db_err)?;
    if let Some(ref path) = stored {
        if normalize_repo_path_key(Path::new(path)) != expected {
            return Err(identity_error());
        }
    } else if clearing {
        // 经迁移核实的纯符号库只有独立身份，用户不必再次授权 AI 才能清空笔记。
        let notes_only: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM wiki_symbol_notes) AND NOT EXISTS(SELECT 1 FROM wiki_pages)",
                [],
                |row| row.get(0),
            )
            .map_err(map_db_err)?;
        if version < 2 || !notes_only {
            return Err(identity_error());
        }
    }
    if version >= 2 {
        let pinned: String = conn
            .query_row("SELECT repo_path FROM wiki_meta WHERE id = 1", [], |row| row.get(0))
            .map_err(map_db_err)?;
        if pinned != expected {
            return Err(identity_error());
        }
    }
    Ok(stored.is_some())
}

/// 只删除已验证归属的 Wiki 数据库和 SQLite 附属文件，再按最新保护集合触发快照 GC。
/// 锁覆盖存在性检查、身份读取、文件删除及 GC，目录、锁文件和未知内容均保留。
pub fn clear_repo_wiki_data(
    data_dir: &Path,
    repo_path: &Path,
    current_head_oid: Option<&str>,
) -> Result<usize> {
    let db_path = wiki_db_path(data_dir, repo_path);
    let _lock = acquire_wiki_process_lock(&db_path)?;
    if !check_entry(&db_path, false)? {
        return Ok(0);
    }
    let sidecars = ["wiki.db-wal", "wiki.db-shm", "wiki.db-journal"]
        .map(|name| db_path.with_file_name(name));
    for path in &sidecars {
        check_entry(path, false)?;
    }
    // 清库不初始化、不升级数据库。关闭验证连接后再删主文件，主文件删除失败时保留其日志。
    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    ).map_err(map_db_err)?;
    verify_repo_identity(&conn, &normalize_repo_path_key(repo_path), true)?;
    conn.close().map_err(|(_, err)| map_db_err(err))?;
    std::fs::remove_file(&db_path).map_err(map_file_err)?;
    for path in sidecars {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(map_file_err(err)),
        }
    }
    let mut protected = HashSet::new();
    if let Some(head) = current_head_oid
        && !head.is_empty()
    {
        protected.insert(head.to_string());
    }
    Ok(crate::code_index::prune_commit_snapshots(
        data_dir,
        repo_path,
        &protected,
        crate::code_index::DEFAULT_MAX_COMMIT_SNAPSHOTS,
    ))
}

fn insert_page_row(tx: &rusqlite::Transaction<'_>, page: &WikiPageRecord) -> Result<()> {
    tx.execute(
        "INSERT INTO wiki_pages (
            slug, parent_slug, order_index, title, kind, summary,
            cluster_ids_json, owned_files_json, focus_symbols_json,
            status, base_commit_oid, language, model, prompt_version,
            markdown, verified_citations_json, invalid_citations_json,
            error_message, generated_at_millis, updated_at_millis
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
        params![
            page.slug,
            page.parent_slug,
            page.order_index as i64,
            page.title,
            page.kind.as_str(),
            page.summary,
            serde_json::to_string(&page.cluster_ids).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&page.owned_files).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&page.focus_symbols).unwrap_or_else(|_| "[]".into()),
            page.status.as_str(),
            page.base_commit_oid,
            page.language,
            page.model,
            i64::from(page.prompt_version),
            page.markdown,
            serde_json::to_string(&page.verified_citations).unwrap_or_else(|_| "[]".into()),
            serde_json::to_string(&page.invalid_citations).unwrap_or_else(|_| "[]".into()),
            page.error_message,
            page.generated_at_millis as i64,
            page.updated_at_millis as i64,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn insert_page_fts(tx: &rusqlite::Transaction<'_>, page: &WikiPageRecord) -> Result<()> {
    tx.execute(
        "INSERT INTO wiki_pages_fts (slug, title, summary, markdown) VALUES (?1, ?2, ?3, ?4)",
        params![page.slug, page.title, page.summary, page.markdown],
    )
    .map_err(map_db_err)?;
    Ok(())
}

fn insert_dep_row(tx: &rusqlite::Transaction<'_>, dep: &WikiPageDep) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO wiki_page_deps (
            page_slug, dep_kind, dep_key, file_path, start_line, end_line, blob_oid
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            dep.page_slug,
            dep.dep_kind.as_str(),
            dep.dep_key,
            dep.file_path,
            i64::from(dep.start_line),
            i64::from(dep.end_line),
            dep.blob_oid,
        ],
    )
    .map_err(map_db_err)?;
    Ok(())
}

/// 转义 SQLite `LIKE ... ESCAPE '\'` 模式中的 `\`、`%` 与 `_`，防止代码标识符中的下划线充当单字符通配符。
pub(crate) fn escape_sql_like(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 4);
    for ch in input.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn map_db_err(err: rusqlite::Error) -> crate::types::GitError {
    wiki_error(
        domain_ui_resources::WIKI_DB_QUERY_FAILED,
        &[("error", &err.to_string())],
    )
}
