//! 只比较当前 Wiki 会话实际交给模型的结果，不把工具参数或源码留到诊断里。
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};

use crate::ai::client::AgentToolCall;
use crate::ui_i18n::UiMessage;

pub(crate) const PROVIDER_STOP: UiMessage = UiMessage::new(
    "ai.wiki.provider_loop",
    "AI 服务因工具重复调用中止了生成，未返回 Wiki 正文。请重试生成，或在模型设置中检查工具调用支持。",
    "The AI service stopped repeated tool calls without returning Wiki content. Retry generation or check tool support in the model settings.",
);

/// 有些兼容服务以成功的文本回复传递停机通知。仅识别通知开头和配套特征，避免误伤讨论循环的文档。
pub(crate) fn provider_stop(text: &str) -> bool {
    let start = text.trim_start_matches(['\u{feff}', ' ', '\n', '\r', '\t', '*', '>', '⚠', '️']);
    if start.starts_with("这一轮在发给模型之前已被停止") || start.starts_with("本轮在发送给模型之前已被停止") {
        return start.contains("调用了同一个工具") || start.contains("停止循环的回复") || start.contains("模型陷入了重复");
    }
    if !start.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("this")) { return false; }
    let prefix = start.chars().take(512).collect::<String>().to_ascii_lowercase();
    (prefix.starts_with("this turn was stopped before") || prefix.starts_with("this round was stopped before"))
        && prefix.contains("model") && prefix.contains("same tool")
        && (prefix.contains("same result") || prefix.contains("loop"))
}

/// 只拒绝整篇都是拆分建议的回复，正文中举例说明 JSON 不受影响。
pub(crate) fn assessment_json(text: &str) -> bool {
    let text = text.trim().trim_start_matches('\u{feff}').trim_start();
    let body = if text.starts_with("```") || text.starts_with("~~~") {
        let Some((_, rest)) = text.split_once('\n') else { return false };
        rest.trim().trim_end_matches(['`', '~']).trim()
    } else { text };
    if !body.starts_with('{') { return false; }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else { return false };
    let Some(items) = value["items"].as_array() else { return false };
    value.as_object().is_some_and(|object| object.keys().all(|key| matches!(key.as_str(), "items" | "reason")))
        && (items.is_empty() || value["reason"].is_string()
            || items.iter().all(|item| item["title"].is_string() && item["files"].is_array()))
}

/// 总览退化为连续散文时才请求补写。判断 Markdown 的实际结构，代码里的标题不算分节。
pub(crate) fn unstructured_overview(text: &str) -> bool {
    use pulldown_cmark::{Event, Options, Parser, Tag};
    let mut prose = false;
    for event in Parser::new_ext(text, Options::ENABLE_TABLES) {
        match event {
            Event::Start(Tag::Heading { .. } | Tag::Table(_) | Tag::List(_)) => return false,
            Event::Start(Tag::Paragraph) => prose = true,
            _ => {}
        }
    }
    prose
}

#[derive(Default)]
pub(crate) struct ToolProgress {
    recent: VecDeque<u64>,
    stalled: usize,
}

impl ToolProgress {
    /// 返回本次结果是否为新信息。读取同一个文件时，即便改变 end，返回内容未变也算重复。
    /// 其他工具保留完整查询身份，避免把不同检索词的空结果当作重复调用。
    pub fn observe(&mut self, call: &AgentToolCall, content: &str) -> bool {
        let mut hash = DefaultHasher::new();
        call.name.hash(&mut hash);
        let path = (call.name == "read_lines").then(|| serde_json::from_str::<serde_json::Value>(&call.arguments).ok()).flatten();
        let identity = path.as_ref().and_then(|args| args["path"].as_str()).unwrap_or(&call.arguments);
        identity.hash(&mut hash);
        content.hash(&mut hash);
        let key = hash.finish();
        if self.recent.contains(&key) { return false; }
        if self.recent.len() == 128 { self.recent.pop_front(); }
        self.recent.push_back(key);
        true
    }

    /// 同一轮内的并行调用全部配对后再判断。连续两轮没有任何新结果才移除工具。
    pub fn finish_round(&mut self, changed: bool) -> bool {
        self.stalled = if changed { 0 } else { self.stalled + 1 };
        self.stalled >= 2
    }
}
