//! 跨仓库的 Wiki 写作偏好。只允许覆盖写作要求，固定契约和仓库上下文由调用方拼入。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::agent;

pub const WIKI_PROMPT_SLOTS: [&str; 6] = [
    "outline", "overview", "module", "incremental", "symbol", "glossary",
];

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", content = "text", rename_all = "snake_case", deny_unknown_fields)]
pub enum WikiPrompt {
    Append(String),
    Replace(String),
}

// 调试任务快照时仅暴露模式，避免把用户填写的提示词写进日志。
impl std::fmt::Debug for WikiPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self { Self::Append(_) => "Append(..)", Self::Replace(_) => "Replace(..)" })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WikiBudget {
    pub max_rounds: usize,
    pub max_calls: usize,
    pub max_result_chars: usize,
    pub max_total_result_chars: usize,
}

impl Default for WikiBudget {
    fn default() -> Self {
        Self {
            max_rounds: agent::WIKI_PAGE_MAX_TOOL_ROUNDS,
            max_calls: agent::WIKI_PAGE_MAX_TOOL_CALLS,
            max_result_chars: agent::WIKI_PAGE_MAX_TOOL_RESULT_CHARS,
            max_total_result_chars: agent::WIKI_PAGE_MAX_TOTAL_TOOL_CHARS,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiSplitMode { #[default] Confirm, Automatic, Single }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiBatchSplitMode { #[default] Collect, Automatic, Single }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WikiSplitPreferences {
    pub enabled: bool,
    pub mode: WikiSplitMode,
    pub recursive: bool,
    pub generate_children: bool,
    pub batch: WikiBatchSplitMode,
}

impl Default for WikiSplitPreferences {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: WikiSplitMode::Confirm,
            recursive: true,
            generate_children: false,
            batch: WikiBatchSplitMode::Collect,
        }
    }
}

impl WikiSplitPreferences {
    pub fn effective_mode(self, batch: bool) -> WikiSplitMode {
        if !self.enabled || self.mode == WikiSplitMode::Single { return WikiSplitMode::Single; }
        if !batch { return self.mode; }
        match self.batch {
            WikiBatchSplitMode::Collect => WikiSplitMode::Confirm,
            WikiBatchSplitMode::Automatic => WikiSplitMode::Automatic,
            WikiBatchSplitMode::Single => WikiSplitMode::Single,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WikiAiPreferences {
    pub split: WikiSplitPreferences,
    pub prompts: BTreeMap<String, WikiPrompt>,
    pub page: WikiBudget,
    pub symbol: WikiBudget,
    pub outline_retries: usize,
    pub consecutive_failures: usize,
}

impl Default for WikiAiPreferences {
    fn default() -> Self {
        Self {
            split: WikiSplitPreferences::default(),
            prompts: BTreeMap::new(),
            page: WikiBudget::default(),
            symbol: WikiBudget {
                max_rounds: agent::SYMBOL_NOTE_MAX_TOOL_ROUNDS,
                max_calls: agent::SYMBOL_NOTE_MAX_TOOL_CALLS,
                max_result_chars: agent::SYMBOL_NOTE_MAX_TOOL_RESULT_CHARS,
                max_total_result_chars: agent::SYMBOL_NOTE_MAX_TOTAL_TOOL_CHARS,
            },
            outline_retries: agent::OUTLINE_MAX_JSON_RETRIES,
            consecutive_failures: agent::WIKI_QUEUE_MAX_CONSECUTIVE_FAILURES,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WikiBudgetGroup { Page, Symbol }

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiToolLimit { MaxRounds, MaxCalls, MaxResultChars, MaxTotalResultChars }

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WikiLimit {
    Tool(WikiBudgetGroup, WikiToolLimit),
    OutlineRetries,
    ConsecutiveFailures,
}

impl WikiLimit {
    pub fn for_group(group: WikiBudgetGroup) -> [Self; 4] {
        use WikiToolLimit::*;
        [MaxRounds, MaxCalls, MaxResultChars, MaxTotalResultChars].map(|kind| Self::Tool(group, kind))
    }

    pub fn all() -> impl Iterator<Item = Self> {
        Self::for_group(WikiBudgetGroup::Page).into_iter()
            .chain(Self::for_group(WikiBudgetGroup::Symbol))
            .chain([Self::OutlineRetries, Self::ConsecutiveFailures])
    }

    pub fn bounds(self) -> (usize, usize) {
        use WikiToolLimit::*;
        match self {
            Self::Tool(_, MaxRounds) => (1, 500),
            Self::Tool(_, MaxCalls) => (1, 1_000),
            Self::Tool(_, MaxResultChars) => (256, 100_000),
            Self::Tool(_, MaxTotalResultChars) => (256, 2_000_000),
            Self::OutlineRetries => (0, 5),
            Self::ConsecutiveFailures => (1, 20),
        }
    }

    pub fn accepts(self, value: usize) -> bool {
        let (min, max) = self.bounds();
        (min..=max).contains(&value)
    }

    pub fn value(self, prefs: &WikiAiPreferences) -> usize {
        match self {
            Self::OutlineRetries => prefs.outline_retries,
            Self::ConsecutiveFailures => prefs.consecutive_failures,
            Self::Tool(group, kind) => {
                let mut budget = match group { WikiBudgetGroup::Page => prefs.page, WikiBudgetGroup::Symbol => prefs.symbol };
                *kind.field(&mut budget)
            }
        }
    }

    pub fn set(self, prefs: &mut WikiAiPreferences, value: usize) {
        let field = match self {
            Self::OutlineRetries => &mut prefs.outline_retries,
            Self::ConsecutiveFailures => &mut prefs.consecutive_failures,
            Self::Tool(WikiBudgetGroup::Page, kind) => kind.field(&mut prefs.page),
            Self::Tool(WikiBudgetGroup::Symbol, kind) => kind.field(&mut prefs.symbol),
        };
        *field = value;
    }
}

impl WikiToolLimit {
    fn field(self, budget: &mut WikiBudget) -> &mut usize {
        match self {
            Self::MaxRounds => &mut budget.max_rounds,
            Self::MaxCalls => &mut budget.max_calls,
            Self::MaxResultChars => &mut budget.max_result_chars,
            Self::MaxTotalResultChars => &mut budget.max_total_result_chars,
        }
    }
}

impl WikiAiPreferences {
    /// 内置文本在任务启动时按语言取值；用户内容保留原始空格、换行和语言。
    pub fn compose(&self, slot: &str, builtin: &str) -> String {
        match self.prompts.get(slot) {
            Some(WikiPrompt::Append(text)) => format!("{builtin}\n\n{text}"),
            Some(WikiPrompt::Replace(text)) => text.clone(),
            None => builtin.to_owned(),
        }
    }

    pub fn is_valid(&self) -> bool {
        self.prompts.iter().all(|(slot, prompt)| {
            let (WikiPrompt::Append(text) | WikiPrompt::Replace(text)) = prompt;
            WIKI_PROMPT_SLOTS.contains(&slot.as_str()) && !text.trim().is_empty()
        }) && WikiLimit::all().all(|limit| limit.accepts(limit.value(self)))
            && [self.page, self.symbol].iter().all(|budget| budget.max_total_result_chars >= budget.max_result_chars)
    }
}
