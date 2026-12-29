use super::*;
use khaslana::remote_workspace::DeviceRouteKind;

fn location(device: &str, root: &str) -> RemoteLocation {
    RemoteLocation {
        device_id: device.to_owned(),
        root: root.to_owned(),
    }
}

fn profile(id: &str) -> DeviceProfile {
    DeviceProfile {
        id: id.to_owned(),
        name: id.to_owned(),
        host: format!("{id}.invalid"),
        port: 22,
        username: "developer".into(),
        auth: DeviceAuth::Password,
        remember: false,
        use_proxy: true,
    }
}

// 只模拟已通过认证的回复。测试不得访问网络、私钥、系统 Git 或用户凭据。
struct IdleSession;

impl khaslana::remote_workspace::RemoteExecutor for IdleSession {
    fn git(&self, _: &str, _: &[&str], _: &[u8]) -> khaslana::Result<khaslana::remote_workspace::CommandOutput> {
        panic!("闲置会话不应执行 Git")
    }
}

impl DeviceSession for IdleSession {
    fn is_connected(&self) -> bool { true }
    fn list(&self, _: &str) -> khaslana::Result<DirectoryListing> {
        Err(khaslana::GitError::Message("permission denied".to_owned()))
    }
}

fn session(id: u64, profile: DeviceProfile) -> Connection {
    let route = DeviceProxy::resolve(&NetworkProxySettings::default()).unwrap()
        .route(&profile.host, profile.use_proxy).unwrap();
    Connection {
        id, ssh: Arc::new(IdleSession), cancel: Arc::new(AtomicBool::new(false)),
        profile, route, proxy_generation: 0,
    }
}

fn mark_pending(view: &mut RepositoryView, id: u64, device: &str) {
    let previous_connection = view.remote_workspaces.connections.get(device).map(|c| c.id);
    view.remote_workspaces.pending.insert(device.into(), PendingDevice { id, previous_connection });
}

#[test]
fn remote_identity_keeps_linux_case_and_isolates_devices() {
    let primary = location("nas", "/repo/App");
    assert_ne!(primary.key(), location("NAS2", "/repo/App").key());
    assert_ne!(primary.key(), location("nas", "/repo/app").key());
    assert_eq!(primary.name(), "App");
    assert_eq!(location("windows", "D:/work/App/").name(), "App");
    assert_eq!(location("nas", "/work/src\\git").name(), "src\\git");
}

#[gpui::test]
fn restore_keeps_offline_remote_tabs_without_opening_local_paths(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, _| {
            let a = profile("nas");
            let b = profile("work");
            view.storage.save_device(&a).unwrap();
            view.storage.save_device(&b).unwrap();
            view.remote_workspaces = RemoteWorkspaces::load(&view.storage);
            let first = WorkspaceLocation::Remote(location(&a.id, "/srv/code"));
            let last = WorkspaceLocation::Remote(location(&b.id, "/srv/code"));
            let state = WorkspaceSession {
                tabs: vec![first.clone(), last.clone()],
                active: Some(first),
            };
            view.storage.save_workspace_session(&state).unwrap();
            view.restore_session();
            assert_eq!(view.tabs.len(), 2);
            assert!(view.remote_workspace_offline());
            assert!(view.repo_path.is_none());
            assert!(view.repository_load_queue.is_empty());
            assert!(view.remote_workspaces.connections.is_empty());
            assert_eq!(view.storage.load_workspace_session().unwrap(), Some(state));
            assert_eq!(view.remote_workspace_label().as_deref(), Some("nas · /srv/code"));
            view.commit_message.set_value("first");
            let id = view.tabs[1].id;
            view.activate_tab(id);
            assert!(view.commit_message.value.is_empty());
            assert_eq!(view.location(), Some(last));
            assert!(view.storage.load_recent_repos().unwrap().is_empty());
            assert_eq!(view.storage.load_remote_recent().unwrap().len(), 1);
            view.set_main_mode(MainMode::Workflow);
            assert_eq!(view.main_mode, MainMode::Worktree);
            view.commit_message.set_value("second");
            view.commit();
            assert_eq!(view.commit_message.value, "second");
            assert!(!view.busy);
            view.close_tab(id);
            assert_eq!(view.commit_message.value, "first");
            view.inherit_main_mode(Some(MainMode::CommitGraph));
            assert_eq!(view.main_mode, MainMode::Worktree);
        });
    });
}

#[gpui::test]
fn remote_encoding_follows_worktree_and_is_removed_with_device(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            for id in ["nas", "other"] {
                view.storage.save_device(&profile(id)).unwrap();
            }
            view.remote_workspaces = RemoteWorkspaces::load(&view.storage);
            let first = view.ensure_remote_tab(location("nas", "/work"));
            view.choose_diff_encoding(DiffEncodingChoice::Gb18030);
            view.ensure_remote_tab(location("nas", "/Work"));
            assert_eq!(view.current_diff_encoding_choice(), DiffEncodingChoice::Auto);
            let second = view.ensure_remote_tab(location("other", "/work"));
            assert_eq!(view.current_diff_encoding_choice(), DiffEncodingChoice::Auto);
            view.choose_diff_encoding(DiffEncodingChoice::Utf8);
            view.remote_workspaces = RemoteWorkspaces::load(&view.storage);
            view.activate_tab(first);
            assert_eq!(view.current_diff_encoding_choice(), DiffEncodingChoice::Gb18030);
            view.storage.delete_device("nas").unwrap();
            mark_pending(view, 71, "nas");
            view.finish_device_intent(71, Ok(device::DeviceReply::Removed("nas".into())), cx);
            assert_eq!(view.active_tab_id(), Some(second));
            assert_eq!(view.current_diff_encoding_choice(), DiffEncodingChoice::Utf8);
            assert_eq!(view.remote_workspaces.encodings.len(), 1);
            view.choose_diff_encoding(DiffEncodingChoice::Auto);
            assert!(view.remote_workspaces.encodings.is_empty());
            assert!(view.diff_encoding_preferences.repositories.is_empty());
        });
    });
}

#[gpui::test]
fn cancelling_dialog_discards_late_reply_and_old_secret(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            view.active_dialog = Some(DialogState::RemoteDevice);
            view.device_dialog.secret.set_value("temporary");
            let cancelled = Arc::new(AtomicBool::new(false));
            view.remote_workspaces.dialog_task = Some((71, cancelled.clone()));
            view.close_dialog();
            assert!(cancelled.load(Ordering::Acquire));
            assert!(view.device_dialog.secret.value.is_empty());
            view.active_dialog = Some(DialogState::RemoteDevice);
            view.device_dialog.busy = true;
            view.remote_workspaces.dialog_task = Some((72, Arc::new(AtomicBool::new(false))));
            view.handle_remote_event(
                RemoteEvent::Device {
                    id: 71,
                    disconnected: None,
                    result: Ok(device::DeviceReply::Proxy {
                        result: Ok(DeviceProxy::resolve(&NetworkProxySettings::default()).unwrap()),
                        reconnect: true,
                    }),
                },
                cx,
            );
            assert!(view.device_dialog.busy);
            assert!(view.device_dialog.notice.is_none());
            assert!(view.device_dialog.proxy.is_none());
            view.close_popups();
            assert!(view.remote_workspaces.dialog_task.is_none());
        });
    });
}

#[gpui::test]
fn persisted_device_results_never_replace_a_newer_form(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            let original = profile("test-device");
            view.storage.save_device(&original).unwrap();
            view.ensure_remote_tab(location(&original.id, "/work"));
            view.active_dialog = Some(DialogState::RemoteDevice);
            view.device_dialog.host.set_value("new.invalid");
            view.device_dialog.busy = true;
            view.remote_workspaces.dialog_task = Some((72, Arc::new(AtomicBool::new(false))));
            mark_pending(view, 70, &original.id);
            view.finish_device_intent(70, Ok(device::DeviceReply::Connected {
                connection: session(70, original.clone()), replaced_secret: false,
            }), cx);
            assert_eq!(view.remote_workspaces.device(&original.id), Some(&original));
            assert!(view.remote_workspaces.connections.is_empty());
            view.storage.delete_device(&original.id).unwrap();
            mark_pending(view, 71, &original.id);
            view.finish_device_intent(71, Ok(device::DeviceReply::Removed(original.id)), cx);
            assert!(view.tabs.is_empty());
            assert!(view.remote_workspaces.devices.is_empty());
            assert_eq!(view.active_dialog, Some(DialogState::RemoteDevice));
            assert_eq!(view.device_dialog.host.value, "new.invalid");
            assert!(view.device_dialog.busy);
            assert!(view.device_dialog.notice.is_none());
        });
    });
}

#[gpui::test]
fn device_result_waits_for_window_close_confirmation_and_expires_with_form(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            for id in [73, 74] {
                view.open_device_dialog(None, None);
                view.device_dialog.busy = true;
                view.remote_workspaces.dialog_task = Some((id, Arc::new(AtomicBool::new(false))));
                assert!(!view.should_close_window());
                let proxy = DeviceProxy::resolve(&NetworkProxySettings::default()).unwrap();
                view.finish_device_intent(id, Ok(device::DeviceReply::RouteChanged(Ok(proxy))), cx);
                view.resume_device_reply(cx);
                assert_eq!(view.active_dialog, Some(DialogState::ConfirmWindowClose));
                assert!(view.device_dialog.notice.is_none());
                view.cancel_window_close();
                if id == 74 {
                    view.close_dialog();
                    view.open_device_dialog(None, None);
                }
                view.resume_device_reply(cx);
                assert_eq!(view.active_dialog, Some(DialogState::RemoteDevice));
                assert_eq!(view.device_dialog.notice.is_some(), id == 73);
                assert!(!view.device_dialog.busy);
                assert!(view.remote_workspaces.dialog_task.is_none());
                view.close_dialog();
            }
        });
    });
}

#[test]
fn reuse_requires_current_generation_auth_and_route_but_allows_renaming() {
    let original = profile("nas");
    let c = session(27, original.clone());
    assert!(c.usable(0));
    assert!(!c.usable(1));
    let mut edited = original.clone();
    edited.name = "renamed".into();
    assert!(c.matches_login(&edited, &c.route));
    edited.auth = DeviceAuth::PrivateKey { path: "test".into(), managed_key_id: None };
    assert!(!c.matches_login(&edited, &c.route));
    edited = original.clone();
    edited.username = "another".into();
    assert!(!c.matches_login(&edited, &c.route));
    edited = original.clone();
    edited.remember = true;
    assert!(!c.matches_login(&edited, &c.route));
    edited = original.clone();
    edited.use_proxy = false;
    assert!(!c.matches_login(&edited, &c.route));
    let mut settings = NetworkProxySettings { mode: NetworkProxyMode::Custom, ..Default::default() };
    settings.custom.socks5_proxy = "socks5://proxy.invalid:1080".into();
    let changed = DeviceProxy::resolve(&settings).unwrap().route(&original.host, true).unwrap();
    assert!(!c.matches_login(&original, &changed));
    c.cancel.store(true, Ordering::Release);
    assert!(!c.usable(0));
}

#[gpui::test]
fn idle_dialog_owns_only_its_new_connection_and_stale_replies_cannot_replace_it(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            let saved = profile("nas");
            view.remote_workspaces.devices.push(saved.clone());
            view.open_device_dialog(Some(saved.id.clone()), None);
            let old = session(41, saved.clone());
            let new = session(42, saved.clone());
            view.remote_workspaces.connections.insert(saved.id.clone(), old.clone());
            mark_pending(view, 43, &saved.id);
            view.remote_workspaces.connections.insert(saved.id.clone(), new.clone());
            view.finish_device_intent(43, Ok(device::DeviceReply::Removed(saved.id.clone())), cx);
            assert_eq!(view.remote_workspaces.device("nas"), Some(&saved));
            assert_eq!(view.remote_connection("nas").unwrap().id, new.id);
            view.remote_workspaces.dialog_connection = Some((saved.id.clone(), old.id));
            view.close_dialog();
            assert!(new.usable(0));
            view.open_device_dialog(Some(saved.id.clone()), None);
            view.remote_workspaces.dialog_connection = Some((saved.id.clone(), new.id));
            view.device_dialog.connected(saved, new.id);
            view.device_dialog.back_to_login();
            view.close_dialog();
            assert!(!new.usable(0));
            assert!(view.remote_workspaces.connections.is_empty());
        });
    });
}

#[gpui::test]
fn a_replaced_directory_session_cannot_apply_a_listing_or_lose_the_typed_path(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            let saved = profile("nas");
            view.remote_workspaces.devices.push(saved.clone());
            view.open_device_dialog(Some(saved.id.clone()), None);
            view.remote_workspaces.connections.insert(saved.id.clone(), session(11, saved.clone()));
            view.device_dialog.connected(saved.clone(), 11);
            view.device_dialog.root.set_value("/typed");
            view.device_dialog.busy = true;
            view.remote_workspaces.dialog_task = Some((31, Arc::new(AtomicBool::new(false))));
            mark_pending(view, 31, &saved.id);
            view.remote_workspaces.connections.insert(saved.id.clone(), session(12, saved.clone()));
            view.finish_device_intent(31, Ok(device::DeviceReply::Browsed(11, DirectoryListing {
                path: "/stale".into(), directories: Vec::new(),
            })), cx);
            assert!(view.device_dialog.listing.is_none() && view.device_dialog.connection_id().is_none());
            assert_eq!(view.remote_connection("nas").unwrap().id, 12);
            view.device_dialog.connected(saved, 12);
            assert_eq!(view.device_dialog.root.value, "/typed");
            view.device_dialog.connection_lost();
            view.device_dialog.username.set_value("other");
            view.device_dialog.field_changed(FieldId::DeviceUsername);
            assert!(view.device_dialog.root.value.is_empty());
        });
    });
}

#[gpui::test]
fn reconnect_reuses_the_same_http_tunnel_or_manual_direct_session(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        for (url, enabled, kind) in [
            ("http://proxy.invalid:8080", true, DeviceRouteKind::Http),
            ("https://proxy.invalid:8443", true, DeviceRouteKind::Https),
            ("http://proxy.invalid:8080", false, DeviceRouteKind::Manual),
        ] {
            let entity = cx.new(RepositoryView::in_memory_for_test);
            entity.update(cx, |view, _| {
                let mut saved = profile("nas");
                saved.use_proxy = enabled;
                view.remote_workspaces.devices.push(saved.clone());
                view.proxy_settings.mode = NetworkProxyMode::Custom;
                view.proxy_settings.custom.https_proxy = url.into();
                let mut live = session(14, saved.clone());
                live.route = DeviceProxy::resolve(&view.proxy_settings).unwrap().route(&saved.host, enabled).unwrap();
                view.remote_workspaces.connections.insert(saved.id.clone(), live);
                view.open_remote_location(location("nas", "/repo"));
                assert_eq!(view.device_dialog.route().unwrap().kind(), kind);
                assert_eq!(view.device_dialog.reconnect_root.as_deref(), Some("/repo"));
                assert!(view.device_dialog.busy && !view.can_change_device_proxy());
                // 只接收复用结果，不向模拟会话派发后续的 Git 命令。
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                loop {
                    if let Ok(UiEvent::RemoteWorkspace(event)) = view.rx.try_recv() {
                        let RemoteEvent::Device { id, result, .. } = *event else { panic!("应收到设备回复") };
                        assert_eq!(id, view.remote_workspaces.dialog_task.as_ref().unwrap().0);
                        let device::DeviceReply::Connected { connection, .. } = result.unwrap() else { panic!("应复用会话") };
                        assert_eq!(connection.id, 14);
                        assert_eq!(connection.profile, saved);
                        assert_eq!(connection.route.kind(), kind);
                        break;
                    }
                    assert!(std::time::Instant::now() < deadline);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            });
        }
    });
}

#[gpui::test]
fn changed_proxy_credentials_and_invalid_config_stop_shortcut_reconnect(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, _| {
            let saved = profile("nas");
            view.remote_workspaces.devices.push(saved.clone());
            view.proxy_settings.mode = NetworkProxyMode::Custom;
            view.proxy_settings.custom.https_proxy = "https://user:first@proxy.invalid:8443".into();
            let mut live = session(14, saved.clone());
            live.route = DeviceProxy::resolve(&view.proxy_settings).unwrap().route(&saved.host, true).unwrap();
            view.remote_workspaces.connections.insert(saved.id.clone(), live);
            view.proxy_settings.custom.https_proxy = "https://user:second@proxy.invalid:8443".into();
            view.open_remote_location(location("nas", "/repo"));
            assert_eq!(view.device_dialog.route().unwrap().kind(), DeviceRouteKind::Https);
            assert_eq!(khaslana::ui_i18n::message_key(view.device_dialog.notice.as_deref().unwrap()).as_deref(), Some(messages::ROUTE_CHANGED.key));
            assert!(!view.device_dialog.busy && view.remote_workspaces.dialog_task.is_none());
            assert!(view.can_change_device_proxy() && view.device_connected("nas"));
            view.proxy_settings.mode = NetworkProxyMode::Unavailable;
            assert!(view.prepare_device_proxy_change());
            assert!(view.device_dialog.route().is_err());
            assert!(!view.device_connected("nas"));
            view.submit_device_dialog();
            assert!(view.device_dialog.error.is_some() && view.remote_workspaces.dialog_task.is_none());
        });
    });
}

#[gpui::test]
fn disconnect_marks_writes_uncertain_and_preserves_drafts(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, _| {
            let a = view.ensure_remote_tab(location("first", "/work"));
            view.commit_message.set_value("retain on disconnect");
            view.busy = true;
            let state = view.remote_workspace.as_mut().unwrap();
            state.writing = true;
            state.request = Some(33);
            let b = view.ensure_remote_tab(location("second", "/work"));
            view.busy = true;
            view.disconnect_device("first");
            assert!(view.tab(b).unwrap().busy);
            let tab = view.tab(a).unwrap();
            assert!(!tab.busy);
            assert!(tab.remote_workspace.as_ref().unwrap().uncertain);
            assert_eq!(tab.commit_message.value, "retain on disconnect");
            assert_eq!(
                khaslana::ui_i18n::message_key(tab.last_error.as_deref().unwrap()).as_deref(),
                Some(messages::UNCERTAIN.key)
            );
        });
    });
}
