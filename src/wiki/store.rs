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
pub const WIKI_SCHEMA_VERSION: u32 = 3;

mod schema;
mod publication;
mod evidence;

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
pub(super) fn check_entry(path: &Path, directory: bool) -> Result<bool> {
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
    repo_path: PathBuf,
    expected_repo_key_path: String,
    observed_version: std::cell::Cell<u64>,
    expected_index: Option<(PathBuf, String)>,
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

        // 先检查格式和身份，再变更持久日志模式，避免触碰未知版本。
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
            repo_path: repo_path.to_path_buf(),
            expected_repo_key_path: normalize_repo_path_key(repo_path),
            observed_version: std::cell::Cell::new(0),
            expected_index: None,
        };
        store.ensure_schema(repo_path)?;
        verify_repo_identity(&store.conn, &store.expected_repo_key_path, false)?;
        store.conn.pragma_update(None, "journal_mode", "WAL").map_err(map_db_err)?;
        store.conn.pragma_update(None, "synchronous", "NORMAL").map_err(map_db_err)?;
        store.observed_version.set(store.data_version()?);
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
        let tx = self.begin_write()?;
        Self::write_state(&tx, &self.expected_repo_key_path, state)?;
        self.commit_write(tx)
    }

    fn write_state(conn: &Connection, expected: &str, state: &WikiStateRecord) -> Result<()> {
        if normalize_repo_path_key(Path::new(&state.repo_path)) != expected {
            return Err(identity_error());
        }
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
        let tx = self.begin_write()?;
        let pages_ready = tx
            .execute(
                "UPDATE wiki_documents
                 SET status = 'ready', updated_at_millis = ?1
                 WHERE status = 'generating' AND trim(markdown) != ''",
                params![now],
            )
            .map_err(map_db_err)?;
        let pages_pending = tx
            .execute(
                "UPDATE wiki_documents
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
        self.commit_write(tx)?;
        Ok(pages_ready + pages_pending + sym_ready + sym_failed)
    }

    /// 仅更新页面状态与错误信息（保留已有正文与引文，便于重生成期间继续展示旧正文）。
    pub fn update_page_status(
        &self,
        slug: &str,
        status: WikiPageStatus,
        error_message: &str,
    ) -> Result<()> {
        let tx = self.begin_write()?;
        tx.execute(
                "UPDATE wiki_documents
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
        self.commit_write(tx)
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
                let mut page = WikiPageRecord {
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
                };
                // 老版本可能将上游的停机通知保存成 Ready。仅隔离内存中的异常正文，重写成功前不改用户库。
                if super::agent::guard::provider_stop(&page.markdown) {
                    page.markdown.clear();
                    if page.status != WikiPageStatus::Generating { page.status = WikiPageStatus::Failed; }
                    if page.error_message.is_empty() {
                        page.error_message = crate::ui_i18n::encode(super::agent::guard::PROVIDER_STOP, &[]);
                    }
                }
                Ok(page)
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
        Ok(self.find_page_slugs_for_symbol_or_file(qualified_name, file_path)?.into_iter().next())
    }

    /// 精确符号、实际取证和文件归属依次降序；同页只返回一次，不把旧索引的关系当作已核实。
    pub fn find_page_slugs_for_symbol_or_file(
        &self, qualified_name: &str, file_path: &str,
    ) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT p.slug, p.base_commit_oid, p.index_generation FROM wiki_dependencies d
             JOIN wiki_documents p USING(page_id) LEFT JOIN wiki_nodes n USING(page_id)
             WHERE (?1 != '' AND d.dep_kind = 'cited_symbol' AND d.dep_key = ?1 AND (?2 = '' OR d.file_path = ?2))
                OR (?2 != '' AND d.file_path = ?2)
             GROUP BY p.page_id
             ORDER BY min(CASE WHEN d.dep_kind = 'cited_symbol' AND d.dep_key = ?1 THEN 0
                           WHEN d.observed = 1 OR d.dep_kind != 'owned_file' THEN 1 ELSE 2 END),
                      p.kind != 'module', n.position IS NULL, n.position, p.order_index, p.slug",
        ).map_err(map_db_err)?;
        let mut rows = stmt.query(params![qualified_name, file_path]).map_err(map_db_err)?;
        let mut versions = HashMap::new();
        let mut hits = Vec::new();
        while let Some(row) = rows.next().map_err(map_db_err)? {
            let generation: String = row.get(2).map_err(map_db_err)?;
            let commit: String = row.get(1).map_err(map_db_err)?;
            if generation.is_empty() || self.generation_matches(&mut versions, &commit, &generation) {
                hits.push(row.get(0).map_err(map_db_err)?);
            }
        }
        Ok(hits)
    }

    /// 保存或更新单符号 AI 深度解读缓存。
    pub fn save_symbol_note(&self, note: &WikiSymbolNoteRecord) -> Result<()> {
        if !super::catalog::safe_path(&note.file_path) {
            return Err(super::catalog::invalid_evidence());
        }
        self.check_generation()?;
        let tx = self.begin_write()?;
        if self.observed_version.get() != self.data_version()? {
            return Err(super::workspace::workspace_changed());
        }
        let markdown = &note.markdown;
        if note.status == WikiPageStatus::Ready && (markdown.trim().is_empty() || super::agent::guard::provider_stop(markdown)) {
            return Err(super::catalog::invalid_evidence());
        }
        tx.execute(
                "INSERT INTO wiki_symbol_notes (
                    qualified_name, symbol_name, symbol_kind, file_path,
                    start_line, end_line, blob_oid, module_slug,
                    base_commit_oid, language, model, prompt_version,
                    status, markdown, verified_citations_json, invalid_citations_json,
                    error_message, generated_at_millis, updated_at_millis
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
                 ON CONFLICT(qualified_name, file_path, symbol_kind, start_line, end_line, blob_oid) DO UPDATE SET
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
                    markdown,
                    serde_json::to_string(&note.verified_citations).unwrap_or_else(|_| "[]".into()),
                    serde_json::to_string(&note.invalid_citations).unwrap_or_else(|_| "[]".into()),
                    note.error_message,
                    note.generated_at_millis as i64,
                    note.updated_at_millis as i64,
                ],
            )
            .map_err(map_db_err)?;
        self.check_generation()?;
        self.commit_write(tx)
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
                 FROM wiki_symbol_notes WHERE qualified_name = ?1
                   AND (SELECT count(*) FROM wiki_symbol_notes WHERE qualified_name = ?1) = 1",
                params![qualified_name],
                read_symbol_note,
            )
            .optional()
            .map_err(map_db_err)
    }

    /// 先查定义位置和提交。同名笔记跨提交仅在目标文件的 Blob 也完全一致时复用。
    pub fn load_symbol_note_for_definition(
        &self, qualified_name: &str, file_path: &str, symbol_kind: &str,
        start_line: u32, end_line: u32, commit: &str,
    ) -> Result<Option<WikiSymbolNoteRecord>> {
        if !super::catalog::safe_path(file_path) || commit.is_empty() {
            return Ok(None);
        }
        let mut stmt = self.conn.prepare(
            "SELECT qualified_name, symbol_name, symbol_kind, file_path, start_line, end_line,
                 blob_oid, module_slug, base_commit_oid, language, model, prompt_version,
                 status, markdown, verified_citations_json, invalid_citations_json,
                 error_message, generated_at_millis, updated_at_millis
             FROM wiki_symbol_notes WHERE qualified_name = ?1 AND file_path = ?2 AND symbol_kind = ?3
             AND start_line = ?4 AND end_line = ?5",
        ).map_err(map_db_err)?;
        let notes = stmt.query_map(params![qualified_name, file_path, symbol_kind, start_line, end_line], read_symbol_note)
            .map_err(map_db_err)?.collect::<rusqlite::Result<Vec<_>>>().map_err(map_db_err)?;
        if notes.is_empty() { return Ok(None); }
        let blob = crate::GitService::open_repository(&self.repo_path).ok().and_then(|repo| {
            let id = crate::git::object_id::full_oid(repo.object_format(), commit).ok()?;
            let entry = repo.find_commit(id).ok()?.tree().ok()?.get_path(Path::new(file_path)).ok()?;
            matches!(entry.filemode(), 0o100644 | 0o100755).then(|| entry.id().to_string())
        });
        let mut matches = notes.into_iter().filter(|n| {
            if n.blob_oid.is_empty() { n.base_commit_oid == commit }
            else { blob.as_ref() == Some(&n.blob_oid) }
        });
        let first = matches.next();
        Ok(if matches.next().is_some() { None } else { first })
    }

    /// 返回当前已缓存 AI 深度解读的符号限定名集合（供左侧符号树显示 `AI` 微标）。
    pub fn list_ready_symbol_note_names(&self) -> Result<HashSet<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT qualified_name FROM wiki_symbol_notes GROUP BY qualified_name HAVING count(*) = 1 AND status = 'ready'")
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
            .query_map([], read_symbol_note)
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
                 FROM wiki_documents_fts f
                 JOIN wiki_documents p ON p.page_id = f.page_id
                 WHERE wiki_documents_fts MATCH ?1
                 ORDER BY bm25(wiki_documents_fts, 0.0, 4.0, 2.0, 1.0), p.order_index ASC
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
                    "SELECT p.slug, p.title, p.summary, p.status FROM wiki_documents p
                     LEFT JOIN wiki_nodes n ON n.page_id = p.page_id
                     WHERE lower(p.title) LIKE ?1 ESCAPE '\\'
                        OR lower(n.title) LIKE ?1 ESCAPE '\\'
                        OR lower(p.summary) LIKE ?1 ESCAPE '\\'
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
            .prepare("SELECT base_commit_oid FROM wiki_pages WHERE base_commit_oid != ''
                      UNION SELECT planned_commit_oid FROM wiki_catalog WHERE planned_commit_oid != ''")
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

fn read_symbol_note(row: &rusqlite::Row<'_>) -> rusqlite::Result<WikiSymbolNoteRecord> {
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
    if version > WIKI_SCHEMA_VERSION || expected.is_empty() || (clearing && !(1..=WIKI_SCHEMA_VERSION).contains(&version)) {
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
        // 只保存规划偏好也会创建库。仍须有独立仓库身份，不能误删空库或缺状态的正文库。
        let config_only = version == WIKI_SCHEMA_VERSION && conn.query_row(
            "SELECT plan_config IS NOT NULL AND NOT EXISTS(SELECT 1 FROM wiki_pages)
             FROM wiki_catalog WHERE id = 1", [], |row| row.get::<_, bool>(0),
        ).map_err(map_db_err)?;
        if version < 2 || (!notes_only && !config_only) {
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
        "INSERT INTO wiki_documents (
            page_id, slug, parent_slug, order_index, title, kind, summary,
            cluster_ids_json, owned_files_json, focus_symbols_json,
            status, base_commit_oid, language, model, prompt_version,
            markdown, verified_citations_json, invalid_citations_json,
            error_message, generated_at_millis, updated_at_millis
         ) VALUES (lower(hex(randomblob(16))), ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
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

fn insert_dep_row(tx: &rusqlite::Transaction<'_>, dep: &WikiPageDep, observed: bool) -> Result<()> {
    let written = tx.execute(
        "INSERT INTO wiki_dependencies (
            page_id, content_version, dep_kind, dep_key, file_path, start_line, end_line, blob_oid, observed
         ) SELECT page_id, content_version, ?2, ?3, ?4, ?5, ?6, ?7, ?8 FROM wiki_documents WHERE slug = ?1
         ON CONFLICT DO UPDATE SET observed = max(observed, excluded.observed), blob_oid = excluded.blob_oid",
        params![
            dep.page_slug,
            dep.dep_kind.as_str(),
            dep.dep_key,
            dep.file_path,
            i64::from(dep.start_line),
            i64::from(dep.end_line),
            dep.blob_oid,
            observed,
        ],
    )
    .map_err(map_db_err)?;
    if written != 1 { return Err(super::catalog::invalid_catalog()); }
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
