//! 工作区与固定提交共享提取和构图管线。未变文件跳过语法解析，所有关系由当前候选集合决定。

use crate::types::domain_ui_resources;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use super::discover::{DiscoveredFile, discover_files_cancellable};
use super::extract::{Extractor, FileExtractResult};
use super::graph::{
    EdgeType, GraphBuffer, NodeId, NodeLabel, calls_edge_properties,
    file_qualified_name, folder_qualified_name, lang_of_rel_path,
};
use super::resolve::Registry;
use super::store::{CodeIndexMeta, CodeIndexStore};
use super::reuse::{self, Records};
use super::{IndexPhase, IndexProgress};
use crate::types::Result;

#[derive(Clone, Debug, Default)]
pub struct IndexRunStats {
    pub files: usize,
    pub symbols: usize,
    pub edges: usize,
    pub calls: usize,
    pub duration_ms: u64,
}

pub struct PipelineOptions {
    /// 取消标志：在文件边界与阶段边界检查；取消后不落盘（增量保留旧库）。
    pub cancel: Arc<AtomicBool>,
    /// 进度回调（节流由管线内部保证：阶段切换或每 50 文件）。
    pub progress: Box<dyn FnMut(IndexProgress) + Send>,
}

impl PipelineOptions {
    pub fn new(cancel: Arc<AtomicBool>, progress: Box<dyn FnMut(IndexProgress) + Send>) -> Self {
        Self { cancel, progress }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

#[derive(Debug)]
pub enum RunOutcome {
    Completed(IndexRunStats),
    /// 增量检查后无任何变化，未写库。
    Unchanged,
    Cancelled,
}

/// 增量专用结果：无变化时零写入快速返回。
#[derive(Debug)]
pub enum IncrementalOutcome {
    NoChange,
    Updated(IndexRunStats),
}

/// 显式重建跳过复用。自动维护、开启开关和普通增量优先接续已有基准。
pub fn run_index(
    repo_root: &Path, db_path: &Path, force_full: bool, options: &mut PipelineOptions,
) -> Result<RunOutcome> {
    if options.cancelled() { return Ok(RunOutcome::Cancelled); }
    let data = reuse::data_dir(db_path, repo_root)?;
    let lease = if let Some(data) = &data {
        let Some(lease) = super::jobs::repository_lock(data, repo_root, "workspace", &options.cancel,
            options.progress.as_mut(), true)? else { return Ok(RunOutcome::Cancelled); };
        Some(lease)
    } else { None };
    // 把锁交给实际执行者，避免跨池等待时 Rayon 重入同仓库任务阻止外层释放锁。
    let owner = options.cancel.as_ref();
    let callback = &mut options.progress;
    let result = super::jobs::compute_pool().install(move || {
        let flag = AtomicBool::new(false);
        let cancel = if lease.is_some() { &flag } else { owner };
        let abandoned = || owner.load(Ordering::Relaxed) && !lease.as_ref().is_some_and(|lock| lock.subscribed());
        let mut report = |event| {
            if let Some(lease) = &lease { lease.publish(&event); }
            if !owner.load(Ordering::Relaxed) { callback(event); }
            if abandoned() {
                flag.store(true, Ordering::Relaxed);
            }
        };
        run_workspace(repo_root, db_path, data.as_deref(), force_full, cancel, &abandoned, &mut report)
    });
    if owner.load(Ordering::Relaxed) { Ok(RunOutcome::Cancelled) } else { result }
}

fn run_workspace(repo_root: &Path, db_path: &Path, data: Option<&Path>, force_full: bool,
    cancel: &AtomicBool, abandoned: &dyn Fn() -> bool, report: &mut (dyn FnMut(IndexProgress) + Send)) -> Result<RunOutcome> {
    let lock = super::jobs::database_lock(db_path);
    // Rayon 跨池等待可能执行其他排队任务；不能在重入任务里阻塞等待自己持有的库锁。
    let _guard = match lock.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Err(crate::types::GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THIS_REPOSITORY_IS_BEING_INDEXED_WAIT_FOR_THE_CURRENT_TASK_TO_FINISH, &[]))),
    };
    if cancel.load(Ordering::Relaxed) { return Ok(RunOutcome::Cancelled); }
    let _process_guard = super::jobs::database_process_lock(db_path)?;
    let started = Instant::now();
    let repo_name = repo_root.file_name().and_then(|n| n.to_str()).unwrap_or("repo");
    let branch = detect_branch(repo_root);
    report(progress(IndexPhase::Discover, 0, 0));
    let outcome = discover_files_cancellable(repo_root, Some(cancel))?;
    let files = outcome.files;
    if cancel.load(Ordering::Relaxed) { return Ok(RunOutcome::Cancelled); }
    let base = reuse::base(db_path, repo_root, None)?.filter(|_| !force_full);
    let format = crate::GitService::open_repository(repo_root).map(|repo| repo.object_format())
        .unwrap_or(git2::ObjectFormat::Sha1);
    let verify = !force_full && (base.is_some() || data.is_some());
    let mut records: Records = files.par_iter().map(|file| {
        let record = reuse::workspace_record(file, format, verify && !cancel.load(Ordering::Relaxed))?;
        Ok((file.rel_path.clone(), record))
    }).collect::<Result<_>>()?;
    if cancel.load(Ordering::Relaxed) { return Ok(RunOutcome::Cancelled); }
    let mut changed = base.as_ref().map(|b| b.changed(&records)).unwrap_or_default();
    if let Some(b) = &base && b.complete && changed.is_empty() && b.branch == branch
        && b.issues == outcome.issues { return Ok(RunOutcome::Unchanged); }
    let incremental = base.as_ref().is_some_and(|b| b.complete);
    if let Some(b) = &base {
        b.fill(&mut records, cancel)?;
        changed.extend(records.iter().filter(|(p, r)| r.needs_parse(p) && r.data.is_none()).map(|(p, _)| p.clone()));
    }
    drop(base);
    let mut guards = Vec::new();
    if !force_full && let Some(data) = data && let Ok(repo) = crate::GitService::open_repository(repo_root) {
        super::snapshot::fill_from_snapshots(data, repo_root, &repo, None, &mut records, cancel, &mut guards)?;
    }
    let reused = records.values().filter(|r| r.data.is_some()).count();
    let Some(graph) = build_graph(repo_name, &branch, &files, &outcome.issues, &mut records,
        Some(format), |file| read_source(file).map_err(|e| e.to_string()), cancel, report)?
        else { return Ok(RunOutcome::Cancelled); };
    report(progress(IndexPhase::Write, 0, 0));
    if cancel.load(Ordering::Relaxed) { return Ok(RunOutcome::Cancelled); }
    let meta = index_meta(repo_root, repo_name, &branch, if incremental { "incremental" } else { "full" });
    let mut store = CodeIndexStore::open(db_path)?;
    let written = if incremental {
        store.update_files_cancellable(&graph, &records, &meta, &changed, reused, cancel, abandoned)?
    } else {
        store.publish(&graph, &records, &meta, reused, cancel, abandoned)?
    };
    if !written { return Ok(RunOutcome::Cancelled); }
    Ok(RunOutcome::Completed(IndexRunStats {
        files: files.len(), symbols: graph.symbol_count(), edges: graph.edges.len(),
        calls: graph.edges.iter().filter(|edge| edge.etype == EdgeType::Calls).count(),
        duration_ms: started.elapsed().as_millis() as u64,
    }))
}

/// 增量便捷入口（仓库打开后的自动刷新）：无变化零写入。
pub fn run_incremental_if_stale(
    repo_root: &Path,
    db_path: &Path,
    options: &mut PipelineOptions,
) -> Result<IncrementalOutcome> {
    match run_index(repo_root, db_path, false, options)? {
        RunOutcome::Completed(stats) => Ok(IncrementalOutcome::Updated(stats)),
        RunOutcome::Unchanged | RunOutcome::Cancelled => Ok(IncrementalOutcome::NoChange),
    }
}

fn detect_branch(repo_root: &Path) -> String {
    crate::GitService::open_repository(repo_root)
        .ok()
        .and_then(|repo| {
            repo.head()
                .ok()
                .and_then(|head| head.shorthand().ok().map(str::to_string))
        })
        .unwrap_or_else(|| "unknown".to_string())
}

fn index_meta(repo_root: &Path, repo_name: &str, branch: &str, mode: &str) -> CodeIndexMeta {
    CodeIndexMeta {
        repo_name: repo_name.to_string(), repo_path: repo_root.to_string_lossy().to_string(),
        branch: branch.to_string(), indexed_at: now_millis(), duration_ms: 0, mode: mode.to_string(),
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// 结构 pass（参照 pass_structure.c）
// ---------------------------------------------------------------------------

pub(super) fn build_structure_pass(
    project: &str,
    branch: &str,
    files: &[&DiscoveredFile],
    graph: &mut GraphBuffer,
) {
    let project_id = graph.upsert_node(
        NodeLabel::Project,
        project,
        project.to_string(),
        "",
        0,
        0,
        "{}".to_string(),
    );
    let branch_id = graph.upsert_node(
        NodeLabel::Branch,
        branch,
        format!("{project}.branch.{branch}"),
        "",
        0,
        0,
        "{}".to_string(),
    );
    graph.add_edge(project_id, branch_id, EdgeType::HasBranch, "{}".to_string());

    // 目录链去重并按路径排序，保证 Folder 创建顺序父先于子且确定。
    let mut dirs = HashSet::new();
    for file in files {
        let mut path = file.rel_path.as_str();
        while let Some((parent, _)) = path.rsplit_once('/') {
            // 已收集的目录必定也已收集全部祖先，重复文件不用再走完整目录链。
            if !dirs.insert(parent) { break; }
            path = parent;
        }
    }
    let mut dirs: Vec<_> = dirs.into_iter().collect();
    dirs.sort();
    for dir in dirs {
        let qn = folder_qualified_name(project, &dir);
        let name = dir.rsplit('/').next_back().unwrap_or(&dir).to_string();
        let id = graph.upsert_node(
            NodeLabel::Folder,
            name,
            qn.clone(),
            "",
            0,
            0,
            "{}".to_string(),
        );
        let parent_qn = match dir.rsplit_once('/') {
            Some((parent, _)) => folder_qualified_name(project, parent),
            None => project.to_string(),
        };
        let parent_id = graph.find_by_qn(&parent_qn).unwrap_or(project_id);
        graph.add_edge(parent_id, id, EdgeType::ContainsFolder, "{}".to_string());
    }

    for f in files {
        let qn = file_qualified_name(project, &f.rel_path);
        let name = f
            .rel_path
            .rsplit('/')
            .next()
            .unwrap_or(&f.rel_path)
            .to_string();
        let file_id = graph.upsert_node(
            NodeLabel::File,
            name,
            qn,
            f.rel_path.clone(),
            0,
            0,
            serde_json::json!({ "line_count": 0, "coverage": initial_coverage(f) }).to_string(),
        );
        let dir = parent_dir(&f.rel_path);
        let parent_id = if dir.is_empty() {
            project_id
        } else {
            graph
                .find_by_qn(&folder_qualified_name(project, &dir))
                .unwrap_or(project_id)
        };
        graph.add_edge(parent_id, file_id, EdgeType::ContainsFile, "{}".to_string());
    }
}

fn parent_dir(rel_path: &str) -> String {
    match rel_path.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    }
}

fn is_parseable(file: &DiscoveredFile) -> bool {
    file.size <= super::PARSE_MAX_BYTES && lang_of_rel_path(&file.rel_path).is_some()
}

// ---------------------------------------------------------------------------
// 提取 pass（并行，参照 pass_parallel.c 阶段 3A）
// ---------------------------------------------------------------------------

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct ParseOutput {
    pub rel_path: String,
    pub result: Option<FileExtractResult>,
    pub line_count: usize,
    pub coverage: super::coverage::FileCoverage,
}

pub(super) fn progress(phase: IndexPhase, done: usize, total: usize) -> IndexProgress {
    let resource = match phase {
        IndexPhase::Discover => domain_ui_resources::DISCOVERED_FILES,
        IndexPhase::Parse => domain_ui_resources::INDEX_PROGRESS_PARSE,
        IndexPhase::Resolve => domain_ui_resources::INDEX_PROGRESS_RESOLVE,
        IndexPhase::Write => domain_ui_resources::INDEX_PROGRESS_WRITE,
    };
    let message = crate::ui_i18n::encode(resource, &[("done", &done.to_string()), ("total", &total.to_string())]);
    IndexProgress { phase, done, total, message }
}

pub(super) fn read_source(file: &DiscoveredFile) -> std::io::Result<Vec<u8>> {
    let meta = file.abs_path.symlink_metadata()?;
    if !meta.is_file() || !super::snapshot::plain_entry(&meta) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(&file.abs_path)?.take(super::PARSE_MAX_BYTES + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// 先建立目标结构，再按稳定路径顺序合并，避免命中缓存的顺序影响重载、导入和候选选择。
pub(super) fn build_graph(
    project: &str, branch: &str, files: &[DiscoveredFile], issues: &[super::FileCoverage],
    records: &mut Records, worktree: Option<git2::ObjectFormat>,
    mut read: impl FnMut(&DiscoveredFile) -> std::result::Result<Vec<u8>, String>,
    cancel: &AtomicBool, report: &mut (dyn FnMut(IndexProgress) + Send),
) -> Result<Option<GraphBuffer>> {
    let mut graph = GraphBuffer::new();
    let refs: Vec<_> = files.iter().collect();
    build_structure_pass(project, branch, &refs, &mut graph);
    let mut merger = GraphMerger::new(project);
    let targets: Vec<_> = refs.into_iter().filter(|file| is_parseable(file)).collect();
    let total = targets.iter().filter(|file| records[&file.rel_path].data.is_none()).count();
    let mut done = 0;
    report(progress(IndexPhase::Parse, 0, total));
    for batch in targets.chunks((super::jobs::worker_count() * 4).clamp(8, 64)) {
        if cancel.load(Ordering::Relaxed) { return Ok(None); }
        let mut cached = Vec::new();
        let mut prepared = Vec::new();
        for file in batch.iter().copied() {
            let record = records.get_mut(&file.rel_path).unwrap();
            if record.data.is_some() {
                cached.push(record.decode(&file.rel_path).ok_or_else(|| reuse::failure(reuse::INVALID))?);
                continue;
            }
            let bytes = read(file);
            if let Some(format) = worktree {
                // 从真正交给解析器的缓冲区计算内容身份，发现到解析之间文件可能发生变化。
                record.oid.clear();
                if let Ok(bytes) = &bytes && bytes.len() as u64 <= super::PARSE_MAX_BYTES {
                    record.size = bytes.len() as u64;
                    record.oid = git2::Oid::hash_object_ext(git2::ObjectType::Blob, bytes, format)?.to_string();
                }
            }
            prepared.push((file, bytes));
        }
        let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| super::jobs::compute_pool().install(|| {
            prepared.par_iter().map_init(Extractor::new, |extractor, (file, bytes)| {
                if cancel.load(Ordering::Relaxed) { return None; }
                Some(match bytes {
                    Ok(bytes) => parse_content(file, bytes, extractor),
                    Err(error) => ParseOutput { rel_path: file.rel_path.clone(), result: None, line_count: 0,
                        coverage: super::FileCoverage::new(&file.rel_path, "read_failed", error) },
                })
            }).flatten().collect::<Vec<_>>()
        }))).map_err(|_| reuse::failure(domain_ui_resources::THE_INDEX_PARSER_THREAD_FAILED_THE_PREVIOUS_INDEX_WAS_RETAINED))?;
        if cancel.load(Ordering::Relaxed) { return Ok(None); }
        for output in &parsed { records.get_mut(&output.rel_path).unwrap().save(output)?; }
        done += parsed.len();
        cached.extend(parsed);
        cached.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
        merger.merge_parsed(&mut graph, cached);
        report(progress(IndexPhase::Parse, done, total));
    }
    merger.resolve_pending(&mut graph, cancel, report)?;
    if cancel.load(Ordering::Relaxed) { return Ok(None); }
    super::coverage::attach_discovery_issues(&mut graph, issues);
    graph.release_build_indexes();
    Ok(Some(graph))
}

pub(super) fn parse_content(file: &DiscoveredFile, bytes: &[u8], extractor: &mut Extractor) -> ParseOutput {
    let mut output = ParseOutput {
        rel_path: file.rel_path.clone(),
        result: None,
        line_count: 0,
        coverage: initial_coverage(file),
    };
    if bytes.len() as u64 > super::PARSE_MAX_BYTES {
        output.coverage.status = "excluded".into();
        output.coverage.reason = "parse_size_limit".into();
        return output;
    }
    let Some(lang) = lang_of_rel_path(&file.rel_path) else {
        return output;
    };
    // 二进制嗅探：前 8KB 出现 NUL 视为二进制（与项目内其他嗅探口径一致）。
    let sniff_len = bytes.len().min(8192);
    if bytes[..sniff_len].contains(&0) {
        output.coverage.status = "excluded".into();
        output.coverage.reason = "binary_file".into();
        return output;
    }
    output.line_count = byte_line_count(&bytes);
    match extractor.extract(lang, bytes) {
        Ok(Some(result)) => {
            output.coverage.status = if result.error_ranges.is_empty() { "indexed" } else { "partial" }.into();
            output.coverage.error_ranges = result.error_ranges.clone();
            output.coverage.error_ranges_truncated = result.error_ranges_truncated;
            output.coverage.call_sites = result.calls.len();
            output.result = Some(result);
        }
        Ok(None) => { output.coverage.status = "parse_failed".into(); output.coverage.reason = "no_syntax_tree".into(); }
        Err(error) => { output.coverage.status = "parse_failed".into(); output.coverage.reason = error.to_string(); }
    }
    output
}

fn initial_coverage(file: &DiscoveredFile) -> super::coverage::FileCoverage {
    let (status, reason) = if file.size > super::PARSE_MAX_BYTES { ("excluded", "parse_size_limit") }
        else if lang_of_rel_path(&file.rel_path).is_none() { ("unsupported", "unsupported_language") }
        else { ("indexed", "") };
    super::coverage::FileCoverage::new(&file.rel_path, status, reason)
}

fn byte_line_count(bytes: &[u8]) -> usize {
    if bytes.is_empty() {
        return 0;
    }
    bytes.iter().filter(|&&b| b == b'\n').count() + usize::from(*bytes.last().unwrap() != b'\n')
}

// ---------------------------------------------------------------------------
// 合并与解析（参照 registry 构建 + calls pass）
// ---------------------------------------------------------------------------

/// 定义键：scope 链 \u{1} 名字。方法归属与调用来源定位共用。
fn def_key(scope: &[String], name: &str) -> String {
    let mut key = scope.join("\u{1}");
    key.push('\u{1}');
    key.push_str(name);
    key
}

pub(super) struct GraphMerger {
    project: String,
    def_index: HashMap<String, NodeId>,
    pending_types: Vec<(NodeId, super::extract::TypeRef)>,
}

impl GraphMerger {
    pub(super) fn new(project: &str) -> Self {
        Self {
            project: project.to_string(),
            def_index: HashMap::new(),
            pending_types: Vec::new(),
        }
    }

    pub(super) fn merge_parsed(&mut self, graph: &mut GraphBuffer, parsed: Vec<ParseOutput>) {

        for output in parsed {
            // 同名函数的归属只在当前文件内查找，不能复用上一文件的定义键。
            self.def_index.clear();
            let rel_path = output.rel_path.as_str();
            let file_qn = file_qualified_name(&self.project, rel_path);
            let Some(file_id) = graph.find_by_qn(&file_qn) else {
                continue;
            };
            graph.nodes[file_id as usize].properties = serde_json::json!({
                "line_count": output.line_count, "coverage": output.coverage }).to_string().into();
            let Some(result) = output.result else { continue; };

            // 导入 → Module 节点 + IMPORTS 边。
            let import_modules: Vec<String> = result
                .imports
                .iter()
                .filter(|i| !i.module.is_empty())
                .map(|i| i.module.clone())
                .collect();
            for module in &import_modules {
                let module_qn = format!("{}.mod.{module}", self.project);
                let module_id = graph.upsert_node(
                    NodeLabel::Module,
                    module.clone(),
                    module_qn,
                    "",
                    0,
                    0,
                    "{}".to_string(),
                );
                graph.add_edge(file_id, module_id, EdgeType::Imports, "{}".to_string());
            }

            // 定义 → 符号节点 + DEFINES / DEFINES_METHOD 边。
            let mut definition_ids = Vec::with_capacity(result.defs.len());
            for def in &result.defs {
                let qn = format!(
                    "{file_qn}{}.{}",
                    if def.scope.is_empty() {
                        String::new()
                    } else {
                        format!(".{}", def.scope.join("."))
                    },
                    def.name
                );
                let node_id = graph.add_symbol(
                    def.label,
                    def.name.clone(),
                    qn,
                    rel_path.to_string(),
                    def.start_line,
                    def.end_line,
                    serde_json::json!({ "signature": def.signature, "docstring": def.docstring, "scope": def.scope,
                        "java_parameters": def.java_parameters, "java_package": result.java_package,
                        "java_definition": def.java_definition }).to_string(),
                );
                definition_ids.push(node_id);
                self.def_index
                    .insert(def_key(&def.scope, &def.name), node_id);
                // 方法/字段挂到容器符号；顶层定义挂到文件。
                match def.scope.split_last() {
                    Some((container, parents)) => {
                        if let Some(&cid) = self.def_index.get(&def_key(parents, container)) {
                            graph.add_edge(cid, node_id, EdgeType::DefinesMethod, "{}".to_string());
                            continue;
                        }
                        graph.add_edge(file_id, node_id, EdgeType::Defines, "{}".to_string());
                    }
                    None => {
                        graph.add_edge(file_id, node_id, EdgeType::Defines, "{}".to_string());
                    }
                }
            }

            // 未解析的引用也跟随文件持久化，新增或移除同名候选时重新裁决。
            for tr in result.type_refs {
                if let Some(&host) = definition_ids.get(tr.definition_index) {
                    self.pending_types.push((host, tr));
                }
            }

            // 调用点采用类型化文件记录，导入表与路径只保留一份。
            let mut strings = HashMap::<String, Arc<str>>::new();
            let mut intern = |value: String| -> Arc<str> {
                Arc::clone(strings.entry(value.clone()).or_insert_with(|| Arc::from(value)))
            };
            let calls = result.calls.into_iter().map(|call| {
                let source = call.owner.as_ref()
                    .and_then(|owner| definition_ids.get(owner.definition_index))
                    .copied().unwrap_or(file_id);
                super::calls::StoredCall {
                    source_qn: Arc::clone(&graph.get(source).qualified_name),
                    callee_display: intern(call.callee_display), name: intern(call.name),
                    scope: intern(call.owner.map(|owner| owner.class_chain.join("\u{1}")).unwrap_or_default()),
                    line: call.line,
                    java: intern(call.java.map(|call| serde_json::to_string(&call).unwrap()).unwrap_or_default()),
                }
            }).collect();
            graph.call_records.insert(Arc::clone(&graph.get(file_id).file_path), super::calls::FileCalls { imports: import_modules, calls });

        }

    }

    fn resolve_pending(&mut self, graph: &mut GraphBuffer, cancel: &AtomicBool,
        report: &mut (dyn FnMut(IndexProgress) + Send)) -> Result<()> {
        report(progress(IndexPhase::Resolve, 0, 0));
        let mut paths: Vec<_> = graph.call_records.keys().cloned().collect();
        paths.sort();
        let registry = Registry::build(graph);
        let total = paths.iter().map(|path| graph.call_records[path].calls.len()).sum();
        let mut done = 0;
        for batch in paths.chunks(super::jobs::worker_count() * 2) {
            if cancel.load(Ordering::Relaxed) { return Ok(()); }
            let results: Vec<_> = super::jobs::compute_pool().install(|| batch.par_iter().map(|path| {
                let records = &graph.call_records[path];
                let imports = registry.imported_files(&records.imports);
                let mut memo = HashMap::<(Arc<str>, Arc<str>, Arc<str>, Arc<str>), Option<super::resolve::ResolvedTarget>>::new();
                let mut edges = HashMap::<(NodeId, NodeId), (super::resolve::ResolvedTarget, Arc<str>, usize, Vec<u32>)>::new();
                let mut unresolved = 0;
                let mut no_candidate = 0;
                for (index, call) in records.calls.iter().enumerate() {
                    if index % 512 == 0 && cancel.load(Ordering::Relaxed) { break; }
                    let key = (Arc::clone(&call.name), Arc::clone(&call.callee_display), Arc::clone(&call.scope), Arc::clone(&call.java));
                    let resolved = if let Some(target) = memo.get(&key) { target.clone() } else {
                        let scope: Vec<_> = call.scope.split('\u{1}').filter(|part| !part.is_empty()).map(str::to_string).collect();
                        let qualifier = qualifier_segment(&call.callee_display);
                        let java = serde_json::from_str(&call.java).ok();
                        let target = registry.resolve_typed(&call.name, path, &imports, qualifier.as_deref(), &scope, java.as_ref());
                        // 有界缓存防御生成代码中的大量不同表达式。
                        if memo.len() < 16384 { memo.insert(key, target.clone()); }
                        target
                    };
                    if let Some(target) = resolved {
                        if let Some(source) = graph.find_by_qn(&call.source_qn) {
                            let edge = edges.entry((source, target.id)).or_insert_with(|| (target, Arc::clone(&call.callee_display), 0, Vec::new()));
                            edge.2 += 1;
                            if edge.3.len() < 100 && call.line > 0 { edge.3.push(call.line); }
                        }
                    } else {
                        unresolved += 1;
                        if !registry.has_call_candidate(&call.name, path) { no_candidate += 1; }
                    }
                }
                let mut edges: Vec<_> = edges.into_iter().map(|((source, target), (resolved, callee, count, lines))| {
                    let mut properties: serde_json::Value = serde_json::from_str(&calls_edge_properties(&callee, resolved.confidence, resolved.strategy)).unwrap();
                    properties["call_sites"] = serde_json::json!({ "file_path": path, "count": count, "truncated": lines.len() < count, "lines": lines });
                    (source, target, properties.to_string())
                }).collect();
                edges.sort_by_key(|(source, target, _)| (*source, *target));
                (Arc::clone(path), edges, unresolved, no_candidate, records.calls.len())
            }).collect());
            for (path, edges, unresolved, no_candidate, count) in results {
                for (source, target, properties) in edges { graph.add_edge(source, target, EdgeType::Calls, properties); }
                if let Some(file_id) = graph.find_by_qn(&file_qualified_name(&self.project, &path)) {
                    let mut properties: serde_json::Value = serde_json::from_str(&graph.nodes[file_id as usize].properties).unwrap_or_default();
                    properties["coverage"]["unresolved_calls"] = serde_json::json!(unresolved);
                    properties["coverage"]["unresolved_no_candidate"] = serde_json::json!(no_candidate);
                    properties["coverage"]["unresolved_with_candidates"] = serde_json::json!(unresolved - no_candidate);
                    graph.nodes[file_id as usize].properties = properties.to_string().into();
                }
                done += count;
            }
            report(progress(IndexPhase::Resolve, done, total));
        }
        for (host_id, tr) in std::mem::take(&mut self.pending_types) {
            if let Some(target) = registry.resolve_type(&tr.name, &graph.get(host_id).file_path) {
                let etype = if tr.inherits {
                    EdgeType::Inherits
                } else {
                    EdgeType::Implements
                };
                graph.add_edge(host_id, target, etype, "{}".to_string());
            }
        }
        report(progress(IndexPhase::Resolve, total, total));
        Ok(())
    }
}

/// 限定表达式的完整前缀（`crate::git::open` → crate.git；
/// 单段调用返回 None）。
fn qualifier_segment(callee_display: &str) -> Option<String> {
    let segs: Vec<&str> = callee_display
        .split(['.', ':', '>'])
        .filter(|s| !s.is_empty())
        .collect();
    if segs.len() >= 2 {
        Some(segs[..segs.len() - 1].join("."))
    } else {
        None
    }
}
