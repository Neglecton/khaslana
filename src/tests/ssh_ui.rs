use crate::repository_ssh_ui::{generation_form_valid, HostOperationRegistry, SshUiEvent};
use crate::{CredentialFormMode, CredentialScope, DialogState, FieldId, RepoTabId, RepositoryView, SettingsCategory};
use gpui::AppContext;
use std::path::PathBuf;
use khaslana::ssh_host_trust::HostTrustOperationScope;

#[test]
fn answered_challenge_operation_remains_cancellable_by_its_tab() {
    let scope = HostTrustOperationScope::enter(None);
    let operation = scope.operation();
    let mut registry = HostOperationRegistry::default();
    registry.register(Some(RepoTabId(1)), operation.clone());
    // 授信响应出队不触碰独立登记表，任务仍活跃时必须可取消。
    registry.prune_inactive();
    assert!(operation.is_active());
    registry.cancel_tab(RepoTabId(1));
    assert!(!operation.is_active());
}

#[test]
fn closing_one_tab_does_not_cancel_another_tab_or_global_test() {
    let first_scope = HostTrustOperationScope::enter(None);
    let first = first_scope.operation();
    let second_scope = HostTrustOperationScope::enter(None);
    let second = second_scope.operation();
    let global_scope = HostTrustOperationScope::enter(None);
    let global = global_scope.operation();
    let mut registry = HostOperationRegistry::default();
    registry.register(Some(RepoTabId(1)), first.clone());
    registry.register(Some(RepoTabId(2)), second.clone());
    registry.register(None, global.clone());
    registry.cancel_tab(RepoTabId(1));
    assert!(!first.is_active());
    assert!(second.is_active());
    assert!(global.is_active());
}

#[test]
fn registration_deduplicates_operation_and_prunes_only_inactive_tokens() {
    let scope = HostTrustOperationScope::enter(None);
    let operation = scope.operation();
    let mut registry = HostOperationRegistry::default();
    registry.register(Some(RepoTabId(1)), operation.clone());
    registry.register(Some(RepoTabId(1)), operation.clone());
    assert_eq!(registry.entries.len(), 1);
    registry.prune_inactive();
    assert_eq!(registry.entries.len(), 1);
    drop(scope);
    registry.prune_inactive();
    assert!(registry.entries.is_empty());
}

#[test]
fn generation_requires_explicit_protection_and_matching_confirmation() {
    assert!(!generation_form_valid("work", "", "", false));
    assert!(!generation_form_valid("work", "secret", "different", false));
    assert!(!generation_form_valid(" ", "secret", "secret", false));
    assert!(generation_form_valid("work", "secret", "secret", false));
    assert!(generation_form_valid("work", "", "", true));
    assert!(!generation_form_valid("work", "secret", "secret", true));
}

fn key_path(key_id: &str, generation: u64, path: &str) -> SshUiEvent {
    SshUiEvent::KeyPath { key_id: key_id.into(), generation, result: Ok(PathBuf::from(path)) }
}

#[gpui::test]
fn ssh_management_cancel_preserves_page_and_save_selects_credentials(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            view.ssh_credential_discovery.result = Some(Default::default());
            view.open_settings_center();
            assert_eq!(view.settings_center, Some(SettingsCategory::Credentials));
            assert_eq!(view.settings_credentials_groups(cx).len(), 1);
            view.cycle_settings_category(true);
            assert_eq!(view.settings_center, Some(SettingsCategory::Ssh));
            assert_eq!(view.settings_ssh_groups(cx).len(), 2);
            let page = view.settings_center_generation;
            view.use_managed_ssh_key("first".into());
            assert_eq!(view.credential_form_mode, CredentialFormMode::Ssh);
            let generation = view.ssh_ui.generation;
            view.close_dialog();
            assert_eq!(view.settings_center, Some(SettingsCategory::Ssh));
            assert_eq!(view.settings_center_generation, page);
            assert!(view.active_dialog.is_none());
            view.use_managed_ssh_key("second".into());
            view.handle_ssh_ui_event(key_path("first", generation, "old"), cx);
            assert!(view.credential_key_path.value.is_empty());
            assert!(view.ssh_ui.credential_key_pending());
            view.handle_ssh_ui_event(key_path("second", view.ssh_ui.generation, "new"), cx);
            assert_eq!(view.credential_key_path.value, "new");
            // 直接模拟存储成功，不向系统密钥库写入测试凭据。
            view.credential_form_saved("record".into());
            assert_eq!(view.settings_center, Some(SettingsCategory::Credentials));
            assert!(view.active_dialog.is_none());
            assert!(view.credential_key_path.value.is_empty());
            assert_eq!(view.pending_gitee_refresh_record.as_deref(), Some("record"));
        });
    });
}

#[gpui::test]
fn selecting_or_generating_a_key_preserves_credential_edit_and_draft(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            let form = Some(DialogState::CredentialForm { editing: Some("edit-id".into()) });
            view.active_dialog = form.clone();
            view.credential_form_mode = CredentialFormMode::Ssh;
            view.credential_scope = CredentialScope::Host;
            view.credential_remote_url.set_value("https://git.example/team/draft");
            view.credential_display_name.set_value("自定义名称");
            view.credential_username.set_value("alice");
            view.credential_passphrase.set_value("old");
            view.credential_key_path.set_value("old-path");
            view.open_generate_ssh_key();
            view.close_ssh_key_form();
            assert_eq!(view.active_dialog, form);
            assert_eq!(view.credential_passphrase.value, "old");
            view.use_managed_ssh_key("a".into());
            view.handle_ssh_ui_event(key_path("a", view.ssh_ui.generation, "a-path"), cx);
            assert!(view.credential_passphrase.value.is_empty());
            assert_eq!(view.active_dialog, form);
            view.open_generate_ssh_key();
            view.ssh_ui.name.set_value("generated");
            view.ssh_ui.generated_key_id = Some("b".into());
            view.ssh_ui.generated_passphrase = Some(zeroize::Zeroizing::new("new".into()));
            view.use_managed_ssh_key("b".into());
            view.handle_ssh_ui_event(key_path("b", view.ssh_ui.generation, "b-path"), cx);
            assert_eq!(view.active_dialog, form);
            assert_eq!(view.credential_display_name.value, "自定义名称");
            assert_eq!(view.credential_username.value, "alice");
            assert_eq!(view.credential_remote_url.value, "https://git.example/team/draft");
            assert_eq!(view.credential_scope, CredentialScope::Host);
            assert_eq!(view.credential_passphrase.value, "new");
            assert_eq!(view.ssh_ui.selected_key_id(&view.credential_key_path.value), Some("b"));
            assert!(view.ssh_ui.generated_passphrase.is_none());
        });
    });
}

#[gpui::test]
fn managed_key_reply_requires_the_same_key_edit_and_mode(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            view.active_dialog = Some(DialogState::CredentialForm { editing: None });
            view.credential_form_mode = CredentialFormMode::Ssh;
            view.use_managed_ssh_key("a".into());
            let generation = view.ssh_ui.generation;
            view.save_credential_form();
            assert!(view.last_error.is_none());
            view.handle_ssh_ui_event(key_path("wrong", generation, "stale"), cx);
            assert!(view.ssh_ui.credential_key_pending());
            view.active_dialog = Some(DialogState::CredentialForm { editing: Some("other".into()) });
            view.handle_ssh_ui_event(key_path("a", generation, "stale"), cx);
            assert!(!view.ssh_ui.credential_key_pending());
            assert!(view.credential_key_path.value.is_empty());
            view.use_managed_ssh_key("b".into());
            let generation = view.ssh_ui.generation;
            view.credential_key_path.set_value("manual");
            view.notify_text_field_changed(FieldId::CredentialKeyPath);
            view.handle_ssh_ui_event(key_path("b", generation, "stale"), cx);
            assert_eq!(view.credential_key_path.value, "manual");
            view.use_managed_ssh_key("missing".into());
            view.handle_ssh_ui_event(SshUiEvent::KeyPath {
                key_id: "missing".into(), generation: view.ssh_ui.generation, result: Err("missing".into()),
            }, cx);
            assert!(!view.ssh_ui.credential_key_pending());
            assert_eq!(view.last_error.as_deref(), Some("missing"));
            assert_eq!(view.credential_key_path.value, "manual");
            view.use_managed_ssh_key("c".into());
            let generation = view.ssh_ui.generation;
            view.set_credential_form_mode(CredentialFormMode::Https);
            view.handle_ssh_ui_event(key_path("c", generation, "stale"), cx);
            assert_eq!(view.credential_key_path.value, "manual");
            assert!(!view.ssh_ui.credential_key_pending());
        });
    });
}
