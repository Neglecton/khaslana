//! 从目标提交的 Git 对象构建独立索引，不 checkout，也不读取工作区源码。

use crate::types::domain_ui_resources;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use git2::{ObjectType, TreeWalkMode, TreeWalkResult};

use super::coverage::FileCoverage;
use super::discover::{DiscoveredFile, excluded_name};
use super::pipeline::{build_graph, progress};
use super::store::{CodeIndexMeta, CodeIndexStore, open_read_only_if_exists};
use super::{IndexPhase, IndexProgress, MAX_INDEX_FILES, jobs, reuse};
use crate::types::Result;

// 目录名和快照元数据只使用已确认存在的提交。旧缓存命中也不能跳过对象检查。
fn review_commit(repo_path: &Path, commit: &str) -> Result<git2::Oid> {
    let repo = crate::GitService::open_repository(repo_path)?;
    let oid = crate::git::object_id::full_oid(repo.object_format(), commit)?;
    Ok(repo.find_commit(oid)?.id())
}

fn snapshot_root(data_dir: &Path, repo_path: &Path) -> PathBuf {
    data_dir.join("code-index-snapshots")
        .join(crate::ai::review_store::repo_key(&repo_path.to_string_lossy()))
}

pub(super) fn plain_entry(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 { return false; }
    }
    !meta.is_symlink()
}

fn plain_dir(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_dir() && plain_entry(&meta))
}

fn invalid_snapshot_path() -> crate::types::GitError {
    crate::types::GitError::Localized(crate::ui_i18n::LocalizedMessage::new(
        domain_ui_resources::FAILED_TO_OPEN_THE_INDEX_DATABASE,
        &[("e", &std::io::Error::from(std::io::ErrorKind::InvalidInput).to_string())],
    ))
}

fn create_snapshot_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).map_err(|error| crate::types::GitError::Localized(
        crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_CREATE_THE_REVIEW_INDEX_DIRECTORY,
            &[("error", &error.to_string())]),
    ))?;
    if !plain_dir(path) { return Err(invalid_snapshot_path()); }
    Ok(())
}

pub fn commit_index_path(data_dir: &Path, repo_path: &Path, commit: &str) -> Result<PathBuf> {
    let oid = review_commit(repo_path, commit)?;
    let root = snapshot_root(data_dir, repo_path);
    create_snapshot_dir(root.parent().unwrap())?;
    create_snapshot_dir(&root)?;
    let dir = root.join(oid.to_string());
    create_snapshot_dir(&dir)?;
    Ok(dir.join("index.db"))
}

// 锁文件留在仓库目录，删快照时也不替换它。共享锁只覆盖登记使用者的短窗口，
// 长时间持有的是各提交自己的共享锁，其他提交仍可回收。
fn snapshot_lock(path: &Path, exclusive: bool) -> Result<File> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() && plain_entry(&meta) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(invalid_snapshot_path()),
    }
    let file = File::options().read(true).write(true).create(true).truncate(false)
        .open(path).map_err(|error| crate::types::GitError::Localized(crate::ui_i18n::LocalizedMessage::new(
            domain_ui_resources::FAILED_TO_OPEN_THE_INDEX_WRITE_LOCK, &[("error", &error.to_string())],
        )))?;
    let result = if exclusive { file.try_lock() } else { file.try_lock_shared() };
    result.map_err(|error| match error {
        fs::TryLockError::WouldBlock => crate::types::GitError::Localized(crate::ui_i18n::LocalizedMessage::new(
            domain_ui_resources::THE_REVIEW_INDEX_FOR_THIS_COMMIT_IS_BEING_BUILT_RETRY_LATER, &[],
        )),
        fs::TryLockError::Error(error) => crate::types::GitError::Localized(crate::ui_i18n::LocalizedMessage::new(
            domain_ui_resources::FAILED_TO_ACQUIRE_THE_INDEX_WRITE_LOCK, &[("error", &error.to_string())],
        )),
    })?;
    Ok(file)
}

/// 持有到最后一次快照查询完成，关闭句柄或进程退出自动解除保护。
#[derive(Debug)]
#[must_use]
pub struct CommitSnapshotGuard {
    _lease: File,
}

/// 接收 `commit_index_path` 返回的路径。先取得守卫再执行 ensure，避免建库和查询之间被 GC。
pub fn guard_commit_snapshot(db_path: &Path) -> Result<CommitSnapshotGuard> {
    let dir = db_path.parent().ok_or_else(invalid_snapshot_path)?;
    let root = dir.parent().ok_or_else(invalid_snapshot_path)?;
    let oid = dir.file_name().and_then(|name| name.to_str()).ok_or_else(invalid_snapshot_path)?;
    if !db_path.ends_with("index.db") || !matches!(oid.len(), 40 | 64)
        || !oid.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        || !root.parent().is_some_and(|p| p.ends_with("code-index-snapshots") && plain_dir(p))
        || !plain_dir(root)
    {
        return Err(invalid_snapshot_path());
    }
    let _gate = snapshot_lock(&root.join("gc.lock"), false)?;
    // 上一步计算路径后 GC 可能已经回收了旧目录，建库方可在保护下重新创建。
    create_snapshot_dir(dir)?;
    if !snapshot_files_only(dir) { return Err(invalid_snapshot_path()); }
    let lease = snapshot_lock(&dir.join("index.db.use"), false)?;
    Ok(CommitSnapshotGuard { _lease: lease })
}

/// 只读使用已核实的旧快照；未使用索引工具的评审和缺失的 Wiki 基准不创建空目录。
pub fn existing_commit_snapshot(
    data_dir: &Path, repo_path: &Path, commit: &str,
) -> Option<(PathBuf, CommitSnapshotGuard)> {
    let id = review_commit(repo_path, commit).ok()?;
    let oid = id.to_string();
    let root = snapshot_root(data_dir, repo_path);
    let db = root.join(&oid).join("index.db");
    let guard = read_guard(&root, &oid).ok()??;
    let base = reuse::base(&db, repo_path, Some(&oid)).ok()??;
    let repo = crate::GitService::open_repository(repo_path).ok()?;
    let target = discover_target(&repo, id, &AtomicBool::new(false)).ok()?.ok()?;
    target.ready(&base).then_some((db, guard))
}

pub fn ensure_commit_index(
    repo_path: &Path,
    commit: &str,
    db_path: &Path,
    cancelled: &AtomicBool,
) -> Result<bool> {
    ensure_commit_index_with_progress(repo_path, commit, db_path, cancelled, &mut |_| {})
}

/// 构建或复用目标提交快照索引，支持按同仓库旧快照的 Git `blob_oid` 增量复用未变动文件，
/// 并向调用方上报阶段与解析进度。
pub fn ensure_commit_index_with_progress(
    repo_path: &Path,
    commit: &str,
    db_path: &Path,
    cancelled: &AtomicBool,
    on_progress: &mut (dyn FnMut(IndexProgress) + Send),
) -> Result<bool> {
    if cancelled.load(Ordering::Relaxed) { return Ok(false); }
    let canonical = review_commit(repo_path, commit)?.to_string();
    let commit = canonical.as_str();
    if !db_path.ends_with(snapshot_root(Path::new(""), repo_path).join(commit).join("index.db")) {
        return Err(invalid_snapshot_path());
    }
    let _snapshot = guard_commit_snapshot(db_path)?;
    let data = db_path.ancestors().nth(4).ok_or_else(invalid_snapshot_path)?;
    match ensure_wiki_index(data, repo_path, commit, true, cancelled, on_progress)? {
        IndexAvailability::Ready => Ok(!cancelled.load(Ordering::Relaxed)),
        IndexAvailability::LimitExceeded => Err(crate::types::GitError::Localized(crate::ui_i18n::LocalizedMessage::new(
            domain_ui_resources::THE_REVIEW_INDEX_EXCEEDS_THE_LIMIT_OF_FILES, &[("MAX_INDEX_FILES", &MAX_INDEX_FILES.to_string())]))),
        _ if cancelled.load(Ordering::Relaxed) => Ok(false),
        _ => Err(reuse::failure(reuse::INVALID)),
    }
}

fn matches_snapshot(store: &CodeIndexStore, repo_path: &Path, commit: &str) -> bool {
    let project = repo_path.file_name().and_then(|name| name.to_str()).unwrap_or("repo");
    store.conn.query_row(
        "SELECT (SELECT value FROM meta WHERE key='mode') = 'commit_snapshot'
            AND (SELECT value FROM meta WHERE key='repo_path') = ?1
            AND (SELECT value FROM meta WHERE key='repo_name') = ?2
            AND (SELECT value FROM meta WHERE key='branch') = ?3
            AND EXISTS (SELECT 1 FROM nodes WHERE label='Branch' AND name=?3)",
        rusqlite::params![repo_path.to_string_lossy().as_ref(), project, commit],
        |row| row.get::<_, bool>(0),
    ).unwrap_or(false)
}

// 只处理引擎自身的文件。目录混有其他内容或任一成员是链接时，整份跳过。
const SNAPSHOT_FILES: &[&str] = &[
    "index.db", "index.db-wal", "index.db-shm", "index.db-journal", "index.db.lock", "index.db.use",
];

fn snapshot_files_only(dir: &Path) -> bool {
    plain_dir(dir) && fs::read_dir(dir).is_ok_and(|mut entries| entries.all(|entry| {
        let Ok(entry) = entry else { return false; };
        entry.file_name().to_str().is_some_and(|name| SNAPSHOT_FILES.contains(&name))
            && entry.metadata().is_ok_and(|meta| meta.is_file() && plain_entry(&meta))
    }))
}

fn snapshot_candidates(repo: &git2::Repository, root: &Path) -> Vec<String> {
    if !root.parent().is_some_and(plain_dir) || !plain_dir(root) { return Vec::new(); }
    let Ok(entries) = fs::read_dir(root) else { return Vec::new(); };
    let mut candidates = entries.flatten().filter_map(|entry| {
        let name = entry.file_name().into_string().ok()?;
        let oid = crate::git::object_id::full_oid(repo.object_format(), &name).ok()?;
        if oid.to_string() != name || !plain_dir(&entry.path()) { return None; }
        let meta = entry.path().join("index.db").symlink_metadata().ok()?;
        if !meta.is_file() || !plain_entry(&meta) || repo.find_commit(oid).is_err() { return None; }
        Some((name, meta.modified().ok()?))
    }).collect::<Vec<_>>();
    candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    candidates.into_iter().map(|(name, _)| name).collect()
}

fn open_snapshot(root: &Path, repo_path: &Path, commit: &str) -> Option<CodeIndexStore> {
    let dir = root.join(commit);
    if !snapshot_files_only(&dir) { return None; }
    let store = open_read_only_if_exists(&dir.join("index.db")).ok()??;
    matches_snapshot(&store, repo_path, commit).then_some(store)
}

// 探测和复用已有快照时只打开既有锁，不调用会创建目录或锁文件的写方入口。
fn read_guard(root: &Path, oid: &str) -> Result<Option<CommitSnapshotGuard>> {
    if !reuse::regular(root.parent().unwrap(), true)? || !reuse::regular(root, true)? { return Ok(None); }
    let gate = root.join("gc.lock");
    let _gate = if reuse::regular(&gate, false)? {
        let file = File::open(&gate)?;
        file.try_lock_shared().map_err(|_| reuse::failure(domain_ui_resources::THE_REVIEW_INDEX_FOR_THIS_COMMIT_IS_BEING_BUILT_RETRY_LATER))?;
        Some(file)
    } else { None };
    let dir = root.join(oid);
    if !reuse::regular(&dir, true)? || !reuse::regular(&dir.join("index.db"), false)? { return Ok(None); }
    if !snapshot_files_only(&dir) { return Err(invalid_snapshot_path()); }
    let path = dir.join("index.db.use");
    if !reuse::regular(&path, false)? { return Ok(None); }
    let lease = File::open(path)?;
    lease.try_lock_shared().map_err(|_| reuse::failure(domain_ui_resources::THE_REVIEW_INDEX_FOR_THIS_COMMIT_IS_BEING_BUILT_RETRY_LATER))?;
    Ok(Some(CommitSnapshotGuard { _lease: lease }))
}

pub(super) fn fill_from_snapshots(
    data: &Path, root: &Path, repo: &git2::Repository, skip: Option<&str>, records: &mut reuse::Records,
    cancel: &AtomicBool, guards: &mut Vec<CommitSnapshotGuard>,
) -> Result<bool> {
    let mut available = false;
    for key in reuse::repo_keys(root)? {
        let dir = data.join("code-index-snapshots").join(key);
        for oid in snapshot_candidates(repo, &dir) {
            if cancel.load(Ordering::Relaxed) { return Ok(false); }
            if skip == Some(oid.as_str()) && dir == snapshot_root(data, root) { continue; }
            if !records.values().any(|r| r.data.is_none()) { return Ok(available); }
            // 其他历史目录可能来自旧版本、已经回收或不属于本仓库，不据此改写目标。
            let Ok(Some(guard)) = read_guard(&dir, &oid) else { continue; };
            let Ok(Some(base)) = reuse::base(&dir.join(&oid).join("index.db"), root, Some(&oid)) else { continue; };
            available |= base.complete;
            if base.fill(records, cancel)? > 0 { guards.push(guard); }
            if records.iter().all(|(p,r)| !r.needs_parse(p) || r.data.is_some()) { return Ok(available); }
        }
    }
    Ok(available)
}

/// 固定提交索引的可用性。只有 Ready 可直接取得受保护的快照。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexAvailability {
    Ready,
    Syncable,
    Building,
    NeedsConfirmation,
    Incomplete,
    LimitExceeded,
}

#[derive(Default)]
struct Target {
    files: Vec<DiscoveredFile>,
    records: reuse::Records,
    blobs: HashMap<String, git2::Oid>,
    issues: Vec<FileCoverage>,
    guards: Vec<CommitSnapshotGuard>,
}

impl Target {
    fn ready(&self, base: &reuse::Base) -> bool {
        base.complete && base.records.len() == self.records.len() && base.issues == self.issues
            && self.records.iter().all(|(path, record)| base.matches(path, record))
    }
}

/// 仅从提交树发现文件，不访问工作区、Git 暂存区或用户过滤器。
fn discover_target(repo: &git2::Repository, oid: git2::Oid, cancelled: &AtomicBool)
    -> Result<std::result::Result<Target, IndexAvailability>> {
    let tree = repo.find_commit(oid)?.tree()?;
    let mut target = Target::default();
    let mut limit = false;
    let walked = tree.walk(TreeWalkMode::PreOrder, |prefix, entry| {
        if cancelled.load(Ordering::Relaxed) { return TreeWalkResult::Abort; }
        let Ok(name) = entry.name() else {
            target.issues.push(FileCoverage::new(prefix, "excluded", "non_utf8_path"));
            return TreeWalkResult::Skip;
        };
        let path = format!("{prefix}{name}");
        let directory = entry.kind() == Some(ObjectType::Tree);
        if excluded_name(name, directory) || entry.filemode() == 0o120000 || entry.kind() == Some(ObjectType::Commit) {
            target.issues.push(FileCoverage::new(&path, "excluded", "filtered_snapshot_entry"));
            return if directory { TreeWalkResult::Skip } else { TreeWalkResult::Ok };
        }
        if entry.kind() != Some(ObjectType::Blob) { return TreeWalkResult::Ok; }
        if target.records.len() >= MAX_INDEX_FILES {
            limit = true;
            return TreeWalkResult::Abort;
        }
        let blob = entry.id();
        target.blobs.insert(path.clone(), blob);
        target.records.insert(path, reuse::Record { oid: blob.to_string(), mode: entry.filemode(), ..Default::default() });
        TreeWalkResult::Ok
    });
    if limit { return Ok(Err(IndexAvailability::LimitExceeded)); }
    if cancelled.load(Ordering::Relaxed) { return Ok(Err(IndexAvailability::Incomplete)); }
    walked?;
    let odb = repo.odb()?;
    let mut sizes = HashMap::new();
    for (path, record) in &mut target.records {
        if cancelled.load(Ordering::Relaxed) { return Ok(Err(IndexAvailability::Incomplete)); }
        let id = target.blobs[path];
        let size = if let Some(&size) = sizes.get(&id) { size } else {
            let Ok((size, ObjectType::Blob)) = odb.read_header(id) else { return Ok(Err(IndexAvailability::Incomplete)); };
            sizes.insert(id, size as u64);
            size as u64
        };
        record.size = size;
        target.files.push(DiscoveredFile { rel_path: path.clone(), abs_path: PathBuf::new(), size, mtime_ns: 0 });
    }
    target.files.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(Ok(target))
}

fn check_target(data: &Path, root: &Path, repo: &git2::Repository, oid: git2::Oid,
    cancelled: &AtomicBool, prepare: bool) -> Result<(IndexAvailability, Option<Target>)> {
    use IndexAvailability::*;
    let mut target = match discover_target(repo, oid, cancelled)? {
        Ok(target) => target,
        Err(state) => return Ok((state, None)),
    };
    let commit = oid.to_string();
    let dir = snapshot_root(data, root);
    let db = dir.join(&commit).join("index.db");
    let guard = read_guard(&dir, &commit)?;
    let mut incomplete = false;
    let mut available = false;
    if let Some(base) = reuse::base(&db, root, Some(&commit))? {
        if guard.is_some() && target.ready(&base) {
            return Ok((Ready, None));
        }
        incomplete = true;
        if let Some(guard) = guard {
            base.fill(&mut target.records, cancelled)?;
            target.guards.push(guard);
        }
    }
    for path in reuse::workspace_paths(data, root)? {
        let parent = path.parent().unwrap();
        if !reuse::regular(parent.parent().unwrap(), true)? || !reuse::regular(parent, true)? { continue; }
        if let Some(base) = reuse::base(&path, root, None)? {
            incomplete |= !base.retry.is_empty();
            available |= base.complete;
            base.fill(&mut target.records, cancelled)?;
        }
    }
    available |= fill_from_snapshots(data, root, repo, Some(&commit), &mut target.records, cancelled, &mut target.guards)?;
    if cancelled.load(Ordering::Relaxed) { return Ok((Incomplete, None)); }
    let needed = target.records.iter().filter(|(p, r)| r.needs_parse(p)).count();
    let reused = target.records.values().filter(|r| r.data.is_some()).count();
    // 只要有未变文件就保留，变动过半时也不丢弃可靠结果。全部必须重解析才需要全量授权。
    let state = if incomplete && !prepare && (reused < needed || !available) { Incomplete }
        else if reused > 0 || (needed == 0 && available) { Syncable }
        else { NeedsConfirmation };
    Ok((state, Some(target)))
}

/// 只读探测。目录、锁、SQLite 伴生文件均不能因为进入确认而创建。
pub fn probe_index(data_dir: &Path, repo_path: &Path, commit: &str) -> Result<IndexAvailability> {
    let oid = review_commit(repo_path, commit)?;
    let db = snapshot_root(data_dir, repo_path).join(oid.to_string()).join("index.db");
    if jobs::building(data_dir, repo_path)? || jobs::locked(&db.with_file_name("index.db.lock"))? {
        return Ok(IndexAvailability::Building);
    }
    let repo = crate::GitService::open_repository(repo_path)?;
    let (state, _) = check_target(data_dir, repo_path, &repo, oid, &AtomicBool::new(false), false)?;
    Ok(state)
}

/// 只授权本次仓库和不可变提交。等待者不占索引池，取得两层锁后按当前基准重新裁决。
pub fn ensure_wiki_index(
    data_dir: &Path, repo_path: &Path, commit: &str, allow_full: bool, cancelled: &AtomicBool,
    on_progress: &mut (dyn FnMut(IndexProgress) + Send),
) -> Result<IndexAvailability> {
    use IndexAvailability::*;
    if cancelled.load(Ordering::Relaxed) { return Ok(Incomplete); }
    let oid = review_commit(repo_path, commit)?;
    let commit = oid.to_string();
    let db = snapshot_root(data_dir, repo_path).join(&commit).join("index.db");
    let writer_path = db.with_file_name("index.db.lock");
    if !jobs::building(data_dir, repo_path)? && !jobs::locked(&writer_path)? {
        let repo = crate::GitService::open_repository(repo_path)?;
        let (state, target) = check_target(data_dir, repo_path, &repo, oid, cancelled, true)?;
        if target.is_none() || (state == NeedsConfirmation && !allow_full) { return Ok(state); }
    }
    let Some(lease) = jobs::repository_lock(data_dir, repo_path, &commit, cancelled, on_progress, true)?
        else { return Ok(Incomplete); };
    let db = commit_index_path(data_dir, repo_path, &commit)?;
    let guard = guard_commit_snapshot(&db)?;
    let lock = jobs::database_lock(&db);
    while jobs::locked(&writer_path)? || matches!(lock.try_lock(), Err(std::sync::TryLockError::WouldBlock)) {
        if cancelled.load(Ordering::Relaxed) { return Ok(Incomplete); }
        jobs::wait_turn();
    }
    // 跨池安装期间 Rayon 可重入其他仓库任务。把锁和同步计算移入同一闭包，避免等锁者
    // 恰好重入持锁调用栈，导致它自己等待外层返回才能释放的锁。
    let result = jobs::index_task_pool().install(move || jobs::compute_pool().install(move || {
        let _guard = guard;
        let _thread = match lock.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Ok(Building),
        };
        let _writer = jobs::database_process_lock(&db)?;
        let flag = AtomicBool::new(false);
        let abandoned = || cancelled.load(Ordering::Relaxed) && !lease.subscribed();
        let mut report = |event| {
            lease.publish(&event);
            if !cancelled.load(Ordering::Relaxed) { on_progress(event); }
            if abandoned() { flag.store(true, Ordering::Relaxed); }
        };
        report(progress(IndexPhase::Discover, 0, 0));
        let repo = crate::GitService::open_repository(repo_path)?;
        let (state, target) = check_target(data_dir, repo_path, &repo, oid, &flag, true)?;
        let Some(mut target) = target else { return Ok(state); };
        if state == NeedsConfirmation && !allow_full { return Ok(state); }
        let project = repo_path.file_name().and_then(|s| s.to_str()).unwrap_or("repo");
        let reused = target.records.values().filter(|r| r.data.is_some()).count();
        let Some(graph) = build_graph(project, &commit, &target.files, &target.issues, &mut target.records,
            None, |file| repo.find_blob(target.blobs[&file.rel_path]).map(|blob| blob.content().to_vec())
                .map_err(|e| e.to_string()), &flag, &mut report)? else { return Ok(Incomplete); };
        // 读取失败或中途取消不能覆盖上一代已发布的数据。
        if target.records.iter().any(|(path, record)| record.needs_parse(path) && record.data.is_none()) {
            return Ok(Incomplete);
        }
        report(progress(IndexPhase::Write, 0, 0));
        if flag.load(Ordering::Relaxed) { return Ok(Incomplete); }
        let mut store = CodeIndexStore::open(&db)?;
        let written = store.publish(&graph, &target.records, &CodeIndexMeta {
            repo_name: project.into(), repo_path: repo_path.to_string_lossy().into_owned(),
            branch: commit.clone(), mode: "commit_snapshot".into(), ..Default::default()
        }, reused, &flag, &abandoned)?;
        drop(store);
        if !written { return Ok(Incomplete); }
        let (state, _) = check_target(data_dir, repo_path, &repo, oid, &flag, false)?;
        Ok(state)
    }));
    if cancelled.load(Ordering::Relaxed) { Ok(Incomplete) } else { result }
}

/// 单仓库提交快照目录的默认保留上限。
pub const DEFAULT_MAX_COMMIT_SNAPSHOTS: usize = 8;

fn remove_snapshot(root: &Path, repo_path: &Path, commit: &str) -> Option<()> {
    // 此锁在待删目录之外。即使 Windows 要先关掉目录内句柄，也不会有新读者或构建者进入。
    let _gate = snapshot_lock(&root.join("gc.lock"), true).ok()?;
    let dir = root.join(commit);
    let db = dir.join("index.db");
    if !snapshot_files_only(&dir) { return None; }
    let lock = super::jobs::database_lock(&db);
    let _thread = lock.try_lock().ok()?;
    let lease = snapshot_lock(&dir.join("index.db.use"), true).ok()?;
    let writer = super::jobs::database_process_lock(&db).ok()?;
    // 枚举到删除之间可能重建过，持锁复核身份并在删除前关闭 SQLite 句柄。
    drop(open_snapshot(root, repo_path, commit)?);
    fs::remove_file(&db).ok()?;
    drop(writer);
    drop(lease);
    for file in &SNAPSHOT_FILES[1..] {
        match fs::remove_file(dir.join(file)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    // 不递归删除，检查后新出现的未知文件也要保留。
    fs::remove_dir(dir).ok()
}

/// 只计算已核实为当前仓库提交快照的目录，按数据库修改时间优先回收最旧的未保护项。
pub fn prune_commit_snapshots(
    data_dir: &Path,
    repo_path: &Path,
    protected_commits: &HashSet<String>,
    max_keep: usize,
) -> usize {
    let root = snapshot_root(data_dir, repo_path);
    if !root.parent().is_some_and(plain_dir) || !plain_dir(&root) { return 0; }
    let Ok(repo) = crate::GitService::open_repository(repo_path) else { return 0; };
    // 多实例不能各按同一份过期计数淘汰；扫描期间仍允许读者登记。
    let Ok(_prune) = snapshot_lock(&root.join("prune.lock"), true) else { return 0; };
    let snapshots: Vec<_> = snapshot_candidates(&repo, &root).into_iter()
        .filter(|name| open_snapshot(&root, repo_path, name).is_some())
        .collect();
    let excess = snapshots.len().saturating_sub(max_keep);
    let mut removed = 0;
    for commit in snapshots.into_iter().rev() {
        if removed == excess { break; }
        if !protected_commits.contains(&commit) && remove_snapshot(&root, repo_path, &commit).is_some() {
            removed += 1;
        }
    }
    removed
}
