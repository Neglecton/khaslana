use super::*;
use gpui::AppContext;

#[gpui::test]
fn proxy_test_uses_draft_without_saving_it(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("work");
    let upstream = dir.path().join("upstream.git");
    git2::Repository::init_bare(&upstream).unwrap();
    git2::Repository::init(&path).unwrap().remote("origin", upstream.to_str().unwrap()).unwrap();
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, _| {
            let id = view.ensure_tab_for_path(path);
            view.snapshot = Some(khaslana::RepositorySnapshot {
                remotes: vec![khaslana::RemoteInfo {
                    name: "origin".into(), url: upstream.to_string_lossy().into(), credential_record_id: None,
                }],
                ..Default::default()
            });
            let old = view.proxy_settings.clone();
            view.set_proxy_mode(NetworkProxyMode::Custom);
            view.proxy_socks5_url.set_value("socks5h://proxy.invalid:1080");
            view.proxy_exclusions.set_value("nas.local\n::1");
            view.test_network_proxy_settings();
            assert_eq!(view.global_busy_tab, Some(id));
            assert_eq!(view.proxy_settings, old);
            assert_eq!(view.storage.load_proxy_settings().unwrap(), old);
            assert_eq!(view.proxy_form_settings().exclusions, "nas.local\n::1");
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                match view.rx.try_recv() {
                    Ok(crate::UiEvent::ProxyTestFinished { message }) => {
                        let text = khaslana::ui_i18n::resolve_in(khaslana::language::Language::En, &message);
                        assert!(text.contains("directly"), "{text}");
                        break;
                    }
                    Ok(crate::UiEvent::OperationFailed { error, .. }) => panic!("{error}"),
                    _ => {
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
            }
            assert_eq!(view.storage.load_proxy_settings().unwrap(), old);
        });
    });
}

#[gpui::test]
fn proxy_exclusions_save_validates_before_committing_and_preserves_draft(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("test.sqlite3");
    let storage = std::sync::Arc::new(khaslana::AppStorage::open(&db).unwrap());
    let conn = rusqlite::Connection::open(&db).unwrap();
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, _| {
            view.storage = storage.clone();
            let old = view.proxy_settings.clone();
            assert!(RepositoryView::is_multiline_field(FieldId::ProxyExclusions));
            view.proxy_exclusions.set_value("nas.local\nbad/rule");
            view.save_network_proxy_settings();
            assert_eq!(khaslana::ui_i18n::message_key(view.last_error.as_ref().unwrap()).as_deref(), Some("domain.proxy.invalid_exclusion"));
            assert_eq!(storage.load_proxy_settings().unwrap(), old);
            view.proxy_exclusions.set_value("nas.local\n::1");
            conn.execute_batch("CREATE TRIGGER fail_proxy BEFORE INSERT ON network_proxy_settings BEGIN SELECT RAISE(ABORT, 'test'); END;").unwrap();
            view.save_network_proxy_settings();
            assert!(view.last_error.is_some());
            assert_eq!(view.proxy_settings, old);
            assert_eq!(storage.load_proxy_settings().unwrap(), old);
            assert_eq!(view.proxy_exclusions.value, "nas.local\n::1");
            conn.execute_batch("DROP TRIGGER fail_proxy;").unwrap();
            view.save_network_proxy_settings();
            assert!(view.last_error.is_none());
            assert_eq!(view.proxy_settings, storage.load_proxy_settings().unwrap());
            assert_eq!(view.proxy_settings.exclusions, "nas.local\n::1");
            view.proxy_exclusions.set_value("");
            view.reset_proxy_form_from_settings();
            assert_eq!(view.field(FieldId::ProxyExclusions).value, "nas.local\n::1");
        });
    });
}

#[test]
fn proxy_mode_help_keeps_each_mode_distinct() {
    use khaslana::{language::Language, ui_i18n};
    let disabled = messages::GIT_NETWORK_OPERATIONS_CONNECT_DIRECTLY_IGNORING_GIT_CONFIGURATION_AND_ENVIRONMENT;
    let system = messages::USE_LIBGIT2_AUTOMATIC_PROXY_SELECTION_GIT_PROXY_CONFIGURATION_FIRST_THEN;
    let custom = messages::SELECT_A_CUSTOM_PROXY_BY_REMOTE_PROTOCOL_HTTP_HTTPS_REMOTES;
    let addresses = messages::FOR_NOW_INCLUDE_PROXY_AUTHENTICATION_IN_THE_URL_FOR_EXAMPLE;
    for (mode, message) in [
        (NetworkProxyMode::Disabled, disabled),
        (NetworkProxyMode::System, system),
        (NetworkProxyMode::Custom, custom),
    ] {
        assert_eq!(proxy_mode_help(mode), ui_i18n::text(message));
    }
    for language in [Language::ZhCn, Language::En] {
        let system = ui_i18n::text_in(language, system);
        assert!(system.contains("http.proxy") && system.contains("SOCKS5H"));
        let custom = ui_i18n::text_in(language, custom);
        for order in ["HTTP → SOCKS5 → HTTPS", "HTTPS → HTTP → SOCKS5", "SOCKS5 → HTTP → HTTPS"] {
            assert!(custom.contains(order));
        }
        let addresses = ui_i18n::text_in(language, addresses);
        for feature in ["CONNECT", "SOCKS5H", "Edge"] {
            assert!(addresses.contains(feature));
        }
    }
}

#[test]
fn proxy_mode_disabled_reason_explains_busy_state() {
    assert_eq!(
        proxy_mode_disabled_reason(false),
        Some(khaslana::ui_i18n::text(messages::AN_OPERATION_IS_IN_PROGRESS_PLEASE_WAIT))
    );
    assert_eq!(proxy_mode_disabled_reason(true), None);
}
