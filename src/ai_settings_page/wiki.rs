//! Wiki 的草稿、输入宿主和保存范围均独立于模型连接。只有成功落盘才替换任务读取的全局值。

mod view;

use std::collections::BTreeMap;

use gpui::{App, Context, ScrollAnchor, ScrollHandle, Window};
use gpui_kit::component::input::InputEvent;
use khaslana::{AppStorage, GitError, language::{Language, TaskLanguages}, ui_i18n::{UiMessage, encode}};
use khaslana::wiki::{
    preferences::{WIKI_PROMPT_SLOTS, WikiAiPreferences, WikiBatchSplitMode, WikiBudgetGroup,
        WikiLimit, WikiPrompt, WikiSplitMode, WikiSplitPreferences, WikiToolLimit},
    prompt::{builtin_wiki_prompt, wiki_system_prompt},
};

use super::messages as m;
use crate::{RepositoryView, SettingsCategory, TextFieldState, TopOverlayKind, ui::fields::KitField};

// Kit 的侧栏可拖至 360 逻辑像素，另给组内边距和滚动条留出空间。
pub(super) fn compact_layout(panel_width: f32, panel_height: f32) -> bool {
    panel_width - 360.0 - 48.0 < 460.0 || panel_height < 420.0
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Section { #[default] Split, Writing, Budget }

impl Section {
    pub(super) const ALL: [Self; 3] = [Self::Split, Self::Writing, Self::Budget];

    pub(super) fn label(self, compact: bool) -> UiMessage {
        match (self, compact) {
            (Self::Split, false) => m::WIKI_SPLIT,
            (Self::Writing, false) => m::WIKI_WRITING,
            (Self::Budget, false) => m::WIKI_BUDGET,
            (Self::Split, true) => m::WIKI_SPLIT_SHORT,
            (Self::Writing, true) => m::WIKI_WRITING_SHORT,
            (Self::Budget, true) => m::WIKI_BUDGET_SHORT,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Mode { #[default] Builtin, Append, Replace }

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Field {
    Prompt(&'static str, Mode),
    Limit(WikiLimit),
}

pub(super) struct Input {
    pub(super) truth: TextFieldState,
    host: Option<KitField>,
    anchor: ScrollAnchor,
}

pub(super) struct Draft {
    pub(super) section: Section,
    pub(super) split: WikiSplitPreferences,
    pub(super) slot: &'static str,
    modes: BTreeMap<&'static str, Mode>,
    pub(super) fields: BTreeMap<Field, Input>,
    pub(super) group: WikiBudgetGroup,
    pub(super) advanced: bool,
    preview: bool,
    pub(super) scroll: ScrollHandle,
    pending_focus: Option<Field>,
    pub(super) save_error: Option<GitError>,
}

pub(crate) struct WikiSettingsForm {
    pub(super) draft: Option<Draft>,
    pub(super) load_error: Option<GitError>,
    notify_load_error: bool,
}

impl WikiSettingsForm {
    pub(crate) fn open_split(&mut self) {
        if let Some(draft) = &mut self.draft {
            draft.select_section(Section::Split);
        }
    }

    pub(crate) fn close(&mut self) {
        self.draft = None;
    }

    pub(crate) fn load(storage: &AppStorage) -> (WikiAiPreferences, Self) {
        let (prefs, load_error) = match storage.load_wiki_ai_preferences() {
            Ok(prefs) => (prefs, None),
            Err(error) => (WikiAiPreferences::default(), Some(error)),
        };
        (prefs, Self { draft: None, notify_load_error: load_error.is_some(), load_error })
    }
}

impl Draft {
    pub(super) fn new(prefs: &WikiAiPreferences, cx: &mut App) -> Self {
        let mut draft = Self {
            section: Section::Split, split: prefs.split,
            slot: "module", modes: BTreeMap::new(), fields: BTreeMap::new(),
            group: WikiBudgetGroup::Page, advanced: false, preview: false,
            scroll: ScrollHandle::new(), pending_focus: None, save_error: None,
        };
        for slot in WIKI_PROMPT_SLOTS {
            let Some(prompt) = prefs.prompts.get(slot) else { continue };
            let (mode, text) = match prompt {
                WikiPrompt::Append(text) => (Mode::Append, text),
                WikiPrompt::Replace(text) => (Mode::Replace, text),
            };
            draft.modes.insert(slot, mode);
            draft.insert(Field::Prompt(slot, mode), text.clone(), cx);
        }
        for limit in WikiLimit::all() {
            draft.insert(Field::Limit(limit), limit.value(prefs).to_string(), cx);
        }
        draft
    }

    fn insert(&mut self, key: Field, value: String, cx: &mut App) {
        self.fields.insert(key, Input {
            truth: TextFieldState::new(cx, "").with_value(value), host: None,
            anchor: ScrollAnchor::for_handle(self.scroll.clone()),
        });
    }

    pub(super) fn select_section(&mut self, section: Section) {
        self.section = section;
        self.pending_focus = None;
        self.scroll.set_offset(Default::default());
    }

    pub(super) fn split_mode(&self) -> WikiSplitMode {
        self.split.effective_mode(false)
    }

    pub(super) fn choose_split_mode(&mut self, mode: WikiSplitMode) {
        // 旧配置可能只关闭了开关。读取时不改写原值，用户选择模式才同步两个字段。
        self.split.enabled = mode != WikiSplitMode::Single;
        self.split.mode = mode;
        self.save_error = None;
    }

    pub(super) fn reset_split(&mut self) {
        self.split = WikiSplitPreferences::default();
        self.save_error = None;
    }

    pub(super) fn restore(&mut self, prefs: &WikiAiPreferences, cx: &mut App) {
        // 放弃或恢复只替换草稿，保留当前页签、任务和预算组，便于核对恢复结果。
        *self = Self { section: self.section, slot: self.slot, group: self.group,
            advanced: self.advanced, ..Self::new(prefs, cx) };
    }

    pub(super) fn mode(&self, slot: &str) -> Mode {
        self.modes.get(slot).copied().unwrap_or_default()
    }

    pub(super) fn choose_mode(&mut self, mode: Mode, language: Language, cx: &mut App) {
        self.modes.insert(self.slot, mode);
        self.save_error = None;
        let key = Field::Prompt(self.slot, mode);
        // 同一任务的两种编辑方式也有独立撤销历史。只在首次选择替换时复制原文。
        if mode != Mode::Builtin && !self.fields.contains_key(&key) {
            let value = if mode == Mode::Replace { builtin_wiki_prompt(self.slot, language) } else { String::new() };
            self.insert(key, value, cx);
        }
    }

    pub(super) fn reset_prompt(&mut self) {
        self.modes.remove(self.slot);
        self.fields.retain(|key, _| !matches!(key, Field::Prompt(slot, _) if *slot == self.slot));
        self.save_error = None;
    }

    pub(super) fn reset_limits(&mut self, limits: impl IntoIterator<Item = WikiLimit>, cx: &mut App) {
        let defaults = WikiAiPreferences::default();
        for limit in limits {
            self.insert(Field::Limit(limit), limit.value(&defaults).to_string(), cx);
        }
        self.save_error = None;
    }

    pub(super) fn parse(&self, limit: WikiLimit) -> Result<usize, UiMessage> {
        let input = &self.fields[&Field::Limit(limit)].truth.value;
        if input.is_empty() || !input.bytes().all(|b| b.is_ascii_digit()) { return Err(m::WIKI_INTEGER); }
        let value = input.parse::<usize>().ok().filter(|n| limit.accepts(*n)).ok_or(m::WIKI_RANGE)?;
        if let WikiLimit::Tool(group, WikiToolLimit::MaxTotalResultChars) = limit {
            let single = WikiLimit::Tool(group, WikiToolLimit::MaxResultChars);
            if self.parse(single).is_ok_and(|n| n > value) { return Err(m::WIKI_TOTAL_SMALL); }
        }
        Ok(value)
    }

    pub(super) fn preferences(&self) -> Result<WikiAiPreferences, Field> {
        let mut prefs = WikiAiPreferences { split: self.split, ..WikiAiPreferences::default() };
        for slot in WIKI_PROMPT_SLOTS {
            let mode = self.mode(slot);
            if mode == Mode::Builtin { continue; }
            let key = Field::Prompt(slot, mode);
            let value = &self.fields[&key].truth.value;
            if value.trim().is_empty() { return Err(key); }
            let prompt = if mode == Mode::Replace { WikiPrompt::Replace(value.clone()) }
                else { WikiPrompt::Append(value.clone()) };
            prefs.prompts.insert(slot.into(), prompt);
        }
        for limit in WikiLimit::all() {
            limit.set(&mut prefs, self.parse(limit).map_err(|_| Field::Limit(limit))?);
        }
        Ok(prefs)
    }

    pub(super) fn reveal(&mut self, key: Field) {
        self.select_section(match key { Field::Prompt(..) => Section::Writing, Field::Limit(_) => Section::Budget });
        match key {
            Field::Prompt(slot, _) => self.slot = slot,
            Field::Limit(WikiLimit::Tool(group, _)) => self.group = group,
            Field::Limit(_) => self.advanced = true,
        }
        self.preview = false;
        self.pending_focus = Some(key);
    }

    pub(super) fn visible(&self, key: Field) -> bool {
        match (self.section, key) {
            (Section::Writing, Field::Prompt(slot, mode)) => self.slot == slot && self.mode(slot) == mode,
            (Section::Budget, Field::Limit(WikiLimit::Tool(group, _))) => self.group == group,
            (Section::Budget, Field::Limit(_)) => self.advanced,
            _ => false,
        }
    }

    fn focused(&self, window: &Window) -> Option<Field> {
        self.fields.iter().find_map(|(&key, input)| {
            (self.visible(key) && input.truth.focus.is_focused(window)).then_some(key)
        })
    }

    pub(super) fn system_prompt(&self, prefs: &WikiAiPreferences, languages: TaskLanguages) -> String {
        if self.slot == "outline" {
            let rules = khaslana::wiki::planning::outline_contract(languages.system);
            let writing = prefs.compose(self.slot, &builtin_wiki_prompt(self.slot, languages.system));
            return format!("{writing}\n\n{rules}\n{}", languages.output_instruction());
        }
        wiki_system_prompt(prefs, self.slot, languages, "", self.slot == "incremental")
    }
}

impl RepositoryView {
    pub(crate) fn open_wiki_ai_settings(&mut self) {
        self.close_popups();
        self.select_settings_category(SettingsCategory::Wiki);
    }

    fn wiki_settings_enabled(&self) -> bool {
        // 同一会话沿用 AI 页所见的开关。直达 Wiki 时不能读取上次关闭时未保存的表单值。
        if self.ai_extensions.form_initialized { self.ai_enabled_form } else { self.ai_settings.enabled }
    }

    fn wiki_settings_visible(&self) -> bool {
        self.settings_center == Some(SettingsCategory::Wiki) && self.wiki_settings_enabled()
    }

    fn select_wiki_section(&mut self, section: Section) {
        if self.wiki_settings_visible() && let Some(draft) = &mut self.wiki_ai_form.draft {
            draft.select_section(section);
        }
    }

    pub(crate) fn wiki_settings_field_focused(&self, window: &Window) -> bool {
        self.wiki_settings_visible() && self.wiki_ai_form.draft.as_ref().is_some_and(|d| d.focused(window).is_some())
    }

    fn wiki_settings_languages(&self) -> TaskLanguages {
        let mut languages = TaskLanguages::new(self.ui_language, self.language_preferences.prompt);
        if let Some(language) = self.locked_wiki_language() { languages.output = language; }
        languages
    }

    pub(crate) fn ensure_wiki_settings_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.wiki_ai_form.notify_load_error) {
            self.notify_error(encode(m::WIKI_LOAD_FAILURE, &[]), cx);
        }
        if !self.wiki_settings_visible() || self.wiki_ai_form.load_error.is_some() { return; }
        let draft = self.wiki_ai_form.draft.get_or_insert_with(|| Draft::new(&self.wiki_ai_preferences, cx));
        let visible: Vec<_> = draft.fields.keys().copied().filter(|key| draft.visible(*key)).collect();
        for key in visible {
            let Some(input) = draft.fields.get_mut(&key) else { continue };
            if input.host.is_none() {
                let uid = input.truth.uid;
                input.host = Some(KitField::for_settings(&mut input.truth, matches!(key, Field::Prompt(..)),
                    window, cx, move |view, event, window, cx| view.wiki_input_event(key, uid, event, window, cx)));
            }
            if draft.pending_focus == Some(key) {
                draft.pending_focus = None;
                window.focus(&input.truth.focus, cx);
                input.anchor.scroll_to(window, cx);
            }
        }
    }

    fn wiki_input_event(&mut self, key: Field, uid: u64, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.wiki_settings_visible() { return; }
        let Some(draft) = &mut self.wiki_ai_form.draft else { return };
        if !draft.visible(key) { return; }
        let Some(input) = draft.fields.get_mut(&key).filter(|input| input.truth.uid == uid) else { return };
        let Some(host) = &input.host else { return };
        match event {
            InputEvent::Change => {
                input.truth.set_value(host.value(cx).to_string());
                draft.save_error = None;
                cx.notify();
            }
            InputEvent::Focus => input.anchor.scroll_to(window, cx),
            InputEvent::PressEnter { .. } if matches!(key, Field::Limit(_))
                && input.truth.focus.is_focused(window) => self.submit_wiki_settings(window, cx),
            _ => {}
        }
    }

    pub(super) fn save_wiki_draft(&mut self) -> bool {
        if !self.wiki_settings_visible() || self.wiki_ai_form.load_error.is_some() { return false; }
        let Some(draft) = &mut self.wiki_ai_form.draft else { return false };
        let prefs = match draft.preferences() {
            Ok(prefs) => prefs,
            Err(key) => { draft.reveal(key); return false; }
        };
        if prefs == self.wiki_ai_preferences { return false; }
        if let Err(error) = self.storage.save_wiki_ai_preferences(&prefs) {
            draft.save_error = Some(error);
            return false;
        }
        draft.save_error = None;
        self.wiki_ai_preferences = prefs;
        true
    }

    pub(super) fn submit_wiki_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.top_overlay_kind() != TopOverlayKind::Settings || self.active_operation_blocker_message().is_some()
            || !self.settings_center_focus.contains_focused(window, cx) { return; }
        if let Some(draft) = &self.wiki_ai_form.draft {
            // 保存覆盖三个页签，任何尚未提交的输入法组合都不能写入配置。
            if draft.fields.values().any(|input| input.host.as_ref().is_some_and(|host| host.composing(window, cx))) {
                return;
            }
        }
        if self.save_wiki_draft() {
            self.notify_success(encode(m::WIKI_SAVED, &[]), cx);
        }
        cx.notify();
    }
}
