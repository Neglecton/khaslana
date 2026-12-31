//! 模型协议仅接受建议。会话、挂载点、版本、范围和持久化身份均不属于模型字段。
use std::borrow::Cow;

use super::*;
use crate::wiki::catalog;
use serde_json::Value;

mod tree;
pub(super) use tree::{Node, Page, Plan, parse, parse_split};

/// 契约校验失败明细：错误对象用于界面展示，脱敏诊断与原因码用于重试自纠和日志排查。
pub(super) struct ParseFailure {
    pub error: GitError,
    pub kind: &'static str,
    pub hint_zh: Cow<'static, str>,
    pub hint_en: Cow<'static, str>,
}

impl ParseFailure {
    fn new(
        message: UiMessage,
        kind: &'static str,
        hint_zh: impl Into<Cow<'static, str>>,
        hint_en: impl Into<Cow<'static, str>>,
    ) -> Self {
        Self { error: error(message), kind, hint_zh: hint_zh.into(), hint_en: hint_en.into() }
    }

    pub(super) fn correction(&self, language: Language) -> String {
        let base = self.error.display_in(language);
        let detail = match language {
            Language::ZhCn => self.hint_zh.as_ref(),
            Language::En => self.hint_en.as_ref(),
        };
        format!("{base} ({detail})")
    }
}

/// 标题和说明只是展示文本。只有 files、expand 等实际引用才进入路径和权限校验。
pub(super) fn valid_text(text: &str, limit: usize) -> bool {
    !text.trim().is_empty() && !text.contains('\0') && text.chars().count() <= limit
}

/// 仅剥离安全且无歧义的外壳（BOM、前导思考标签、标准多行围栏），返回原始 JSON 切片。
/// 不经过 `serde_json::Value` 重序列化，确保下游反序列化仍能严格拒绝重复键。
fn extract_json_slice(raw: &str) -> std::result::Result<&str, ParseFailure> {
    if raw.len() > 512 * 1024 {
        return Err(ParseFailure::new(
            msg::SCHEMA,
            "oversized",
            "输出超过 512 KiB 上限，请精简摘要和节点数量",
            "Response exceeds the 512 KiB limit; shorten summaries or reduce nodes",
        ));
    }
    let mut text = raw.trim_start_matches('\u{feff}').trim();
    // 部分兼容网关会把思考过程以 <think>...</think> 前缀放在正文里，先剥离前导闭合思考块。
    while let Some(rest) = strip_leading_think_block(text) {
        text = rest.trim();
    }
    // 1. 整段恰好是标准多行代码块围栏（```json\n...\n``` 或 ```\n...\n```），直接切片提取内部正文。
    if let Some(inner) = strip_standard_code_fence(text) {
        text = inner.trim();
    } else if !text.starts_with('{') {
        // 2. 若模型在围栏前附带了简短说明，仅在存在唯一标准代码块且外部不含花括号时提取该块。
        if let Some(inner) = extract_unique_fenced_json(text) {
            text = inner;
        }
    }
    if text.starts_with('{') && text.ends_with('}') {
        Ok(text)
    } else {
        Err(ParseFailure::new(
            msg::SCHEMA,
            "not_json_object",
            "响应不是单个完整的 JSON 对象，请仅输出一个以 { 开头、以 } 结尾的合法 JSON 对象，不要附带额外解释或截断内容",
            "Response is not a single complete JSON object; return only one valid JSON object starting with { and ending with }, with no extra text or truncation",
        ))
    }
}

/// 剥离前导完整闭合的 `<think>...</think>` 思考段（大小写不敏感）。
fn strip_leading_think_block(text: &str) -> Option<&str> {
    let lower = text.to_ascii_lowercase();
    if !lower.starts_with("<think>") {
        return None;
    }
    let close = lower.find("</think>")?;
    Some(&text[close + "</think>".len()..])
}

/// 仅匹配首行带换行的标准围栏（``` 或 ```json 等），不接受单行 ```{...}``` 非法拼接。
fn strip_standard_code_fence(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("```")?;
    let nl = rest.find('\n')?;
    let lang = rest[..nl].trim();
    if !lang.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
        return None;
    }
    let body = &rest[nl + 1..];
    let trimmed = body.trim_end();
    let without_close = trimmed.strip_suffix("```")?;
    // 结束围栏必须位于独立行，避免把行内字符误当围栏。
    if !without_close.ends_with('\n') {
        return None;
    }
    Some(without_close.trim_end_matches(['\r', '\n']))
}

/// 当模型在标准代码块前写了简短说明文字时，仅在全篇恰好有一个围栏块且外部无 JSON 花括号时提取。
fn extract_unique_fenced_json(text: &str) -> Option<&str> {
    let open = text.find("```")?;
    let before = &text[..open];
    if before.contains(['{', '}']) {
        return None;
    }
    let rest = &text[open + 3..];
    let nl = rest.find('\n')?;
    let lang = rest[..nl].trim();
    if !lang.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) {
        return None;
    }
    let body_start = &rest[nl + 1..];
    // 查找第一个行首闭合围栏，防止跨多个代码块误拼。
    let mut offset = 0;
    let mut close_pos = None;
    for line in body_start.split_inclusive('\n') {
        if line.trim() == "```" {
            close_pos = Some(offset);
            break;
        }
        offset += line.len();
    }
    let close = close_pos?;
    let after = &body_start[close..];
    let after_fence = after.strip_prefix("```").unwrap_or(after).trim_start();
    // 围栏之后不能再出现另一个围栏或花括号，避免静默丢弃多段 JSON。
    if after_fence.contains("```") || after_fence.contains(['{', '}']) {
        return None;
    }
    let inner = body_start[..close].trim();
    (inner.starts_with('{') && inner.ends_with('}')).then_some(inner)
}
