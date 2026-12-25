// Diff-first Agentic 代码评审：让大模型通过工具调用按需深入仓库代码。
//
// 初始输入只包含变更文件清单 + 预算内的 diff（省 token），模型在真正需要
// 时调用内置工具（读文件/读差异/看树/搜代码/查历史/看追溯）获取上下文，
// 多轮循环直到给出最终评审。全程非流式：每轮结束后通过 AgentEvent 把
// 思维链与工具轨迹回传 UI（Codex/ZCode 式时间线）。
//
// 守卫（成本控制）：轮次 / 工具总次数 / 单结果与累计结果字符数均有上限，
// 超限后请求省略 tools 字段强制模型收尾；不支持工具调用的端点不降级，
// 由 client 层按状态码直接报错引导更换供应商。

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::GitService;
use crate::language::{Language, TaskLanguages};
use super::prompt::text as localized;
use crate::ai::client::{AGENT_STREAM_MAX_RETRIES, AgentChatMessage, ChatClient, ToolSchema};
use crate::ai::review::{AiReviewResult, AiReviewStep};
use crate::git::CodeSearchMatch;
use crate::types::{
    BlameHunkInfo, BrowseCompareFile, CommitInfo, DiffEncodingChoice, DiffLineKind, FileDiff,
    GitError, HistoryScope, Result,
};

macro_rules! lfmt {
    ($language:expr, $zh:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        match $language { Language::ZhCn => format!($zh $(, $arg)*), Language::En => format!($en $(, $arg)*) }
    };
}

/// 最多带工具的请求轮数。带 tool_calls 的轮必有 ≥1 次调用，轮数 ≤ 调用数 + 1，
/// 与 `MAX_TOOL_CALLS_TOTAL` 同值即永不先于调用线触顶（避免「每轮 1 次调用」
/// 的模型被轮次线提前截停）。
pub(crate) const MAX_TOOL_ROUNDS: usize = 120;
/// 工具调用总次数上限。
pub(crate) const MAX_TOOL_CALLS_TOTAL: usize = 120;
/// 单个工具结果的字符上限（截断带标注）。
pub(crate) const MAX_TOOL_RESULT_CHARS: usize = 8_000;
/// 全部工具结果的累计字符上限，超限强制收尾。按 ~200K token 上下文
///（3-4 字符/token）估算：30K 初始 + 400K 工具结果 + 历史与最终输出
/// ≈ 120-150K token，留足余量。
pub(crate) const MAX_TOTAL_TOOL_RESULT_CHARS: usize = 400_000;
/// 初始 diff 的总字符预算；全量放得下就全量给。
pub(crate) const INITIAL_DIFF_BUDGET_CHARS: usize = 30_000;
/// 预算超限时单个文件 diff 的字符上限。
pub(crate) const INITIAL_PER_FILE_CHARS: usize = 4_000;
/// read_lines 单次最大行数窗口。
const READ_LINES_MAX_LINES: usize = 400;
/// read_lines 单文件字节上限。
const READ_LINES_MAX_BYTES: u64 = 1024 * 1024;
/// get_file_tree 条目数上限。
const FILE_TREE_MAX_ENTRIES: usize = 300;
/// get_file_history 条数上限（钳制模型传入的 limit）。
const FILE_HISTORY_MAX_LIMIT: usize = 20;
/// search_code 命中上限。
const SEARCH_MAX_HITS: usize = 50;

/// agent 评审的输入：目标引用 + 差异文件清单（由 UI 侧浏览状态提供）。
pub struct ReviewAgentInput {
    pub repo_path: PathBuf,
    pub target_display_name: String,
    pub target_commit_oid: String,
    pub compare_files: Vec<BrowseCompareFile>,
}

/// agent 运行期间回传 UI 的事件。
pub enum AgentEvent {
    /// 一个新步骤（思维链或工具调用完成）。
    Step(AiReviewStep),
    /// 进度文案（如「第 2 轮 · 已执行工具 5 次」）。
    Progress(String),
    /// 当前轮的流式增量（正文/思考链），供 UI 实时显示「思考中」文本。
    Delta {
        content: Option<String>,
        reasoning: Option<String>,
    },
    /// 评审完成（与返回值同源，便于闭包直接映射为 UiEvent）。
    Done(AiReviewResult),
}

/// 初始上下文里的一个文件条目（差异已加载为 patch 文本）。
pub(crate) struct InitialDiffEntry {
    pub path: String,
    pub status_label: &'static str,
    pub patch: String,
}

// ── 工具参数（serde 解析模型传入的 arguments JSON 字符串） ────────────────

#[derive(Deserialize)]
struct ReadLinesArgs {
    path: String,
    start: Option<usize>,
    end: Option<usize>,
}

#[derive(Deserialize)]
struct PathOnlyArgs {
    path: String,
}

#[derive(Deserialize)]
struct FileTreeArgs {
    path: Option<String>,
}

#[derive(Deserialize)]
struct FileHistoryArgs {
    path: String,
    limit: Option<usize>,
}

#[derive(Deserialize)]
struct SearchCodeArgs {
    query: String,
    is_regex: Option<bool>,
    /// 可选的目录前缀限定（如 "src/"），大仓库降噪。
    path_prefix: Option<String>,
}

/// 工具调用预算记账：轮次 / 次数 / 累计结果体积，任一超限即强制收尾。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ToolBudget {
    pub rounds: usize,
    pub calls: usize,
    pub result_chars: usize,
}

impl ToolBudget {
    /// 是否应停止提供工具（本轮请求省略 tools，逼模型直接给结论）。
    pub fn force_finish(&self) -> bool {
        self.rounds >= MAX_TOOL_ROUNDS
            || self.calls >= MAX_TOOL_CALLS_TOTAL
            || self.result_chars >= MAX_TOTAL_TOOL_RESULT_CHARS
    }

    /// 首个触顶限额的命名，供强制收尾指令与报错文案引用——「超出工具调用
    /// 限额」的笼统文案会让用户误以为只有调用次数一条线（体积线约 50 次
    /// 满额结果就触顶，轮次线另有独立计数）。
    pub fn limit_reason(&self) -> Option<&'static str> {
        if self.rounds >= MAX_TOOL_ROUNDS {
            Some("工具调用轮次上限")
        } else if self.calls >= MAX_TOOL_CALLS_TOTAL {
            Some("工具调用次数上限")
        } else if self.result_chars >= MAX_TOTAL_TOOL_RESULT_CHARS {
            Some("工具结果累计体积上限")
        } else {
            None
        }
    }

    fn limit_reason_in(&self, language: Language) -> Option<&'static str> {
        self.limit_reason().map(|reason| match reason {
            "工具调用轮次上限" => localized(language, "工具调用轮次上限", "tool-round limit"),
            "工具调用次数上限" => localized(language, "工具调用次数上限", "tool-call limit"),
            _ => localized(language, "工具结果累计体积上限", "cumulative result-size limit"),
        })
    }

    pub fn note_result(&mut self, chars: usize) {
        self.result_chars = self.result_chars.saturating_add(chars);
    }
}

/// 按字符数截断工具结果，超出时追加中文标注。
#[cfg(test)]
pub(crate) fn truncate_result_chars(value: &str, limit: usize) -> String { truncate_result_chars_in(value, limit, Language::ZhCn) }

fn truncate_result_chars_in(text: &str, limit: usize, language: Language) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let truncated: String = text.chars().take(limit).collect();
    lfmt!(language, "{truncated}\n…（结果过长，已截断）", "{truncated}\n… (result too long; truncated)")
}

/// read_lines 行窗口钳制：默认从 1 开始；窗口最宽 READ_LINES_MAX_LINES；
/// 越界钳到文件范围内；返回 1 基闭区间。空文件返回 (1, 0) 表示无行。
pub(crate) fn clamp_line_range(
    total_lines: usize,
    start: Option<usize>,
    end: Option<usize>,
) -> (usize, usize) {
    if total_lines == 0 {
        return (1, 0);
    }
    let start = start.unwrap_or(1).clamp(1, total_lines);
    let end = end.unwrap_or(total_lines).clamp(start, total_lines);
    let end = end.min(start + READ_LINES_MAX_LINES - 1).min(total_lines);
    (start, end)
}

/// 装配初始 user prompt：目标分支 + 变更文件清单 + 预算内 diff。
///
/// diff 总量在预算内时全量给出；超预算时逐文件截到 `INITIAL_PER_FILE_CHARS`
/// **且总量仍受 `INITIAL_DIFF_BUDGET_CHARS` 二次封顶**——否则文件数 × 4K
/// 会随变更文件数线性膨胀（200 个文件 ≈ 800K 字符），远超初始预算并撑爆
/// 上下文。预算耗尽后的文件只进清单不附 diff，标注可用 read_diff 获取。
/// 纯函数，便于单测。
#[cfg(test)]
pub(crate) fn assemble_initial_user_prompt(
    target_name: &str,
    entries: &[InitialDiffEntry],
) -> String {
    assemble_initial_user_prompt_in(target_name, entries, Language::ZhCn)
}

fn assemble_initial_user_prompt_in(target_name: &str, entries: &[InitialDiffEntry], language: Language) -> String {
    let mut prompt = String::new();
    prompt.push_str(&lfmt!(language,
        "目标分支：{target_name}（相对当前分支的三点比较，只包含目标分支领先引入的改动）\n\n", "Target branch: {target_name} (three-dot comparison against current; target-only changes)\n\n"
    ));
    prompt.push_str(&lfmt!(language, "变更文件（{} 个）：\n", "Changed files ({}):\n", entries.len()));
    for entry in entries {
        prompt.push_str(&format!("- [{}] {}\n", entry.status_label, entry.path));
    }

    let total: usize = entries.iter().map(|e| e.patch.chars().count()).sum();
    let per_file_truncate = total > INITIAL_DIFF_BUDGET_CHARS;
    // 截断模式下的剩余总预算：计入每个文件实际发出的全部字符——diff 本体、
    // 截断标注与 `===== [M] path =====` 头部，否则文件数多时头部开销会让
    // 实际 prompt 略超预算线性膨胀。预算耗尽的文件降级为「仅清单 +
    // read_diff 引导」。
    let mut remaining_budget = INITIAL_DIFF_BUDGET_CHARS;
    prompt.push_str(localized(language, "\n差异：\n", "\nDiffs:\n"));
    for entry in entries {
        let header = format!("\n===== [{}] {} =====\n", entry.status_label, entry.path);
        prompt.push_str(&header);
        if entry.patch.is_empty() {
            prompt.push_str(localized(language, "（无文本差异）\n", "(No text diff)\n"));
            continue;
        }
        if !per_file_truncate {
            prompt.push_str(&entry.patch);
            if !entry.patch.ends_with('\n') {
                prompt.push('\n');
            }
            continue;
        }
        remaining_budget = remaining_budget.saturating_sub(header.chars().count());
        if remaining_budget == 0 {
            prompt.push_str(localized(language, "（差异未附：初始预算已用尽，请用 read_diff 获取）\n", "(Diff omitted: budget exhausted; use read_diff)\n"));
            continue;
        }
        let allowance = remaining_budget.min(INITIAL_PER_FILE_CHARS);
        let patch_chars = entry.patch.chars().count().min(allowance);
        let emitted = truncate_result_chars_in(&entry.patch, patch_chars.max(1), language);
        remaining_budget = remaining_budget.saturating_sub(emitted.chars().count());
        prompt.push_str(&emitted);
        prompt.push('\n');
    }
    prompt
}

/// 把 FileDiff 转成 patch 风格文本，供 AI prompt 与 read_diff 工具共用。
pub fn file_diff_to_patch_text(diff: &FileDiff) -> String { file_diff_to_patch_text_in(diff, Language::ZhCn) }

fn file_diff_to_patch_text_in(diff: &FileDiff, language: Language) -> String {
    if diff.is_binary {
        return lfmt!(language, "（{} 是二进制文件）\n", "({} is binary)\n", diff.path);
    }
    let mut text = String::new();
    for line in &diff.lines {
        match line.kind {
            DiffLineKind::Header => {
                text.push_str(&line.content);
                text.push('\n');
            }
            DiffLineKind::Context => {
                text.push(' ');
                text.push_str(&line.content);
                text.push('\n');
            }
            DiffLineKind::Added => {
                text.push('+');
                text.push_str(&line.content);
                text.push('\n');
            }
            DiffLineKind::Removed => {
                text.push('-');
                text.push_str(&line.content);
                text.push('\n');
            }
        }
    }
    text
}

/// 追溯块 → 「行段 → 归属」摘要文本。纯函数，便于单测。
#[cfg(test)]
pub(crate) fn format_blame_hunks(hunks: &[BlameHunkInfo]) -> String { format_blame_hunks_in(hunks, Language::ZhCn) }

fn format_blame_hunks_in(hunks: &[BlameHunkInfo], language: Language) -> String {
    let mut text = String::new();
    for hunk in hunks {
        let end = hunk.start_line + hunk.line_count.saturating_sub(1);
        match &hunk.commit {
            Some(commit) => {
                let date = chrono::DateTime::<chrono::Utc>::from_timestamp(commit.time, 0)
                    .map(|time| time.format("%Y-%m-%d").to_string())
                    .unwrap_or_else(|| localized(language, "时间未知", "unknown time").to_string());
                text.push_str(&format!(
                    "L{}-L{} {} {} {} {}\n",
                    hunk.start_line, end, commit.short_oid, commit.author, date, commit.summary
                ));
            }
            None => {
                text.push_str(&lfmt!(language, "L{}-L{} （工作区未提交）\n", "L{}-L{} (uncommitted worktree)\n", hunk.start_line, end));
            }
        }
    }
    text
}

/// 文件历史条目 → 摘要文本。纯函数，便于单测。
#[cfg(test)]
pub(crate) fn format_history_lines(commits: &[CommitInfo]) -> String { format_history_lines_in(commits, Language::ZhCn) }

fn format_history_lines_in(commits: &[CommitInfo], language: Language) -> String {
    let mut text = String::new();
    for commit in commits {
        let date = chrono::DateTime::<chrono::Utc>::from_timestamp(commit.time, 0)
            .map(|time| time.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| localized(language, "时间未知", "unknown time").to_string());
        text.push_str(&format!(
            "{} {} — {}, {}\n",
            commit.short_oid, commit.summary, commit.author, date
        ));
    }
    text
}

/// 代码搜索命中 → 摘要文本。纯函数，便于单测。
pub(crate) fn format_search_hits(matches: &[CodeSearchMatch]) -> String {
    let mut text = String::new();
    for hit in matches {
        text.push_str(&format!("{}:{}: {}\n", hit.path, hit.lineno, hit.line));
    }
    text
}

// ── agent 主循环 ─────────────────────────────────────────────────────────

/// 运行完整评审 agent。在后台线程调用；`on_event` 在本线程同步回调。
///
/// `is_cancelled` 在每轮边界检查：用户取消后不再发起后续请求，返回
/// `Ok(None)`（不算失败、不触发 Done）；正常完成返回 `Ok(Some(结果))`。
pub fn run_review_agent(
    input: &ReviewAgentInput,
    service: &GitService,
    client: &ChatClient,
    is_cancelled: &std::sync::atomic::AtomicBool,
    on_event: &mut impl FnMut(AgentEvent),
) -> Result<Option<AiReviewResult>> {
    run_review_agent_with_languages(input, service, client, is_cancelled, on_event, TaskLanguages::default())
}

/// 快照贯穿全部轮次与网络重试，不依赖进程 UI 语言。
pub fn run_review_agent_with_languages(
    input: &ReviewAgentInput,
    service: &GitService,
    client: &ChatClient,
    is_cancelled: &std::sync::atomic::AtomicBool,
    on_event: &mut impl FnMut(AgentEvent),
    languages: TaskLanguages,
) -> Result<Option<AiReviewResult>> {
    let repo = crate::GitService::open_repository(&input.repo_path)?;

    on_event(AgentEvent::Progress(localized(languages.output, "正在准备评审上下文…", "Preparing review context…").to_string()));
    let entries = collect_initial_entries(service, &repo, input, languages.system)?;
    let user_prompt = assemble_initial_user_prompt_in(&input.target_display_name, &entries, languages.system);

    let mut messages = vec![
        AgentChatMessage::System(format!("{}

{}", agent_system_prompt_in(languages.system), languages.output_instruction())),
        AgentChatMessage::User(user_prompt),
    ];
    let mut steps: Vec<AiReviewStep> = Vec::new();
    let mut budget = ToolBudget::default();
    let mut code_index = super::review_index::ReviewIndex::new(input.repo_path.clone(), input.target_commit_oid.clone());
    let tools = tool_schemas_in(languages.system);
    // 强制收尾指令只注入一次（触顶后可能连续多轮收尾重试）。
    let mut finish_instruction_injected = false;

    let final_turn = loop {
        // 取消检查在轮次边界：当前轮的流式请求自然读完后退出。
        if is_cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(None);
        }
        on_event(AgentEvent::Progress(lfmt!(languages.output,
            "第 {} 轮 · 已执行工具 {} 次", "Round {} · {} tool calls completed",
            budget.rounds + 1,
            budget.calls
        )));
        // 触顶后的强制收尾轮：省略 tools 之外，先注入一条明确的 user 指令——
        // 只靠省略 tools，部分模型会延续对话惯性继续吐 tool_calls，导致
        // 「没到工具调用次数上限却报限额错误」的误伤。
        let force_finish = budget.force_finish();
        if force_finish && !finish_instruction_injected {
            messages.push(AgentChatMessage::User(lfmt!(languages.system,
                "工具调用预算已用尽（已到{}），请立即基于已获得的信息输出最终评审，不要再调用工具。", "Tool budget exhausted ({}). Give the final review now using existing evidence; do not call tools.",
                budget.limit_reason_in(languages.system).unwrap_or(localized(languages.system, "工具调用上限", "tool-call limit"))
            )));
            finish_instruction_injected = true;
        }
        let effective_tools: &[ToolSchema] = if force_finish { &[] } else { &tools };
        // 每轮都走流式：增量实时回传 UI（思考中/正文），且超时是读空闲
        // 语义，长思维链不会被整体限时掐断。瞬态失败（供应商网关掐流、
        // 5xx、限流）在此层自动重试：重试提示走 Progress 事件，UI 侧
        // Progress 会清空上一轮的 live 流式文本，半截思考随之复位。
        let mut turn: Option<crate::ai::client::AgentTurn> = None;
        let mut last_retry_reason = String::new();
        for attempt in 0..=AGENT_STREAM_MAX_RETRIES {
            if attempt > 0 {
                // 退避期间复查取消：用户取消后不再消耗重试请求与等待。
                if is_cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                    return Ok(None);
                }
                on_event(AgentEvent::Progress(lfmt!(languages.output,
                    "响应中断（{last_retry_reason}），正在重试第 {attempt}/{} 次…", "Response interrupted ({last_retry_reason}); retry {attempt}/{}…",
                    AGENT_STREAM_MAX_RETRIES
                )));
                std::thread::sleep(std::time::Duration::from_secs(1u64 << (attempt - 1)));
            }
            match client.request_agent_stream(
                &messages,
                effective_tools,
                client.max_output_tokens(),
                &mut |delta| {
                    let (content, reasoning) = match delta {
                        crate::ai::client::StreamDelta::Content(text) => (Some(text), None),
                        crate::ai::client::StreamDelta::Reasoning(text) => (None, Some(text)),
                    };
                    on_event(AgentEvent::Delta { content, reasoning });
                },
            ) {
                Ok(result) => {
                    turn = Some(result);
                    break;
                }
                Err(err) => {
                    tracing::warn!(
                        target: "khaslana::ai",
                        "agent 第 {} 轮请求失败（第 {} 次尝试，可重试：{}）：{}",
                        budget.rounds + 1,
                        attempt + 1,
                        err.retryable(),
                        err
                    );
                    // 按错误自带的重试上限判停：瞬态故障给满 3 次，
                    // finish_reason=length 型截断基本确定性，只再试 1 次。
                    if !err.retryable() || attempt >= err.retry_ceiling() {
                        let message = if attempt > 0 {
                            lfmt!(languages.output,"{}（已自动重试 {attempt} 次仍失败）", "{} (still failed after {attempt} automatic retries)", err.display_in(languages.output))
                        } else {
                            err.display_in(languages.output)
                        };
                        return Err(GitError::Message(message));
                    }
                    last_retry_reason = err.display_in(languages.output);
                }
            }
        }
        let turn = turn.expect("重试循环必然经 break 或 return 退出");
        budget.rounds += 1;

        if let Some(reasoning) = turn
            .reasoning
            .clone()
            .filter(|reasoning| !reasoning.trim().is_empty())
        {
            steps.push(AiReviewStep::Reasoning { text: reasoning });
            on_event(AgentEvent::Step(steps.last().cloned().unwrap()));
        }

        if turn.tool_calls.is_empty() {
            break turn;
        }
        // 强制收尾轮里模型仍尝试调用工具：有正文就宽容接受为最终结论，
        // 没有正文才报错，且文案指明具体触顶的限额。
        if force_finish {
            if !turn.content.trim().is_empty() {
                break turn;
            }
            return Err(GitError::Message(lfmt!(languages.output,
                "AI 评审已达{}后仍未输出结论，请重试或更换模型", "AI review reached {} without a conclusion. Retry or change models.",
                budget.limit_reason_in(languages.system).unwrap_or(localized(languages.system, "工具调用上限", "tool-call limit"))
            )));
        }

        // 中间轮的非思考链正文（模型明确说的话）进入时间线，不折叠展示。
        if !turn.content.trim().is_empty() {
            steps.push(AiReviewStep::Message {
                text: turn.content.trim().to_string(),
            });
            on_event(AgentEvent::Step(steps.last().cloned().unwrap()));
        }

        let calls = turn.tool_calls.clone();
        messages.push(turn.into_message());
        for call in calls {
            if is_cancelled.load(std::sync::atomic::Ordering::Relaxed) { return Ok(None); }
            // 单轮内额度检查：模型一轮批量发起多个调用时不能整体放行
            //（否则 119 + 一轮 10 个 = 129 次超额）。超限的调用不执行，
            // 但仍回填 tool 消息——OpenAI 协议要求每个 tool_call_id 配对。
            if budget.force_finish() {
                let note = lfmt!(languages.system,
                    "工具预算已用尽（已到{}），请直接输出最终评审。", "Tool budget exhausted ({}). Give the final review now.",
                    budget.limit_reason_in(languages.system).unwrap_or(localized(languages.system, "工具调用上限", "tool-call limit"))
                );
                budget.note_result(note.chars().count());
                steps.push(AiReviewStep::ToolCall {
                    name: call.name.clone(),
                    args_summary: tool_args_summary_in(&call.name, &call.arguments, languages.output),
                    result_excerpt: note.clone(),
                    error: true,
                });
                on_event(AgentEvent::Step(steps.last().cloned().unwrap()));
                messages.push(AgentChatMessage::Tool {
                    tool_call_id: call.id,
                    content: note,
                });
                continue;
            }
            budget.calls += 1;
            let (step, tool_message) = execute_tool(service, &repo, input, &call, &mut code_index, is_cancelled, languages);
            budget.note_result(tool_message.chars().count());
            steps.push(step);
            on_event(AgentEvent::Step(steps.last().cloned().unwrap()));
            messages.push(AgentChatMessage::Tool {
                tool_call_id: call.id,
                content: tool_message,
            });
        }
    };

    // 取消边界兜底：末轮流式恰好在用户按下取消后才完成时，按取消语义
    // 收尾（不落盘、不算完成），避免「已取消却仍保存记录并提示后台完成」。
    if is_cancelled.load(std::sync::atomic::Ordering::Relaxed) {
        return Ok(None);
    }

    // 空正文按失败处理，与单文件评审一致。
    let content = final_turn.content.trim().to_string();
    if content.is_empty() {
        return Err(GitError::Message(
            if final_turn
                .reasoning
                .as_deref()
                .is_some_and(|reasoning| !reasoning.trim().is_empty())
            {
                localized(languages.output, "AI 未返回评审正文（仅返回了思考过程），请重试或更换模型", "AI returned only reasoning without a review. Retry or change models.")
            } else {
                localized(languages.output, "AI 返回的评审内容为空，请重试或检查模型配置", "AI returned an empty review. Retry or check model configuration.")
            }
            .into(),
        ));
    }

    let result = AiReviewResult {
        content,
        reasoning: final_turn.reasoning,
        steps,
    };
    on_event(AgentEvent::Done(result.clone()));
    Ok(Some(result))
}

/// agent 评审的 system prompt：评审规则 + 工具使用方式 + 输出格式。
fn agent_system_prompt_in(language: Language) -> &'static str {
    if language == Language::En { return REVIEW_SYSTEM_EN; }
    "你是一名资深代码评审专家，对目标分支相对当前分支的全部改动做 diff-first 评审。\n\
     工作方式：\n\
     - 初始输入包含变更文件清单与预算内的差异；被截断的文件可用 read_diff 获取完整差异。\n\
     - 需要理解上下文时用 read_lines 读取目标分支上的文件片段，用 get_file_tree 浏览目录，\
     优先用 search_symbols 找定义、get_symbol_detail 读定义源码、trace_path 查调用方和被调用方，\
     这些索引工具固定对应目标提交，不使用当前工作区索引。命中后用 check_index_coverage 核对覆盖；\
     部分解析、未解析调用或空结果需用 read_lines / search_code 回查，不能推断代码不存在。\
     搜索和调用关系有 has_more 时保持条件并用 offset=next_offset 翻页。\
     search_code 可按文本或正则定位引用（可限定目录前缀），get_file_history / get_blame \
     了解改动历史与行归属（get_blame 基于当前 HEAD 与工作区，不是目标分支版本）。\n\
     - 相互独立的调查请在同一轮批量发起多个工具调用，减少往返轮次。\n\
     - 小改动若初始差异已足够评审，可以不调用任何工具直接输出结论。\n\
     - 工具调用有次数与体积上限，请克制使用：优先评审差异本身，只对真正需要核实的点深入。\n\
     - 全部调查完成后输出最终评审（之后的回复不再调用工具）。\n\
     输出要求（最终回复，按指定输出语言，Markdown）：\n\
     1. 按文件分组：每个文件一个 `### <路径>` 小节；跨文件的整体问题放最前的 `### 总体` 小节。\n\
     2. 小节内按“严重问题 / 建议 / 风险点”用列表组织，没有的组可省略。\n\
     3. 只评论实际改动与经工具核实过的代码，不要凭空假设未展示的代码。\n\
     4. 指出潜在 bug、安全、性能、可读性问题并给出简短改进建议；示例只给关键片段。\n\
     5. 严重问题尽量引用差异或 read_lines 中的行号作为证据，便于核对。\n\
     6. 保持简洁，聚焦最重要的问题（全部文件合计不超过 15 个要点）。"
}

/// 加载初始上下文：逐文件取紧凑 diff 并转 patch 文本。
fn collect_initial_entries(
    service: &GitService,
    repo: &git2::Repository,
    input: &ReviewAgentInput,
    language: Language,
) -> Result<Vec<InitialDiffEntry>> {
    // 逐文件差异允许降级；目标提交本身无效时必须在发送评审请求前终止。
    service.find_commit_by_oid(repo, &input.target_commit_oid)?;
    let mut entries = Vec::with_capacity(input.compare_files.len());
    for file in &input.compare_files {
        let patch = match service.browse_file_diff_for_compare(
            repo,
            &input.target_commit_oid,
            Path::new(&file.path),
            file.old_path.as_deref().map(Path::new),
            false,
            DiffEncodingChoice::Auto,
        ) {
            Ok(diff) => file_diff_to_patch_text_in(&diff, language),
            Err(err) => lfmt!(language, "（差异加载失败：{err}）\n", "(Failed to load diff: {err})\n"),
        };
        entries.push(InitialDiffEntry {
            path: file.path.clone(),
            status_label: file.status.label(),
            patch,
        });
    }
    Ok(entries)
}

/// 内置工具定义（名称 / 中文描述 / 手写 JSON Schema）。
fn tool_schemas_in(language: Language) -> Vec<ToolSchema> {
    let mut tools = vec![
        ToolSchema {
            name: "read_lines",
            description: localized(language, "读取目标分支上某文件的指定行范围（1 基闭区间），返回带行号的文本。", "Read an inclusive 1-based line range of a target-branch file, with line numbers."),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": localized(language, "仓库相对路径", "Repository-relative path") },
                    "start": { "type": "integer", "description": localized(language, "起始行（默认 1）", "Start line (default 1)") },
                    "end": { "type": "integer", "description": localized(language, "结束行（默认起始行 + 400）", "End line (default start + 400)") }
                },
                "required": ["path"]
            }),
        },
        ToolSchema {
            name: "read_diff",
            description: localized(language, "读取某个变更文件的完整差异（目标分支相对当前分支，三点比较）。", "Read a changed file diff (target vs current, three-dot comparison)."),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": localized(language, "变更文件列表中的路径", "Path from the changed-file list") }
                },
                "required": ["path"]
            }),
        },
        ToolSchema {
            name: "get_file_tree",
            description: localized(language, "列出目标分支某目录的直接子条目（不传 path 为仓库根）。", "List direct children of a target-branch directory (omit path for root)."),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": localized(language, "目录路径（默认根目录）", "Directory path (default root)") }
                }
            }),
        },
        ToolSchema {
            name: "get_file_history",
            description: localized(language, "查看某文件最近的提交历史（全部引用范围，默认 20 条）。", "Read recent file history across all refs (default 20)."),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": localized(language, "仓库相对路径", "Repository-relative path") },
                    "limit": { "type": "integer", "description": localized(language, "条数上限（默认 20，最大 20）", "Count limit (default 20, maximum 20)") }
                },
                "required": ["path"]
            }),
        },
        ToolSchema {
            name: "get_blame",
            description: localized(language, "查看某文件每段行的归属提交（基于当前 HEAD 与工作区未提交改动）。", "Read line attribution using current HEAD and uncommitted worktree changes."),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": localized(language, "仓库相对路径", "Repository-relative path") }
                },
                "required": ["path"]
            }),
        },
        ToolSchema {
            name: "search_code",
            description: localized(language, "在目标分支的代码里按子串或正则逐行搜索，返回文件、行号与命中行；可用目录前缀缩小范围。", "Search target-branch code by substring or regex, returning paths, line numbers and matching lines. Narrow scope with a directory prefix."),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": localized(language, "搜索内容（子串或正则）", "Search query (substring or regex)") },
                    "is_regex": { "type": "boolean", "description": localized(language, "是否按正则解释（默认 false）", "Interpret as regex (default false)") },
                    "path_prefix": { "type": "string", "description": localized(language, "可选目录前缀（如 src/），限定搜索范围", "Optional directory prefix (e.g. src/) to limit scope") }
                },
                "required": ["query"]
            }),
        },
    ];
    tools.extend(super::review_index::tool_schemas_in(language));
    tools
}

/// 执行一次工具调用，返回 (UI 步骤, 回填给模型的 tool 消息文本)。
///
/// 工具执行失败不终止整个评审：错误文本作为工具结果回填，模型可自行调整。
fn execute_tool(
    service: &GitService,
    repo: &git2::Repository,
    input: &ReviewAgentInput,
    call: &crate::ai::client::AgentToolCall,
    index: &mut super::review_index::ReviewIndex,
    cancelled: &std::sync::atomic::AtomicBool,
    languages: TaskLanguages,
) -> (AiReviewStep, String) {
    let language = languages.system;
    let outcome = dispatch_tool_in(service, repo, input, &call.name, &call.arguments, index, cancelled, language);
    let (result_excerpt, error) = match outcome {
        Ok(text) => (text, false),
        Err(err) => (lfmt!(language,"工具执行失败：{}", "Tool execution failed: {}", err.display_in(language)), true),
    };
    let step = AiReviewStep::ToolCall {
        name: call.name.clone(),
        args_summary: tool_args_summary_in(&call.name, &call.arguments, languages.output),
        result_excerpt: result_excerpt.clone(),
        error,
    };
    (step, result_excerpt)
}

/// 工具参数的一行摘要（时间线上展示）。
#[cfg(test)]
fn tool_args_summary(name: &str, arguments: &str) -> String {
    tool_args_summary_in(name, arguments, Language::ZhCn)
}

/// 新轨迹使用任务输出语言；查询文本与已保存的历史摘要均不重译。
fn tool_args_summary_in(name: &str, arguments: &str, output_language: Language) -> String {
    let value: serde_json::Value =
        serde_json::from_str(arguments).unwrap_or(serde_json::Value::Null);
    let quote = |text: &str| {
        let mut visible = text.replace('\n', " ");
        if visible.chars().count() > 60 {
            visible = visible.chars().take(60).collect::<String>() + "…";
        }
        visible
    };
    match name {
        "read_lines" => {
            let path = value["path"].as_str().unwrap_or("");
            let start = value["start"].as_u64();
            let end = value["end"].as_u64();
            match (start, end) {
                (Some(start), Some(end)) => format!("read_lines {path}:{start}-{end}"),
                (Some(start), None) => format!("read_lines {path}:{start}-…"),
                _ => format!("read_lines {path}"),
            }
        }
        "read_diff" => format!("read_diff {}", quote(value["path"].as_str().unwrap_or(""))),
        "get_file_tree" => {
            let path = value["path"].as_str().unwrap_or("");
            if path.is_empty() {
                "get_file_tree /".to_string()
            } else {
                format!("get_file_tree {path}")
            }
        }
        "get_file_history" => format!(
            "get_file_history {}",
            quote(value["path"].as_str().unwrap_or(""))
        ),
        "get_blame" => format!("get_blame {}", quote(value["path"].as_str().unwrap_or(""))),
        "search_code" => format!(
            "search_code {}{}",
            quote(value["query"].as_str().unwrap_or("")),
            if value["is_regex"].as_bool().unwrap_or(false) {
                localized(output_language, "（正则）", " (regex)")
            } else {
                ""
            }
        ),
        "search_symbols" => format!("search_symbols {}", quote(value["query"].as_str().unwrap_or(""))),
        "get_symbol_detail" => format!("get_symbol_detail {}", quote(value["name"].as_str().unwrap_or(""))),
        "trace_path" => format!("trace_path {}", quote(value["function_name"].as_str().unwrap_or(""))),
        "check_index_coverage" => "check_index_coverage".into(),
        other => other.to_string(),
    }
}

/// 按工具名分发执行；参数 JSON 无效时返回中文错误。
fn dispatch_tool_in(
    service: &GitService,
    repo: &git2::Repository,
    input: &ReviewAgentInput,
    name: &str,
    arguments: &str,
    index: &mut super::review_index::ReviewIndex,
    cancelled: &std::sync::atomic::AtomicBool,
    language: Language,
) -> Result<String> {
    let parse_error = |err: serde_json::Error| GitError::Message(lfmt!(language,"参数解析失败：{err}", "Failed to parse arguments: {err}"));
    match name {
        "search_symbols" | "get_symbol_detail" | "trace_path" | "check_index_coverage" => index.dispatch_in(repo, name, arguments, cancelled, language),
        "read_lines" => {
            let args: ReadLinesArgs = serde_json::from_str(arguments).map_err(parse_error)?;
            tool_read_lines_in(service, repo, input, &args, language)
        }
        "read_diff" => {
            let args: PathOnlyArgs = serde_json::from_str(arguments).map_err(parse_error)?;
            tool_read_diff_in(service, repo, input, &args.path, language)
        }
        "get_file_tree" => {
            let args: FileTreeArgs = serde_json::from_str(arguments).map_err(parse_error)?;
            tool_get_file_tree_in(service, repo, input, args.path.as_deref(), language)
        }
        "get_file_history" => {
            let args: FileHistoryArgs = serde_json::from_str(arguments).map_err(parse_error)?;
            tool_get_file_history_in(service, repo, &args.path, args.limit, language)
        }
        "get_blame" => {
            let args: PathOnlyArgs = serde_json::from_str(arguments).map_err(parse_error)?;
            tool_get_blame_in(service, repo, &args.path, language)
        }
        "search_code" => {
            let args: SearchCodeArgs = serde_json::from_str(arguments).map_err(parse_error)?;
            tool_search_code_in(
                service,
                repo,
                input,
                &args.query,
                args.is_regex.unwrap_or(false),
                args.path_prefix
                    .as_deref()
                    .map(str::trim)
                    .filter(|p| !p.is_empty()),
                language,
            )
        }
        other => Err(GitError::Message(lfmt!(language,"未知工具：{other}", "Unknown tool: {other}"))),
    }
}

/// read_lines：读目标分支文件指定行范围（带行号输出）。
fn tool_read_lines_in(service: &GitService, repo: &git2::Repository, input: &ReviewAgentInput, args: &ReadLinesArgs, language: Language) -> Result<String> {
    let path = PathBuf::from(&args.path);
    if args.path.trim().is_empty() {
        return Err(GitError::Message(localized(language, "缺少 path 参数", "Missing path argument").into()));
    }
    // 体积守卫：先读对象头，超过 1MB 不整体加载。
    if !blob_size_within(
        repo,
        service,
        &input.target_commit_oid,
        &path,
        READ_LINES_MAX_BYTES,
        language,
    )? {
        return Ok(lfmt!(language,
            "（{} 超过 1MB，超出读取上限，请用 read_diff 或缩小范围）", "({} exceeds the 1MB read limit; use read_diff or narrow scope)",
            args.path
        ));
    }
    let content = service.browse_file_content(
        repo,
        &input.target_commit_oid,
        &path,
        DiffEncodingChoice::Auto,
    )?;
    if content.is_binary {
        return Ok(lfmt!(language,"（{} 是二进制文件，无法按行读取）", "({} is binary and cannot be read by line)", args.path));
    }
    let (start, end) = clamp_line_range(content.lines.len(), args.start, args.end);
    let mut text = String::new();
    for (index, line) in content
        .lines
        .iter()
        .enumerate()
        .take(end)
        .skip(start.saturating_sub(1))
    {
        text.push_str(&format!("{:>5} | {}\n", index + 1, line));
    }
    if text.is_empty() {
        text.push_str(localized(language, "（文件为空）\n", "(Empty file)\n"));
    }
    Ok(truncate_result_chars_in(&text, MAX_TOOL_RESULT_CHARS, language))
}

/// read_diff：某变更文件的完整差异（超长截断）。
fn tool_read_diff_in(service: &GitService, repo: &git2::Repository, input: &ReviewAgentInput, path: &str, language: Language) -> Result<String> {
    if path.trim().is_empty() {
        return Err(GitError::Message(localized(language, "缺少 path 参数", "Missing path argument").into()));
    }
    let old_path = input
        .compare_files
        .iter()
        .find(|file| file.path == path)
        .and_then(|file| file.old_path.clone());
    let diff = service.browse_file_diff_for_compare(
        repo,
        &input.target_commit_oid,
        Path::new(path),
        old_path.as_deref().map(Path::new),
        false,
        DiffEncodingChoice::Auto,
    )?;
    Ok(truncate_result_chars_in(
        &file_diff_to_patch_text_in(&diff, language),
        MAX_TOOL_RESULT_CHARS,
        language,
    ))
}

/// get_file_tree：列目录直接子条目（上限 300 条）。
fn tool_get_file_tree_in(service: &GitService, repo: &git2::Repository, input: &ReviewAgentInput, path: Option<&str>, language: Language) -> Result<String> {
    let prefix = path
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from);
    let entries = service.browse_tree_entries(repo, &input.target_commit_oid, prefix.as_deref())?;
    let mut text = String::new();
    for entry in entries.iter().take(FILE_TREE_MAX_ENTRIES) {
        match entry.kind {
            crate::types::BrowseEntryKind::Directory => {
                text.push_str(&format!("dir  {}/\n", entry.name));
            }
            crate::types::BrowseEntryKind::Submodule => {
                text.push_str(&lfmt!(language, "sub  {} (子模块)\n", "sub  {} (submodule)\n", entry.name));
            }
            crate::types::BrowseEntryKind::File => {
                text.push_str(&format!("file {} ({} B)\n", entry.name, entry.size));
            }
        }
    }
    if entries.len() > FILE_TREE_MAX_ENTRIES {
        text.push_str(&lfmt!(language,
            "…（共 {} 条，仅显示前 {} 条）\n", "… ({} entries total; showing first {})\n",
            entries.len(),
            FILE_TREE_MAX_ENTRIES
        ));
    }
    Ok(text)
}

/// get_file_history：文件最近提交历史（钳 20 条）。
fn tool_get_file_history_in(service: &GitService, repo: &git2::Repository, path: &str, limit: Option<usize>, language: Language) -> Result<String> {
    if path.trim().is_empty() {
        return Err(GitError::Message(localized(language, "缺少 path 参数", "Missing path argument").into()));
    }
    let limit = limit
        .unwrap_or(FILE_HISTORY_MAX_LIMIT)
        .clamp(1, FILE_HISTORY_MAX_LIMIT);
    let (commits, _) = service.file_history(repo, HistoryScope::AllRefs, path, 0, limit, None)?;
    let mut text = format_history_lines_in(&commits, language);
    if text.is_empty() {
        text.push_str(localized(language, "（没有找到该文件的历史）\n", "(No file history found)\n"));
    }
    Ok(truncate_result_chars_in(&text, MAX_TOOL_RESULT_CHARS, language))
}

/// get_blame：行段归属摘要（基于 HEAD + 工作区；target 版本追溯留作后续）。
fn tool_get_blame_in(service: &GitService, repo: &git2::Repository, path: &str, language: Language) -> Result<String> {
    if path.trim().is_empty() {
        return Err(GitError::Message(localized(language, "缺少 path 参数", "Missing path argument").into()));
    }
    let view = service.blame_file(repo, Path::new(path), DiffEncodingChoice::Auto)?;
    let mut text = format_blame_hunks_in(&view.hunks, language);
    if text.is_empty() {
        text.push_str(localized(language, "（没有追溯信息）\n", "(No attribution information)\n"));
    }
    // 基准说明：其它工具都读目标提交，blame 只有 HEAD + 工作区版本，
    // 行号/归属可能与评审对象对不上，明示模型避免据此下错结论。
    let text = lfmt!(language,
        "（注意：以下追溯基于当前 HEAD 与工作区，不是目标分支版本，行号可能与目标分支不一致）\n{text}", "(Note: attribution is based on current HEAD and worktree, not the target branch; line numbers may differ.)\n{text}"
    );
    Ok(truncate_result_chars_in(&text, MAX_TOOL_RESULT_CHARS, language))
}

/// search_code：目标分支代码搜索（上限 50 命中，可限定目录前缀）。
fn tool_search_code_in(service: &GitService, repo: &git2::Repository, input: &ReviewAgentInput, query: &str, is_regex: bool, path_prefix: Option<&str>, language: Language) -> Result<String> {
    let matches = service.search_code(
        repo,
        &input.target_commit_oid,
        query,
        is_regex,
        path_prefix,
        SEARCH_MAX_HITS,
    )?;
    let mut text = format_search_hits(&matches);
    if text.is_empty() {
        text.push_str(localized(language, "（没有命中）\n", "(No matches)\n"));
    }
    Ok(truncate_result_chars_in(&text, MAX_TOOL_RESULT_CHARS, language))
}

/// 读 blob 对象头判断文件体积是否在限制内；路径不存在直接报错。
fn blob_size_within(
    repo: &git2::Repository,
    service: &GitService,
    commit_oid: &str,
    path: &Path,
    limit: u64,
    language: Language,
) -> Result<bool> {
    let commit = service.find_commit_by_oid(repo, commit_oid)?;
    let tree = commit.tree()?;
    let entry = tree
        .get_path(path)
        .map_err(|_| GitError::Message(lfmt!(language, "文件不存在: {}", "File does not exist: {}", path.display())))?;
    if let Ok(odb) = repo.odb()
        && let Ok((size, _)) = odb.read_header(entry.id())
        && size as u64 > limit
    {
        return Ok(false);
    }
    Ok(true)
}

#[cfg(test)]
#[path = "../tests/ai/review_agent.rs"]
mod tests;

const REVIEW_SYSTEM_EN: &str = "You are an experienced code reviewer. Review every change introduced by the target branch relative to the current branch using a diff-first approach.
Working method:
- The initial input contains a changed-file list and budgeted diffs; use read_diff for truncated files.
- Read target-branch context with read_lines and get_file_tree. Prefer search_symbols for definitions, get_symbol_detail for definition source, and trace_path for callers/callees. Index tools are pinned to the target commit, never the current workspace index. Verify hits with check_index_coverage; partial parsing, unresolved calls and empty results require read_lines/search_code verification and do not prove absence. When has_more is true, preserve filters and page with offset=next_offset. search_code supports text/regex and directory prefixes. get_file_history/get_blame explain history and attribution; get_blame uses current HEAD and worktree, not the target version.
- Batch independent investigations in the same round to reduce round trips.
- If initial diffs suffice for a small change, finish without tools.
- Tool calls and result volume are bounded. Focus on diffs; investigate only points requiring verification.
- After investigation, give the final review and make no further tool calls.
Final output requirements (Markdown, in the specified output language):
1. Group by file with one ### <path> section each; put cross-file issues in a leading overall section, with a localized heading.
2. Group bullets into critical issues / suggestions / risks; omit empty groups and localize headings.
3. Review only actual changes and code verified by tools; do not invent unseen code.
4. Identify bugs, security, performance and readability issues with short actionable suggestions; examples contain only essential snippets.
5. Cite diff/read_lines line numbers for serious findings where possible.
6. Stay concise and prioritize important findings (at most 15 bullets across all files).";
