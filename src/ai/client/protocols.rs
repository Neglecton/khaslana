//! 协议适配与共享传输。保持同步 ureq，不引入业务线程或第二套代理策略。
use crate::ai::messages::ai_error;
use super::*;
use crate::ai::config::AiApiType;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant};
mod responses;
mod anthropic;
mod sse;

/// 只在即将发送和解析出实际模型输出时更新。响应头、心跳和未成事件的字节均不续期。
struct WikiProgress {
    cancel: Option<Arc<AtomicBool>>,
    timeout: Duration,
    last: Mutex<Option<Instant>>,
}

impl WikiProgress {
    fn advance(&self) {
        let mut last = self.last.lock().unwrap();
        let now = Instant::now();
        // 监控关闭套接字后，缓冲区里迟到的事件不能把已超时的请求重新变成成功。
        if last.is_none_or(|at| now.duration_since(at) < self.timeout) { *last = Some(now); }
    }

    fn expired(&self) -> bool {
        self.last.lock().unwrap().is_some_and(|at| at.elapsed() >= self.timeout)
    }

    fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|flag| flag.load(Ordering::Acquire))
    }

    fn stopped(&self) -> bool { self.cancelled() || self.expired() }
}

fn wiki_timeout() -> AgentStreamError {
    AgentStreamError::fatal_error(ai_error!("ai.wiki.stream_timeout",
        "Wiki 请求超时，未能及时收到有效输出。请检查模型服务或调整请求超时设置。",
        "The Wiki request timed out waiting for model output. Check the model service or adjust the request timeout."))
}

impl ChatClient {
    /// 非流式工具回合；当前业务优先流式，保留同步协议入口。
    #[allow(dead_code)]
    pub fn request_agent(&self, messages: &[AgentChatMessage], tools: &[ToolSchema], max_tokens: u32) -> Result<AgentTurn, AgentStreamError> {
        let turn = self.request_protocol(messages, tools, max_tokens, false, &mut |_| {}, &|| false)?;
        validate_agent_turn(turn)
    }

    pub(super) fn request_protocol_plain(&self, messages: &[ChatMessage], stream: bool, on_delta: &mut impl FnMut(StreamDelta)) -> KhaslanaResult<ChatResult> {
        let messages = messages.iter().map(|m| match m.role.as_str() {
            "system" | "developer" => AgentChatMessage::System(m.content.clone()),
            "assistant" => AgentChatMessage::Assistant { content: m.content.clone(), tool_calls: vec![] },
            _ => AgentChatMessage::User(m.content.clone()),
        }).collect::<Vec<_>>();
        let turn = self.request_protocol(&messages, &[], self.settings.max_tokens, stream, on_delta, &|| false)
            .map_err(AgentStreamError::into_git_error)?;
        Ok(ChatResult { content: turn.content, reasoning: turn.reasoning })
    }

    pub(super) fn request_protocol(&self, messages: &[AgentChatMessage], tools: &[ToolSchema], max_tokens: u32, stream: bool, on_delta: &mut impl FnMut(StreamDelta), should_stop: &impl Fn() -> bool) -> Result<AgentTurn, AgentStreamError> {
        self.send_protocol(messages, tools, max_tokens, stream, on_delta, should_stop, None)
    }

    /// Wiki 请求绑定到配置的服务路径。同源跳转也不能转发原请求，计数只发生在真正发送前。
    pub fn request_wiki_stream_until(
        &self,
        messages: &[AgentChatMessage],
        tools: &[ToolSchema],
        max_tokens: u32,
        on_delta: &mut impl FnMut(StreamDelta),
        should_stop: &impl Fn() -> bool,
    ) -> Result<AgentTurn, AgentStreamError> {
        self.request_wiki_stream_counted(messages, tools, max_tokens, on_delta, should_stop, &mut || {}, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn request_wiki_stream_counted(
        &self,
        messages: &[AgentChatMessage],
        tools: &[ToolSchema],
        max_tokens: u32,
        on_delta: &mut impl FnMut(StreamDelta),
        should_stop: &impl Fn() -> bool,
        on_send: &mut dyn FnMut(),
        cancel: Option<Arc<AtomicBool>>,
    ) -> Result<AgentTurn, AgentStreamError> {
        let progress = Arc::new(WikiProgress {
            cancel, timeout: Duration::from_secs(self.settings.request_timeout_secs.max(1)), last: Mutex::new(None),
        });
        let result = self.send_protocol(messages, tools, max_tokens, true, on_delta,
            &|| progress.stopped() || should_stop(), Some((on_send, &progress)));
        // shutdown 在不同传输阶段可能表现为 EOF、TLS 错误或普通网络错误，优先保留中止原因。
        if progress.cancelled() || should_stop() {
            return Err(AgentStreamError::fatal_error(ai_error!("ai.wiki.cancelled", "Wiki 请求已取消", "Wiki request cancelled")));
        }
        if progress.expired() { return Err(wiki_timeout()); }
        validate_agent_turn(result?)
    }

    #[allow(clippy::too_many_arguments)]
    fn send_protocol(
        &self,
        messages: &[AgentChatMessage],
        tools: &[ToolSchema],
        max_tokens: u32,
        stream: bool,
        on_delta: &mut impl FnMut(StreamDelta),
        should_stop: &impl Fn() -> bool,
        mut wiki: Option<(&mut dyn FnMut(), &Arc<WikiProgress>)>,
    ) -> Result<AgentTurn, AgentStreamError> {
        if should_stop() { return Err(AgentStreamError::fatal_error(ai_error!("ai.protocols.b949b24dc9a1", "AI 请求已中止", "AI request aborted"))); }
        let body = build_body(&self.settings, messages, tools, max_tokens, stream)?;
        let url = format!("{}{}", self.settings.normalized_base_url(), self.settings.api_type.endpoint_path());
        let started = std::time::Instant::now();
        let mut response = http::authenticated_request(&url, ureq::http::Method::POST, |target| {
            if should_stop() {
                return Err(ai_error!("ai.protocols.b949b24dc9a1", "AI 请求已中止", "AI request aborted").into());
            }
            let agent = if let Some((_, progress)) = &wiki {
                let watch = Arc::clone(progress);
                self.agent_builder(target)?.build_watched(watch.timeout, move || watch.stopped())
            } else {
                self.build_agent(target, stream, started)?
            };
            let mut request = agent.post(target).header("Content-Type", "application/json").header("User-Agent", AI_USER_AGENT);
            if self.settings.api_type == AiApiType::AnthropicMessages {
                request = request.header("x-api-key", &self.settings.api_key).header("anthropic-version", "2023-06-01");
            } else {
                request = request.header("Authorization", format!("Bearer {}", self.settings.api_key));
            }
            if let Some((on_send, progress)) = &mut wiki {
                if should_stop() {
                    return Err(ai_error!("ai.protocols.b949b24dc9a1", "AI 请求已中止", "AI request aborted").into());
                }
                progress.advance();
                on_send();
            }
            let response = request.send_json(&body)?;
            if wiki.is_some() && response.status().is_redirection() {
                return Err(ai_error!("ai.wiki.redirect_blocked", "Wiki 请求不允许重定向，请检查已配置的服务地址", "Wiki requests cannot follow redirects. Check the configured service URL.").into());
            }
            Ok(response)
        }).map_err(|error| match error {
            http::RequestError::Policy(error) => AgentStreamError::fatal_error(error),
            http::RequestError::Transport(ureq::Error::Timeout(_)) if wiki.is_some() => wiki_timeout(),
            http::RequestError::Transport(ureq::Error::Io(error)) if wiki.is_some() && error.kind() == std::io::ErrorKind::TimedOut => wiki_timeout(),
            http::RequestError::Transport(error) => classify_agent_http_error(error),
        })?;
        if should_stop() { return Err(AgentStreamError::fatal_error(ai_error!("ai.protocols.b949b24dc9a1", "AI 请求已中止", "AI request aborted"))); }
        let turn = if stream {
            let mut body = response.into_body();
            let reader = BufReader::new(body.as_reader());
            if let Some((_, progress)) = wiki {
                sse::read_with_progress(reader, self.settings.api_type, max_tokens, on_delta, should_stop, Some(progress))?
            } else {
                sse::read(reader, self.settings.api_type, max_tokens, on_delta, should_stop)?
            }
        } else {
            let value: Value = response.body_mut().read_json().map_err(|e| AgentStreamError::transient_error(ai_error!("ai.protocols.2a3a2b1cc472", "AI 响应解析失败：{e}", "Failed to parse AI response: {e}", "e" => http::safe_error(&e))))?;
            parse_turn(self.settings.api_type, &value, max_tokens)?
        };
        if should_stop() { return Err(AgentStreamError::fatal_error(ai_error!("ai.protocols.b949b24dc9a1", "AI 请求已中止", "AI request aborted"))); }
        if turn.content.is_empty() && turn.tool_calls.is_empty() && turn.reasoning.is_none() {
            return Err(AgentStreamError::transient_error(agent_turn_empty_error(1, turn.reasoning.is_some())));
        }
        Ok(turn)
    }
}

fn build_body(settings: &AiProviderSettings, messages: &[AgentChatMessage], tools: &[ToolSchema], max_tokens: u32, stream: bool) -> Result<Value, AgentStreamError> {
    // 温度始终按配置发送；模型不兼容应明确失败，不能擅自省略或改值。
    let mut body = json!({"model":settings.model,"temperature":settings.temperature,"stream":stream});
    let effort = settings.reasoning_effort.as_deref().map(str::trim).filter(|s| !s.is_empty());
    match settings.api_type {
        AiApiType::Responses => responses::build(&mut body, messages, tools, max_tokens, effort)?,
        AiApiType::AnthropicMessages => anthropic::build(&mut body, messages, tools, max_tokens, effort)?,
        AiApiType::ChatCompletions => {
            if messages.iter().any(|m| matches!(m, AgentChatMessage::AssistantOpaque { .. })) { return Err(AgentStreamError::fatal_error(ai_error!("ai.protocols.8ea8b5a03e6e", "不能跨 AI 接口回填协议历史，请新建会话", "Cannot replay protocol history across AI APIs; start a new session"))); }
            body["messages"] = serde_json::to_value(messages.iter().map(agent_message_to_request).collect::<Vec<_>>()).unwrap();
            body["max_tokens"] = json!(max_tokens);
            if let Some(effort) = effort { body["reasoning_effort"] = json!(effort); }
            if !tools.is_empty() { body["tools"] = json!(tools.iter().map(|t| json!({"type":"function","function":{"name":t.name,"description":t.description,"parameters":t.parameters}})).collect::<Vec<_>>()); body["tool_choice"] = json!("auto"); }
        }
    }
    Ok(body)
}

fn parse_turn(api: AiApiType, value: &Value, max_tokens: u32) -> Result<AgentTurn, AgentStreamError> {
    if !value["error"].is_null() { return Err(protocol_error(&value["error"])); }
    match api {
        AiApiType::Responses => responses::parse(value, max_tokens),
        AiApiType::AnthropicMessages => anthropic::parse(value, max_tokens),
        AiApiType::ChatCompletions => {
            let choice = value["choices"].as_array().and_then(|a| a.first()).ok_or_else(|| AgentStreamError::transient_error(ai_error!("ai.protocols.7e841b466edc", "AI 响应中没有 choices", "AI response has no choices")))?;
            check_finish(choice["finish_reason"].as_str(), max_tokens)?;
            let m = &choice["message"];
            let (content, reasoning) = split_response_message_parts(m["content"].as_str().map(str::to_owned), m["reasoning_content"].as_str().map(str::to_owned));
            let mut calls = vec![];
            if let Some(items) = m["tool_calls"].as_array() { for c in items { calls.push(call(c, "id", &c["function"], "arguments")?); } }
            Ok(AgentTurn { content: content.trim().into(), reasoning, tool_calls: calls, protocol_history: None })
        }
    }
}

fn check_finish(reason: Option<&str>, max_tokens: u32) -> Result<(), AgentStreamError> {
    match reason {
        Some("length" | "max_tokens" | "max_output_tokens" | "model_context_window_exceeded") => Err(AgentStreamError::transient_once_error(ai_error!("ai.protocols.aa9008bcefe0", "AI 输出触及 max_tokens 上限（{max_tokens}）被截断", "AI output was truncated at the max_tokens limit ({max_tokens})", "max_tokens" => max_tokens))),
        Some("content_filter" | "refusal") => Err(AgentStreamError::fatal_error(ai_error!("ai.protocols.98e67532853a", "AI 输出被安全策略拒绝，内容不完整", "AI output was rejected by a safety policy and is incomplete"))),
        _ => Ok(()),
    }
}
fn protocol_error(v: &Value) -> AgentStreamError {
    let Some(message) = v["message"].as_str() else {
        return AgentStreamError::transient_error(ai_error!("ai.protocol.provider_error", "供应商返回错误", "Provider returned an error"));
    };
    match v["type"].as_str().or(v["code"].as_str()) {
        Some("invalid_request_error" | "authentication_error" | "permission_error" | "not_found_error" | "invalid_api_key" | "unsupported_parameter" | "invalid_value" | "invalid_request") => AgentStreamError::fatal_error(ai_error!("ai.protocols.da5be4b9ab17", "AI 响应错误：{message}", "AI response error: {message}", "message" => message)),
        _ => AgentStreamError::transient_error(ai_error!("ai.protocols.da5be4b9ab17", "AI 响应错误：{message}", "AI response error: {message}", "message" => message)),
    }
}
fn call(v: &Value, id_key: &str, function: &Value, arguments_key: &str) -> Result<AgentToolCall, AgentStreamError> {
    let id = v[id_key].as_str().filter(|s| !s.is_empty()).ok_or_else(|| AgentStreamError::transient_error(ai_error!("ai.protocols.257291087736", "AI 工具调用缺少身份", "AI tool call is missing its identity")))?;
    let name = function["name"].as_str().filter(|s| !s.is_empty()).ok_or_else(|| AgentStreamError::transient_error(ai_error!("ai.protocols.69634c56a089", "AI 工具调用缺少名称", "AI tool call is missing its name")))?;
    let args = &function[arguments_key];
    let arguments = args.as_str().map(str::to_owned).unwrap_or_else(|| args.to_string());
    let parsed = serde_json::from_str::<Value>(&arguments).map_err(|_| AgentStreamError::transient_error(ai_error!("ai.protocols.45052fa9af44", "AI 工具参数被截断或不是有效 JSON", "AI tool arguments are truncated or invalid JSON")))?;
    if !parsed.is_object() { return Err(AgentStreamError::transient_error(ai_error!("ai.protocols.96143672aaf4", "AI 工具参数必须为 JSON 对象", "AI tool arguments must be a JSON object"))); }
    Ok(AgentToolCall { id: id.into(), name: name.into(), arguments })
}

#[cfg(test)]
#[path = "../../tests/ai/client_protocols.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/ai/wiki_stream.rs"]
mod wiki_stream_tests;

// 普通请求允许仅有思考链，由生成业务层给出用途相关错误；agent 必须有可执行回合。
pub(super) fn validate_agent_turn(turn: AgentTurn) -> Result<AgentTurn, AgentStreamError> {
    if turn.content.is_empty() && turn.tool_calls.is_empty() {
        return Err(AgentStreamError::transient_error(agent_turn_empty_error(1, turn.reasoning.is_some())));
    }
    Ok(turn)
}
