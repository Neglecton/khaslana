use super::state::{AiConnectionTestState, ConnectionTestOutcome};
use super::wiki::{Draft, Field, Mode, Section, WikiSettingsForm};
use super::{AiSettingsTab, RepositoryView};
use gpui::AppContext;
use khaslana::language::{Language, TaskLanguages};
use khaslana::wiki::preferences::{WIKI_PROMPT_SLOTS, WikiAiPreferences, WikiBatchSplitMode, WikiBudgetGroup,
    WikiLimit, WikiSplitMode, WikiSplitPreferences, WikiToolLimit};
use khaslana::wiki::prompt::builtin_wiki_prompt;
use khaslana::AiProviderSettings;

fn settings() -> AiProviderSettings {
    AiProviderSettings {
        enabled: true,
        base_url: "https://example.test/v1".into(),
        model: "test-model".into(),
        ..Default::default()
    }
}

#[test]
fn ai_and_wiki_tab_navigation_wrap_independently() {
    use super::tab_navigation_target as target;
    use AiSettingsTab::*;
    assert_eq!(AiSettingsTab::ALL, [Connection, Skill, Mcp, Runtime]);
    assert_eq!(Section::ALL, [Section::Split, Section::Writing, Section::Budget]);
    for count in [AiSettingsTab::ALL.len(), Section::ALL.len()] {
        for index in 0..count {
            assert_eq!(target(index, count, "home"), Some(0));
            assert_eq!(target(index, count, "end"), Some(count - 1));
            assert_eq!(target(index, count, "enter"), None);
        }
        assert_eq!(target(0, count, "left"), Some(count - 1));
        assert_eq!(target(count - 1, count, "right"), Some(0));
        assert_eq!(target(count - 1, count, "left"), Some(count - 2));
    }
}

#[test]
fn wiki_settings_sections_and_search_cover_both_languages_and_narrow_windows() {
    use super::wiki::compact_layout;
    use khaslana::ui_i18n::text_in;
    assert!(!compact_layout(900.0, 640.0));
    for (width, height) in [(828.0, 488.0), (656.0, 384.0), (480.0, 320.0), (900.0, 390.0)] {
        assert!(compact_layout(width, height));
    }
    for (language, labels) in [
        (Language::ZhCn, ["章节拆分", "写作要求", "生成预算"]),
        (Language::En, ["Chapter splitting", "Writing instructions", "Generation budget"]),
    ] {
        assert_eq!(Section::ALL.map(|section| text_in(language, section.label(false))), labels);
        for section in Section::ALL {
            let label = text_in(language, section.label(false));
            let compact = text_in(language, section.label(true));
            assert!(crate::settings_center::WIKI_SETTINGS_KEYWORDS.contains(label));
            assert!(compact.chars().count() <= label.chars().count());
        }
    }
}

#[gpui::test]
fn wiki_split_mode_roundtrips_and_restores_without_overwriting_other_sections(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let defaults = WikiAiPreferences::default();
        let mut draft = Draft::new(&defaults, cx);
        assert_eq!(draft.section, Section::Split);
        assert_eq!(draft.split, WikiSplitPreferences { enabled: true, mode: WikiSplitMode::Confirm,
            recursive: true, generate_children: false, batch: WikiBatchSplitMode::Collect });
        for (enabled, mode) in [(false, WikiSplitMode::Automatic), (true, WikiSplitMode::Single)] {
            let mut prefs = defaults.clone();
            prefs.split.enabled = enabled;
            prefs.split.mode = mode;
            draft.restore(&prefs, cx);
            assert_eq!(draft.split_mode(), WikiSplitMode::Single);
            assert_eq!(draft.preferences().unwrap(), prefs);
        }
        draft.split.batch = WikiBatchSplitMode::Automatic;
        draft.split.generate_children = true;
        draft.split.recursive = false;
        for mode in [WikiSplitMode::Single, WikiSplitMode::Confirm, WikiSplitMode::Automatic] {
            draft.choose_split_mode(mode);
            let prefs = draft.preferences().unwrap();
            assert_eq!(prefs.split.mode, mode);
            assert_eq!(prefs.split.enabled, mode != WikiSplitMode::Single);
            assert_eq!(prefs.split.batch, WikiBatchSplitMode::Automatic);
            assert_eq!(prefs.split.effective_mode(true), if mode == WikiSplitMode::Single {
                WikiSplitMode::Single
            } else { WikiSplitMode::Automatic });
            assert!(prefs.split.generate_children && !prefs.split.recursive);
            assert_eq!(Draft::new(&prefs, cx).preferences().unwrap(), prefs);
        }
        draft.select_section(Section::Writing);
        draft.choose_mode(Mode::Append, Language::ZhCn, cx);
        let prompt = Field::Prompt("module", Mode::Append);
        let uid = draft.fields[&prompt].truth.uid;
        draft.select_section(Section::Split);
        assert!(!draft.visible(prompt));
        draft.reset_split();
        assert_eq!(draft.split, defaults.split);
        let invalid = draft.preferences().unwrap_err();
        assert_eq!(invalid, prompt);
        draft.reveal(invalid);
        assert!(draft.visible(prompt));
        assert_eq!(draft.section, Section::Writing);
        assert_eq!(draft.fields[&prompt].truth.uid, uid);
        draft.restore(&defaults, cx);
        assert_eq!(draft.section, Section::Writing);
        assert_eq!(draft.preferences().unwrap(), defaults);
    });
}

#[gpui::test]
fn wiki_all_prompt_modes_keep_other_drafts_and_use_the_actual_system_language(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let defaults = WikiAiPreferences::default();
        let mut draft = Draft::new(&defaults, cx);
        assert_eq!(draft.preferences().unwrap(), defaults);
        for slot in WIKI_PROMPT_SLOTS {
            draft.slot = slot;
            let zh = builtin_wiki_prompt(slot, Language::ZhCn);
            let en = builtin_wiki_prompt(slot, Language::En);
            assert!(!zh.is_empty() && !en.is_empty() && en != zh);
            assert_eq!(defaults.compose(slot, &zh), zh);
            draft.choose_mode(Mode::Replace, Language::En, cx);
            let replace = Field::Prompt(slot, Mode::Replace);
            assert_eq!(draft.fields[&replace].truth.value, en);
            let uid = draft.fields[&replace].truth.uid;
            draft.fields.get_mut(&replace).unwrap().truth.set_value(format!("原文 {slot}"));
            draft.choose_mode(Mode::Append, Language::ZhCn, cx);
            let append = Field::Prompt(slot, Mode::Append);
            draft.fields.get_mut(&append).unwrap().truth.set_value("  \n ");
            assert_eq!(draft.preferences().unwrap_err(), append);
            draft.fields.get_mut(&append).unwrap().truth.set_value("  附加 {raw}  ");
            assert_eq!(draft.preferences().unwrap().compose(slot, &en), format!("{en}\n\n  附加 {{raw}}  "));
            draft.choose_mode(Mode::Replace, Language::ZhCn, cx);
            assert_eq!(draft.fields[&replace].truth.uid, uid);
            assert_eq!(draft.preferences().unwrap().compose(slot, &zh), format!("原文 {slot}"));
        }
        let prefs = draft.preferences().unwrap();
        assert_eq!(prefs.prompts.len(), 6);
        let languages = TaskLanguages { system: Language::En, output: Language::ZhCn };
        for slot in WIKI_PROMPT_SLOTS {
            draft.slot = slot;
            let preview = draft.system_prompt(&prefs, languages);
            assert!(preview.contains(&format!("原文 {slot}")));
            assert!(preview.contains(languages.output_instruction()));
            assert_eq!(preview.contains("原文 module"), matches!(slot, "module" | "incremental"));
            if slot == "outline" {
                for system in [Language::ZhCn, Language::En] {
                    let preview = draft.system_prompt(&prefs, TaskLanguages { system, ..languages });
                    assert!(preview.contains(khaslana::wiki::planning::outline_contract(system)));
                    assert!(preview.contains("\"items\"") && preview.contains("\"files\""));
                    assert!(!preview.contains("\"documents\"") && !preview.contains("\"spec_changes\""));
                }
            }
        }
        draft.slot = "module";
        draft.reset_prompt();
        let after = draft.preferences().unwrap();
        assert_eq!(after.prompts.len(), 5);
        assert_eq!(after.compose("module", "updated default"), "updated default");
        assert_eq!(after.compose("overview", "other"), "原文 overview");
        assert_eq!(Draft::new(&after, cx).preferences().unwrap(), after);
    });
}

#[gpui::test]
fn wiki_limits_reject_invalid_text_and_reveal_hidden_errors(cx: &mut gpui::TestAppContext) {
    use WikiBudgetGroup::{Page, Symbol};
    use WikiLimit::{ConsecutiveFailures, OutlineRetries, Tool};
    use WikiToolLimit::*;
    cx.update(|cx| {
        let defaults = WikiAiPreferences::default();
        let mut draft = Draft::new(&defaults, cx);
        for limit in WikiLimit::all() {
            let key = Field::Limit(limit);
            for bad in ["", " ", " 2", "1.0", "+2", "-1", "１", "1e3", "184467440737095516160"] {
                draft.fields.get_mut(&key).unwrap().truth.set_value(bad);
                assert_eq!(draft.preferences().unwrap_err(), key, "{limit:?} {bad}");
            }
            let (min, max) = limit.bounds();
            if min > 0 { assert!(!limit.accepts(min - 1)); }
            assert!(limit.accepts(min) && limit.accepts(max) && !limit.accepts(max + 1));
            draft.reset_limits([limit], cx);
        }
        let single = Field::Limit(Tool(Symbol, MaxResultChars));
        let total = Field::Limit(Tool(Symbol, MaxTotalResultChars));
        draft.fields.get_mut(&single).unwrap().truth.set_value("512");
        draft.fields.get_mut(&total).unwrap().truth.set_value("511");
        draft.fields.get_mut(&Field::Limit(OutlineRetries)).unwrap().truth.set_value("6");
        assert_eq!(draft.preferences().unwrap_err(), total);
        draft.reveal(total);
        assert_eq!(draft.section, Section::Budget);
        assert_eq!(draft.group, Symbol);
        assert!(draft.visible(total));
        draft.fields.get_mut(&total).unwrap().truth.set_value("512");
        let error = draft.preferences().unwrap_err();
        assert_eq!(error, Field::Limit(OutlineRetries));
        draft.reveal(error);
        assert!(draft.advanced);
        draft.fields.get_mut(&error).unwrap().truth.set_value("0");
        draft.fields.get_mut(&Field::Limit(ConsecutiveFailures)).unwrap().truth.set_value("20");
        draft.reset_limits(WikiLimit::for_group(Page), cx);
        let prefs = draft.preferences().unwrap();
        assert_eq!(prefs.page, defaults.page);
        assert_eq!(prefs.symbol.max_total_result_chars, 512);
        assert_eq!((prefs.outline_retries, prefs.consecutive_failures), (0, 20));
        draft.reset_limits(WikiLimit::for_group(Symbol), cx);
        assert_eq!(draft.preferences().unwrap().symbol, defaults.symbol);
        draft.reset_limits([OutlineRetries, ConsecutiveFailures], cx);
        assert_eq!(draft.preferences().unwrap(), defaults);
    });
}

#[gpui::test]
fn wiki_save_is_independent_and_failed_writes_keep_draft_and_live_values(cx: &mut gpui::TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("test.sqlite3");
    let storage = std::sync::Arc::new(khaslana::AppStorage::open(&path).unwrap());
    let conn = rusqlite::Connection::open(&path).unwrap();
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            view.storage = storage.clone();
            view.apply_settings_category(crate::SettingsCategory::Ai);
            view.set_ai_enabled_form(true);
            view.ai_model.set_value("draft-model");
            view.ai_temperature.set_value("invalid");
            view.ai_extensions.save_error = Some("draft error".into());
            let old = view.ai_settings.clone();
            view.open_wiki_ai_settings();
            assert_eq!(view.settings_center, Some(crate::SettingsCategory::Wiki));
            assert_eq!(view.ai_extensions.tab, AiSettingsTab::Connection);
            let mut draft = Draft::new(&view.wiki_ai_preferences, cx);
            draft.choose_split_mode(WikiSplitMode::Automatic);
            draft.split.batch = WikiBatchSplitMode::Single;
            draft.split.generate_children = true;
            draft.split.recursive = false;
            draft.select_section(Section::Writing);
            draft.choose_mode(Mode::Append, Language::ZhCn, cx);
            let key = Field::Prompt("module", Mode::Append);
            draft.fields.get_mut(&key).unwrap().truth.set_value("local only");
            let expected = draft.preferences().unwrap();
            view.wiki_ai_form.draft = Some(draft);
            view.cycle_settings_category(false);
            assert_eq!(view.settings_center, Some(crate::SettingsCategory::Ai));
            assert_eq!(view.ai_extensions.save_error.as_deref(), Some("draft error"));
            assert!(!view.save_wiki_draft());
            view.set_ai_enabled_form(false);
            view.cycle_settings_category(true);
            assert_eq!(view.settings_center, Some(crate::SettingsCategory::Wiki));
            assert!(!view.save_wiki_draft());
            view.set_ai_enabled_form(true);
            assert_eq!(view.wiki_ai_form.draft.as_ref().unwrap().section, Section::Split);
            conn.execute_batch("CREATE TRIGGER fail_wiki BEFORE INSERT ON schema_meta
                BEGIN SELECT RAISE(ABORT, 'test'); END;").unwrap();
            assert!(!view.save_wiki_draft());
            assert!(view.wiki_ai_form.draft.as_ref().unwrap().save_error.is_some());
            assert_eq!(view.wiki_ai_preferences, WikiAiPreferences::default());
            assert_eq!(view.wiki_ai_form.draft.as_ref().unwrap().preferences().unwrap(), expected);
            conn.execute_batch("DROP TRIGGER fail_wiki;").unwrap();
            assert!(view.save_wiki_draft());
            assert_eq!(view.wiki_ai_preferences, expected);
            assert_eq!(storage.load_wiki_ai_preferences().unwrap(), expected);
            assert_eq!(view.ai_settings, old);
            assert_eq!(view.ai_model.value, "draft-model");
            assert_eq!(view.ai_temperature.value, "invalid");
            assert_eq!(storage.load_ai_provider_settings().unwrap(), old);
            let draft = view.wiki_ai_form.draft.as_mut().unwrap();
            draft.reset_prompt();
            draft.reset_split();
            assert_eq!(view.wiki_ai_preferences, expected);
            assert!(view.save_wiki_draft());
            assert_eq!(storage.load_wiki_ai_preferences().unwrap(), WikiAiPreferences::default());
            view.wiki_ai_form.draft.as_mut().unwrap().choose_split_mode(WikiSplitMode::Single);
            assert!(view.save_wiki_draft());
            assert!(!view.save_wiki_draft());
            let saved = storage.load_wiki_ai_preferences().unwrap();
            assert!(!saved.split.enabled);
            assert_eq!(saved.split.effective_mode(true), WikiSplitMode::Single);
            assert_eq!(saved.split.effective_mode(false), WikiSplitMode::Single);
            view.close_settings_center();
            assert!(view.wiki_ai_form.draft.is_none());
            assert!(!view.ai_extensions.form_initialized);
            view.open_wiki_ai_settings();
            assert_eq!(view.wiki_ai_preferences, saved);
            storage.set_meta_value("wiki_ai_preferences_v1", "broken").unwrap();
            let (_, form) = WikiSettingsForm::load(&storage);
            assert!(form.load_error.is_some());
            view.wiki_ai_form = form;
            assert!(!view.save_wiki_draft());
            assert_eq!(storage.get_meta_value("wiki_ai_preferences_v1").unwrap().as_deref(), Some("broken"));
        });
    });
}

// 界面语言和主题是进程全局值。用独立进程覆盖英文深色，避免污染其余并行测试。
#[test]
fn english_dark_wiki_layouts() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .env("KLADO_WIKI_ENGLISH_LAYOUT_TEST", "1")
        .args(["--test-threads=1", "wiki_narrow_page_keeps_save_and_discard_below_the_scroll_view",
            "review_panel_wraps_actions_and_cancels_without_a_write"])
        .output().unwrap();
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success() && log.contains("2 passed"), "{log} {}", String::from_utf8_lossy(&output.stderr));
}

impl RepositoryView {
    pub(crate) fn prepare_wiki_layout_test(&mut self, cx: &mut gpui::App) {
        if std::env::var_os("KLADO_WIKI_ENGLISH_LAYOUT_TEST").is_none() { return; }
        self.ui_language = Language::En;
        khaslana::ui_i18n::set_language(Language::En);
        gpui_kit::component::set_locale(Language::En.kit_locale());
        let variant = crate::ui::theme::ThemeVariant::Dark;
        crate::ui::theme::set_active_variant(variant);
        crate::ui::kit_theme::apply(cx, variant, crate::ui::theme::active_accent());
    }
}

#[gpui::test]
fn wiki_narrow_page_keeps_save_and_discard_below_the_scroll_view(cx: &mut gpui::TestAppContext) {
    use gpui::{Context, Entity, IntoElement, Render, Window, px, size};
    struct Page(Entity<RepositoryView>);
    impl Render for Page {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |view, cx| {
                view.ensure_wiki_settings_fields(window, cx);
                view.render_wiki_settings_page(window, cx)
            })
        }
    }
    cx.update(gpui_kit::init);
    let entity = cx.new(RepositoryView::in_memory_for_test);
    entity.update(cx, |view, cx| {
        view.prepare_wiki_layout_test(cx);
        view.ai_settings.enabled = true;
        view.open_wiki_ai_settings();
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let panel = cx.new(|_| Page(entity.clone()));
        gpui_kit::component::Root::new(panel, window, cx).bordered(false)
    });
    // 直接模拟扣除设置侧栏后的可用宽度，检查每个页签的实际按钮命中区。
    for width in [290.0, 390.0] {
        cx.simulate_resize(size(px(width), px(416.0)));
        cx.run_until_parked();
        for section in Section::ALL {
            cx.update(|window, cx| {
                entity.update(cx, |view, cx| {
                    view.ensure_wiki_settings_fields(window, cx);
                    let draft = view.wiki_ai_form.draft.as_mut().unwrap();
                    draft.choose_split_mode(WikiSplitMode::Automatic);
                    draft.select_section(section);
                });
                window.draw(cx).clear(cx);
            });
            let scroll = cx.debug_bounds("wiki-settings-scroll").unwrap();
            assert!(scroll.size.height > px(0.0));
            for id in ["wiki-discard", "wiki-save"] {
                let bounds = cx.debug_bounds(id).unwrap();
                assert!(bounds.origin.x >= px(0.0) && bounds.right() <= px(width), "{id} {section:?}");
                assert!(bounds.origin.y >= scroll.bottom() && bounds.bottom() <= px(416.0), "{id} {section:?}");
            }
        }
    }
}

#[gpui::test]
fn wiki_kit_enter_and_shortcuts_only_submit_the_visible_form(cx: &mut gpui::TestAppContext) {
    use gpui::{Context, Entity, IntoElement, Render, Window, div, prelude::*};

    struct WikiPanel(Entity<RepositoryView>);
    impl Render for WikiPanel {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |view, cx| {
                view.ensure_wiki_settings_fields(window, cx);
                div().track_focus(&view.settings_center_focus)
                    .on_action(cx.listener(RepositoryView::text_submit))
                    .child(view.render_wiki_settings(false, cx))
            })
        }
    }

    let view = cx.update(|cx| {
        gpui_kit::init(cx);
        crate::register_all_key_bindings(cx, &Default::default(), &Default::default(), false);
        cx.new(RepositoryView::in_memory_for_test)
    });
    let prompt = Field::Prompt("module", Mode::Append);
    let number = Field::Limit(WikiLimit::Tool(WikiBudgetGroup::Page, WikiToolLimit::MaxRounds));
    let (_, cx) = cx.add_window_view(|window, cx| {
        view.update(cx, |view, cx| {
            view.ai_settings.enabled = true;
            view.open_wiki_ai_settings();
            let mut draft = Draft::new(&view.wiki_ai_preferences, cx);
            draft.select_section(Section::Writing);
            draft.choose_mode(Mode::Append, Language::En, cx);
            draft.fields.get_mut(&number).unwrap().truth.set_value("1");
            view.wiki_ai_form.draft = Some(draft);
            view.ensure_wiki_settings_fields(window, cx);
            window.focus(&view.wiki_ai_form.draft.as_ref().unwrap().fields[&prompt].truth.focus, cx);
        });
        WikiPanel(view.clone())
    });
    cx.run_until_parked();
    let saved = |cx: &gpui::VisualTestContext| cx.read(|cx| view.read(cx).storage.load_wiki_ai_preferences().unwrap());
    cx.simulate_input("test");
    cx.simulate_keystrokes("enter");
    cx.read(|cx| {
        assert_eq!(view.read(cx).wiki_ai_form.draft.as_ref().unwrap().fields[&prompt].truth.value, "test\n");
    });
    assert_eq!(saved(cx), WikiAiPreferences::default());
    cx.simulate_keystrokes("secondary-enter");
    assert_eq!(saved(cx).compose("module", "default"), "default\n\ntest\n");
    assert_eq!(saved(cx).page.max_rounds, 1);
    cx.update(|window, cx| view.update(cx, |view, cx| {
        view.wiki_ai_form.draft.as_mut().unwrap().select_section(Section::Budget);
        assert!(!view.wiki_settings_field_focused(window));
        view.ensure_wiki_settings_fields(window, cx);
        let focus = view.wiki_ai_form.draft.as_ref().unwrap().fields[&number].truth.focus.clone();
        window.focus(&focus, cx);
        cx.notify();
        window.refresh();
    }));
    cx.run_until_parked();
    cx.simulate_input("2");
    cx.simulate_keystrokes("enter");
    assert_eq!(saved(cx).page.max_rounds, 12);
    cx.update(|window, cx| view.update(cx, |view, cx| {
        assert!(view.kit_field_focused(window, cx));
        view.close_settings_center();
        view.ensure_wiki_settings_fields(window, cx);
        assert!(view.wiki_ai_form.draft.is_none());
        assert!(!view.kit_field_focused(window, cx));
    }));
}

#[test]
fn stale_completion_does_not_finish_new_test() {
    let mut state = AiConnectionTestState::default();
    let first = state.begin(settings());
    let second = state.begin(settings());
    assert!(!state.finish(first, Ok("旧结果".into())));
    assert!(state.is_running());
    assert!(state.finish(second, Ok("新结果".into())));
    assert!(matches!(state.outcome_for(&settings()), ConnectionTestOutcome::Passed(message) if message == "新结果"));
}

#[test]
fn changed_connection_never_displays_old_success() {
    let mut state = AiConnectionTestState::default();
    let original = settings();
    let request = state.begin(original.clone());
    assert!(state.finish(request, Ok("通过".into())));
    for field in ["address", "key", "model"] {
        let mut edited = original.clone();
        match field {
            "address" => edited.base_url = "https://other.test/v1".into(),
            "key" => edited.api_key = "new-secret".into(),
            _ => edited.model = "other-model".into(),
        }
        assert!(matches!(state.outcome_for(&edited), ConnectionTestOutcome::Idle));
    }
    assert!(matches!(state.outcome_for(&original), ConnectionTestOutcome::Passed(_)));
}

#[test]
fn editing_during_test_preserves_pending_request_and_scopes_failure() {
    let mut state = AiConnectionTestState::default();
    let original = settings();
    let request = state.begin(original.clone());
    let mut edited = original.clone();
    edited.model = "edited-model".into();
    assert!(matches!(state.outcome_for(&edited), ConnectionTestOutcome::Idle));
    assert!(state.is_running());
    assert!(state.finish(request, Err("服务不可用".into())));
    assert!(!state.is_running());
    assert!(matches!(state.outcome_for(&edited), ConnectionTestOutcome::Idle));
    assert!(matches!(state.outcome_for(&original), ConnectionTestOutcome::Failed(error) if error == "服务不可用"));
}

#[test]
fn duplicate_completion_cannot_overwrite_result() {
    let mut state = AiConnectionTestState::default();
    let request = state.begin(settings());
    assert!(state.finish(request, Err("连接失败".into())));
    assert!(!state.finish(request, Ok("迟到结果".into())));
    assert!(matches!(state.outcome_for(&settings()), ConnectionTestOutcome::Failed(_)));
}

#[test]
fn global_reset_invalidates_in_flight_completion() {
    let mut state = AiConnectionTestState::default();
    let request = state.begin(settings());
    state.interrupt("后台任务异常".into());
    assert!(!state.is_running());
    assert!(!state.finish(request, Ok("迟到结果".into())));
    assert!(matches!(state.outcome_for(&settings()), ConnectionTestOutcome::Failed(_)));
    let next = state.begin(settings());
    assert!(!state.finish(request, Err("旧失败".into())));
    assert!(state.is_running());
    assert!(state.finish(next, Ok("通过".into())));
}

#[test]
fn form_parser_trims_effort_and_keeps_custom_values() {
    use super::state::{parse_form_settings, form_is_dirty};
    let saved = settings();
    let unchanged = parse_form_settings(saved.clone(), " 0.3 ", &saved.max_tokens.to_string(), "60", "  ");
    assert!(!form_is_dirty(&unchanged, &saved));
    let parsed = parse_form_settings(saved.clone(), "1", "800", "120", " vendor-value ").unwrap();
    assert_eq!(parsed.reasoning_effort.as_deref(), Some("vendor-value"));
    assert!(form_is_dirty(&Ok(parsed), &saved));
    for (temp, tokens, timeout) in [("", "4000", "60"), ("NaN", "4000", "60"),
        ("inf", "4000", "60"), ("-0.1", "4000", "60"), ("2.1", "4000", "60"),
        ("0.3", "0", "60"), ("0.3", "1.5", "60"), ("0.3", "4294967296", "60"),
        ("0.3", "4000", "0"), ("0.3", "4000", "-1"),
        ("0.3", "4000", "18446744073709551616")] {
        let invalid = parse_form_settings(saved.clone(), temp, tokens, timeout, "");
        assert!(invalid.is_err(), "{temp}/{tokens}/{timeout}");
        assert!(form_is_dirty(&invalid, &saved));
    }
}

#[test]
fn max_output_hint_matches_the_default_in_both_languages() {
    let tokens = AiProviderSettings::default().max_tokens.to_string();
    for language in [Language::ZhCn, Language::En] {
        let hint = khaslana::ui_i18n::text_in(language, super::messages::MAX_OUTPUT_HINT);
        assert!(hint.contains(tokens.as_str()), "{hint}");
    }
}

#[test]
fn form_accepts_seven_digit_output_and_the_full_positive_u32_range() {
    use super::state::parse_form_settings;
    let saved = AiProviderSettings { max_tokens: 4_000, ..settings() };
    for tokens in [1, 1_000_000, 1_000_001, u32::MAX] {
        let parsed = parse_form_settings(saved.clone(), "0.3", &tokens.to_string(), "60", "").unwrap();
        assert_eq!(parsed.max_tokens, tokens);
    }
}

#[test]
fn connection_snapshot_includes_protocol_and_every_advanced_parameter() {
    let mut state = AiConnectionTestState::default();
    let saved = settings();
    let request = state.begin(saved.clone());
    assert!(state.finish(request, Ok("通过".into())));
    let mut variants = vec![saved.clone(); 5];
    variants[0].api_type = khaslana::AiApiType::Responses;
    variants[1].temperature = 1.0;
    variants[2].max_tokens = 800;
    variants[3].request_timeout_secs = 120;
    variants[4].reasoning_effort = Some("high".into());
    for edited in variants {
        assert!(matches!(state.outcome_for(&edited), ConnectionTestOutcome::Idle));
    }
}

#[test]
fn parser_errors_keep_identity_and_render_in_both_languages_without_global_changes() {
    use super::{messages, state::parse_form_settings};
    use khaslana::{language::Language, ui_i18n::{message_key, resolve_in}};
    for (temperature, tokens, timeout, resource, zh, en) in [
        ("invalid", "800", "60", messages::TEMPERATURE_PARSE_ERROR,
            "温度必须是有限数值", "Temperature must be a finite number"),
        ("0.3", "1.5", "60", messages::MAX_OUTPUT_PARSE_ERROR,
            "最大输出必须是大于 0 的整数（不超过 4294967295）", "Maximum output must be a positive integer (at most 4294967295)"),
        ("0.3", "800", "-1", messages::TIMEOUT_PARSE_ERROR,
            "请求超时必须是大于 0 的整数秒数", "Request timeout must be a positive integer number of seconds"),
    ] {
        let error = parse_form_settings(settings(), temperature, tokens, timeout, "").unwrap_err();
        assert_eq!(message_key(&error).as_deref(), Some(resource.key));
        assert_eq!(resolve_in(Language::ZhCn, &error), zh);
        assert_eq!(resolve_in(Language::En, &error), en);
    }
}
