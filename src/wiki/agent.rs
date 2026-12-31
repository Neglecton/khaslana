//! Code Wiki 生成编排器（大纲规划、单页全量/增量生成、总览术语表与单符号微解读）。
//!
//! 所有 AI 生成均复用共享 `agent_loop` 与 `CommitReadOnlyTools`（含敏感文件拒读），
//! 并在落盘前经 `citations::verify_and_sanitize_markdown` 完成 0 Token 引文校验。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use git2::Repository;

use crate::GitService;
use crate::ai::agent_loop::{WikiLoop, wait_while_active};
use crate::ai::messages::ai_error;
use crate::ai::client::ChatClient;
use crate::ai::commit_tools::{CommitReadOnlyTools, CommitToolsConfig};
use crate::code_index::{
    IndexProgress, commit_index_path, ensure_commit_index_with_progress, open_read_only_if_exists,
};
use crate::language::TaskLanguages;
use crate::types::{GitError, Result, domain_ui_resources};

use super::citations::verify_and_sanitize_markdown;
use super::access::WikiAccessPolicy;
use super::downstream::{build_page_downstream_summary, build_symbol_downstream_summary};
use super::prompt::{
    clamp_glossary, glossary_summary_prompts_with_options, outline_prompts_with_options,
    page_generation_messages_with_options, parse_and_normalize_outline, symbol_note_messages_with_options,
};
use super::symbol_lens::SymbolLensModel;
use super::{
    RepoClusterGraph, WIKI_PROMPT_VERSION, WikiDepKind, WikiPageDep, WikiPageKind, WikiPageRecord,
    WikiPageStatus, WikiSymbolNoteRecord, now_unix_millis, wiki_error,
};

mod assessment;
pub(crate) mod guard;

pub use assessment::{WikiExploration, assess_chapter};

/// 总览、章节和目录规划共用文档生成预算，按任务实际所需的证据提前结束探索。
pub const WIKI_PAGE_MAX_TOOL_ROUNDS: usize = 120;
pub const WIKI_PAGE_MAX_TOOL_CALLS: usize = 120;
pub const WIKI_PAGE_MAX_TOOL_RESULT_CHARS: usize = 12_000;
pub const WIKI_PAGE_MAX_TOTAL_TOOL_CHARS: usize = 400_000;

/// 单符号 AI 深度解读（Symbol Wiki Lens）预算护栏（与 AI 评审高上限对齐，支持下游全链深解）。
pub const SYMBOL_NOTE_MAX_TOOL_ROUNDS: usize = 120;
pub const SYMBOL_NOTE_MAX_TOOL_CALLS: usize = 120;
pub const SYMBOL_NOTE_MAX_TOOL_RESULT_CHARS: usize = 12_000;
pub const SYMBOL_NOTE_MAX_TOTAL_TOOL_CHARS: usize = 400_000;

/// 批量队列连续失败上限：达到后自动暂停队列，防止限流或配额耗尽时继续空转。
pub const WIKI_QUEUE_MAX_CONSECUTIVE_FAILURES: usize = 3;

const SNAPSHOT_BUSY_MAX_RETRIES: usize = 5;
pub(crate) const OUTLINE_MAX_JSON_RETRIES: usize = 2;

/// 规划仅透传阶段、已核对的工具摘要与字符统计，不暴露未校验的模型响应。
#[derive(Clone, Debug)]
pub enum WikiPlanActivity {
    ToolActivity(String),
    /// `step` 0=准备范围，1=探索，2=组织目录，3=校验。
    Stage {
        step: u8,
        done: usize,
        total: usize,
        message: String,
    },
    /// 发起新一次模型请求。
    RequestStarted,
    /// 流式输出增量统计（仅传字符计数，用于实时反映思考或接收进度）。
    StreamChars {
        content_chars: usize,
        reasoning_chars: usize,
    },
}

/// 每页新建一个选项快照。同页评估、生成与限流重试共享取证历史和累计用量。
#[derive(Clone, Default)]
pub struct WikiGenerationOptions {
    pub preferences: super::preferences::WikiAiPreferences,
    pub policy: super::access::WikiAccessPolicy,
    pub template: String,
    /// 已挂载章节的代表性证据路径。仅作总览查证线索，不能代替工具读取或引文。
    pub overview_topics: Vec<(String, String)>,
    /// 章节角色以当前已挂载的树为准，不从历史页面的 parent_slug 推断。
    pub chapter: super::catalog::ChapterContext,
    /// 宿主按本次范围核对过的当前章节职责。受限任务不能回退使用旧页面摘要。
    pub chapter_summary: Option<String>,
    /// 供应商提供的整个上下文窗口，不能用 max_tokens（输出上限）代替。
    pub context_window_tokens: Option<usize>,
    /// 目录规划借此报告请求用量和网络重试。
    pub progress: Option<std::sync::Arc<dyn Fn(String) + Send + Sync>>,
    /// 目录规划细粒度活动回调（探索、工具、请求开始、思考和接收字符数）。
    pub activity: Option<std::sync::Arc<dyn Fn(WikiPlanActivity) + Send + Sync>>,
    pub usage: std::sync::Arc<std::sync::Mutex<WikiGenerationStats>>,
    /// 仅用于同一章节，跨任务续写时与 usage 一并转移，保留新任务的策略及回调。
    pub exploration: WikiExploration,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WikiGenerationStats {
    pub rounds: usize,
    pub calls: usize,
    pub result_chars: usize,
    pub requests: usize,
    pub retries: usize,
    /// 单次请求的输入峰值估算，不含输出上限，也不代表实际计费量。
    pub estimated_tokens: usize,
    pub finish_reason: Option<String>,
    pub failure_reason: Option<String>,
    /// 只保留声明过的工具名和计数。参数、路径、工具正文不进入诊断。
    pub recent_tools: Vec<&'static str>,
    pub repeated_rounds: usize,
    pub tool_errors: usize,
}

impl WikiGenerationOptions {
    /// 新规划器共享网络重试、统计及窗口检查。JSON 纠错由相应契约的校验器控制。
    pub fn request_wiki_text(
        &self,
        client: &ChatClient,
        messages: &[crate::ai::client::AgentChatMessage],
        languages: TaskLanguages,
        cancelled: &AtomicBool,
        retry: bool,
    ) -> Result<Option<String>> {
        WikiLoop { options: self, client, languages, cancelled }.plain(messages.to_vec(), retry, true)
    }

    pub fn stats(&self) -> WikiGenerationStats {
        self.usage.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn update_stats(&self, update: impl FnOnce(&mut WikiGenerationStats)) {
        update(&mut self.usage.lock().unwrap_or_else(|e| e.into_inner()));
    }

    pub(crate) fn active(&self, cancelled: &AtomicBool) -> Result<bool> {
        if cancelled.load(Ordering::Acquire) {
            return Ok(false);
        }
        let check = self.policy.check();
        if cancelled.load(Ordering::Acquire) {
            return Ok(false);
        }
        check.map(|_| true)
    }
}

pub(crate) fn scope_error() -> GitError {
    ai_error!("ai.wiki.scope", "Wiki 证据不在本次所选范围内，请检查所选提交和路径", "Wiki evidence is outside the selected scope. Check the selected commit and paths.")
}

/// 受限时不复用全库生成的名称、摘要、符号或边。只从允许的路径重新构造骨架，
/// 临时分组编号不能反推出原始簇名或未授权文件的数量。
fn scoped_graph(graph: &RepoClusterGraph, policy: &WikiAccessPolicy, commit: &str) -> Option<RepoClusterGraph> {
    if !policy.is_restricted() && (graph.commit_oid.is_empty() || graph.commit_oid == commit) {
        return None;
    }
    let mut scoped = RepoClusterGraph { commit_oid: commit.into(), ..Default::default() };
    if !graph.commit_oid.is_empty() && graph.commit_oid != commit {
        return Some(scoped);
    }
    for cluster in &graph.clusters {
        let mut seen = HashSet::new();
        let files = cluster.top_files.iter().chain(&cluster.all_files)
            .filter(|p| policy.allows(p) && seen.insert(p.as_str())).cloned().collect::<Vec<_>>();
        if files.is_empty() { continue; }
        scoped.total_files += files.len();
        let id = format!("group-{}", scoped.clusters.len() + 1);
        scoped.clusters.push(super::ModuleCluster {
            suggested_name: id.clone(), id, file_count: files.len(),
            top_files: files.iter().take(16).cloned().collect(), all_files: files,
            ..Default::default()
        });
    }
    Some(scoped)
}

fn project_material(repo_path: &Path, commit: &str, policy: &WikiAccessPolicy) -> Vec<(String, String)> {
    super::access::project_context(repo_path, commit, policy).ok().into_iter()
        .map(|text| ("project_context".into(), text)).collect()
}

fn downstream_material(policy: &WikiAccessPolicy, summary: super::downstream::DownstreamTreeSummary) -> Option<String> {
    if summary.total_nodes == 0 || summary.involved_files.iter().any(|file| !policy.allows(file)) {
        return None;
    }
    // 只登记图谱提供的真实定义位置，不信任模型自行生成的行号。
    for line in summary.formatted_markdown.lines() {
        if let Some((_, rest)) = line.rsplit_once(" (")
            && let Some((location, _)) = rest.split_once(')')
            && let Some((path, range)) = location.rsplit_once(":L")
            && summary.involved_files.iter().any(|file| file == path)
            && let Some((start, end)) = range.split_once("-L")
            && let (Ok(start), Ok(end)) = (start.parse(), end.parse())
        {
            policy.record_evidence(path, start, end);
        }
    }
    Some(summary.formatted_markdown)
}

fn check_verified(policy: &WikiAccessPolicy, verified: &super::citations::CitationVerifyOutcome) -> Result<()> {
    if verified.deps.iter().any(|dep| !policy.allows(&dep.file_path))
        || verified.invalid.iter().filter_map(|item| super::citations::parse_source_uri(&item.raw_uri))
            .any(|source| !policy.allows(&source.file_path))
        || verified.sanitized_markdown.trim().is_empty()
    {
        return Err(scope_error());
    }
    for item in &verified.verified {
        if let Some(start) = item.start_line {
            policy.record_evidence(&item.file_path, start, item.end_line.unwrap_or(start));
        }
    }
    Ok(())
}

/// Wiki 生成期间回传 UI 的细粒度事件。
#[derive(Clone, Debug)]
pub enum WikiAgentEvent {
    /// 同一任务下一轮请求（含重试）将替换上一轮临时输出，阶段变化本身不清空预览。
    RequestStarted,
    Progress(String),
    Delta {
        content: Option<String>,
        reasoning: Option<String>,
    },
    /// 模型推理思考字符增量统计（仅用于实时反映思考进展，不展示未校验思考原文）。
    ThinkingChars(usize),
    ToolActivity(String),
}

/// 单页生成产物（已通过引文校验与清洗，可直接单事务落盘）。
#[derive(Clone, Debug)]
pub struct GeneratedPageOutcome {
    pub page: WikiPageRecord,
    pub deps: Vec<WikiPageDep>,
    /// 仅在生成 `overview` 页后尽力提炼；失败时为 `None` 不影响总览成功。
    pub glossary_summary: Option<String>,
}

/// 构建或复用目标 Commit 的快照索引，遇 `WouldBlock` 并发建库冲突自动指数退避重试。
///
/// 若文件数超出 `MAX_INDEX_FILES`，返回 `Ok(None)` 让调用方优雅降级到纯目录模式。
pub fn ensure_commit_snapshot_with_backoff(
    data_dir: &Path,
    repo_path: &Path,
    commit_oid: &str,
    cancelled: &AtomicBool,
    on_waiting: impl FnMut(usize),
) -> Result<Option<PathBuf>> {
    ensure_commit_snapshot_with_progress(
        data_dir,
        repo_path,
        commit_oid,
        cancelled,
        on_waiting,
        |_| {},
    )
}

/// 构建或复用目标 Commit 的快照索引，并实时向外透传 `IndexProgress`（阶段、已完成数、总数）。
pub fn ensure_commit_snapshot_with_progress(
    data_dir: &Path,
    repo_path: &Path,
    commit_oid: &str,
    cancelled: &AtomicBool,
    mut on_waiting: impl FnMut(usize),
    mut on_progress: impl FnMut(IndexProgress) + Send,
) -> Result<Option<PathBuf>> {
    let db_path = commit_index_path(data_dir, repo_path, commit_oid)?;
    for attempt in 0..=SNAPSHOT_BUSY_MAX_RETRIES {
        if cancelled.load(Ordering::Relaxed) {
            return Err(wiki_error(domain_ui_resources::WIKI_CANCELLED, &[]));
        }
        let snapshot = ensure_commit_index_with_progress(
            repo_path,
            commit_oid,
            &db_path,
            cancelled,
            &mut on_progress,
        );
        if cancelled.load(Ordering::Acquire) {
            return Err(wiki_error(domain_ui_resources::WIKI_CANCELLED, &[]));
        }
        match snapshot {
            Ok(true) => return Ok(Some(db_path)),
            Ok(false) => return Err(wiki_error(domain_ui_resources::WIKI_CANCELLED, &[])),
            Err(err)
                if err.is_message(
                    domain_ui_resources::THE_REVIEW_INDEX_EXCEEDS_THE_LIMIT_OF_FILES.key,
                ) =>
            {
                // 超大仓降级为纯目录模式，不阻断 Wiki 流程。
                return Ok(None);
            }
            Err(err)
                if err.is_message(
                    domain_ui_resources::THE_REVIEW_INDEX_FOR_THIS_COMMIT_IS_BEING_BUILT_RETRY_LATER
                        .key,
                ) && attempt < SNAPSHOT_BUSY_MAX_RETRIES =>
            {
                on_waiting(attempt + 1);
                let sleep_ms = 500u64 << attempt.min(3);
                if !wait_while_active(Duration::from_millis(sleep_ms), || Ok(!cancelled.load(Ordering::Acquire)))? {
                    return Err(wiki_error(domain_ui_resources::WIKI_CANCELLED, &[]));
                }
            }
            Err(err) => return Err(err),
        }
    }
    Err(wiki_error(
        domain_ui_resources::THE_REVIEW_INDEX_FOR_THIS_COMMIT_IS_BEING_BUILT_RETRY_LATER,
        &[],
    ))
}

/// 阶段 2：规划并规范化目录大纲（JSON 校验失败自动自纠最多 2 次）。
pub fn plan_wiki_outline(
    repo_path: &Path,
    commit_oid: &str,
    snapshot_db: Option<&Path>,
    cluster_graph: &RepoClusterGraph,
    client: &ChatClient,
    languages: TaskLanguages,
    cancelled: &AtomicBool,
) -> Result<Option<(String, Vec<WikiPageRecord>)>> {
    plan_wiki_outline_with_options(
        &WikiGenerationOptions::default(), repo_path, commit_oid, snapshot_db, cluster_graph, client, languages, cancelled,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn plan_wiki_outline_with_options(
    options: &WikiGenerationOptions,
    repo_path: &Path,
    commit_oid: &str,
    snapshot_db: Option<&Path>,
    cluster_graph: &RepoClusterGraph,
    client: &ChatClient,
    languages: TaskLanguages,
    cancelled: &AtomicBool,
) -> Result<Option<(String, Vec<WikiPageRecord>)>> {
    if !options.active(cancelled)? { return Ok(None); }
    let runtime = WikiLoop { options, client, languages, cancelled };
    let policy = &options.policy;
    let repo = GitService::open_repository(repo_path)?;
    let repo_name = repo_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("repository");
    let scoped = scoped_graph(cluster_graph, policy, commit_oid);
    let cluster_graph = scoped.as_ref().unwrap_or(cluster_graph);
    if policy.is_restricted() && cluster_graph.clusters.is_empty() {
        return Err(scope_error());
    }
    let meta_snippets = project_material(repo_path, commit_oid, policy);

    let mut last_error: Option<String> = None;
    for attempt in 0..=options.preferences.outline_retries {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let messages = outline_prompts_with_options(
            options,
            repo_name,
            cluster_graph,
            &meta_snippets,
            languages,
            last_error.as_deref(),
        );
        let Some(content) = runtime.plain(messages, attempt > 0, false)? else { return Ok(None) };
        let normalized = parse_and_normalize_outline(
            &content,
            &repo,
            commit_oid,
            snapshot_db,
            cluster_graph,
            languages.output,
        );
        if !options.active(cancelled)? { return Ok(None); }
        match normalized {
            Ok((summary, mut pages)) => {
                for page in &mut pages {
                    page.owned_files.retain(|path| policy.allows(path));
                    if policy.is_restricted() { page.focus_symbols.clear(); }
                }
                return Ok(Some((summary, pages)));
            }
            Err(err) => {
                if attempt >= options.preferences.outline_retries {
                    return Err(err);
                }
                last_error = Some(err.display_in(languages.system));
            }
        }
    }
    unreachable!()
}

/// 阶段 3 + 4：执行单个模块/总览页的 Agentic 生成（全量或增量修补）与引文机器校验。
#[allow(clippy::too_many_arguments)]
pub fn generate_wiki_page(
    repo_path: &Path,
    commit_oid: &str,
    snapshot_db: Option<&Path>,
    data_dir: Option<&Path>,
    page: &WikiPageRecord,
    page_deps: &[WikiPageDep],
    all_pages: &[WikiPageRecord],
    cluster_graph: &RepoClusterGraph,
    glossary: &str,
    incremental_old_commit: Option<&str>,
    service: &GitService,
    client: &ChatClient,
    model_name: &str,
    languages: TaskLanguages,
    cancelled: &AtomicBool,
    on_event: impl FnMut(WikiAgentEvent),
) -> Result<Option<GeneratedPageOutcome>> {
    generate_wiki_page_with_options(
        &WikiGenerationOptions::default(), repo_path, commit_oid, snapshot_db, data_dir, page, page_deps,
        all_pages, cluster_graph, glossary, incremental_old_commit, service, client, model_name,
        languages, cancelled, on_event,
    )
}

fn page_executor(
    options: &WikiGenerationOptions, repo_path: &Path, commit_oid: &str,
    snapshot_db: Option<&Path>, data_dir: Option<&Path>,
) -> CommitReadOnlyTools {
    let mut executor = CommitReadOnlyTools::new(
        repo_path.to_path_buf(), commit_oid.to_owned(), snapshot_db.map(Path::to_path_buf), data_dir.map(Path::to_path_buf),
        CommitToolsConfig { max_result_chars: options.preferences.page.max_result_chars, block_sensitive_paths: true },
    );
    executor.set_wiki_policy(options.policy.clone());
    executor
}

#[allow(clippy::too_many_arguments)]
pub fn generate_wiki_page_with_options(
    options: &WikiGenerationOptions,
    repo_path: &Path,
    commit_oid: &str,
    snapshot_db: Option<&Path>,
    data_dir: Option<&Path>,
    page: &WikiPageRecord,
    page_deps: &[WikiPageDep],
    all_pages: &[WikiPageRecord],
    cluster_graph: &RepoClusterGraph,
    glossary: &str,
    incremental_old_commit: Option<&str>,
    service: &GitService,
    client: &ChatClient,
    model_name: &str,
    languages: TaskLanguages,
    cancelled: &AtomicBool,
    mut on_event: impl FnMut(WikiAgentEvent),
) -> Result<Option<GeneratedPageOutcome>> {
    if !options.active(cancelled)? { return Ok(None); }
    let runtime = WikiLoop { options, client, languages, cancelled };
    let policy = &options.policy;
    let repo = GitService::open_repository(repo_path)?;

    let restricted = policy.is_restricted();
    // 旧版页面缺少生成范围证明。受限时只使用选定任务与允许文件，全站派生资料不可复用。
    let scoped = scoped_graph(cluster_graph, policy, commit_oid);
    let cluster_graph = scoped.as_ref().unwrap_or(cluster_graph);
    let mut target = page.clone();
    target.owned_files.retain(|path| policy.allows(path));
    let reusable = scoped.is_none() && target.owned_files.len() == page.owned_files.len()
        && page_deps.iter().all(|dep| policy.allows(&dep.file_path));
    if (!page.owned_files.is_empty() && target.owned_files.is_empty())
        || (restricted && target.owned_files.is_empty() && cluster_graph.clusters.is_empty())
    {
        return Err(scope_error());
    }
    if !reusable {
        target.focus_symbols.clear();
        target.markdown.clear();
    }
    let all_pages = if reusable { all_pages } else { &[][..] };
    let page = &target;
    // 若为增量修补且旧基准可达，预先汇总归属文件 + 跨模块引用文件 + 1 跳间接影响文件的精简 Diff。
    let diff_summary_owned = incremental_old_commit.and_then(|old_oid| {
        if page.markdown.trim().is_empty() {
            return None;
        }
        let base_snapshot = data_dir
            .and_then(|dir| crate::code_index::existing_commit_snapshot(dir, repo_path, old_oid));
        scoped_incremental_diff(
            policy,
            service,
            &repo,
            old_oid,
            commit_oid,
            &page.owned_files,
            page_deps,
            base_snapshot.as_ref().map(|(db, _guard)| db.as_path()),
        )
    });
    let incremental_pair = diff_summary_owned
        .as_deref()
        .map(|diff| (page.markdown.as_str(), diff));

    // 总览页预喂顶层项目元信息（README / Cargo.toml / package.json 等），减少无谓的读文件工具轮次。
    let meta_snippets = if page.kind == WikiPageKind::Overview {
        project_material(repo_path, commit_oid, policy)
    } else {
        Vec::new()
    };

    let overview = page.kind == WikiPageKind::Overview;
    let budget = options.preferences.page;
    // 只有叶子页需要下游定位线索。父页跳过建树，也不把子功能的实现位置登记为本页证据。
    let downstream_owned = snapshot_db.filter(|_| !overview && !options.chapter.is_parent && reusable).and_then(|db| {
        let summary = build_page_downstream_summary(db, page, cluster_graph);
        downstream_material(policy, summary)
    });

    let mut messages = page_generation_messages_with_options(
        options,
        page,
        reusable,
        cluster_graph,
        glossary,
        &meta_snippets,
        downstream_owned.as_deref(),
        incremental_pair,
        languages,
    );

    let (history, previous_summary) = if overview { Default::default() } else {
        options.exploration.resume(&repo, commit_oid, snapshot_db, policy)?
    };
    if restricted && !overview
        && let Some(summary) = options.chapter_summary.as_ref().or(previous_summary.as_ref()).filter(|s| !s.trim().is_empty())
        && let Some(crate::ai::client::AgentChatMessage::User(target)) = messages.get_mut(1)
    {
        target.push_str(&format!("Summary: {}\n", summary.chars().take(1024).collect::<String>()));
    }
    let mut executor = page_executor(options, repo_path, commit_oid, snapshot_db, data_dir);
    let tools = executor.configure_wiki_tools(languages.system);
    let Some(output) = runtime.run_page(messages, &tools, budget, page.kind, history, &mut on_event, |call, cap| {
        executor.set_wiki_result_limit(cap);
        executor.dispatch_in(service, &repo, &call.name, &call.arguments, cancelled, languages.system)
    })? else { return Ok(None) };
    if !options.active(cancelled)? { return Ok(None); }

    // 阶段 4：0 Token 引文核验与原文区间降级。
    on_event(WikiAgentEvent::Progress(crate::ui_i18n::encode(
        crate::ui_i18n::UiMessage::new("ai.wiki.verify_citations", "正文已生成，正在核验源码引文并保存…", "Content received. Verifying source citations and saving…"), &[],
    )));
    let markdown = if overview {
        super::citations::overview_source_links(&output, |path| policy.allows(path))
    } else { std::borrow::Cow::Borrowed(output.as_str()) };
    let verified = verify_and_sanitize_markdown(
        service,
        &repo,
        commit_oid,
        snapshot_db,
        &page.slug,
        &page.owned_files,
        &markdown,
    )?;
    check_verified(policy, &verified)?;

    let now = now_unix_millis();
    let mut updated_page = page.clone();
    updated_page.status = WikiPageStatus::Ready;
    updated_page.base_commit_oid = commit_oid.to_string();
    updated_page.language = languages.output.kit_locale().to_string();
    updated_page.model = model_name.to_string();
    updated_page.prompt_version = WIKI_PROMPT_VERSION;
    updated_page.markdown = verified.sanitized_markdown;
    updated_page.verified_citations = verified.verified;
    updated_page.invalid_citations = verified.invalid;
    updated_page.error_message.clear();
    updated_page.generated_at_millis = now;
    updated_page.updated_at_millis = now;

    // 若为总览页，发一次独立无工具短请求提炼共享术语表（失败留空，不影响总览成功）。
    let glossary_summary = if updated_page.kind == WikiPageKind::Overview
        && !cancelled.load(Ordering::Relaxed)
    {
        on_event(WikiAgentEvent::Progress(crate::ui_i18n::encode(
            crate::ui_i18n::UiMessage::new("ai.wiki.glossary_wait", "总览正文已核验，正在提取术语表…", "Overview verified. Extracting the glossary…"), &[],
        )));
        let gm = glossary_summary_prompts_with_options(options, &updated_page.markdown, all_pages, languages);
        runtime.plain(gm, false, false).ok().flatten()
            .map(|text| clamp_glossary(&text))
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    // 术语表请求失败可忽略，但等待响应期间的取消必须丢弃整个页面。
    if !options.active(cancelled)? { return Ok(None); }
    Ok(Some(GeneratedPageOutcome {
        page: updated_page,
        deps: verified.deps,
        glossary_summary,
    }))
}

/// 单符号 AI 深度解读（Symbol Wiki Lens 按需触发，含多跳下游调用链全量追踪）。
#[allow(clippy::too_many_arguments)]
pub fn generate_symbol_note(
    repo_path: &Path,
    commit_oid: &str,
    snapshot_db: Option<&Path>,
    data_dir: Option<&Path>,
    lens: &SymbolLensModel,
    glossary: &str,
    service: &GitService,
    client: &ChatClient,
    model_name: &str,
    languages: TaskLanguages,
    cancelled: &AtomicBool,
    on_event: impl FnMut(WikiAgentEvent),
) -> Result<Option<WikiSymbolNoteRecord>> {
    generate_symbol_note_with_options(
        &WikiGenerationOptions::default(), repo_path, commit_oid, snapshot_db, data_dir, lens, glossary,
        service, client, model_name, languages, cancelled, on_event,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn generate_symbol_note_with_options(
    options: &WikiGenerationOptions,
    repo_path: &Path,
    commit_oid: &str,
    snapshot_db: Option<&Path>,
    data_dir: Option<&Path>,
    lens: &SymbolLensModel,
    glossary: &str,
    service: &GitService,
    client: &ChatClient,
    model_name: &str,
    languages: TaskLanguages,
    cancelled: &AtomicBool,
    mut on_event: impl FnMut(WikiAgentEvent),
) -> Result<Option<WikiSymbolNoteRecord>> {
    if !options.active(cancelled)? { return Ok(None); }
    let runtime = WikiLoop { options, client, languages, cancelled };
    let policy = &options.policy;
    let repo = GitService::open_repository(repo_path)?;
    if !policy.allows(&lens.file_path) || lens.commit_oid != commit_oid {
        return Err(scope_error());
    }
    let mut target = lens.clone();
    target.callers.retain(|item| policy.allows(&item.file_path));
    target.callees.retain(|item| policy.allows(&item.file_path));
    let lens = &target;
    let glossary = if policy.is_restricted() { "" } else { glossary };
    policy.record_evidence(&lens.file_path, lens.start_line, lens.end_line);
    // 基于快照索引 0 Token 预展开该符号的多跳下游调用树，支撑端到端全链路逐层深读。
    let downstream_owned = snapshot_db.filter(|_| !policy.is_restricted()).and_then(|db| {
        let summary = build_symbol_downstream_summary(db, lens);
        downstream_material(policy, summary)
    });
    let messages = symbol_note_messages_with_options(options, lens, glossary, downstream_owned.as_deref(), languages);
    let mut executor = CommitReadOnlyTools::new(
        repo_path.to_path_buf(),
        commit_oid.to_string(),
        snapshot_db.map(Path::to_path_buf),
        data_dir.map(Path::to_path_buf),
        CommitToolsConfig {
            max_result_chars: options.preferences.symbol.max_result_chars,
            block_sensitive_paths: true,
        },
    );
    executor.set_wiki_policy(policy.clone());
    let tools = executor.configure_wiki_tools(languages.system);
    let Some(output) = runtime.run(messages, &tools, options.preferences.symbol, &mut on_event, |call, cap| {
        executor.set_wiki_result_limit(cap);
        executor.dispatch_in(service, &repo, &call.name, &call.arguments, cancelled, languages.system)
    })? else { return Ok(None) };
    if !options.active(cancelled)? { return Ok(None); }

    on_event(WikiAgentEvent::Progress(crate::ui_i18n::encode(
        crate::ui_i18n::UiMessage::new("ai.wiki.verify_citations", "解读已生成，正在核验源码引文并保存…", "Note received. Verifying source citations and saving…"), &[],
    )));
    let verified = verify_and_sanitize_markdown(
        service,
        &repo,
        commit_oid,
        snapshot_db,
        &lens.qualified_name,
        &[lens.file_path.clone()],
        &output,
    )?;
    check_verified(policy, &verified)?;

    let blob_oid = crate::git::object_id::full_oid(repo.object_format(), commit_oid)
        .ok()
        .and_then(|oid| repo.find_commit(oid).ok())
        .and_then(|c| c.tree().ok())
        .and_then(|tree| tree.get_path(Path::new(&lens.file_path)).ok())
        .map(|e| e.id().to_string())
        .unwrap_or_default();

    if !options.active(cancelled)? { return Ok(None); }
    let now = now_unix_millis();
    Ok(Some(WikiSymbolNoteRecord {
        qualified_name: lens.qualified_name.clone(),
        symbol_name: lens.name.clone(),
        symbol_kind: lens.label.clone(),
        file_path: lens.file_path.clone(),
        start_line: lens.start_line,
        end_line: lens.end_line,
        blob_oid,
        module_slug: lens.module_slug.clone().unwrap_or_default(),
        base_commit_oid: commit_oid.to_string(),
        language: languages.output.kit_locale().to_string(),
        model: model_name.to_string(),
        prompt_version: WIKI_PROMPT_VERSION,
        status: WikiPageStatus::Ready,
        markdown: verified.sanitized_markdown,
        verified_citations: verified.verified,
        invalid_citations: verified.invalid,
        error_message: String::new(),
        generated_at_millis: now,
        updated_at_millis: now,
    }))
}

/// 判断错误是否属于 HTTP 429 / 限流类错误，供批量队列执行退避等待。
pub fn is_rate_limit_error(err: &GitError) -> bool {
    let text = err.to_string().to_lowercase();
    text.contains("429") || text.contains("rate limit") || text.contains("too many requests") || text.contains("限流")
}

#[cfg(test)]
pub(crate) fn build_incremental_diff_summary(
    service: &GitService,
    repo: &Repository,
    old_oid: &str,
    new_oid: &str,
    owned_files: &[String],
    page_deps: &[WikiPageDep],
    base_snapshot_db: Option<&Path>,
) -> Option<String> {
    scoped_incremental_diff(&WikiAccessPolicy::default(), service, repo, old_oid, new_oid, owned_files, page_deps, base_snapshot_db)
}

#[allow(clippy::too_many_arguments)]
fn scoped_incremental_diff(
    policy: &WikiAccessPolicy,
    service: &GitService,
    repo: &Repository,
    old_oid: &str,
    new_oid: &str,
    owned_files: &[String],
    page_deps: &[WikiPageDep],
    base_snapshot_db: Option<&Path>,
) -> Option<String> {
    const MAX_SUMMARY_CHARS: usize = 24_000;
    const MAX_PATCH_LINES_PER_FILE: usize = 120;
    const MAX_OVERVIEW_FILES: usize = 80;

    let old_commit = service.find_commit_by_oid(repo, old_oid).ok()?;
    let new_commit = service.find_commit_by_oid(repo, new_oid).ok()?;
    let old_tree = old_commit.tree().ok()?;
    let new_tree = new_commit.tree().ok()?;
    let diff = repo
        .diff_tree_to_tree(Some(&old_tree), Some(&new_tree), None)
        .ok()?;

    // 合并归属文件与正文引文依赖（CitedFile + CitedSymbol 定义文件），解决跨模块引用的增量盲写。
    let mut direct_files: HashSet<String> = owned_files
        .iter()
        .map(|p| p.replace('\\', "/"))
        .filter(|p| !p.is_empty() && !super::is_sensitive_path(p))
        .collect();
    let mut cited_symbols: Vec<&str> = Vec::new();
    for dep in page_deps {
        if !dep.file_path.is_empty() && !super::is_sensitive_path(&dep.file_path) {
            direct_files.insert(dep.file_path.replace('\\', "/"));
        }
        if dep.dep_kind == WikiDepKind::CitedSymbol && !dep.dep_key.is_empty() {
            cited_symbols.push(dep.dep_key.as_str());
        }
    }

    // 若页面引用了符号且旧基准快照存在，反查 1 跳调用邻居所在文件，覆盖 `Indirect` 过期页的关联变更。
    let indirect_files: HashSet<String> = if !cited_symbols.is_empty()
        && let Some(base_db) = base_snapshot_db
    {
        find_indirect_neighbor_files(base_db, &cited_symbols)
            .into_iter()
            .filter(|p| !direct_files.contains(p) && !super::is_sensitive_path(p))
            .collect()
    } else {
        HashSet::new()
    };

    let has_scoped_targets = !direct_files.is_empty() || !indirect_files.is_empty();
    let mut summary = String::new();
    let mut shown_files = 0usize;
    for idx in 0..diff.deltas().len() {
        let Some(delta) = diff.get_delta(idx) else {
            continue;
        };
        let new_path = delta
            .new_file()
            .path()
            .map(|p| p.to_string_lossy().replace('\\', "/"));
        let old_path = delta
            .old_file()
            .path()
            .map(|p| p.to_string_lossy().replace('\\', "/"));

        // 重命名和删除同时检查两侧路径。
        if new_path.iter().chain(&old_path).any(|p| !policy.allows(p))
        {
            continue;
        }

        let Some(display_path) = new_path.as_deref().or(old_path.as_deref()) else {
            continue;
        };
        let mut is_indirect_hit = false;
        if has_scoped_targets {
            let matches_direct = new_path.as_deref().is_some_and(|p| direct_files.contains(p))
                || old_path.as_deref().is_some_and(|p| direct_files.contains(p));
            let matches_indirect = !matches_direct
                && (new_path.as_deref().is_some_and(|p| indirect_files.contains(p))
                    || old_path.as_deref().is_some_and(|p| indirect_files.contains(p)));
            if !matches_direct && !matches_indirect {
                continue;
            }
            is_indirect_hit = matches_indirect;
        } else if shown_files >= MAX_OVERVIEW_FILES {
            continue;
        }

        let patch_opt = git2::Patch::from_diff(&diff, idx).ok().flatten();
        let stats_suffix = patch_opt
            .as_ref()
            .and_then(|p| p.line_stats().ok())
            .map(|(_, adds, dels)| format!(" (+{adds} / -{dels})"))
            .unwrap_or_default();
        let relation_tag = if is_indirect_hit { " [indirect-1hop]" } else { "" };
        summary.push_str(&format!(
            "- [{:?}]{relation_tag} {display_path}{stats_suffix}\n",
            delta.status()
        ));
        shown_files += 1;

        // 无作用域目标（如无归属文件的总览页）仅汇总非敏感变更文件列表，按需由工具受控读取；
        // 有作用域目标则提取真实 Diff Hunk 行，使增量修补直接看到精确改动。
        if has_scoped_targets
            && [delta.old_file(), delta.new_file()].iter().all(|file| matches!(file.mode(),
                git2::FileMode::Unreadable | git2::FileMode::Blob | git2::FileMode::BlobExecutable))
            && summary.chars().count() < MAX_SUMMARY_CHARS
            && !delta.new_file().is_binary()
            && !delta.old_file().is_binary()
            && let Some(patch) = patch_opt
        {
            let mut emitted_lines = 0usize;
            'hunks: for hunk_idx in 0..patch.num_hunks() {
                let Ok((hunk, num_lines)) = patch.hunk(hunk_idx) else {
                    continue;
                };
                let header = String::from_utf8_lossy(hunk.header());
                summary.push_str("  ");
                summary.push_str(header.trim_end());
                summary.push('\n');
                for line_idx in 0..num_lines {
                    if emitted_lines >= MAX_PATCH_LINES_PER_FILE
                        || summary.chars().count() >= MAX_SUMMARY_CHARS
                    {
                        summary.push_str("  ... (diff truncated)\n");
                        break 'hunks;
                    }
                    if let Ok(line) = patch.line_in_hunk(hunk_idx, line_idx) {
                        let origin = line.origin();
                        if matches!(origin, '+' | '-' | ' ') {
                            if let Some(line_no) = line.new_lineno() {
                                policy.record_evidence(display_path, line_no, line_no);
                            }
                            let text = String::from_utf8_lossy(line.content());
                            summary.push_str(&format!(
                                "  {origin}{}\n",
                                text.trim_end_matches(['\r', '\n'])
                            ));
                            emitted_lines += 1;
                        }
                    }
                }
            }
        }
    }
    (!summary.is_empty()).then_some(summary)
}

/// 在页面的旧基准快照库中反查引用符号的 1 跳调用邻居（入边/出边）所在文件路径。
fn find_indirect_neighbor_files(base_db: &Path, cited_symbols: &[&str]) -> HashSet<String> {
    let Ok(Some(store)) = open_read_only_if_exists(base_db) else {
        return HashSet::new();
    };
    let conn = store.connection();
    let mut out = HashSet::new();
    for chunk in cited_symbols.chunks(128) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let sql = format!(
            "SELECT DISTINCT other.file_path
             FROM nodes sym
             JOIN edges e ON (e.source_id = sym.id OR e.target_id = sym.id) AND e.type = 'CALLS'
             JOIN nodes other ON other.id = CASE WHEN e.source_id = sym.id THEN e.target_id ELSE e.source_id END
             WHERE sym.qualified_name IN ({placeholders})
               AND other.file_path != ''"
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            continue;
        };
        let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(chunk.iter().copied()), |row| {
            row.get::<_, String>(0)
        }) else {
            continue;
        };
        for path in rows.flatten() {
            out.insert(path.replace('\\', "/"));
        }
    }
    out
}
