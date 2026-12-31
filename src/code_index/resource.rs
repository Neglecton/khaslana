//! 按需核对单个已发现资源，版本仅绑定基础图与该路径，不保存正文。

use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use git2::{ObjectFormat, ObjectType, Oid};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use crate::types::Result;
use super::reuse::{self, database_error, failure, INVALID, MISMATCH};
use super::PARSE_MAX_BYTES;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexResourceVersion {
    pub generation: String,
    pub path: String,
    pub content_oid: String,
    pub version: i64,
    repo: String,
    commit: Option<String>,
    mode: i32,
}

impl IndexResourceVersion {
    /// 解析器需用同一份实际读取的字节匹配令牌，防止两次读取间文件被替换。
    pub fn matches_bytes(&self, bytes: &[u8]) -> bool {
        let format = if self.content_oid.len() == 64 { ObjectFormat::Sha256 } else { ObjectFormat::Sha1 };
        Oid::hash_object_ext(ObjectType::Blob, bytes, format).is_ok_and(|id| id.to_string() == self.content_oid)
    }
}

pub(super) fn workspace_bytes(root: &Path, path: &str) -> Result<Vec<u8>> {
    let mut file = root.to_owned();
    let mut parts = path.split('/').peekable();
    while let Some(name) = parts.next() {
        if name.is_empty() || matches!(name, "." | "..") || name.eq_ignore_ascii_case(".git")
            || name.contains([':', '\\']) { return Err(failure(INVALID)); }
        file.push(name);
        if !reuse::regular(&file, parts.peek().is_some())? { return Err(failure(INVALID)); }
    }
    let mut bytes = Vec::new();
    std::fs::File::open(file)?.take(PARSE_MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > PARSE_MAX_BYTES { return Err(failure(INVALID)); }
    Ok(bytes)
}

fn read(conn: &Connection, root: &Path, commit: Option<&str>, path: &str) -> Result<IndexResourceVersion> {
    let repo = crate::GitService::open_repository(root)?;
    let identity = reuse::identity(root)?;
    let commit = commit.map(|value| crate::git::object_id::full_oid(repo.object_format(), value)
        .map(|oid| oid.to_string())).transpose()?;
    let (generation, mode, blob): (String, i32, String) = conn.query_row(
        "SELECT (SELECT value FROM meta WHERE key='generation'),p.mode,f.sha256
         FROM file_hashes f JOIN file_parses p ON p.path=f.rel_path WHERE f.rel_path=?1
         AND (SELECT value FROM meta WHERE key='repo_identity')=?2
         AND (SELECT value FROM meta WHERE key='parse_format')=?3
         AND ((?4 IS NULL AND (SELECT value FROM meta WHERE key='mode') IN ('incremental','full'))
           OR (?4 IS NOT NULL AND (SELECT value FROM meta WHERE key='mode')='commit_snapshot'
           AND (SELECT value FROM meta WHERE key='branch')=?4))",
        params![path, identity, reuse::FORMAT, commit], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional().map_err(database_error)?.ok_or_else(|| failure(MISMATCH))?;
    let content_oid = if let Some(oid) = &commit {
        let oid = crate::git::object_id::full_oid(repo.object_format(), oid)?;
        let entry = repo.find_commit(oid)?.tree()?.get_path(Path::new(path))?;
        if !matches!(mode, 0o100644 | 0o100755) || mode != entry.filemode() || blob != entry.id().to_string() {
            return Err(failure(MISMATCH));
        }
        blob
    } else {
        Oid::hash_object_ext(ObjectType::Blob, &workspace_bytes(root, path)?, repo.object_format())?.to_string()
    };
    let version = conn.query_row("SELECT version FROM resource_versions WHERE path=?1 AND generation=?2",
        params![path, generation], |r| r.get(0)).optional().map_err(database_error)?.unwrap_or(0);
    Ok(IndexResourceVersion { generation, path: path.into(), content_oid, version, repo: identity, commit, mode })
}

/// 调用方先应用权限与路径策略。固定快照由调用方持有 CommitSnapshotGuard 至发布结束。
pub fn index_resource_version(db_path: &Path, repo_path: &Path, commit: Option<&str>, path: &str)
    -> Result<IndexResourceVersion> {
    let store = reuse::read_store(db_path)?.ok_or_else(|| failure(INVALID))?;
    read(&store.conn, repo_path, commit, path)
}

/// 只核对本次任务依赖的版本。在 Wiki 提交前及展示派生证据前分别调用。
pub fn index_resource_is_current(db_path: &Path, repo_path: &Path, expected: &IndexResourceVersion) -> Result<bool> {
    let Some(store) = reuse::read_store(db_path)? else { return Ok(false); };
    match read(&store.conn, repo_path, expected.commit.as_deref(), &expected.path) {
        Ok(version) => Ok(&version == expected),
        Err(error) if error.is_message(MISMATCH.key) => Ok(false),
        Err(error) => Err(error),
    }
}

/// 事务内比较代际和实际内容；幂等重试不推进同一内容的版本，其他路径的分页不失效。
pub fn publish_index_resource_version(db_path: &Path, repo_path: &Path, expected: &IndexResourceVersion,
    cancelled: &AtomicBool) -> Result<Option<IndexResourceVersion>> {
    if cancelled.load(Ordering::Relaxed) || !reuse::regular(db_path, false)? { return Ok(None); }
    let _writer = super::jobs::database_process_lock(db_path)?;
    let mut conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(database_error)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate).map_err(database_error)?;
    let mut current = match read(&tx, repo_path, expected.commit.as_deref(), &expected.path) {
        Ok(v) if &v == expected => v,
        Ok(_) => return Ok(None),
        Err(error) if error.is_message(MISMATCH.key) => return Ok(None),
        Err(error) => return Err(error),
    };
    let changed = tx.execute("INSERT INTO resource_versions(path,generation,oid,version) VALUES(?1,?2,?3,1)
        ON CONFLICT(path) DO UPDATE SET generation=excluded.generation, oid=excluded.oid,
          version=CASE WHEN generation<>excluded.generation THEN 1 ELSE version+1 END
        WHERE generation<>excluded.generation OR oid<>excluded.oid",
        params![current.path, current.generation, current.content_oid]).map_err(database_error)?;
    if changed != 0 { current.version += 1; }
    if cancelled.load(Ordering::Relaxed) { return Ok(None); }
    tx.commit().map_err(database_error)?;
    Ok(Some(current))
}
