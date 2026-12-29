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
