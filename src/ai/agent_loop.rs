//! 共享多轮 Agentic 工具调用循环（AI 评审与 Code Wiki 共用）。
//!
//! 统一收敛以下防回归守卫，避免两处各自维护一套循环导致行为漂移：
//! 1. 轮次边界与重试退避期间的取消检查；
//! 2. 轮次 / 调用次数 / 累计工具字符三线预算，触顶后仅注入一次强制收尾指令并省略 `tools`；
//! 3. 瞬态流中断按错误自带的 `retryable()` / `retry_ceiling()` 自动指数退避重试；
//! 4. 单轮内多条 `tool_calls` 逐条检查预算，超额项不执行但仍回填 `AgentChatMessage::Tool`
//!    保持 `tool_call_id` 严格配对；
//! 5. 空正文（含仅返回思考过程）明确报错，绝不把截断或空回复当作成功。

use std::sync::atomic::{AtomicBool, Ordering};

use crate::ai::client::{
    AGENT_STREAM_MAX_RETRIES, AgentChatMessage, AgentToolCall, ChatClient, StreamDelta, ToolSchema,
};
use crate::ai::prompt::text as localized;
use crate::ai::review::AiReviewStep;
use crate::language::{Language, TaskLanguages};
use crate::types::{GitError, Result};
use crate::ai::client::AgentTurn;
use crate::ai::messages::{ai_error, ai_text_in};
use crate::wiki::access::WikiAccessPolicy;
use crate::wiki::agent::{WikiAgentEvent, WikiGenerationOptions, WikiPlanActivity, guard};
use crate::wiki::preferences::WikiBudget;
use serde_json::{Value, json};

#[cfg(test)]
#[path = "../tests/ai/wiki_runtime.rs"]
pub(crate) mod wiki_runtime;

/// 工具预算上限配置（评审与 Wiki 各传自己的预算档位）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentLoopBudgetConfig {
    pub max_rounds: usize,
    pub max_calls: usize,
    pub max_total_result_chars: usize,
}

/// 运行时预算记账状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentLoopBudget {
    pub rounds: usize,
    pub calls: usize,
    pub result_chars: usize,
    pub config: AgentLoopBudgetConfig,
}

impl AgentLoopBudget {
    pub fn new(config: AgentLoopBudgetConfig) -> Self {
        Self {
            rounds: 0,
            calls: 0,
            result_chars: 0,
            config,
        }
    }

    /// 任一预算线触顶即强制停止提供工具，逼模型基于已有证据输出最终结果。
    pub fn force_finish(&self) -> bool {
        self.rounds >= self.config.max_rounds
            || self.calls >= self.config.max_calls
            || self.result_chars >= self.config.max_total_result_chars
    }

    pub fn limit_reason_in(&self, language: Language) -> Option<&'static str> {
        if self.rounds >= self.config.max_rounds {
            Some(localized(language, "工具调用轮次上限", "tool-round limit"))
        } else if self.calls >= self.config.max_calls {
            Some(localized(language, "工具调用次数上限", "tool-call limit"))
        } else if self.result_chars >= self.config.max_total_result_chars {
            Some(localized(
                language,
                "工具结果累计体积上限",
                "cumulative result-size limit",
            ))
        } else {
            None
        }
    }

    pub fn note_result(&mut self, chars: usize) {
        self.result_chars = self.result_chars.saturating_add(chars);
    }
}

/// 共享循环对外发出的实时事件。
#[derive(Clone, Debug)]
pub enum AgentLoopEvent {
    Progress(String),
    Delta {
        content: Option<String>,
        reasoning: Option<String>,
    },
    Step(AiReviewStep),
}

/// 循环收尾时用到的场景文案（区分评审与 Wiki，保持各场景精确报错语义）。
#[derive(Clone, Copy, Debug)]
pub struct AgentLoopCopy {
    pub finish_zh: &'static str,
    pub finish_en: &'static str,
    pub exhausted_tool_zh: &'static str,
    pub exhausted_tool_en: &'static str,
    pub reached_limit_zh: &'static str,
    pub reached_limit_en: &'static str,
    pub reasoning_only_zh: &'static str,
    pub reasoning_only_en: &'static str,
    pub empty_zh: &'static str,
    pub empty_en: &'static str,
}

/// 循环成功产出的原始结果。
#[derive(Clone, Debug)]
pub struct AgentLoopOutput {
    pub content: String,
    pub reasoning: Option<String>,
    pub steps: Vec<AiReviewStep>,
}

/// 运行通用多轮 Agentic 工具调用循环。
///
/// 取消返回 `Ok(None)`；正常收尾返回 `Ok(Some(AgentLoopOutput))`。
#[allow(clippy::too_many_arguments)]
pub fn run_agent_loop<FEvent, FTool, FSummary>(
    client: &ChatClient,
    mut messages: Vec<AgentChatMessage>,
    tools: &[ToolSchema],
    budget_config: AgentLoopBudgetConfig,
    languages: TaskLanguages,
    copy: AgentLoopCopy,
    is_cancelled: &AtomicBool,
    mut on_event: FEvent,
    mut on_tool: FTool,
    args_summary: FSummary,
) -> Result<Option<AgentLoopOutput>>
where
    FEvent: FnMut(AgentLoopEvent),
    FTool: FnMut(&AgentToolCall) -> (AiReviewStep, String),
    FSummary: Fn(&str, &str, Language) -> String,
{
    let mut steps: Vec<AiReviewStep> = Vec::new();
    let mut budget = AgentLoopBudget::new(budget_config);
    let mut finish_instruction_injected = false;

    let final_turn = loop {
        if is_cancelled.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let progress = match languages.output {
            Language::ZhCn => format!(
                "第 {} 轮 · 已执行工具 {} 次",
                budget.rounds + 1,
                budget.calls
            ),
            Language::En => format!(
                "Round {} · {} tool calls completed",
                budget.rounds + 1,
                budget.calls
            ),
        };
        on_event(AgentLoopEvent::Progress(progress));

        // 触顶强制收尾：省略 tools 且首次注入明确收尾指令，防止模型惯性继续吐 tool_calls。
        let force_finish = budget.force_finish();
        if force_finish && !finish_instruction_injected {
            let reason = budget
                .limit_reason_in(languages.system)
                .unwrap_or(localized(languages.system, "工具调用上限", "tool-call limit"));
            let template = localized(languages.system, copy.finish_zh, copy.finish_en);
            messages.push(AgentChatMessage::User(template.replace("{reason}", reason)));
            finish_instruction_injected = true;
        }
        let effective_tools: &[ToolSchema] = if force_finish { &[] } else { tools };

        let mut turn = None;
        let mut last_retry_reason = String::new();
        for attempt in 0..=AGENT_STREAM_MAX_RETRIES {
            if attempt > 0 {
                if is_cancelled.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                let retry_msg = match languages.output {
                    Language::ZhCn => format!(
                        "响应中断（{last_retry_reason}），正在重试第 {attempt}/{AGENT_STREAM_MAX_RETRIES} 次…"
                    ),
                    Language::En => format!(
                        "Response interrupted ({last_retry_reason}); retry {attempt}/{AGENT_STREAM_MAX_RETRIES}…"
                    ),
                };
                on_event(AgentLoopEvent::Progress(retry_msg));
                std::thread::sleep(std::time::Duration::from_secs(1u64 << (attempt - 1)));
            }
            match client.request_agent_stream(
                &messages,
                effective_tools,
                client.max_output_tokens(),
                &mut |delta| {
                    let (content, reasoning) = match delta {
                        StreamDelta::Content(text) => (Some(text), None),
                        StreamDelta::Reasoning(text) => (None, Some(text)),
                    };
                    on_event(AgentLoopEvent::Delta { content, reasoning });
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
                    if !err.retryable() || attempt >= err.retry_ceiling() {
                        let base = err.display_in(languages.output);
                        let message = if attempt > 0 {
                            match languages.output {
                                Language::ZhCn => format!("{base}（已自动重试 {attempt} 次仍失败）"),
                                Language::En => {
                                    format!("{base} (still failed after {attempt} automatic retries)")
                                }
                            }
                        } else {
                            base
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
            let step = AiReviewStep::Reasoning { text: reasoning };
            steps.push(step.clone());
            on_event(AgentLoopEvent::Step(step));
        }

        if turn.tool_calls.is_empty() {
            break turn;
        }

        // 强制收尾轮中模型仍吐出 tool_calls：已有正文则宽容接受，否则报具体触顶限额。
        if force_finish {
            if !turn.content.trim().is_empty() {
                break turn;
            }
            let reason = budget
                .limit_reason_in(languages.system)
                .unwrap_or(localized(languages.system, "工具调用上限", "tool-call limit"));
            let template = localized(languages.output, copy.reached_limit_zh, copy.reached_limit_en);
            return Err(GitError::Message(template.replace("{reason}", reason)));
        }

        if !turn.content.trim().is_empty() {
            let step = AiReviewStep::Message {
                text: turn.content.trim().to_string(),
            };
            steps.push(step.clone());
            on_event(AgentLoopEvent::Step(step));
        }

        let calls = turn.tool_calls.clone();
        messages.push(turn.into_message());

        for call in calls {
            if is_cancelled.load(Ordering::Relaxed) {
                return Ok(None);
            }
            // 单轮批量调用中超额的调用不执行，但必须回填 Tool 消息保证 tool_call_id 配对。
            if budget.force_finish() {
                let reason = budget
                    .limit_reason_in(languages.system)
                    .unwrap_or(localized(languages.system, "工具调用上限", "tool-call limit"));
                let template = localized(
                    languages.system,
                    copy.exhausted_tool_zh,
                    copy.exhausted_tool_en,
                );
                let note = template.replace("{reason}", reason);
                budget.note_result(note.chars().count());
                let step = AiReviewStep::ToolCall {
                    name: call.name.clone(),
                    args_summary: args_summary(&call.name, &call.arguments, languages.output),
                    result_excerpt: note.clone(),
                    error: true,
                };
                steps.push(step.clone());
                on_event(AgentLoopEvent::Step(step));
                messages.push(AgentChatMessage::Tool {
                    tool_call_id: call.id,
                    content: note,
                });
                continue;
            }
            budget.calls += 1;
            let (step, tool_message) = on_tool(&call);
            budget.note_result(tool_message.chars().count());
            steps.push(step.clone());
            on_event(AgentLoopEvent::Step(step));
            messages.push(AgentChatMessage::Tool {
                tool_call_id: call.id,
                content: tool_message,
            });
        }
    };

    if is_cancelled.load(Ordering::Relaxed) {
        return Ok(None);
    }

    let content = final_turn.content.trim().to_string();
    if content.is_empty() {
        let msg = if final_turn
            .reasoning
            .as_deref()
            .is_some_and(|r| !r.trim().is_empty())
        {
            localized(languages.output, copy.reasoning_only_zh, copy.reasoning_only_en)
        } else {
            localized(languages.output, copy.empty_zh, copy.empty_en)
        };
        return Err(GitError::Message(msg.into()));
    }

    Ok(Some(AgentLoopOutput {
        content,
        reasoning: final_turn.reasoning,
        steps,
    }))
}

// Wiki 使用显式选择的严格预算；评审仍走原有 run_agent_loop，保持轮次、重试与事件语义。
const MIN_TOOL_REPLY: &str = r#"{"error":"limit"}"#;

/// 只缩减可分页的明细，保留证据身份和分页位置。一个完整条目仍放不下时返回错误，
/// 不伪造已读页，也不把路径、JSON 字符串或转义序列切成两半。
fn bounded_tool_reply(text: String, limit: usize, language: Language) -> String {
    debug_assert!(limit >= MIN_TOOL_REPLY.len());
    let fits = text.chars().count() <= limit;
    if text.trim_start().starts_with(['{', '[']) {
        let Ok(mut value) = serde_json::from_str::<Value>(&text) else { return MIN_TOOL_REPLY.into() };
        if fits {
            // 查询器在连状态字段也放不下时可能返回空对象，统一为已预留的错误结构。
            return if value.as_object().is_some_and(|o| o.is_empty()) { MIN_TOOL_REPLY.into() } else { text };
        }
        if value.is_object() {
            // 不重写由查询器绑定到会话和位置的游标。查询器已按本次 cap 重新分页。
            if value.get("next_cursor").is_some() { return MIN_TOOL_REPLY.into(); }
            for key in ["results", "items", "matches", "entries", "hits", "callers", "callees", "suggestions"] {
                let Some(rows) = value.get_mut(key).and_then(Value::as_array_mut) else { continue };
                if rows.len() < 2 { continue; }
                let all = std::mem::take(rows);
                let offset = value["offset"].as_u64().unwrap_or(0);
                let mut low = 1;
                let mut high = all.len() - 1;
                let mut best = None;
                while low <= high {
                    let count = (low + high) / 2;
                    value[key] = json!(&all[..count]);
                    value["has_more"] = json!(true);
                    if value.get("next_offset").is_some() || value.get("offset").is_some() {
                        value["next_offset"] = json!(offset.saturating_add(count as u64));
                    }
                    let candidate = value.to_string();
                    if candidate.chars().count() <= limit {
                        best = Some(candidate);
                        low = count + 1;
                    } else {
                        high = count - 1;
                    }
                }
                if let Some(result) = best { return result; }
            }
        }
        return MIN_TOOL_REPLY.into();
    }
    if fits && !text.trim().is_empty() { return text; }
    let suffix = localized(language, "\n…（已截断）", "\n… (truncated)");
    if text.trim().is_empty() || limit <= suffix.chars().count() {
        return MIN_TOOL_REPLY.into();
    }
    let mut out: String = text.chars().take(limit - suffix.chars().count()).collect();
    out.push_str(suffix);
    out
}

/// 按 UTF-8 字节保守估算输入，包括历史签名、参数和工具定义。输出上限不计入用量。
fn estimate_tokens(messages: &[AgentChatMessage], tools: &[ToolSchema]) -> usize {
    let message_bytes: usize = messages.iter().map(|m| m.context_bytes() + 64).sum();
    let tool_bytes: usize = tools.iter().map(|t| {
        t.name.len() + t.description.len() + t.parameters.to_string().len() + 96
    }).sum();
    (message_bytes + tool_bytes).div_ceil(2) + 32
}

// 工具字符数是整个任务的累计额度。未获知供应商窗口时，限制每次重放的输入，
// 保留新近证据，避免把数十万字符的工具结果逐轮重新上传。输出预留另算。
const WIKI_REPLAY_INPUT_TOKENS: usize = 48 * 1024;
// 规划另有宿主维护的取证清单。历史软上限不挤占任务契约、工具定义和输出预留。
const PLAN_REPLAY_BYTES: usize = 32 * 1024;
const PLAN_NOTE_CHARS: usize = 4096;

fn compact_tool_history(messages: &mut Vec<AgentChatMessage>, start: usize, mut excess: usize) {
    // 只压缩工具内容，不改模型返回的调用参数、签名或配对 ID。
    for message in &mut messages[start..] {
        if excess == 0 { return; }
        let AgentChatMessage::Tool { content, .. } = message else { continue };
        if content.len() <= 768 { continue; }
        let prefix: String = content.chars().take(256).collect();
        let excerpt = json!({"truncated":true, "excerpt":prefix}).to_string();
        if excerpt.len() < content.len() {
            excess = excess.saturating_sub(content.len() - excerpt.len());
            *content = excerpt;
        }
    }
    // 超长思考签名或大量短调用仍可能溢出。整轮移除过旧的协议历史，
    // 不把独立 Tool 消息留在请求开头，也不删除任务身份或末尾的收尾指令。
    let mut end = start;
    while excess > 0 && matches!(messages.get(end), Some(AgentChatMessage::Assistant { .. } | AgentChatMessage::AssistantOpaque { .. })) {
        let first = end;
        end += 1;
        while matches!(messages.get(end), Some(AgentChatMessage::Tool { .. })) { end += 1; }
        if !matches!(messages.get(end), Some(AgentChatMessage::Assistant { .. } | AgentChatMessage::AssistantOpaque { .. })) {
            end = first;
            break;
        }
        for message in &messages[first..end] {
            excess = excess.saturating_sub(message.context_bytes() + 64);
        }
    }
    messages.drain(start..end);
}

/// 等待时不占用任何共享锁。每个片段前后都检查任务是否仍然有效。
pub(crate) fn wait_while_active(duration: std::time::Duration, mut active: impl FnMut() -> Result<bool>) -> Result<bool> {
    let start = std::time::Instant::now();
    while active()? {
        let left = duration.saturating_sub(start.elapsed());
        if left.is_zero() { return Ok(true); }
        std::thread::sleep(left.min(std::time::Duration::from_millis(50)));
    }
    Ok(false)
}

/// 合并 SSE 片段后按完整行刷新，避免每个增量都触发一次界面更新。
#[derive(Default)]
struct WikiDeltaBuffer {
    text: String,
    emitted: bool,
}

impl WikiDeltaBuffer {
    fn push(&mut self, delta: &str, done: bool) -> Option<String> {
        self.push_checked(delta, done, false)
    }

    fn push_checked(&mut self, delta: &str, done: bool, chapter: bool) -> Option<String> {
        self.text.push_str(delta);
        // 可能是误回的建议对象或围栏 JSON，等终态校验后再显示。普通 Markdown 仍逐行刷新。
        if chapter && !self.emitted && !done {
            let start = self.text.trim_start().trim_start_matches('\u{feff}').trim_start();
            if start.is_empty() || start.starts_with(['{', '`', '~']) { return None; }
        }
        // 首行尽快展示，之后合并短行。只保留未发送的尾部，长文档无需反复扫描全文。
        if !done && (!delta.contains('\n') || self.emitted && self.text.len() < 256) { return None; }
        let end = if done { self.text.len() } else { self.text.rfind('\n')? + 1 };
        if end == 0 { return None; }
        self.emitted = true;
        Some(self.text.drain(..end).collect())
    }
}

/// 历史只检查调用配对和明确的文件目标，源码、查询词和协议签名保持原样。
fn replay_allowed(turn: &AgentTurn, policy: &WikiAccessPolicy) -> bool {
    let mut ids = std::collections::HashSet::new();
    turn.tool_calls.iter().all(|call| {
        if !ids.insert(&call.id) { return false; }
        if !matches!(call.name.as_str(), "read_lines" | "query_json" | "query_xml" | "search_document") { return true; }
        serde_json::from_str::<Value>(&call.arguments).is_ok_and(|args| {
            args["path"].as_str().is_none_or(|path| policy.allows(path))
        })
    })
}

/// 只展示工具实际返回且能与请求精确对应的路径，不把检索词、行内容或任意参数用作活动文本。
fn plan_tool_activity(call: &AgentToolCall, content: &str, policy: &WikiAccessPolicy) -> String {
    if matches!(call.name.as_str(), "read_lines" | "get_file_tree")
        && let Ok(reply) = serde_json::from_str::<Value>(content)
        && reply.get("error").is_none()
        && let Some(result) = reply["results"][0]["path"].as_str()
        && policy.allows(result)
        && let Ok(args) = serde_json::from_str::<Value>(&call.arguments)
    {
        let (path, requested) = if call.name == "get_file_tree" {
            (result.rsplit_once('/').map(|(dir, _)| dir), args.get("path_prefix").or_else(|| args.get("path")))
        } else {
            (Some(result), args.get("path"))
        };
        if let Some(path) = path && requested.and_then(Value::as_str) == Some(path)
            && policy.allows(path)
        {
            return format!("{} {path}", call.name);
        }
    }
    call.name.clone()
}

fn finish_reason(reason: &str) -> crate::ui_i18n::UiMessage {
    use crate::ui_i18n::UiMessage;
    match reason {
        "rounds" => UiMessage::new("ai.wiki.limit.rounds", "工具轮次上限", "tool-round limit"),
        "calls" => UiMessage::new("ai.wiki.limit.calls", "工具调用次数上限", "tool-call limit"),
        "pairing" => UiMessage::new("ai.wiki.limit.pairing", "剩余额度不足以配对整批调用", "insufficient space to pair the batch"),
        "history" => UiMessage::new("ai.wiki.limit.history", "本轮历史无法安全回填", "unsafe tool history"),
        "context_window" => UiMessage::new("ai.wiki.limit.context_window", "上下文窗口不足", "insufficient context space"),
        "output_limit" => UiMessage::new("ai.wiki.limit.output", "输出超限，正在重写本页", "output limit reached, rewriting this page"),
        "repeated_results" => UiMessage::new("ai.wiki.limit.repeated_results", "连续两轮工具查询没有新结果", "no new tool results for two consecutive rounds"),
        _ => UiMessage::new("ai.wiki.limit.chars", "工具结果累计字符上限", "cumulative result-size limit"),
    }
}

fn request_status(stats: &crate::wiki::agent::WikiGenerationStats, estimated: usize, retry: bool) -> String {
    use crate::ui_i18n::{UiMessage, encode, encode_with_messages};
    let stage = match stats.finish_reason.as_deref() {
        Some(reason) => encode_with_messages(UiMessage::new("ai.wiki.phase.finish",
            "正在收尾（{reason}）", "Finishing ({reason})"),
            &[], &[("reason", &encode(finish_reason(reason), &[]))]),
        // 等待或接收由界面随流状态切换，用量摘要会保留到本次请求结束。
        None => encode(UiMessage::new("ai.wiki.phase.generate", "正在生成", "Generating"), &[]),
    };
    encode_with_messages(UiMessage::new("ai.wiki.request_status",
        "{stage} · 第 {request} 次请求 · 工具 {rounds} 轮 / {calls} 次 · {chars} 字符 · 重试 {retries} 次 · 输入约 {tokens} Token",
        "{stage} · Request {request} · {rounds} rounds / {calls} calls · {chars} characters · {retries} retries · ~{tokens} input tokens"),
        &[("request", &(stats.requests + 1).to_string()), ("rounds", &stats.rounds.to_string()),
          ("calls", &stats.calls.to_string()), ("chars", &stats.result_chars.to_string()),
          ("retries", &(stats.retries + usize::from(retry)).to_string()), ("tokens", &estimated.to_string())],
        &[("stage", &stage)])
}

// 普通无工具请求沿用原有的单次请求语义；规划有重试和字符统计，只有正文可转发文本。
#[derive(Clone, Copy, PartialEq, Eq)]
enum WikiStream { Silent, Activity, Assessment, Document, Overview, Chapter }

impl WikiStream {
    fn shows_document(self) -> bool {
        matches!(self, Self::Document | Self::Overview | Self::Chapter)
    }

    fn rewrites_on_limit(self) -> bool {
        matches!(self, Self::Overview | Self::Chapter)
    }
}

/// 只保存评估结束时的工具历史和请求基线。正文提示词由新任务重新构造。
#[derive(Clone, Default)]
pub(crate) struct WikiPageHistory {
    messages: Vec<AgentChatMessage>,
    requests: usize,
}

impl WikiPageHistory {
    fn capture(&mut self, mut messages: Vec<AgentChatMessage>, requests: usize) {
        use crate::ai::client::AgentProtocolHistory;
        self.requests = requests;
        // 末尾可能是预算收尾指令。工具轮夹带的可见文字也可能包含草拟建议，
        // 只去掉独立文本块，签名、加密推理、原始调用块及其配对结果保持原样。
        if matches!(messages.last(), Some(AgentChatMessage::User(_))) { messages.pop(); }
        for message in &mut messages {
            match message {
                AgentChatMessage::Assistant { content, .. } => *content = String::new(),
                AgentChatMessage::AssistantOpaque { content, history, .. } => {
                    *content = String::new();
                    match history {
                        AgentProtocolHistory::AnthropicMessages(items) => items.retain(|v| v["type"] != "text"),
                        AgentProtocolHistory::Responses(items) => items.retain(|v| v["type"] != "message"),
                    }
                }
                AgentChatMessage::Tool { .. } => {}
                _ => return,
            }
        }
        // 重放压缩会保留最后一个完整工具轮。单轮签名仍然过大时整轮舍弃，不能拆开配对。
        let bytes = |items: &[AgentChatMessage]| items.iter().map(|m| m.context_bytes() + 64).sum::<usize>();
        let excess = bytes(&messages).saturating_sub(PLAN_REPLAY_BYTES);
        compact_tool_history(&mut messages, 0, excess);
        if bytes(&messages) <= PLAN_REPLAY_BYTES {
            self.messages = messages;
        }
    }
}

pub(crate) struct WikiLoop<'a> {
    pub options: &'a WikiGenerationOptions,
    pub client: &'a ChatClient,
    pub languages: TaskLanguages,
    pub cancelled: &'a AtomicBool,
}

impl WikiLoop<'_> {
    fn active(&self) -> Result<bool> {
        self.options.active(self.cancelled)
    }

    /// 无工具请求不消耗工具轮次。新目录先严格解析原始 JSON，再由规划器按字段检查，
    /// 此前不能经 Value 重排，否则重复键会在校验前丢失。
    pub(crate) fn plain(&self, messages: Vec<AgentChatMessage>, retry: bool, strict_outline: bool) -> Result<Option<String>> {
        self.plain_guarded(messages, retry, strict_outline, || Ok(()))
    }

    pub(crate) fn plain_guarded(
        &self,
        mut messages: Vec<AgentChatMessage>,
        retry: bool,
        strict_outline: bool,
        mut require_active: impl FnMut() -> Result<()>,
    ) -> Result<Option<String>> {
        if !self.active()? { return Ok(None); }
        self.prepare(&mut messages);
        let end = messages.len();
        self.tool_free(messages, end, retry, strict_outline, &mut require_active)
    }

    fn plan_event(&self, event: WikiAgentEvent) {
        match event {
            WikiAgentEvent::RequestStarted => {
                if let Some(activity) = &self.options.activity { activity(WikiPlanActivity::RequestStarted); }
            }
            WikiAgentEvent::Progress(message) => {
                if let Some(progress) = &self.options.progress { progress(message); }
            }
            WikiAgentEvent::ToolActivity(summary) => {
                if let Some(activity) = &self.options.activity { activity(WikiPlanActivity::ToolActivity(summary)); }
            }
            WikiAgentEvent::Delta { .. } | WikiAgentEvent::ThinkingChars(_) => {}
        }
    }

    fn tool_free(
        &self,
        mut messages: Vec<AgentChatMessage>,
        mut optional_end: usize,
        retry: bool,
        strict_outline: bool,
        require_active: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<String>> {
        if !self.active()? { return Ok(None); }
        let stream = if strict_outline { WikiStream::Activity } else { WikiStream::Silent };
        let estimated = self.fit_context(&mut messages, &mut optional_end, &[], stream)?;
        let turn = self.request(&messages, estimated, &[], retry, stream, require_active, &mut |event| self.plan_event(event))?;
        match turn {
            Some(turn) if !turn.tool_calls.is_empty() => Err(ai_error!("ai.wiki.unexpected_tools",
                "Wiki 无工具请求返回了工具调用，请重试", "Wiki received tool calls for a tool-free request. Retry.")),
            _ => Ok(turn.map(|turn| turn.content)),
        }
    }

    fn prepare(&self, messages: &mut Vec<AgentChatMessage>) {
        messages.retain(|m| !matches!(m, AgentChatMessage::User(s) if s.trim().is_empty()));
    }

    pub(crate) fn run(
        &self,
        messages: Vec<AgentChatMessage>,
        tools: &[ToolSchema],
        limits: WikiBudget,
        on_event: impl FnMut(WikiAgentEvent),
        dispatch: impl FnMut(&AgentToolCall, usize) -> Result<String>,
    ) -> Result<Option<String>> {
        self.tool_loop(messages, tools, limits, WikiStream::Document, &mut WikiPageHistory::default(), on_event, dispatch, |_, _| {}, None, || Ok(()))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn assess(
        &self,
        messages: Vec<AgentChatMessage>,
        tools: &[ToolSchema],
        history: &mut WikiPageHistory,
        on_event: impl FnMut(WikiAgentEvent),
        dispatch: impl FnMut(&AgentToolCall, usize) -> Result<String>,
        observe: impl FnMut(&str, &str),
        require_active: impl FnMut() -> Result<()>,
    ) -> Result<Option<String>> {
        self.tool_loop(messages, tools, self.options.preferences.page, WikiStream::Assessment, history,
            on_event, dispatch, observe, None, require_active)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_page(
        &self,
        messages: Vec<AgentChatMessage>,
        tools: &[ToolSchema],
        limits: WikiBudget,
        kind: crate::wiki::WikiPageKind,
        mut history: WikiPageHistory,
        on_event: impl FnMut(WikiAgentEvent),
        dispatch: impl FnMut(&AgentToolCall, usize) -> Result<String>,
    ) -> Result<Option<String>> {
        let stream = match kind {
            crate::wiki::WikiPageKind::Overview => WikiStream::Overview,
            crate::wiki::WikiPageKind::Module => WikiStream::Chapter,
        };
        self.tool_loop(messages, tools, limits, stream, &mut history, on_event, dispatch, |_, _| {}, None, || Ok(()))
    }

    /// 探索只收集工具结果和可选笔记。证据是否足够由宿主在生成最终指令时检查。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn plan(
        &self,
        messages: Vec<AgentChatMessage>,
        tools: &[ToolSchema],
        limits: WikiBudget,
        dispatch: impl FnMut(&AgentToolCall, usize) -> Result<String>,
        observe: impl FnMut(&str, &str),
        mut finish: impl FnMut() -> Result<String>,
        require_active: impl FnMut() -> Result<()>,
    ) -> Result<Option<String>> {
        self.tool_loop(messages, tools, limits, WikiStream::Activity, &mut WikiPageHistory::default(),
            |event| self.plan_event(event), dispatch, observe, Some(&mut finish), require_active)
    }

    /// Wiki 的最后一个工具轮仍有权执行整批；只有下一次模型请求才移除工具。
    #[allow(clippy::too_many_arguments)]
    fn tool_loop(
        &self,
        mut messages: Vec<AgentChatMessage>,
        tools: &[ToolSchema],
        limits: WikiBudget,
        stream: WikiStream,
        history: &mut WikiPageHistory,
        mut on_event: impl FnMut(WikiAgentEvent),
        mut dispatch: impl FnMut(&AgentToolCall, usize) -> Result<String>,
        mut observe: impl FnMut(&str, &str),
        finish_plan: Option<&mut dyn FnMut() -> Result<String>>,
        mut require_active: impl FnMut() -> Result<()>,
    ) -> Result<Option<String>> {
        if !self.active()? { return Ok(None); }
        self.prepare(&mut messages);
        let mut optional_end = messages.len();
        // 先固定新任务可裁剪的预载段边界，再追加整轮历史，避免把单条 Tool 当作可选材料删掉。
        let mut resuming = !history.messages.is_empty();
        messages.append(&mut history.messages);
        let mut compact_retry = false;
        let mut requested_sections = false;
        // 评估与正文是两个阶段。正文发过首个请求后再次进入才是整页重试。
        let mut retry = stream.shows_document() && self.options.stats().requests > history.requests;
        let system = self.languages.system;
        let language = self.languages.output;
        let policy = &self.options.policy;
        let mut finish = self.options.stats().finish_reason;
        let mut progress = guard::ToolProgress::default();
        let finalize = loop {
            if !self.active()? { return Ok(None); }
            let stats = self.options.stats();
            let remaining = limits.max_total_result_chars.saturating_sub(stats.result_chars);
            let reason = if stats.rounds >= limits.max_rounds {
                Some("rounds")
            } else if stats.calls >= limits.max_calls {
                Some("calls")
            } else if remaining < MIN_TOOL_REPLY.len() || limits.max_result_chars < MIN_TOOL_REPLY.len() {
                Some("result_chars")
            } else { None };
            if finish.is_none() { finish = reason.map(str::to_owned); }
            if let Some(reason) = &finish {
                self.options.update_stats(|s| s.finish_reason = finish.clone());
                if let Some(finalize) = finish_plan { break finalize; }
                let reason = crate::ui_i18n::text_in(system, finish_reason(reason));
                messages.push(AgentChatMessage::User(match (stream, system) {
                    (WikiStream::Assessment, _) => localized(system,
                        "工具查询结束。仅根据已查证的内容直接返回约定的 JSON。证据不足时返回 {\"items\":[]}。",
                        "Tool use has ended. Return only the requested JSON using verified evidence. If insufficient, return {\"items\":[]}.").into(),
                    (WikiStream::Overview, Language::ZhCn) if compact_retry => "上次输出超限。根据已有证据从头重写完整总览，保留分节标题、架构关系、代表性流程、源码链接和阅读路径。合并重复说明，舍去次要分支和模块清单，为结尾留足空间。不要续写或调用工具。".into(),
                    (WikiStream::Overview, Language::En) if compact_retry => "The last response exceeded the output limit. Rewrite a complete overview from existing evidence. Keep section headings, architecture, a representative workflow, source links and reading paths. Combine repetition and drop secondary branches and module lists. Leave room to finish. Do not continue the draft or use tools.".into(),
                    (WikiStream::Overview, Language::ZhCn) => format!("工具查询结束（{reason}）。按约定分节写完整总览，用已有证据解释架构和代表性流程，附源码链接与阅读路径，标明未确认处。模块导航将自动生成。"),
                    (WikiStream::Overview, Language::En) => format!("Tool use ended ({reason}). Write the complete overview in sections. Explain architecture and a representative workflow with verified source links and reading paths. Identify gaps. Navigation is automatic."),
                    (WikiStream::Chapter, _) if compact_retry && self.options.chapter.is_parent => localized(system,
                        "上次输出超限。用已有证据重写完整父页，聚焦共同入口、职责分工和交接，保留必要源码引文。独立实现交给子章节，导航由 Klado 添加。不要调用工具或续写残稿。",
                        "The previous response was truncated. Rewrite a complete parent page from existing evidence. Cover shared entry points, responsibilities and handoffs with key citations. Leave implementations to child chapters. Klado adds navigation. Do not call tools or continue the draft.").into(),
                    (WikiStream::Chapter, _) if compact_retry => localized(system,
                        "上次输出超限。用已有证据重写本功能的完整文档，保留关键步骤、决策、结果和源码引文。相邻功能只说明交接点，省略重复和旁支。不要调用工具或续写残稿。",
                        "The previous response was truncated. Rewrite a complete page about this feature using existing evidence. Keep key steps, decisions, outcomes and source links. Stop at handoffs to other features. Omit repetition and side branches. Do not use tools or continue the draft.").into(),
                    (_, Language::ZhCn) => format!("工具查询结束（{reason}）。请立即基于现有证据输出完整的 Wiki Markdown 正文，不再调用工具。早期结果可能仅保留摘要，缺失的依据请标明。"),
                    (_, Language::En) => format!("Tool use ended ({reason}). Write the complete Wiki Markdown using existing evidence without more tools. Earlier results may be excerpts. Identify missing evidence."),
                }));
            }
            let effective = if finish.is_some() { &[][..] } else { tools };
            let estimated = match self.fit_context(&mut messages, &mut optional_end, effective, stream) {
                Ok(estimated) => estimated,
                // 新正文契约可能更长。仅首次续接时允许舍弃最后一组旧历史，仍保留本次收尾指令。
                Err(err) if resuming && err.is_message("ai.wiki.context_window") => {
                    let end = messages.len() - usize::from(finish.is_some());
                    messages.drain(optional_end..end);
                    self.fit_context(&mut messages, &mut optional_end, effective, stream)?
                }
                // 最后一轮连同工具定义放不下时不重放空历史继续查。宿主仍可用已观察的证据完成收尾。
                Err(err) if finish_plan.is_some() && messages.len() > optional_end && err.is_message("ai.wiki.context_window") => {
                    finish = Some("context_window".into());
                    continue;
                }
                Err(err) => return Err(err),
            };
            resuming = false;
            let turn = match self.request(&messages, estimated, effective, retry, stream, &mut require_active, &mut on_event) {
                Ok(Some(turn)) => turn,
                Ok(None) => return Ok(None),
                Err(err) if stream.rewrites_on_limit() && !compact_retry
                    && err.is_message(crate::ai::client::AgentStreamError::OUTPUT_LIMIT_KEY) => {
                    // 只替换上轮收尾指令，保留成对的工具历史，不把截断正文拼入重试。
                    if finish.is_some() { messages.pop(); }
                    compact_retry = true;
                    retry = true;
                    finish = Some("output_limit".into());
                    continue;
                }
                Err(err) => return Err(err),
            };
            retry = false;
            if stream == WikiStream::Assessment && (turn.tool_calls.is_empty() || finish.is_some()) {
                // 直接交由宿主校验原文。工具收尾指令和本轮建议都不能进入下一阶段。
                history.capture(messages.split_off(optional_end), self.options.stats().requests);
                // 连续重复等收尾条件只属于本阶段。正文会按累计用量重新检查剩余预算。
                self.options.update_stats(|s| s.finish_reason = None);
                return Ok(Some(turn.content));
            }
            if turn.tool_calls.is_empty() {
                if let Some(finalize) = finish_plan {
                    // 只携带有界正文，避免把原始思考块或签名拼入笔记。
                    let content: String = turn.content.trim().chars().take(PLAN_NOTE_CHARS).collect();
                    if !content.is_empty() {
                        messages.push(AgentChatMessage::Assistant { content, tool_calls: Vec::new() });
                    }
                    break finalize;
                }
                if turn.content.trim().is_empty() {
                    self.options.update_stats(|s| s.failure_reason = Some("empty".into()));
                    return Err(ai_error!("ai.wiki.empty", "AI 返回的文档内容为空", "AI returned empty documentation content."));
                }
                // 已有证据仍可使用。仅对内置总览做一次结构补写，允许模型继续查证，
                // 不对用户指定的写法、预算收尾或长度重试追加要求。
                if stream == WikiStream::Overview && finish.is_none() && !requested_sections
                    && !self.options.preferences.prompts.contains_key("overview")
                    && guard::unstructured_overview(&turn.content)
                {
                    requested_sections = true;
                    messages.push(turn.into_message());
                    messages.push(AgentChatMessage::User(localized(system,
                        "这版只有连续段落。请用 ## 标题分节，补出核心组件之间的交接、一次实际操作从入口到结果的步骤，以及面向开发任务的阅读路径。缺少依据时可以继续查证，直接输出完整修订版并在相关步骤附可点击的源码链接。",
                        "The draft is continuous prose. Use ## sections and explain how components hand work off, trace a real operation from entry to result, and offer task-oriented reading paths. Investigate missing evidence if needed. Return the complete revision with clickable source links beside the relevant steps.",
                    ).into()));
                    continue;
                }
                return Ok(Some(turn.content.trim().to_string()));
            }
            if finish.is_some() {
                self.options.update_stats(|s| s.failure_reason = Some("no_final_answer".into()));
                return Err(ai_error!("ai.wiki.no_final_answer", "收尾时模型仍请求工具，未得到完整的 Wiki 正文", "The model requested more tools instead of completing the Wiki document."));
            }
            self.options.update_stats(|s| s.rounds += 1);
            let count = turn.tool_calls.len();
            if count > remaining / MIN_TOOL_REPLY.len() {
                finish = Some("pairing".into());
                continue;
            }
            if !replay_allowed(&turn, policy)
                || !stream.shows_document() && turn.tool_calls.iter().any(|call| !tools.iter().any(|tool| tool.name == call.name))
            {
                if stream == WikiStream::Assessment { return Err(crate::wiki::agent::scope_error()); }
                finish = Some("history".into());
                continue;
            }
            let calls = turn.tool_calls.clone();
            messages.push(turn.into_message());
            let mut changed = false;
            for (index, call) in calls.into_iter().enumerate() {
                if !self.active()? { return Ok(None); }
                let stats = self.options.stats();
                let reserved = (count - index - 1) * MIN_TOOL_REPLY.len();
                let cap = (limits.max_total_result_chars - stats.result_chars - reserved).min(limits.max_result_chars);
                let content = if stats.calls >= limits.max_calls {
                    MIN_TOOL_REPLY.to_owned()
                } else {
                    self.options.update_stats(|s| {
                        s.calls += 1;
                        if s.recent_tools.len() == 4 { s.recent_tools.remove(0); }
                        s.recent_tools.push(tools.iter().find(|t| t.name == call.name).map_or("unknown", |t| t.name));
                    });
                    let result = dispatch(&call, cap);
                    if !self.active()? { return Ok(None); }
                    let text = match result {
                        Ok(text) => text,
                        Err(error) => {
                            self.options.update_stats(|s| s.tool_errors += 1);
                            // 评估只允许模型自行修正查询条件。授权、仓库和快照错误必须交还宿主。
                            if stream == WikiStream::Assessment && !matches!(&error, GitError::Message(code)
                                if matches!(code.as_str(), "invalid_arguments" | "invalid_offset" | "invalid_cursor"
                                    | "invalid_query" | "invalid_regex" | "invalid_line_range" | "directory_unavailable"))
                            {
                                return Err(error);
                            }
                            // 工具错误只回填稳定原因码，不传递底层 IO 消息和本机绝对路径。
                            let code = match &error {
                                GitError::Message(code) if !code.is_empty() && code.len() <= 64
                                    && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') => code.as_str(),
                                _ => "tool_failed",
                            };
                            json!({"error":code}).to_string()
                        }
                    };
                    let content = bounded_tool_reply(text, cap, system);
                    changed |= progress.observe(&call, &content);
                    // 只观察实际执行后的最终回填。超额占位和模型笔记都不构成工具证据。
                    observe(&call.name, &content);
                    let summary = if !stream.shows_document() {
                        plan_tool_activity(&call, &content, policy)
                    } else {
                        crate::ai::commit_tools::CommitReadOnlyTools::args_summary(&call.name, &call.arguments, language)
                    };
                    on_event(WikiAgentEvent::ToolActivity(summary));
                    content
                };
                self.options.update_stats(|s| s.result_chars += content.chars().count());
                messages.push(AgentChatMessage::Tool { tool_call_id: call.id, content });
            }
            if !changed { self.options.update_stats(|s| s.repeated_rounds += 1); }
            if progress.finish_round(changed) { finish = Some("repeated_results".into()); }
        };

        if !self.active()? { return Ok(None); }
        // 只生成一次收尾指令；保留预载段边界，重试和压缩均不可移除最后的任务契约。
        let instruction = finalize()?;
        messages.push(AgentChatMessage::User(instruction));
        self.tool_free(messages, optional_end, false, true, &mut require_active)
    }

    fn fit_context(&self, messages: &mut Vec<AgentChatMessage>, optional_end: &mut usize, tools: &[ToolSchema], stream: WikiStream) -> Result<usize> {
        let replaying = messages.len() > *optional_end;
        // 已知窗口时最多预留一半给输出，发送时再按实际剩余空间限制上限。
        // 未知窗口只约束历史重放，不因提高输出上限额外裁掉证据。
        let window = match self.options.context_window_tokens {
            Some(total) => total - (self.client.max_output_tokens() as usize).min(total / 2),
            None if replaying => WIKI_REPLAY_INPUT_TOKENS,
            None => usize::MAX,
        };
        let mut estimated = estimate_tokens(messages, tools);
        let final_plan = replaying && stream == WikiStream::Activity && tools.is_empty()
            && matches!(messages.last(), Some(AgentChatMessage::User(_)));
        let mut excess = estimated.saturating_sub(window).saturating_mul(2);
        if replaying && stream == WikiStream::Activity {
            let end = messages.len() - usize::from(final_plan);
            let history_bytes: usize = messages[*optional_end..end].iter().map(|m| m.context_bytes() + 64).sum();
            excess = excess.max(history_bytes.saturating_sub(PLAN_REPLAY_BYTES));
        }
        if replaying && excess > 0 {
            compact_tool_history(messages, *optional_end, excess);
            estimated = estimate_tokens(messages, tools);
        }
        if final_plan && estimated > window {
            // 宿主已把可用的证据提示写入最后一条指令。必要时连最后一组调用或笔记也整组移除。
            let end = messages.len() - 1;
            messages.drain(*optional_end..end);
            estimated = estimate_tokens(messages, tools);
        }
        loop {
            if estimated <= window {
                self.options.update_stats(|s| s.estimated_tokens = s.estimated_tokens.max(estimated));
                return Ok(estimated);
            }
            // 身份、工具配对和最终指令不可拆分。再按优先级去掉可选预载段。
            if *optional_end <= 2 {
                self.options.update_stats(|s| {
                    s.estimated_tokens = s.estimated_tokens.max(estimated);
                    s.failure_reason = Some("context_window".into());
                });
                return Err(ai_error!("ai.wiki.context_window", "Wiki 上下文估算需要 {estimated} 个 Token，超过模型窗口，请缩小范围", "Estimated Wiki context requires {estimated} tokens, exceeding the model window. Narrow the scope.", "estimated" => estimated));
            }
            *optional_end -= 1;
            messages.remove(*optional_end);
            estimated = estimate_tokens(messages, tools);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn request(
        &self,
        messages: &[AgentChatMessage],
        estimated: usize,
        tools: &[ToolSchema],
        retry: bool,
        stream: WikiStream,
        require_active: &mut dyn FnMut() -> Result<()>,
        on_event: &mut impl FnMut(WikiAgentEvent),
    ) -> Result<Option<AgentTurn>> {
        let policy = &self.options.policy;
        let language = self.languages.output;
        for attempt in 0..=AGENT_STREAM_MAX_RETRIES {
            if !self.active()? { return Ok(None); }
            if attempt > 0 {
                on_event(WikiAgentEvent::Progress(ai_text_in!(language, "ai.wiki.retry",
                    "响应中断，正在重试第 {attempt}/{max} 次…", "Response interrupted. Retry {attempt}/{max}…",
                    "attempt" => attempt, "max" => AGENT_STREAM_MAX_RETRIES)));
                if !wait_while_active(std::time::Duration::from_secs(1 << (attempt - 1)), || self.active())? {
                    return Ok(None);
                }
            }
            // HEAD 复核可能需要磁盘访问，仅在每次请求（包括退避后的重试）前执行一次。
            require_active()?;
            if !self.active()? { return Ok(None); }
            let stats = self.options.stats();
            on_event(WikiAgentEvent::RequestStarted);
            on_event(WikiAgentEvent::Progress(request_status(&stats, estimated, retry || attempt > 0)));
            if !self.active()? { return Ok(None); }
            let mut body = WikiDeltaBuffer::default();
            let mut thinking = WikiDeltaBuffer::default();
            let stopped = || self.cancelled.load(Ordering::Acquire) || policy.check().is_err();
            let mut max_output = self.client.max_output_tokens();
            if let Some(total) = self.options.context_window_tokens {
                max_output = (max_output as usize).min(total.saturating_sub(estimated)) as u32;
            }
            let result = self.client.request_wiki_stream_counted(
                messages, tools, max_output,
                &mut |delta| {
                    if stream == WikiStream::Silent || stopped() { return; }
                    // 仅上报安全字符统计，确保紧凑单行 JSON 或无换行思考流也能实时刷新界面状态。
                    let (raw_content_chars, raw_reasoning_chars) = match &delta {
                        StreamDelta::Content(text) => (text.chars().count(), 0),
                        StreamDelta::Reasoning(text) => (0, text.chars().count()),
                    };
                    if (raw_content_chars > 0 || raw_reasoning_chars > 0)
                        && let Some(activity) = &self.options.activity
                    {
                        activity(WikiPlanActivity::StreamChars {
                            content_chars: raw_content_chars,
                            reasoning_chars: raw_reasoning_chars,
                        });
                    }
                    // 规划只上报字符统计，未校验的 JSON 不进入正文预览。
                    if !stream.shows_document() { return; }
                    if raw_reasoning_chars > 0 {
                        on_event(WikiAgentEvent::ThinkingChars(raw_reasoning_chars));
                    }
                    let (content, reasoning) = match delta {
                        StreamDelta::Content(text) => (body.push_checked(&text, false, stream == WikiStream::Chapter), None),
                        StreamDelta::Reasoning(text) => (None, thinking.push(&text, false)),
                    };
                    if content.is_some() || reasoning.is_some() {
                        on_event(WikiAgentEvent::Delta { content, reasoning });
                    }
                },
                &stopped,
                &mut || self.options.update_stats(|s| {
                    s.failure_reason = None;
                    s.requests += 1;
                    s.retries += usize::from(retry || attempt > 0);
                }),
                Some(policy.cancel_flag()),
            );
            if !self.active()? { return Ok(None); }
            match result {
                // 部分兼容接口用正常的 stop 结束流，正文却是代理的循环保护提示。
                Ok(turn) if turn.tool_calls.is_empty() && guard::provider_stop(&turn.content) => {
                    self.options.update_stats(|s| s.failure_reason = Some("provider_loop".into()));
                    return Err(crate::wiki::wiki_error(guard::PROVIDER_STOP, &[]));
                }
                Ok(turn) if stream == WikiStream::Chapter && guard::assessment_json(&turn.content) => {
                    self.options.update_stats(|s| s.failure_reason = Some("no_final_answer".into()));
                    return Err(ai_error!("ai.wiki.assessment_instead_of_page",
                        "AI 返回了章节拆分建议，未生成正文，请重试。", "The AI returned a chapter split proposal instead of page content. Retry generation."));
                }
                Ok(turn) => {
                    if stream.shows_document() {
                        let content = body.push("", true);
                        let reasoning = thinking.push("", true);
                        if content.is_some() || reasoning.is_some() {
                            on_event(WikiAgentEvent::Delta { content, reasoning });
                        }
                    }
                    if !self.active()? { return Ok(None); }
                    return Ok(Some(turn));
                }
                Err(err) => {
                    let limited = err.output_limited();
                    let retryable = err.retryable() && attempt < err.retry_ceiling();
                    let mut failure = err.into_git_error();
                    // 只将客户端确认的空答、纯思考和超限视为无建议。中断、拒答及授权错误仍失败。
                    if stream == WikiStream::Assessment && (limited || matches!(failure.message_key(),
                        Some("ai.stream.empty" | "ai.stream.reasoning_only")))
                    {
                        return Ok(Some(AgentTurn { content: String::new(), reasoning: None,
                            tool_calls: Vec::new(), protocol_history: None }));
                    }
                    // 页面和目录终稿分别由外层聚焦主题或拆分，原样重发容易再次截断。
                    if stream != WikiStream::Silent && retryable && !(limited && (stream.rewrites_on_limit()
                        || stream == WikiStream::Activity && tools.is_empty())) { continue; }
                    let reason = if limited { "output_limit" } else { "request" };
                    // 上游错误可能回显请求或凭据。业务文档原样保留，服务端错误详情不进持久化状态。
                    if let GitError::Localized(localized) = &mut failure {
                        for (name, value) in &mut localized.args {
                            if matches!(name.as_str(), "message" | "body" | "detail") { *value = "…".into(); }
                        }
                    }
                    self.options.update_stats(|s| s.failure_reason = Some(reason.into()));
                    return Err(failure);
                }
            }
        }
        unreachable!()
    }
}
