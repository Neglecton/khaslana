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
use crate::ai::agent_loop::{AgentLoopBudgetConfig, AgentLoopCopy, AgentLoopEvent, run_agent_loop};
use crate::ai::client::ChatClient;
use crate::ai::commit_tools::{CommitReadOnlyTools, CommitToolsConfig};
use crate::code_index::{
    IndexProgress, commit_index_path, ensure_commit_index_with_progress, open_read_only_if_exists,
};
use crate::language::{Language, TaskLanguages};
use crate::types::{GitError, Result, domain_ui_resources};

use super::citations::verify_and_sanitize_markdown;
use super::cluster::collect_repo_meta_snippets;
use super::prompt::{
    clamp_glossary, glossary_summary_prompts, outline_prompts, page_generation_messages,
    parse_and_normalize_outline, symbol_note_messages,
};
use super::symbol_lens::SymbolLensModel;
use super::{
    RepoClusterGraph, WIKI_PROMPT_VERSION, WikiDepKind, WikiPageDep, WikiPageKind, WikiPageRecord,
    WikiPageStatus, WikiSymbolNoteRecord, now_unix_millis, wiki_error,
};

/// 单页模块文档生成的紧预算护栏。
pub const WIKI_PAGE_MAX_TOOL_ROUNDS: usize = 12;
pub const WIKI_PAGE_MAX_TOOL_CALLS: usize = 16;
pub const WIKI_PAGE_MAX_TOOL_RESULT_CHARS: usize = 6_000;
pub const WIKI_PAGE_MAX_TOTAL_TOOL_CHARS: usize = 80_000;

/// 单符号 AI 深度解读（Symbol Wiki Lens）紧预算护栏。
pub const SYMBOL_NOTE_MAX_TOOL_ROUNDS: usize = 4;
pub const SYMBOL_NOTE_MAX_TOOL_CALLS: usize = 6;
pub const SYMBOL_NOTE_MAX_TOOL_RESULT_CHARS: usize = 5_000;
pub const SYMBOL_NOTE_MAX_TOTAL_TOOL_CHARS: usize = 24_000;

/// 批量队列连续失败上限：达到后自动暂停队列，防止限流或配额耗尽时继续空转。
pub const WIKI_QUEUE_MAX_CONSECUTIVE_FAILURES: usize = 3;

const SNAPSHOT_BUSY_MAX_RETRIES: usize = 5;
const OUTLINE_MAX_JSON_RETRIES: usize = 2;

/// Wiki 生成期间回传 UI 的细粒度事件。
#[derive(Clone, Debug)]
pub enum WikiAgentEvent {
    Progress(String),
    Delta {
        content: Option<String>,
        reasoning: Option<String>,
    },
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
                std::thread::sleep(Duration::from_millis(sleep_ms));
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
    if cancelled.load(Ordering::Acquire) {
        return Ok(None);
    }
    let repo = GitService::open_repository(repo_path)?;
    let repo_name = repo_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("repository");
    let meta_snippets = collect_repo_meta_snippets(&repo, commit_oid, 6_000).unwrap_or_default();

    let mut last_error: Option<String> = None;
    for attempt in 0..=OUTLINE_MAX_JSON_RETRIES {
        if cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let messages = outline_prompts(
            repo_name,
            cluster_graph,
            &meta_snippets,
            languages,
            last_error.as_deref(),
        );
        let chat = client.request_stream(&messages, &mut |_| {});
        if cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let normalized = parse_and_normalize_outline(
            &chat?.content,
            &repo,
            commit_oid,
            snapshot_db,
            cluster_graph,
            languages.output,
        );
        if cancelled.load(Ordering::Acquire) {
            return Ok(None);
        }
        match normalized {
            Ok(normalized) => return Ok(Some(normalized)),
            Err(err) => {
                if attempt >= OUTLINE_MAX_JSON_RETRIES {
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
    mut on_event: impl FnMut(WikiAgentEvent),
) -> Result<Option<GeneratedPageOutcome>> {
    if cancelled.load(Ordering::Acquire) {
        return Ok(None);
    }
    let repo = GitService::open_repository(repo_path)?;

    // 若为增量修补且旧基准可达，预先汇总归属文件 + 跨模块引用文件 + 1 跳间接影响文件的精简 Diff。
    let diff_summary_owned = incremental_old_commit.and_then(|old_oid| {
        if page.markdown.trim().is_empty() {
            return None;
        }
        let base_snapshot = data_dir
            .and_then(|dir| crate::code_index::existing_commit_snapshot(dir, repo_path, old_oid));
        build_incremental_diff_summary(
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
        collect_repo_meta_snippets(&repo, commit_oid, 4_000).unwrap_or_default()
    } else {
        Vec::new()
    };

    let messages = page_generation_messages(
        page,
        all_pages,
        cluster_graph,
        glossary,
        &meta_snippets,
        incremental_pair,
        languages,
    );

    let mut executor = CommitReadOnlyTools::new(
        repo_path.to_path_buf(),
        commit_oid.to_string(),
        snapshot_db.map(Path::to_path_buf),
        data_dir.map(Path::to_path_buf),
        CommitToolsConfig {
            max_result_chars: WIKI_PAGE_MAX_TOOL_RESULT_CHARS,
            block_sensitive_paths: true,
        },
    );

    let tools = executor.configure_wiki_tools(languages.system);
    let budget = AgentLoopBudgetConfig {
        max_rounds: WIKI_PAGE_MAX_TOOL_ROUNDS,
        max_calls: WIKI_PAGE_MAX_TOOL_CALLS,
        max_total_result_chars: WIKI_PAGE_MAX_TOTAL_TOOL_CHARS,
    };

    let output = run_agent_loop(
        client,
        messages,
        &tools,
        budget,
        languages,
        wiki_loop_copy(),
        cancelled,
        |event| match event {
            AgentLoopEvent::Progress(msg) => on_event(WikiAgentEvent::Progress(msg)),
            AgentLoopEvent::Delta { content, reasoning } => {
                on_event(WikiAgentEvent::Delta { content, reasoning });
            }
            AgentLoopEvent::Step(crate::ai::AiReviewStep::ToolCall { args_summary, .. }) => {
                on_event(WikiAgentEvent::ToolActivity(args_summary));
            }
            AgentLoopEvent::Step(_) => {}
        },
        |call| {
            let outcome = executor.dispatch_in(
                service,
                &repo,
                &call.name,
                &call.arguments,
                cancelled,
                languages.system,
            );
            let (text, error) = match outcome {
                Ok(ok) => (ok, false),
                Err(err) => (
                    match languages.system {
                        Language::ZhCn => format!("工具执行失败：{}", err.display_in(languages.system)),
                        Language::En => format!("Tool execution failed: {}", err.display_in(languages.system)),
                    },
                    true,
                ),
            };
            let step = crate::ai::AiReviewStep::ToolCall {
                name: call.name.clone(),
                args_summary: CommitReadOnlyTools::args_summary(
                    &call.name,
                    &call.arguments,
                    languages.output,
                ),
                result_excerpt: text.clone(),
                error,
            };
            (step, text)
        },
        CommitReadOnlyTools::args_summary,
    );
    if cancelled.load(Ordering::Acquire) {
        return Ok(None);
    }
    let Some(output) = output? else {
        return Ok(None);
    };

    // 阶段 4：0 Token 引文核验与原文区间降级。
    let verified = verify_and_sanitize_markdown(
        service,
        &repo,
        commit_oid,
        snapshot_db,
        &page.slug,
        &page.owned_files,
        &output.content,
    )?;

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
        let gm = glossary_summary_prompts(&updated_page.markdown, all_pages, languages);
        client
            .request_stream(&gm, &mut |_| {})
            .ok()
            .map(|res| clamp_glossary(&res.content))
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    // 术语表请求失败可忽略，但等待响应期间的取消必须丢弃整个页面。
    if cancelled.load(Ordering::Acquire) {
        return Ok(None);
    }
    Ok(Some(GeneratedPageOutcome {
        page: updated_page,
        deps: verified.deps,
        glossary_summary,
    }))
}

/// 单符号 AI 深度解读（Symbol Wiki Lens 按需触发，4 轮紧预算）。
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
    mut on_event: impl FnMut(WikiAgentEvent),
) -> Result<Option<WikiSymbolNoteRecord>> {
    if cancelled.load(Ordering::Acquire) {
        return Ok(None);
    }
    let repo = GitService::open_repository(repo_path)?;
    if super::is_sensitive_path(&lens.file_path) {
        return Err(wiki_error(domain_ui_resources::WIKI_SENSITIVE_FILE_BLOCKED, &[("path", &lens.file_path)]));
    }
    let messages = symbol_note_messages(lens, glossary, languages);
    let mut executor = CommitReadOnlyTools::new(
        repo_path.to_path_buf(),
        commit_oid.to_string(),
        snapshot_db.map(Path::to_path_buf),
        data_dir.map(Path::to_path_buf),
        CommitToolsConfig {
            max_result_chars: SYMBOL_NOTE_MAX_TOOL_RESULT_CHARS,
            block_sensitive_paths: true,
        },
    );
    let tools = executor.configure_wiki_tools(languages.system);
    let budget = AgentLoopBudgetConfig {
        max_rounds: SYMBOL_NOTE_MAX_TOOL_ROUNDS,
        max_calls: SYMBOL_NOTE_MAX_TOOL_CALLS,
        max_total_result_chars: SYMBOL_NOTE_MAX_TOTAL_TOOL_CHARS,
    };

    let output = run_agent_loop(
        client,
        messages,
        &tools,
        budget,
        languages,
        wiki_loop_copy(),
        cancelled,
        |event| match event {
            AgentLoopEvent::Progress(msg) => on_event(WikiAgentEvent::Progress(msg)),
            AgentLoopEvent::Delta { content, reasoning } => {
                on_event(WikiAgentEvent::Delta { content, reasoning });
            }
            AgentLoopEvent::Step(crate::ai::AiReviewStep::ToolCall { args_summary, .. }) => {
                on_event(WikiAgentEvent::ToolActivity(args_summary));
            }
            AgentLoopEvent::Step(_) => {}
        },
        |call| {
            let outcome = executor.dispatch_in(
                service,
                &repo,
                &call.name,
                &call.arguments,
                cancelled,
                languages.system,
            );
            let (text, error) = match outcome {
                Ok(ok) => (ok, false),
                Err(err) => (err.display_in(languages.system), true),
            };
            let step = crate::ai::AiReviewStep::ToolCall {
                name: call.name.clone(),
                args_summary: CommitReadOnlyTools::args_summary(
                    &call.name,
                    &call.arguments,
                    languages.output,
                ),
                result_excerpt: text.clone(),
                error,
            };
            (step, text)
        },
        CommitReadOnlyTools::args_summary,
    );
    if cancelled.load(Ordering::Acquire) {
        return Ok(None);
    }
    let Some(output) = output? else {
        return Ok(None);
    };

    let verified = verify_and_sanitize_markdown(
        service,
        &repo,
        commit_oid,
        snapshot_db,
        &lens.qualified_name,
        &[lens.file_path.clone()],
        &output.content,
    )?;

    let blob_oid = crate::git::object_id::full_oid(repo.object_format(), commit_oid)
        .ok()
        .and_then(|oid| repo.find_commit(oid).ok())
        .and_then(|c| c.tree().ok())
        .and_then(|tree| tree.get_path(Path::new(&lens.file_path)).ok())
        .map(|e| e.id().to_string())
        .unwrap_or_default();

    if cancelled.load(Ordering::Acquire) {
        return Ok(None);
    }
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

fn wiki_loop_copy() -> AgentLoopCopy {
    AgentLoopCopy {
        finish_zh: "工具调用预算已用尽（已到{reason}），请立即基于已有信息输出完整的 Wiki Markdown 正文，不要再调用工具。",
        finish_en: "Tool budget exhausted ({reason}). Write the complete Wiki Markdown now using existing evidence; do not call tools.",
        exhausted_tool_zh: "工具预算已用尽（已到{reason}），请直接输出最终文档。",
        exhausted_tool_en: "Tool budget exhausted ({reason}). Write the final documentation now.",
        reached_limit_zh: "Wiki 生成已达{reason}后仍未输出正文，请重试或更换模型",
        reached_limit_en: "Wiki generation reached {reason} without producing content. Retry or change models.",
        reasoning_only_zh: "AI 仅返回了思考过程而未输出文档正文，请重试或更换模型",
        reasoning_only_en: "AI returned only reasoning without documentation content. Retry or change models.",
        empty_zh: "AI 返回的文档内容为空，请重试或检查模型配置",
        empty_en: "AI returned empty documentation content. Retry or check model configuration.",
    }
}

pub(crate) fn build_incremental_diff_summary(
    service: &GitService,
    repo: &Repository,
    old_oid: &str,
    new_oid: &str,
    owned_files: &[String],
    page_deps: &[WikiPageDep],
    base_snapshot_db: Option<&Path>,
) -> Option<String> {
    const MAX_SUMMARY_CHARS: usize = 10_000;
    const MAX_PATCH_LINES_PER_FILE: usize = 60;
    const MAX_OVERVIEW_FILES: usize = 60;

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

        // 硬守卫：新旧路径任一命中敏感文件清单均直接跳过，绝不拼入外部模型提示词。
        if new_path.as_deref().is_some_and(super::is_sensitive_path)
            || old_path.as_deref().is_some_and(super::is_sensitive_path)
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
