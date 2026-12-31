//! Code Wiki 独立设置分类。页签与保存栏固定，长文案、编辑器和本地预览只在主体滚动。

use gpui::{Context, Div, FontWeight, IntoElement, Window, div, prelude::*, px};
use gpui_kit::component::{
    button::Button, h_flex, menu::{DropdownMenu as _, PopupMenuItem}, v_flex,
};
use khaslana::ui_i18n::{UiMessage, format as message, text};
use khaslana::wiki::preferences::WikiBudget;

use super::{Draft, Field, Input, Language, Mode, RepositoryView, Section, SettingsCategory, TaskLanguages,
    WIKI_PROMPT_SLOTS, WikiAiPreferences, WikiBatchSplitMode, WikiBudgetGroup, WikiLimit, WikiSettingsForm,
    WikiSplitMode, WikiToolLimit, builtin_wiki_prompt, m};
use super::super::{ScrollbarMode, SettingsButtonTone, body, caption, card, dialog_panel_size, error_text,
    form_row, heading, rgb, scrollable_frame_when, settings_command_button, ui_theme};

fn prompt_label(slot: &str) -> UiMessage {
    match slot {
        "outline" => m::WIKI_OUTLINE,
        "overview" => m::WIKI_OVERVIEW,
        "module" => m::WIKI_MODULE,
        "incremental" => m::WIKI_INCREMENTAL,
        "symbol" => m::WIKI_SYMBOL,
        "glossary" => m::WIKI_GLOSSARY,
        _ => unreachable!("未知的 Wiki 提示词项"),
    }
}

fn mode_label(mode: Mode) -> UiMessage {
    match mode {
        Mode::Builtin => m::WIKI_BUILTIN,
        Mode::Append => m::WIKI_APPEND,
        Mode::Replace => m::WIKI_REPLACE,
    }
}

fn limit_label(limit: WikiLimit) -> UiMessage {
    match limit {
        WikiLimit::Tool(_, WikiToolLimit::MaxRounds) => m::WIKI_ROUNDS,
        WikiLimit::Tool(_, WikiToolLimit::MaxCalls) => m::WIKI_CALLS,
        WikiLimit::Tool(_, WikiToolLimit::MaxResultChars) => m::WIKI_RESULT,
        WikiLimit::Tool(_, WikiToolLimit::MaxTotalResultChars) => m::WIKI_TOTAL,
        WikiLimit::OutlineRetries => m::WIKI_RETRIES,
        WikiLimit::ConsecutiveFailures => m::WIKI_FAILURES,
    }
}

fn budget_summary(budget: WikiBudget) -> String {
    message(m::WIKI_SUMMARY, &[("rounds", &budget.max_rounds.to_string()),
        ("calls", &budget.max_calls.to_string()), ("single", &budget.max_result_chars.to_string()),
        ("total", &budget.max_total_result_chars.to_string())])
}

fn readonly(id: String, value: String) -> Div {
    div().w_full().min_w(px(0.0)).p_2().rounded(px(ui_theme::RADIUS_SM))
        .bg(rgb(ui_theme::SURFACE_SUNKEN)).text_color(rgb(ui_theme::CONTENT_PRIMARY))
        .text_size(px(ui_theme::TYPE_BODY)).line_height(px(18.0)).cursor_text()
        .child(gpui_kit::base::SelectableText::new(id, value))
}

fn action(id: &'static str, label: UiMessage, selected: Option<bool>, cx: &mut Context<RepositoryView>,
    run: impl Fn(&mut Draft, Language, &mut gpui::App) + 'static) -> Button {
    settings_command_button(id, text(label), if selected == Some(true) { SettingsButtonTone::SelectedTab }
        else { SettingsButtonTone::Quiet }, true, cx)
        .min_w(px(0.0)).px_2().when_some(selected, |button, active| button.toggled(active))
        .on_click(cx.listener(move |view, _, window, cx| {
            let language = view.wiki_settings_languages().system;
            if let Some(draft) = &mut view.wiki_ai_form.draft {
                // Kit 按钮鼠标按下不会自动取焦点。先归还焦点，避免提交给即将隐藏的输入框。
                if draft.focused(window).is_some() {
                    window.focus(&view.settings_center_focus, cx);
                }
                run(draft, language, cx);
                cx.notify();
            }
        }))
}

fn reset_all(cx: &mut Context<RepositoryView>) -> Button {
    action("wiki-reset-all", m::WIKI_RESET_ALL, None, cx,
        |draft, _, cx| draft.restore(&WikiAiPreferences::default(), cx))
}

impl Input {
    fn render(&self, label: UiMessage, blocked: bool) -> impl IntoElement {
        div().id(("wiki-setting-field", self.truth.uid)).w_full().min_w(px(0.0))
            .anchor_scroll(Some(self.anchor.clone()))
            .when_some(self.host.as_ref(), |row, host| row.child(host.render_settings(text(label), blocked)))
    }
}

impl Draft {
    fn prompt_controls(&self, compact: bool, languages: TaskLanguages, blocked: bool, cx: &mut Context<RepositoryView>) -> Div {
        let slot = self.slot;
        let mode = self.mode(slot);
        let view = cx.entity();
        let tasks = settings_command_button("wiki-prompt-task", text(prompt_label(slot)), SettingsButtonTone::Secondary, true, cx)
            .accessibility_label(message(m::WIKI_SELECTED_TASK, &[("task", text(prompt_label(slot)))]))
            .h(px(34.0)).w_full().min_w(px(0.0))
            .child(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::ChevronDown))
            .dropdown_menu(move |mut menu, _, _| {
                for task in WIKI_PROMPT_SLOTS {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(text(prompt_label(task))).checked(task == slot)
                        .on_click(move |_, _, cx| view.update(cx, |view, cx| {
                            if let Some(draft) = &mut view.wiki_ai_form.draft {
                                draft.slot = task;
                                cx.notify();
                            }
                        })));
                }
                menu
            });
        let modes = h_flex().w_full().flex_wrap().gap_1().children([
            ("wiki-mode-builtin", Mode::Builtin), ("wiki-mode-append", Mode::Append),
            ("wiki-mode-replace", Mode::Replace),
        ].into_iter().map(|(id, choice)| action(id, mode_label(choice), Some(mode == choice), cx,
            move |draft, language, cx| draft.choose_mode(choice, language, cx))));
        let mut content = v_flex().w_full().min_w(px(0.0)).gap_2()
            .child(h_flex().w_full().flex_wrap().justify_between().gap_2()
                .child(heading(text(m::WIKI_PROMPTS)))
                .child(action("wiki-preview", if self.preview { m::WIKI_HIDE_PREVIEW } else { m::WIKI_PREVIEW },
                    Some(self.preview), cx, |draft, _, _| {
                        if !draft.preview && let Err(key) = draft.preferences() { draft.reveal(key); }
                        else { draft.preview = !draft.preview; }
                    })))
            .child(form_row(text(m::WIKI_TASK), tasks, compact))
            .child(form_row(text(m::WIKI_MODE), modes, compact));
        // 预览放在操作附近，避免较长的内置正文把新展开的内容推到视口之外。
        if self.preview {
            content = content.child(match self.preferences() {
                Ok(prefs) => self.preview_content(&prefs, languages),
                Err(_) => error_text(text(m::WIKI_INVALID)),
            });
        }
        if mode != Mode::Replace {
            content = content.child(caption(message(m::WIKI_DEFAULT_LANGUAGE, &[("language", languages.system.kit_locale())])))
                .child(readonly(format!("wiki-builtin-{slot}"), builtin_wiki_prompt(slot, languages.system)));
        }
        if mode != Mode::Builtin {
            let input = &self.fields[&Field::Prompt(slot, mode)];
            content = content.child(input.render(mode_label(mode), blocked))
                .when(input.truth.value.trim().is_empty(), |row| row.child(error_text(text(m::WIKI_EMPTY))));
        }
        content = content.child(h_flex().w_full().flex_wrap().gap_2().justify_between()
            .child(caption(text(m::WIKI_SECRET)).flex_1().min_w(px(120.0)))
            .child(action("wiki-reset-prompt", m::WIKI_RESET_PROMPT, None, cx, |draft, _, _| draft.reset_prompt())));
        content
    }

    fn preview_content(&self, prefs: &WikiAiPreferences, languages: TaskLanguages) -> Div {
        let budget = match self.slot {
            "glossary" => text(m::WIKI_NO_TOOLS).into(),
            "symbol" => budget_summary(prefs.symbol),
            _ => budget_summary(prefs.page),
        };
        let context = match self.slot {
            "outline" => m::WIKI_CONTEXT_OUTLINE,
            "incremental" => m::WIKI_CONTEXT_CHANGES,
            "glossary" => m::WIKI_CONTEXT_GLOSSARY,
            "symbol" => m::WIKI_CONTEXT_SYMBOL,
            _ => m::WIKI_CONTEXT_PAGE,
        };
        card().child(heading(text(m::WIKI_PREVIEW)))
            .child(caption(text(m::WIKI_LOCAL)))
            .child(body(message(m::WIKI_SOURCE, &[("task", text(prompt_label(self.slot))),
                ("mode", text(mode_label(self.mode(self.slot)))), ("system", languages.system.kit_locale()),
                ("output", languages.output.kit_locale())])))
            .when(self.slot == "incremental", |row| row.child(caption(message(m::WIKI_INCREMENTAL_BASE,
                &[("mode", text(mode_label(self.mode("module"))))]))))
            .when(self.slot == "outline", |row| row.child(caption(message(m::WIKI_OUTLINE_BUDGET,
                &[("count", &prefs.outline_retries.to_string())]))))
            .child(body(budget))
            .child(heading(text(m::WIKI_RULES)))
            .child(readonly(format!("wiki-effective-{}", self.slot), self.system_prompt(prefs, languages)))
            .child(heading(text(m::WIKI_CONTEXT))).child(caption(text(context)))
    }

    fn limit_row(&self, limit: WikiLimit, defaults: &WikiAiPreferences, blocked: bool, cx: &mut Context<RepositoryView>) -> Div {
        let input = &self.fields[&Field::Limit(limit)];
        let (min, max) = limit.bounds();
        let default = limit.value(defaults);
        let range = |resource| message(resource, &[("min", &min.to_string()), ("max", &max.to_string()),
            ("default", &default.to_string())]);
        let label = limit_label(limit);
        let hint = match self.parse(limit) {
            Err(error) => Some(error_text(range(error))),
            Ok(value) if value > default => Some(caption(text(m::WIKI_COST)).text_color(rgb(ui_theme::FEEDBACK_WARNING_TEXT))),
            Ok(_) => None,
        };
        let reset = message(m::WIKI_RESET_FIELD_HINT, &[("name", text(label)), ("default", &default.to_string())]);
        let changed = input.truth.value != default.to_string();
        h_flex().w_full().min_w(px(0.0)).flex_wrap().items_start().gap_2()
            .child(v_flex().flex_1().flex_basis(px(178.0)).min_w(px(0.0)).gap_1()
                .child(body(text(label))).child(caption(range(m::WIKI_ALLOWED)))
                .when_some(hint, |row, hint| row.child(hint)))
            .child(h_flex().gap_1().items_center()
                .child(div().w(px(110.0)).child(input.render(label, blocked)))
                .child(settings_command_button(("wiki-reset-limit", input.truth.uid), text(m::WIKI_RESET_FIELD),
                    SettingsButtonTone::Quiet, changed, cx).min_w(px(0.0)).px_2()
                    .accessibility_label(reset.clone()).tooltip(if changed { reset } else { text(m::UNCHANGED).into() })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if let Some(draft) = &mut view.wiki_ai_form.draft {
                            window.focus(&view.settings_center_focus, cx);
                            draft.reset_limits([limit], cx);
                            cx.notify();
                        }
                    }))))
    }

    fn limits(&self, blocked: bool, cx: &mut Context<RepositoryView>) -> Div {
        let defaults = WikiAiPreferences::default();
        v_flex().w_full().min_w(px(0.0)).gap_3()
            .child(heading(text(m::WIKI_LIMITS)))
            .child(h_flex().w_full().flex_wrap().gap_1().children([
                ("wiki-budget-page", WikiBudgetGroup::Page, m::WIKI_PAGE_GROUP),
                ("wiki-budget-symbol", WikiBudgetGroup::Symbol, m::WIKI_SYMBOL_GROUP),
            ].into_iter().map(|(id, group, label)| action(id, label, Some(self.group == group), cx,
                move |draft, _, _| draft.group = group))))
            .child(caption(text(if self.group == WikiBudgetGroup::Page { m::WIKI_PAGE_HELP } else { m::WIKI_SYMBOL_HELP })))
            .children(WikiLimit::for_group(self.group).into_iter().map(|limit| self.limit_row(limit, &defaults, blocked, cx)))
            .child(h_flex().w_full().flex_wrap().gap_2().justify_between()
                .child(caption(text(m::WIKI_TOKEN)).flex_1().min_w(px(120.0)))
                .child(action("wiki-reset-budget", m::WIKI_RESET_BUDGET, None, cx,
                    |draft, _, cx| draft.reset_limits(WikiLimit::for_group(draft.group), cx))))
            .child(h_flex().w_full().flex_wrap().gap_2()
                .child(action("wiki-advanced", m::ADVANCED, Some(self.advanced), cx,
                    |draft, _, _| draft.advanced = !draft.advanced))
                .child(caption(text(m::WIKI_ADVANCED_HINT))))
            .when(self.advanced, |row| row
                .child(self.limit_row(WikiLimit::OutlineRetries, &defaults, blocked, cx))
                .child(caption(text(m::WIKI_RETRY_HINT)))
                .child(self.limit_row(WikiLimit::ConsecutiveFailures, &defaults, blocked, cx))
                .child(caption(text(m::WIKI_FAILURE_HINT)))
                .child(action("wiki-reset-advanced", m::WIKI_RESET_ADVANCED, None, cx,
                    |draft, _, cx| draft.reset_limits([WikiLimit::OutlineRetries, WikiLimit::ConsecutiveFailures], cx))))
    }
}

impl RepositoryView {
    fn split_controls(&self, draft: &Draft, cx: &mut Context<Self>) -> Div {
        let mode = draft.split_mode();
        let batch = draft.split.batch;
        let mut content = v_flex().w_full().min_w(px(0.0)).gap_3()
            .child(v_flex().w_full().gap_1()
                .child(heading(text(m::WIKI_SPLIT_MODE)))
                .child(caption(text(m::WIKI_ASSESSMENT))))
            .child(h_flex().w_full().flex_wrap().gap_1().children([
                ("wiki-split-confirm", WikiSplitMode::Confirm, m::WIKI_CONFIRM),
                ("wiki-split-auto", WikiSplitMode::Automatic, m::WIKI_AUTO),
                ("wiki-split-single", WikiSplitMode::Single, m::WIKI_SINGLE),
            ].into_iter().map(|(id, choice, label)| action(id, label, Some(mode == choice), cx,
                move |draft, _, _| draft.choose_split_mode(choice)))))
            .child(body(text(match mode {
                WikiSplitMode::Confirm => m::WIKI_CONFIRM_HINT,
                WikiSplitMode::Automatic => m::WIKI_AUTO_HINT,
                WikiSplitMode::Single => m::WIKI_SINGLE_HINT,
            })));
        // 保持单页时整批也跳过评估，隐藏不生效的选项，重新启用时保留原值。
        if mode != WikiSplitMode::Single {
            content = content.child(v_flex().w_full().gap_2().pt_1()
                .child(heading(text(m::WIKI_BATCH)))
                .child(h_flex().w_full().flex_wrap().gap_1().children([
                    ("wiki-batch-collect", WikiBatchSplitMode::Collect, m::WIKI_COLLECT),
                    ("wiki-batch-auto", WikiBatchSplitMode::Automatic, m::WIKI_AUTO),
                    ("wiki-batch-single", WikiBatchSplitMode::Single, m::WIKI_SINGLE),
                ].into_iter().map(|(id, choice, label)| action(id, label, Some(batch == choice), cx,
                    move |draft, _, _| { draft.split.batch = choice; draft.save_error = None; }))))
                .child(caption(text(match batch {
                    WikiBatchSplitMode::Collect => m::WIKI_COLLECT_HINT,
                    WikiBatchSplitMode::Automatic => m::WIKI_BATCH_AUTO_HINT,
                    WikiBatchSplitMode::Single => m::WIKI_BATCH_SINGLE_HINT,
                }))));
        }
        let options = card()
            .when(mode != WikiSplitMode::Single, |row| row.child(h_flex().w_full().gap_3()
                .child(v_flex().flex_1().min_w(px(0.0)).gap_1()
                    .child(body(text(m::WIKI_RECURSIVE)).font_weight(FontWeight::SEMIBOLD))
                    .child(caption(text(m::WIKI_RECURSIVE_HINT))))
                .child(self.toggle_switch("wiki-split-recursive", draft.split.recursive, false,
                    |view, value, _, _| {
                        if let Some(draft) = &mut view.wiki_ai_form.draft {
                            draft.split.recursive = value;
                            draft.save_error = None;
                        }
                    }, cx).accessibility_label(text(m::WIKI_RECURSIVE)))))
            .child(h_flex().w_full().gap_3()
                .child(v_flex().flex_1().min_w(px(0.0)).gap_1()
                    .child(body(text(m::WIKI_GENERATE_CHILDREN)).font_weight(FontWeight::SEMIBOLD))
                    .child(caption(text(m::WIKI_CHILDREN_HINT))))
                .child(self.toggle_switch("wiki-split-children", draft.split.generate_children, false,
                    |view, value, _, _| {
                        if let Some(draft) = &mut view.wiki_ai_form.draft {
                            draft.split.generate_children = value;
                            draft.save_error = None;
                        }
                    }, cx).accessibility_label(text(m::WIKI_GENERATE_CHILDREN))));
        content.when(mode != WikiSplitMode::Single, |page| page.child(options))
            .child(h_flex().w_full().justify_end()
                .child(action("wiki-reset-split", m::WIKI_RESET_SPLIT, None, cx, |draft, _, _| draft.reset_split())))
    }

    pub(crate) fn render_wiki_settings_page(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let (width, height) = dialog_panel_size(window, 900.0, 640.0);
        let compact = super::compact_layout(width.into(), height.into());
        let enabled = self.wiki_settings_enabled();
        let draft = self.wiki_ai_form.draft.as_ref().filter(|_| enabled);
        let scroll_id = "wiki-settings-scroll";
        let handle = draft.map(|draft| draft.scroll.clone()).unwrap_or_else(|| self.scroll_handle(scroll_id));
        let content = div().id(scroll_id).debug_selector(|| scroll_id.into())
            .size_full().overflow_y_scroll().track_scroll(&handle)
            .child(v_flex().w_full().min_w(px(0.0)).px(px(8.0)).py_2().gap_3()
                .child(self.render_wiki_settings(compact, cx))
                .when(compact && draft.is_some(), |row| row.child(reset_all(cx))));
        let header = v_flex().flex_none().w_full().gap_1().px(px(8.0))
            .child(div().text_size(px(20.0)).font_weight(FontWeight::BOLD)
                .text_color(rgb(ui_theme::CONTENT_PRIMARY)).child(text(m::WIKI_TITLE)))
            .when_some(draft, |header, draft| {
                let tabs = Section::ALL.map(|section| (section, text(section.label(compact))));
                header.child(caption(text(m::WIKI_SAVE_SCOPE)))
                    .child(self.settings_page_tabs("wiki-settings-tab", tabs, draft.section, true,
                        Self::select_wiki_section, cx))
            });
        v_flex().w_full().h(px((f32::from(height) - 96.0).max(0.0))).min_w(px(0.0)).min_h(px(0.0))
            .child(header)
            .child(v_flex().flex_1().min_h(px(0.0)).w_full().overflow_hidden()
                .child(scrollable_frame_when(scroll_id, ScrollbarMode::Vertical,
                    content.into_any_element(), handle, true, cx)))
            .when_some(draft, |page, draft| page.child(self.render_wiki_save_bar(draft, compact, cx)))
    }

    pub(in crate::ai_settings_page) fn render_wiki_settings(&self, compact: bool, cx: &mut Context<Self>) -> Div {
        if !self.wiki_settings_enabled() {
            return card().items_center().gap_3().py_4()
                .child(heading(text(m::WIKI_LOCKED)))
                .child(caption(text(m::WIKI_LOCKED_HINT)))
                .child(settings_command_button("wiki-open-ai", text(m::WIKI_OPEN_AI), SettingsButtonTone::Secondary, true, cx)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.select_settings_category(SettingsCategory::Ai);
                        cx.notify();
                    })));
        }
        if let Some(error) = &self.wiki_ai_form.load_error {
            return card().child(error_text(text(m::WIKI_LOAD_FAILURE))).child(error_text(error.display_in(self.ui_language)))
                .child(settings_command_button("wiki-settings-reload", text(m::WIKI_RELOAD), SettingsButtonTone::Secondary, true, cx)
                    .on_click(cx.listener(|this, _, _, cx| {
                        let (prefs, form) = WikiSettingsForm::load(&this.storage);
                        if form.load_error.is_none() { this.wiki_ai_preferences = prefs; }
                        this.wiki_ai_form = form;
                        cx.notify();
                    })));
        }
        let Some(draft) = &self.wiki_ai_form.draft else { return div() };
        let blocked = self.active_operation_blocker_message().is_some();
        v_flex().w_full().min_w(px(0.0)).gap_3()
            .on_action(cx.listener(|view, _: &crate::TextSubmit, window, cx| {
                if view.wiki_settings_field_focused(window) {
                    view.submit_wiki_settings(window, cx);
                    cx.stop_propagation();
                } else { cx.propagate(); }
            }))
            .child(match draft.section {
                Section::Split => self.split_controls(draft, cx),
                Section::Writing => draft.prompt_controls(compact, self.wiki_settings_languages(), blocked, cx),
                Section::Budget => draft.limits(blocked, cx),
            })
    }

    fn render_wiki_save_bar(&self, draft: &Draft, compact: bool, cx: &mut Context<Self>) -> Div {
        let pending = draft.preferences();
        let changed = pending.as_ref().ok() != Some(&self.wiki_ai_preferences);
        let status = if let Some(error) = &draft.save_error {
            error_text(message(m::WIKI_SAVE_FAILURE, &[("error", &error.display_in(self.ui_language))]))
        } else if pending.is_err() {
            error_text(text(m::WIKI_INVALID))
        } else if changed {
            caption(text(m::WIKI_DIRTY)).text_color(rgb(ui_theme::FEEDBACK_WARNING_TEXT))
        } else { caption(text(m::WIKI_SAVED)) };
        let actions = h_flex().min_w(px(0.0)).flex_wrap().justify_end().gap_2()
            .when(!compact, |row| row.child(reset_all(cx)))
            .child(settings_command_button("wiki-discard", text(m::WIKI_DISCARD), SettingsButtonTone::Secondary, changed, cx)
                .debug_selector(|| "wiki-discard".into())
                .min_w(px(0.0)).px_2().tooltip(text(if changed { m::WIKI_DISCARD_HINT } else { m::UNCHANGED }))
                .on_click(cx.listener(|view, _, window, cx| {
                    window.focus(&view.settings_center_focus, cx);
                    if let Some(draft) = &mut view.wiki_ai_form.draft {
                        draft.restore(&view.wiki_ai_preferences, cx);
                    }
                    cx.notify();
                })))
            .child(settings_command_button("wiki-save", text(m::SAVE), SettingsButtonTone::Primary, changed, cx)
                .debug_selector(|| "wiki-save".into())
                .min_w(px(0.0)).px_2().tooltip(text(if changed { m::WIKI_SAVE_SCOPE } else { m::UNCHANGED }))
                .on_click(cx.listener(|view, _, window, cx| view.submit_wiki_settings(window, cx))));
        h_flex().flex_none().w_full().min_h(px(56.0)).px(px(8.0)).py_2().gap_2().flex_wrap().justify_between()
            .border_t_1().border_color(rgb(ui_theme::BORDER_MUTED)).bg(rgb(ui_theme::WB_PANEL))
            .child(status.flex_1().flex_basis(px(155.0)).min_w(px(0.0)))
            .child(actions)
    }
}
