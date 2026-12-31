//! 索引间只传递文件提取结果。路径和实际字节一致仍须用目标文件集合重建关系。

use super::pipeline::ParseOutput;
use super::snapshot::plain_entry;
use super::{CodeIndexStore, DiscoveredFile, MAX_INDEX_FILES, PARSE_MAX_BYTES};
use crate::types::{GitError, Result, domain_ui_resources};
use crate::ui_i18n::{LocalizedMessage, UiMessage};
use rusqlite::{Connection, OpenFlags, params};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

// 格式包含提取器、原始字节编码策略、文件过滤和全图解析规则。旧结果不得事后补盖内容标识。
pub(super) const FORMAT: &str = "raw-blob-v1/full-tree-v1/extract-v1/relations-v1";
pub(super) const MISMATCH: UiMessage = UiMessage::new(
    "code_index.identity_mismatch", "索引与目标仓库或提交不匹配，已保留原库。",
    "The index belongs to another repository or commit. The existing database was preserved.",
);
pub(super) const INVALID: UiMessage = UiMessage::new(
    "code_index.invalid_index", "无法验证索引格式或内容，已保留原库。",
    "The index format or contents could not be verified. The existing database was preserved.",
);

pub(super) fn failure(message: UiMessage) -> GitError {
    GitError::Localized(LocalizedMessage::new(message, &[]))
}

pub(super) fn database_error(e: rusqlite::Error) -> GitError {
    GitError::Localized(LocalizedMessage::new(domain_ui_resources::FAILED_TO_OPEN_THE_INDEX_DATABASE,
        &[("e", &e.to_string())]))
}

pub(super) fn identity(path: &Path) -> Result<String> {
    let canonical = fs::canonicalize(path)?;
    let value = canonical.to_str().ok_or_else(|| failure(MISMATCH))?;
    #[cfg(windows)]
    let value = value.to_lowercase();
    Ok(value.to_owned())
}

/// Windows 设置页使用 canonicalize 后的扩展路径，旧快照及评审也可能来自普通盘符路径。
/// 这些短键只用于查找候选，实际复用仍由库内的完整身份和目标清单决定。
pub(super) fn repo_keys(root: &Path) -> Result<Vec<String>> {
    let canonical = identity(root)?;
    let mut keys = vec![crate::ai::review_store::repo_key(&root.to_string_lossy())];
    let mut add = |value: &str| {
        let key = crate::ai::review_store::repo_key(value);
        if !keys.contains(&key) { keys.push(key); }
    };
    add(&canonical);
    #[cfg(windows)]
    if let Some(value) = canonical.strip_prefix(r"\\?\") {
        if let Some(share) = value.strip_prefix(r"unc\") { add(&format!(r"\\{share}")); }
        else { add(value); }
    }
    Ok(keys)
}

pub(super) fn workspace_paths(data: &Path, root: &Path) -> Result<Vec<PathBuf>> {
    Ok(repo_keys(root)?.into_iter().map(|key| data.join("code-index").join(key).join("index.db")).collect())
}

pub(super) fn data_dir(db: &Path, root: &Path) -> Result<Option<PathBuf>> {
    let Some(data) = db.ancestors().nth(3) else { return Ok(None); };
    Ok(workspace_paths(data, root)?.iter().any(|p| p == db).then(|| data.to_owned()))
}

pub(super) fn regular(path: &Path, directory: bool) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) if plain_entry(&meta) && if directory { meta.is_dir() } else { meta.is_file() } => Ok(true),
        Ok(_) => Err(failure(INVALID)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// SQLite 的普通只读连接也可能创建 WAL/SHM。无日志时使用 immutable，
/// 有未合并日志时只允许打开已有的 WAL 与共享内存，绝不绕过已提交的 WAL 内容。
pub(super) fn read_store(path: &Path) -> Result<Option<CodeIndexStore>> {
    if !regular(path, false)? { return Ok(None); }
    let sidecar = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    let wal = sidecar("-wal");
    let live = regular(&wal, false)? && wal.metadata()?.len() > 0;
    let shm = regular(&sidecar("-shm"), false)?;
    if (live && !shm) || regular(&sidecar("-journal"), false)? { return Err(failure(INVALID)); }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
    let conn = if live {
        Connection::open_with_flags(path, flags)
    } else {
        let mut uri = url::Url::from_file_path(std::path::absolute(path)?).map_err(|_| failure(INVALID))?;
        uri.set_query(Some("immutable=1"));
        Connection::open_with_flags(uri.as_str(), flags | OpenFlags::SQLITE_OPEN_URI)
    }.map_err(database_error)?;
    conn.execute_batch("PRAGMA query_only=ON; BEGIN").map_err(database_error)?;
    Ok(Some(CodeIndexStore { conn }))
}

#[derive(Default)]
pub(super) struct Record {
    pub oid: String,
    pub mode: i32,
    pub size: u64,
    pub mtime_ns: u64,
    // 发现但未读取的文件没有解析数据，不能以大小和时间冒充内容一致。
    pub data: Option<Vec<u8>>,
}

impl Record {
    pub fn needs_parse(&self, path: &str) -> bool {
        self.size <= PARSE_MAX_BYTES && super::graph::lang_of_rel_path(path).is_some()
    }

    pub fn save(&mut self, output: &ParseOutput) -> Result<()> {
        if !matches!(output.coverage.status.as_str(), "read_failed" | "parse_failed") && !self.oid.is_empty() {
            self.data = Some(serde_json::to_vec(output).map_err(|_| failure(INVALID))?);
        }
        Ok(())
    }

    pub fn decode(&self, path: &str) -> Option<ParseOutput> {
        let output: ParseOutput = serde_json::from_slice(self.data.as_deref()?).ok()?;
        (output.rel_path == path && output.coverage.path == path && match &output.result {
            Some(result) => matches!(output.coverage.status.as_str(), "indexed" | "partial")
                && result.calls.len() == output.coverage.call_sites
                && result.type_refs.iter().all(|r| r.definition_index < result.defs.len()),
            None => output.coverage.reason == "binary_file",
        }).then_some(output)
    }
}

pub(super) type Records = HashMap<String, Record>;

pub(super) struct Base {
    store: CodeIndexStore,
    pub records: Records,
    pub complete: bool,
    pub branch: String,
    pub issues: Vec<super::FileCoverage>,
    pub retry: HashSet<String>,
}

/// 每个候选独立持有同一只读事务直至提取结果读完。先核对完整身份，再考虑版本兼容性。
pub(super) fn base(path: &Path, root: &Path, commit: Option<&str>) -> Result<Option<Base>> {
    let Some(store) = read_store(path)? else { return Ok(None); };
    let conn = &store.conn;
    let meta = conn.prepare("SELECT key,value FROM meta").map_err(database_error)?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(database_error)?
        .collect::<rusqlite::Result<HashMap<_, _>>>().map_err(database_error)?;
    let get = |key: &str| meta.get(key).map(String::as_str).unwrap_or_default();
    if !matches!(get("schema_version"), "2" | "3" | "4") { return Err(failure(INVALID)); }
    if get("repo_path").is_empty() && get("generation").is_empty() { return Ok(None); }
    if get("repo_path").is_empty() || identity(Path::new(get("repo_path"))).ok() != Some(identity(root)?)
        || (cfg!(windows) && get("repo_name").to_lowercase() != root.file_name().unwrap_or_default().to_string_lossy().to_lowercase())
        || (!cfg!(windows) && get("repo_name") != root.file_name().unwrap_or_default().to_string_lossy())
        || match commit {
            Some(oid) => get("mode") != "commit_snapshot" || get("branch") != oid,
            None => !matches!(get("mode"), "incremental" | "full"),
        }
    { return Err(failure(MISMATCH)); }
    if !store.has_search_metadata() || get("parse_format") != FORMAT
        || get("schema_version") != super::CODE_INDEX_SCHEMA_VERSION.to_string() { return Ok(None); }
    if get("repo_identity") != identity(root)? { return Err(failure(MISMATCH)); }
    let mut records = Records::new();
    let mut retry = store.retry_files()?;
    {
        let mut stmt = conn.prepare("SELECT h.rel_path,h.sha256,h.mtime_ns,h.size,p.mode,p.data IS NOT NULL,
            json_extract(n.properties,'$.coverage.status'),c.file_path IS NOT NULL FROM file_hashes h
            LEFT JOIN file_parses p ON p.path=h.rel_path
            LEFT JOIN nodes n ON n.file_path=h.rel_path AND n.label='File'
            LEFT JOIN call_records c ON c.file_path=h.rel_path").map_err(database_error)?;
        let mut rows = stmt.query([]).map_err(database_error)?;
        while let Some(row) = rows.next().map_err(database_error)? {
            let path: String = row.get(0).map_err(database_error)?;
            let record = Record {
                oid: row.get(1).map_err(database_error)?, mtime_ns: row.get::<_, i64>(2).map_err(database_error)? as u64,
                size: row.get::<_, i64>(3).map_err(database_error)? as u64, mode: row.get::<_, Option<i32>>(4).map_err(database_error)?.unwrap_or_default(),
                data: None,
            };
            let status = row.get::<_, Option<String>>(6).map_err(database_error)?.unwrap_or_default();
            let parsed = record.needs_parse(&path);
            if !matches!(record.mode, 0o100644 | 0o100755)
                || (!matches!(status.as_str(), "indexed" | "partial" | "unsupported" | "excluded"))
                || (parsed && (!row.get::<_, bool>(5).map_err(database_error)? || record.oid.is_empty()))
                || (commit.is_some() && record.oid.is_empty())
                || (matches!(status.as_str(), "indexed" | "partial") && !row.get::<_, bool>(7).map_err(database_error)?)
            { retry.insert(path.clone()); }
            records.insert(path, record);
        }
    }
    // 缺少内容标识的历史解析结果不能靠现有字节追认。读取失败仍单独标记为可重试。
    if records.iter().any(|(path, record)| record.needs_parse(path) && record.oid.is_empty())
        && store.retry_files()?.is_empty() { return Ok(None); }
    let counts = super::store::read_counts(conn)?;
    let valid = conn.query_row("SELECT (SELECT count(*) FROM nodes_fts)=?1
        AND (SELECT count(*) FROM nodes WHERE label='File')=?2
        AND EXISTS(SELECT 1 FROM nodes WHERE label='Branch' AND name=?3)
        AND EXISTS(SELECT 1 FROM nodes WHERE label='Project' AND name=?4)",
        params![counts[0] as i64, records.len() as i64, get("branch"), get("repo_name")], |r| r.get::<_, bool>(0)).map_err(database_error)?;
    let issues = store.discovery_issues()?;
    let complete = valid && retry.is_empty() && records.len() <= MAX_INDEX_FILES
        && !get("generation").is_empty() && !get("coverage_summary").is_empty()
        && serde_json::from_str::<[usize; 5]>(get("counts")).ok() == Some(counts);
    Ok(Some(Base { store, records, complete, branch: get("branch").into(), issues, retry }))
}

impl Base {
    pub fn matches(&self, path: &str, target: &Record) -> bool {
        !self.retry.contains(path) && self.records.get(path).is_some_and(|old| {
            old.mode == target.mode && old.size == target.size && !target.oid.is_empty() && old.oid == target.oid
        })
    }

    pub fn changed(&self, target: &Records) -> HashSet<String> {
        let mut changed: HashSet<_> = self.records.keys().filter(|p| !target.contains_key(*p)).cloned().collect();
        for (path, record) in target {
            let same = if record.needs_parse(path) { self.matches(path, record) } else {
                !self.retry.contains(path) && self.records.get(path).is_some_and(|old|
                    old.size == record.size && old.mtime_ns == record.mtime_ns && old.mode == record.mode)
            };
            if !same { changed.insert(path.clone()); }
        }
        changed
    }

    /// 解码失败的文件继续尝试其他候选，授权判断以实际可用的文件数为准。
    pub fn fill(&self, target: &mut Records, cancelled: &AtomicBool) -> Result<usize> {
        let mut stmt = self.store.conn.prepare("SELECT data FROM file_parses WHERE path=?1").map_err(database_error)?;
        let mut reused = 0;
        for (path, record) in target {
            if cancelled.load(Ordering::Relaxed) { break; }
            if record.data.is_some() || !record.needs_parse(path) || !self.matches(path, record) { continue; }
            record.data = stmt.query_row([path], |r| r.get(0)).map_err(database_error)?;
            if record.decode(path).is_some() { reused += 1; } else { record.data = None; }
        }
        Ok(reused)
    }
}

/// 与图、FTS、调用记录和 generation 在同一事务发布。覆盖范围以目标清单为准。
pub(super) fn write(conn: &Connection, root: &Path, records: &Records, changed: Option<&HashSet<String>>,
    reused: usize, cancelled: &AtomicBool) -> Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS file_parses(
        path TEXT PRIMARY KEY REFERENCES file_hashes(rel_path) ON DELETE CASCADE,
        mode INTEGER NOT NULL, data BLOB);
        CREATE TABLE IF NOT EXISTS resource_versions(path TEXT PRIMARY KEY, generation TEXT NOT NULL,
        oid TEXT NOT NULL, version INTEGER NOT NULL);
        DELETE FROM resource_versions").map_err(database_error)?;
    let mut hash = conn.prepare("INSERT INTO file_hashes(rel_path,sha256,mtime_ns,size) VALUES(?1,?2,?3,?4)").map_err(database_error)?;
    let mut parse = conn.prepare("INSERT INTO file_parses(path,mode,data) VALUES(?1,?2,?3)").map_err(database_error)?;
    for (path, record) in records {
        if cancelled.load(Ordering::Relaxed) { return Ok(()); }
        if changed.is_some_and(|set| !set.contains(path)) { continue; }
        hash.execute(params![path, record.oid, record.mtime_ns as i64, record.size as i64]).map_err(database_error)?;
        parse.execute(params![path, record.mode, record.data]).map_err(database_error)?;
    }
    for (key, value) in [("parse_format", FORMAT), ("repo_identity", &identity(root)?), ("reused_files", &reused.to_string())] {
        conn.execute("INSERT OR REPLACE INTO meta(key,value) VALUES(?1,?2)", [key, value]).map_err(database_error)?;
    }
    Ok(())
}

pub(super) fn workspace_record(file: &DiscoveredFile, format: git2::ObjectFormat, verify: bool) -> Result<Record> {
    let mut record = Record { mode: 0o100644, size: file.size, mtime_ns: file.mtime_ns, ..Default::default() };
    #[cfg(unix)]
    if let Ok(meta) = file.abs_path.symlink_metadata() {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o100 != 0 { record.mode = 0o100755; }
    }
    if verify && record.needs_parse(&file.rel_path) && let Ok(bytes) = super::pipeline::read_source(file)
        && bytes.len() as u64 == file.size {
        record.oid = git2::Oid::hash_object_ext(git2::ObjectType::Blob, &bytes, format)?.to_string();
    }
    Ok(record)
}
