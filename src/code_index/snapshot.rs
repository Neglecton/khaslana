//! 从目标提交的 Git 对象构建独立索引，不 checkout，也不读取工作区源码。

use crate::types::domain_ui_resources;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use git2::{ObjectType, TreeWalkMode, TreeWalkResult};
use rayon::prelude::*;

use super::coverage::{FileCoverage, attach_discovery_issues};
use super::discover::{DiscoveredFile, excluded_name};
use super::graph::{EdgeType, GraphBuffer, NodeLabel, lang_of_rel_path};
use super::pipeline::{
    GraphMerger, ParseOutput, PipelineOptions, build_structure_pass, java_getter_names,
    parse_content,
};
use super::store::{CodeIndexMeta, CodeIndexStore, open_read_only_if_exists};
use super::{Extractor, IndexPhase, IndexProgress, MAX_INDEX_FILES, PARSE_MAX_BYTES};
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

fn plain_entry(meta: &fs::Metadata) -> bool {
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
pub(crate) fn existing_commit_snapshot(
    data_dir: &Path, repo_path: &Path, commit: &str,
) -> Option<(PathBuf, CommitSnapshotGuard)> {
    let oid = review_commit(repo_path, commit).ok()?.to_string();
    let root = snapshot_root(data_dir, repo_path);
    let (_, guard) = open_guarded_snapshot(&root, repo_path, &oid)?;
    Some((root.join(oid).join("index.db"), guard))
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
    // 已有快照的只读复用不必排队等待其他仓库的全量任务。
    if commit_index_ready(repo_path, commit, db_path)? { return Ok(!cancelled.load(Ordering::Relaxed)); }
    // 同提交并发评审共用建库锁；只串行化快照构建，不占用 Git 工作区锁。
    let lock = super::jobs::database_lock(db_path);
    super::jobs::index_task_pool().install(|| {
        let _guard = match lock.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return Err(crate::types::GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_REVIEW_INDEX_FOR_THIS_COMMIT_IS_BEING_BUILT_RETRY_LATER, &[]))),
        };
        if cancelled.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let _process_guard = super::jobs::database_process_lock(db_path)?;
        if commit_index_ready(repo_path, commit, db_path)? { return Ok(!cancelled.load(Ordering::Relaxed)); }
        build_commit_index_with_progress(repo_path, commit, db_path, cancelled, on_progress)
    })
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

fn commit_index_ready(repo_path: &Path, commit: &str, db_path: &Path) -> Result<bool> {
    let Some(store) = open_read_only_if_exists(db_path)? else { return Ok(false); };
    Ok(matches_snapshot(&store, repo_path, commit)
        && store.has_search_metadata() && store.retry_files()?.is_empty())
}

struct SnapshotTreeEntry {
    file: DiscoveredFile,
    blob_id: git2::Oid,
    blob_hex: String,
    header_error: Option<String>,
}

fn report_snapshot_progress(
    on_progress: &mut (dyn FnMut(IndexProgress) + Send),
    phase: IndexPhase,
    done: usize,
    total: usize,
) {
    let done_s = done.to_string();
    let total_s = total.to_string();
    let resource = match phase {
        IndexPhase::Discover => domain_ui_resources::DISCOVERED_FILES,
        IndexPhase::Parse => domain_ui_resources::INDEX_PROGRESS_PARSE,
        IndexPhase::Resolve => domain_ui_resources::INDEX_PROGRESS_RESOLVE,
        IndexPhase::Write => domain_ui_resources::INDEX_PROGRESS_WRITE,
    };
    let message = crate::ui_i18n::encode(resource, &[("done", &done_s), ("total", &total_s)]);
    on_progress(IndexProgress {
        phase,
        done,
        total,
        message,
    });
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

fn open_guarded_snapshot(
    root: &Path, repo_path: &Path, commit: &str,
) -> Option<(CodeIndexStore, CommitSnapshotGuard)> {
    if !root.parent().is_some_and(plain_dir) || !plain_dir(root) { return None; }
    let _gate = snapshot_lock(&root.join("gc.lock"), false).ok()?;
    let store = open_snapshot(root, repo_path, commit)?;
    let lease = snapshot_lock(&root.join(commit).join("index.db.use"), false).ok()?;
    Some((store, CommitSnapshotGuard { _lease: lease }))
}

/// 基准快照在载入图之后仍需多次查询调用记录，整个增量阶段都保留其共享锁。
struct SnapshotBase {
    store: CodeIndexStore,
    blobs: HashMap<String, String>,
    _guard: CommitSnapshotGuard,
}

fn find_reusable_base_snapshot(
    repo: &git2::Repository,
    repo_path: &Path,
    target_db_path: &Path,
) -> Option<SnapshotBase> {
    let target_dir = target_db_path.parent()?;
    let root = target_dir.parent()?;
    for name in snapshot_candidates(repo, root) {
        let dir = root.join(&name);
        if dir == target_dir { continue; }
        let Some((store, guard)) = open_guarded_snapshot(root, repo_path, &name) else { continue; };
        if store.has_search_metadata()
            && let Ok(blobs) = store.load_file_blob_oids() && !blobs.is_empty()
        {
            return Some(SnapshotBase { store, blobs, _guard: guard });
        }
    }
    None
}

/// 将指定快照文件列表分批读取 Git Blob 并在共用计算池中并行执行 tree-sitter 解析。
fn parse_snapshot_entries_parallel(
    repo: &git2::Repository,
    entries: &[&SnapshotTreeEntry],
    cancelled: &AtomicBool,
    on_progress: &mut (dyn FnMut(IndexProgress) + Send),
    mut on_batch: impl FnMut(Vec<ParseOutput>),
) -> Result<bool> {
    let parse_targets: Vec<&SnapshotTreeEntry> = entries
        .iter()
        .copied()
        .filter(|e| {
            e.header_error.is_some()
                || (e.file.size <= PARSE_MAX_BYTES && lang_of_rel_path(&e.file.rel_path).is_some())
        })
        .collect();
    let total = parse_targets.len();
    report_snapshot_progress(on_progress, IndexPhase::Parse, 0, total);
    if total == 0 {
        return Ok(true);
    }

    let batch_size = (super::jobs::worker_count() * 8).max(16);
    let mut done = 0usize;
    for batch in parse_targets.chunks(batch_size) {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(false);
        }
        // `git2::Repository` 非 Sync：按批在当前线程读取字节向量后交由 rayon 并行解析。
        let mut prepared: Vec<(&DiscoveredFile, std::result::Result<Vec<u8>, String>)> =
            Vec::with_capacity(batch.len());
        for entry in batch {
            if let Some(ref err) = entry.header_error {
                prepared.push((&entry.file, Err(err.clone())));
            } else {
                match repo.find_blob(entry.blob_id) {
                    Ok(blob) => prepared.push((&entry.file, Ok(blob.content().to_vec()))),
                    Err(err) => prepared.push((&entry.file, Err(err.to_string()))),
                }
            }
        }

        let mut parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            super::jobs::compute_pool().install(|| {
                prepared
                    .par_iter()
                    .map_init(Extractor::new, |extractor, (file, content)| {
                        if cancelled.load(Ordering::Relaxed) {
                            return None;
                        }
                        let output = match content {
                            Ok(bytes) => parse_content(file, bytes, extractor),
                            Err(err) => ParseOutput {
                                rel_path: file.rel_path.clone(),
                                result: None,
                                line_count: 0,
                                coverage: FileCoverage::new(&file.rel_path, "read_failed", err),
                            },
                        };
                        Some(output)
                    })
                    .filter_map(|o| o)
                    .collect::<Vec<_>>()
            })
        }))
        .map_err(|_| {
            crate::types::GitError::Localized(crate::ui_i18n::LocalizedMessage::new(
                domain_ui_resources::THE_INDEX_PARSER_THREAD_FAILED_THE_PREVIOUS_INDEX_WAS_RETAINED,
                &[],
            ))
        })?;

        if cancelled.load(Ordering::Relaxed) {
            return Ok(false);
        }
        done += parsed.len();
        parsed.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        on_batch(parsed);
        report_snapshot_progress(on_progress, IndexPhase::Parse, done, total);
    }
    Ok(true)
}

fn build_commit_index_with_progress(
    repo_path: &Path,
    commit: &str,
    db_path: &Path,
    cancelled: &AtomicBool,
    on_progress: &mut (dyn FnMut(IndexProgress) + Send),
) -> Result<bool> {
    report_snapshot_progress(on_progress, IndexPhase::Discover, 0, 0);
    let repo = crate::GitService::open_repository(repo_path)?;
    let oid = crate::git::object_id::full_oid(repo.object_format(), commit)?;
    let tree = repo.find_commit(oid)?.tree()?;
    let mut entries: Vec<SnapshotTreeEntry> = Vec::new();
    let mut issues = Vec::new();
    let mut limit_hit = false;
    let walked = tree.walk(TreeWalkMode::PreOrder, |prefix, entry| {
        if cancelled.load(Ordering::Relaxed) {
            return TreeWalkResult::Abort;
        }
        let Ok(name) = entry.name() else {
            issues.push(FileCoverage::new(prefix, "excluded", "non_utf8_path"));
            return TreeWalkResult::Skip;
        };
        let path = format!("{prefix}{name}");
        let directory = entry.kind() == Some(ObjectType::Tree);
        if excluded_name(name, directory)
            || entry.filemode() == 0o120000
            || entry.kind() == Some(ObjectType::Commit)
        {
            issues.push(FileCoverage::new(
                &path,
                "excluded",
                "filtered_snapshot_entry",
            ));
            return if directory {
                TreeWalkResult::Skip
            } else {
                TreeWalkResult::Ok
            };
        }
        if entry.kind() != Some(ObjectType::Blob) {
            return TreeWalkResult::Ok;
        }
        if entries.len() >= MAX_INDEX_FILES {
            limit_hit = true;
            return TreeWalkResult::Abort;
        }
        let blob_id = entry.id();
        let (size, header_error) = match repo.odb().and_then(|odb| odb.read_header(blob_id)) {
            Ok((size, _)) => (size as u64, None),
            Err(error) => (0, Some(error.to_string())),
        };
        entries.push(SnapshotTreeEntry {
            file: DiscoveredFile {
                rel_path: path,
                abs_path: PathBuf::new(),
                size,
                mtime_ns: 0,
            },
            blob_id,
            blob_hex: blob_id.to_string(),
            header_error,
        });
        TreeWalkResult::Ok
    });
    if cancelled.load(Ordering::Relaxed) {
        return Ok(false);
    }
    if limit_hit {
        return Err(crate::types::GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_REVIEW_INDEX_EXCEEDS_THE_LIMIT_OF_FILES, &[("MAX_INDEX_FILES", &format!("{}", MAX_INDEX_FILES))])));
    }
    walked?;

    let project = repo_path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("repo");
    let blob_hashes: Vec<(String, String, u64)> = entries
        .iter()
        .map(|e| (e.file.rel_path.clone(), e.blob_hex.clone(), e.file.size))
        .collect();

    // 尝试从同仓库最近一份可用提交快照按 `blob_oid` 增量复用未改动文件。
    let mut reused_files = 0usize;
    let mut graph_opt: Option<GraphBuffer> = None;

    if let Some(base) = find_reusable_base_snapshot(&repo, repo_path, db_path) {
        let base_store = &base.store;
        let old_blobs = &base.blobs;
        let retry_files = base_store.retry_files()?;
        let new_paths: HashSet<&str> = entries.iter().map(|e| e.file.rel_path.as_str()).collect();
        let mut changed_entries: Vec<&SnapshotTreeEntry> = Vec::new();
        for entry in &entries {
            let unchanged = old_blobs
                .get(&entry.file.rel_path)
                .is_some_and(|old_oid| old_oid == &entry.blob_hex)
                && !retry_files.contains(&entry.file.rel_path)
                && entry.header_error.is_none();
            if !unchanged {
                changed_entries.push(entry);
            }
        }
        let deleted_paths: HashSet<String> = old_blobs
            .keys()
            .filter(|p| !new_paths.contains(p.as_str()))
            .cloned()
            .collect();
        let purge_set: HashSet<String> = changed_entries
            .iter()
            .map(|e| e.file.rel_path.clone())
            .chain(deleted_paths.iter().cloned())
            .collect();

        // 变更及删除文件占比 ≤ 50% 时启用增量复用；否则直接走全量并行构建。
        if purge_set.len() * 2 <= entries.len().max(1)
            && let Ok(mut graph) = base_store.load_graph()
        {
            reused_files = entries.len().saturating_sub(changed_entries.len());

            // 1. 捕获幸存文件指向待清除文件的非 CALLS 入边，重解析后恢复。
            let mut inbound_snapshot: Vec<(String, String, EdgeType, String)> = Vec::new();
            for edge in &graph.edges {
                let src_file = &graph.get(edge.source).file_path;
                let tgt_file = &graph.get(edge.target).file_path;
                let src_survives = src_file.is_empty() || !purge_set.contains(src_file.as_ref());
                if src_survives
                    && !tgt_file.is_empty()
                    && purge_set.contains(tgt_file.as_ref())
                    && edge.etype != EdgeType::Calls
                {
                    inbound_snapshot.push((
                        graph.get(edge.source).qualified_name.to_string(),
                        graph.get(edge.target).qualified_name.to_string(),
                        edge.etype,
                        edge.properties.to_string(),
                    ));
                }
            }

            let mut changed_names: HashSet<String> = graph
                .nodes
                .iter()
                .filter(|node| node.label.is_symbol() && purge_set.contains(node.file_path.as_ref()))
                .map(|node| node.name.clone())
                .collect();
            for node in graph.nodes.iter().filter(|node| {
                node.label == NodeLabel::Field
                    && purge_set.contains(node.file_path.as_ref())
                    && lang_of_rel_path(&node.file_path) == Some(super::LangId::Java)
            }) {
                changed_names.extend(java_getter_names(&node.name));
            }

            // 2. 清除变更与删除文件的旧节点/边，并重建新提交 Branch 及变更文件结构节点。
            graph.purge_files(&purge_set);
            // 旧目录的限定名与替换它的新文件相同，须在结构重建之前释放。
            graph.prune_stale_structure(project, commit);
            let changed_file_refs: Vec<&DiscoveredFile> =
                changed_entries.iter().map(|e| &e.file).collect();
            build_structure_pass(project, commit, &changed_file_refs, &mut graph);

            // 3. 仅对变更文件并行解析 tree-sitter AST，并记录新增/改动符号名。
            let mut merger = GraphMerger::new(project);
            if !parse_snapshot_entries_parallel(
                &repo,
                &changed_entries,
                cancelled,
                on_progress,
                |parsed| {
                    changed_names.extend(
                        parsed
                            .iter()
                            .filter_map(|output| output.result.as_ref())
                            .flat_map(|result| result.defs.iter().map(|def| def.name.clone())),
                    );
                    for output in &parsed {
                        if lang_of_rel_path(&output.rel_path) == Some(super::LangId::Java)
                            && let Some(result) = &output.result
                        {
                            for def in result
                                .defs
                                .iter()
                                .filter(|def| def.label == NodeLabel::Field)
                            {
                                changed_names.extend(java_getter_names(&def.name));
                            }
                        }
                    }
                    merger.merge_parsed(&mut graph, parsed);
                },
            )? {
                return Ok(false);
            }

            // 4. 仅重算变更文件与引用变更符号名的调用文件的 CALLS 边，其余未受影响 CALLS 边保持不动；
            //    同时载入全部幸存文件的 call_records 以便新快照落盘后可继续链式增量复用。
            let mut affected = purge_set.clone();
            if let Ok(callers) = base_store.callers_for_names(&changed_names) {
                affected.extend(callers);
            }
            base_store.load_surviving_call_records(&mut graph, &purge_set)?;
            report_snapshot_progress(on_progress, IndexPhase::Resolve, 0, affected.len());
            merger.set_resolve_paths(affected);
            let mut options = PipelineOptions::new(
                std::sync::Arc::new(AtomicBool::new(false)),
                Box::new(|_| {}),
            );
            merger.resolve_pending_cancellable(&mut graph, &mut options, Some(cancelled))?;
            if cancelled.load(Ordering::Relaxed) {
                return Ok(false);
            }

            // 5. 恢复幸存跨文件非调用入边，清扫孤儿模块。
            for (src_qn, tgt_qn, etype, props) in &inbound_snapshot {
                if let (Some(src), Some(tgt)) = (graph.find_by_qn(src_qn), graph.find_by_qn(tgt_qn))
                {
                    graph.add_edge(src, tgt, *etype, props.clone());
                }
            }
            graph.prune_orphan_modules();
            attach_discovery_issues(&mut graph, &issues);
            drop(merger);
            graph.release_build_indexes();
            graph_opt = Some(graph);
        }
    }

    // 回退路径：首次建库或大跨度重构（变动 > 50%）走全量并行解析。
    let graph = if let Some(graph) = graph_opt {
        graph
    } else {
        reused_files = 0;
        let mut graph = GraphBuffer::new();
        let file_refs: Vec<&DiscoveredFile> = entries.iter().map(|e| &e.file).collect();
        build_structure_pass(project, commit, &file_refs, &mut graph);
        let mut merger = GraphMerger::new(project);
        let all_refs: Vec<&SnapshotTreeEntry> = entries.iter().collect();
        if !parse_snapshot_entries_parallel(
            &repo,
            &all_refs,
            cancelled,
            on_progress,
            |parsed| merger.merge_parsed(&mut graph, parsed),
        )? {
            return Ok(false);
        }
        report_snapshot_progress(on_progress, IndexPhase::Resolve, 0, entries.len());
        let mut options = PipelineOptions::new(
            std::sync::Arc::new(AtomicBool::new(false)),
            Box::new(|_| {}),
        );
        merger.resolve_pending_cancellable(&mut graph, &mut options, Some(cancelled))?;
        if cancelled.load(Ordering::Relaxed) {
            return Ok(false);
        }
        attach_discovery_issues(&mut graph, &issues);
        drop(merger);
        graph.release_build_indexes();
        graph
    };

    report_snapshot_progress(on_progress, IndexPhase::Write, 0, 0);
    let mut store = CodeIndexStore::open(db_path)?;
    if !store.replace_snapshot_cancellable(
        &graph,
        &blob_hashes,
        &CodeIndexMeta {
            repo_name: project.into(),
            repo_path: repo_path.to_string_lossy().into_owned(),
            branch: commit.into(),
            mode: "commit_snapshot".into(),
            ..Default::default()
        },
        reused_files,
        Some(cancelled),
    )? {
        return Ok(false);
    }
    Ok(true)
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
