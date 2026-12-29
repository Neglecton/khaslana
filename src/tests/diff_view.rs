use super::*;
use gpui::AppContext;
use khaslana::{GitError, language::Language, ui_i18n::{LocalizedMessage, UiMessage, resolve_in}};

#[test]
fn remote_diff_options_require_text_or_a_full_file_fallback() {
    assert!(show_diff_view_options(true, Some(false), false));
    assert!(!show_diff_view_options(true, Some(true), false));
    assert!(!show_diff_view_options(true, None, false));
    assert!(show_diff_view_options(true, None, true));
    assert!(show_diff_view_options(false, None, false));
    assert!(!show_diff_view_options(false, Some(true), true));
}

#[gpui::test]
fn remote_worktree_options_defer_cached_history_diff_until_visible(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            view.ensure_remote_tab(khaslana::remote_workspace::RemoteLocation {
                device_id: "nas".into(), root: "/work".into(),
            });
            view.history_selected_commit = Some("abc".into());
            view.history_selected_file = Some("src/a.rs".into());
            let diff = Arc::new(FileDiff {
                path: "src/a.rs".into(), scope: DiffScope::Staged, is_binary: false,
                untracked: false, old_size: None, new_size: None, lines: vec![],
                encoding: khaslana::DiffEncodingInfo {
                    requested: DiffEncodingChoice::Auto, resolved: DiffEncodingChoice::Utf8, lossy: false,
                },
            });
            for full in [true, false] {
                view.set_main_mode(MainMode::Worktree);
                view.history_diff = Some(diff.clone());
                view.history_diff_headers_expanded = true;
                if full {
                    view.toggle_full_file_view(cx);
                } else {
                    view.toggle_ignore_whitespace(cx);
                }
                assert!(view.history_diff.is_none() && !view.history_diff_headers_expanded);
                assert!(view.last_error.is_none() && view.missing_remote_history_diff().is_none());
                view.set_main_mode(MainMode::History);
                assert_eq!(view.missing_remote_history_diff().as_deref(), Some("src/a.rs"));
                view.history_refreshing = true;
                assert!(view.missing_remote_history_diff().is_none());
                view.history_refreshing = false;
                view.history_loading.diff = true;
                assert!(view.missing_remote_history_diff().is_none());
                view.history_loading.diff = false;
                view.history_diff = Some(diff.clone());
                assert!(view.missing_remote_history_diff().is_none());
            }
        });
    });
}

#[gpui::test]
fn remote_pending_history_diff_fallback_replaces_once_in_own_tab(cx: &mut gpui::TestAppContext) {
    use khaslana::{remote_workspace::RemoteLocation, ui_i18n::{encode, message_key}};

    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, _| {
            let first = view.ensure_remote_tab(RemoteLocation { device_id: "a".into(), root: "/work".into() });
            view.history_selected_commit = Some("abc".into());
            view.history_selected_file = Some("a.rs".into());
            view.history_loading.diff = true;
            view.full_file_view = true;
            let second = view.ensure_remote_tab(RemoteLocation { device_id: "b".into(), root: "/work".into() });
            view.full_file_view = true;
            view.with_tab_context(first, |this| {
                this.last_error = Some(encode(khaslana::types::domain_ui_resources::FULL_FILE_TOO_LARGE, &[]));
                this.revert_full_file_if_too_large_error();
                assert!(!this.full_file_view);
                // 离线标签可观察到重载走到了远程分发入口，不需要真实连接。
                assert_eq!(message_key(this.last_error.as_deref().unwrap()).as_deref(),
                    Some(crate::remote_workspace_resources::OFFLINE.key));
                // 模拟替换请求已在途，远程回退分支随后补载同一文件应直接复用。
                this.last_error = None;
                this.history_loading.diff = true;
                this.select_history_file_with_reload("a.rs".into(), true);
                assert!(this.history_loading.diff && this.last_error.is_none());
            }).unwrap();
            assert_eq!(view.active_tab_id(), Some(second));
            assert!(view.full_file_view && view.history_selected_file.is_none());
        });
    });
}

#[test]
fn full_file_limit_identity_survives_string_events_and_language_changes() {
    let message = UiMessage::new("domain.full_file_too_large", "文件过大，无法显示全文视图", "The file is too large to display in full");
    let encoded = diff_task_error(GitError::Localized(LocalizedMessage::new(message, &[])));
    assert!(is_full_file_too_large_error(&encoded));
    assert_eq!(resolve_in(Language::ZhCn, &encoded), message.zh);
    assert_eq!(resolve_in(Language::En, &encoded), message.en);
    // 译文不承担身份：即使正文相同，外部错误或其他资源也不能触发回退。
    assert!(!is_full_file_too_large_error(message.zh));
    assert!(!is_full_file_too_large_error(message.en));
    assert!(!is_full_file_too_large_error(&diff_task_error(GitError::Message(message.zh.into()))));
    let unrelated = UiMessage::new("test.unrelated", message.zh, message.en);
    assert!(!is_full_file_too_large_error(&khaslana::ui_i18n::encode(unrelated, &[])));
}

#[test]
fn full_file_fallback_feedback_is_a_live_bilingual_message() {
    let status = full_file_fallback_status();
    assert_eq!(resolve_in(Language::ZhCn, &status), "文件过大，已回退到差异视图");
    assert_eq!(resolve_in(Language::En, &status), "File is too large; switched back to diff view");
}
