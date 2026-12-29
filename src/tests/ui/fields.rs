use super::*;

/// 迁移范围就是注册表本身减去唯一例外。这条断言的意义在于「例外是唯一例外」：
/// `ensure_kit_fields` 遍历的是 `DEDICATED_FIELDS`，若这里多出一个未迁移字段，
/// 说明有人给某个静态字段开了后门（或往 `kit_field_migrated` 里加了新的排除项），
/// 那个字段会悄悄退回旧自绘外观。
#[test]
fn dedicated_fields_are_migrated_except_conflict_editor() {
    for (id, _) in crate::DEDICATED_FIELDS {
        let expected = *id != FieldId::ConflictEditor;
        assert_eq!(
            kit_field_migrated(*id),
            expected,
            "FieldId {id:?} 的迁移判定与预期不符"
        );
    }
}

/// 冲突结果区自 M6 起固定为只读文档视图，`ConflictEditor` 的自绘编辑器路径
/// 已删除；字段只剩 focus 锚点职责，不建任何输入宿主（建了也没有渲染点）。
#[test]
fn conflict_editor_stays_without_input_host() {
    assert!(!kit_field_migrated(FieldId::ConflictEditor));
}

/// 工作流动态字段在 M6 迁入 Kit：它们不进 `DEDICATED_FIELDS`，由
/// `ensure_kit_fields` 末段的「动态字段多退少补」单独维护宿主生命周期。
/// 这里断言它们落在迁移判定内，防止将来有人把排除项加回去。
#[test]
fn workflow_dynamic_fields_are_migrated() {
    assert!(kit_field_migrated(FieldId::WorkflowInput(0)));
    assert!(kit_field_migrated(FieldId::WorkflowEditor(
        crate::workflow_editor::WorkflowEditorFieldId::Name
    )));
}

/// 多行字段必须建多行宿主：`Textarea` 与 `Input` 是两套状态类型，把多行字段按
/// 单行建会静默丢掉换行、自动增高与内部滚动。
#[test]
fn multiline_fields_use_textarea_state() {
    for id in [FieldId::CommitMessage, FieldId::TagMessage] {
        assert!(
            RepositoryView::is_multiline_field(id),
            "FieldId {id:?} 应走多行宿主"
        );
        assert!(kit_field_migrated(id), "FieldId {id:?} 应在迁移范围内");
    }
    // 单行字段不应被误判成多行（多行宿主会接受换行、Enter 语义也随之改变）。
    for id in [FieldId::CloneUrl, FieldId::TagName, FieldId::AiModel,
        FieldId::AiTemperature, FieldId::AiMaxTokens, FieldId::AiRequestTimeout, FieldId::AiReasoningEffort] {
        assert!(!RepositoryView::is_multiline_field(id));
    }
}

#[test]
fn textarea_press_enter_never_submits_after_mutating_the_value() {
    assert!(!kit_press_enter_submits(true));
    assert!(kit_press_enter_submits(false));
}

#[gpui::test]
fn proxy_exclusions_submit_only_after_ime_commit(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;

    // 只挂载代理输入框，保留设置页的焦点归属、Kit 输入订阅和应用快捷键。
    struct ProxyInput(Entity<RepositoryView>);
    impl Render for ProxyInput {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |view, cx| {
                view.sync_kit_field(FieldId::ProxyExclusions, window, cx);
                gpui::div()
                    .track_focus(&view.settings_center_focus)
                    .on_action(cx.listener(RepositoryView::text_submit))
                    .child(view.input(FieldId::ProxyExclusions, false, window, cx))
            })
        }
    }

    let view = cx.update(|cx| {
        gpui_kit::init(cx);
        crate::register_all_key_bindings(cx, &Default::default(), &Default::default(), false);
        cx.new(RepositoryView::in_memory_for_test)
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        view.update(cx, |view, cx| {
            view.settings_center = Some(crate::SettingsCategory::Proxy);
            view.proxy_exclusions.set_value("");
            view.spawn_kit_field(FieldId::ProxyExclusions, window, cx);
            window.focus(&view.proxy_exclusions.focus, cx);
        });
        ProxyInput(view.clone())
    });
    cx.run_until_parked();
    let input = cx.read(|cx| match &view.read(cx).kit_field(FieldId::ProxyExclusions).unwrap().input {
        KitFieldInput::Multi(input) => input.clone(),
        _ => panic!("排除规则必须使用多行输入"),
    });
    let saved = |cx: &gpui::VisualTestContext| {
        cx.read(|cx| view.read(cx).storage.load_proxy_settings().unwrap().exclusions)
    };
    let before = saved(cx);
    cx.simulate_input("nas.test");
    cx.simulate_keystrokes("enter");
    cx.read(|cx| assert_eq!(view.read(cx).proxy_exclusions.value, "nas.test\n"));
    assert_eq!(saved(cx), before);
    cx.update(|window, cx| input.update(cx, |state, cx| {
        state.replace_and_mark_text_in_range(None, "ce", None, window, cx);
    }));
    cx.simulate_keystrokes("secondary-enter");
    assert_eq!(saved(cx), before);
    cx.update(|window, cx| input.update(cx, |state, cx| {
        assert!(state.marked_text_range(window, cx).is_some());
        state.replace_text_in_range(None, "测试.example", window, cx);
    }));
    cx.simulate_keystrokes("secondary-enter");
    assert_eq!(saved(cx), "nas.test\n测试.example");
}

#[test]
fn language_only_placeholder_update_keeps_the_editing_entity() {
    let host = super::KitFieldIdentity { uid: 7, placeholder: "提交信息".into() };
    assert!(!super::localized_field_needs_rebind(&host, 7, &"Commit message".into(), true));
    // 换语言不重建实体，但不同仓库/表单对象仍须隔离撤销历史。
    assert!(super::localized_field_needs_rebind(&host, 8, &"Commit message".into(), true));
    assert!(super::localized_field_needs_rebind(&host, 7, &"另一个字段".into(), false));
}

/// 宿主身份决定「同一个输入框」还是「同一个位置换了内容」。文本比较
/// 看不出来的是 uid：两份业务字段恰好同文本时，只有 uid 变化才需要
/// 完整重绑（审查 R5：切换模板后 Ctrl+Z 不得回到前一模板的编辑）。
#[test]
fn kit_field_needs_rebind_distinguishes_object_replacement() {
    let host = super::KitFieldIdentity {
        uid: 7,
        placeholder: "模板 A 的分支名".into(),
    };
    // 同一份业务真值：值稳定后每帧同步都不重绑（不清撤销历史）。
    assert!(!super::kit_field_needs_rebind(
        &host,
        7,
        &"模板 A 的分支名".into()
    ));
    // 换了业务对象（uid 变）但文本/占位符相同：必须重绑。
    assert!(super::kit_field_needs_rebind(
        &host,
        8,
        &"模板 A 的分支名".into()
    ));
    // 同一对象换了占位符来源（label 变化）：必须重绑。
    assert!(super::kit_field_needs_rebind(
        &host,
        7,
        &"模板 B 的分支名".into()
    ));
}
