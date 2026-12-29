use super::*;
use khaslana::language::Language;

fn device(id: &str) -> DeviceProfile {
    DeviceProfile {
        id: id.to_owned(),
        name: format!("{id} {{host}}"),
        host: format!("{id}.invalid"),
        port: 2222,
        username: "developer".into(),
        auth: DeviceAuth::Password,
        remember: true,
        use_proxy: true,
    }
}

fn form() -> DeviceDialogState {
    gpui::TestAppContext::single().update(DeviceDialogState::new)
}

#[test]
fn switching_device_replaces_secret_and_directory_without_reusing_editor_identity() {
    let mut state = form();
    state.select(Some(&device("a")), Some("/home/a".into()));
    state.secret.set_value("temporary");
    state.error = Some(encode(messages::INVALID, &[]));
    state.notice = Some(encode(messages::CONNECTING, &[]));
    state.listing = Some(DirectoryListing { path: "/home/a".into(), directories: vec![] });
    let previous = (state.name.uid, state.root.uid, state.secret.uid);
    state.select(Some(&device("b")), None);
    assert_eq!(state.profile().unwrap(), device("b"));
    assert!(state.secret.value.is_empty() && state.secret.secret);
    assert!(state.root.value.is_empty() && state.listing.is_none());
    assert!(state.error.is_none() && state.notice.is_none());
    assert_ne!(previous.0, state.name.uid);
    assert_ne!(previous.1, state.root.uid);
    assert_ne!(previous.2, state.secret.uid);
    assert_eq!(state.secret.displayed_placeholder().as_ref(), text(messages::SAVED_SECRET));
    assert!(state.reconnect_root.is_none());
    assert_eq!(state.submit_intent(), DeviceIntent::Connect);
    assert!(state.request(&DeviceIntent::Browse(String::new())).is_err());
    let (profile, secret) = state.request(&DeviceIntent::Connect).unwrap();
    assert_eq!(profile.id, "b");
    assert!(secret.is_empty());
    state.clear();
    assert!(state.saved.is_none() && !state.remember && state.secret.secret);
    assert_eq!(state.port.value, "22");
}

#[test]
fn changed_endpoint_is_new_and_cannot_reuse_a_password() {
    let mut state = form();
    for id in [FieldId::DeviceHost, FieldId::DevicePort, FieldId::DeviceUsername] {
        let mut original = device("original");
        original.use_proxy = false;
        state.select(Some(&original), Some("/old".into()));
        state.secret.set_value("previous");
        match id {
            FieldId::DeviceHost => state.host.set_value("next.invalid"),
            FieldId::DevicePort => state.port.set_value("22"),
            _ => state.username.set_value("another"),
        }
        state.field_changed(id);
        assert!(state.endpoint_changed());
        assert!(state.profile().unwrap().id.is_empty());
        assert!(!state.remember && state.secret.value.is_empty());
        assert_eq!(state.request(&DeviceIntent::Connect).unwrap_err(), messages::PASSWORD_REQUIRED);
        assert!(state.request(&DeviceIntent::Disconnect).is_err());
        assert!(state.request(&DeviceIntent::Remove).is_err());
        state.secret.set_value(" new password ");
        let (mut profile, secret) = state.request(&DeviceIntent::Connect).unwrap();
        assert_eq!(secret.as_str(), " new password ");
        assert!(profile.id.is_empty() && profile.use_proxy);
        assert!(state.reconnect_root.is_none());
        profile.id = "new".into();
        state.connected(profile, 7);
        assert!(state.secret.value.is_empty());
        assert!(!state.endpoint_changed());
        assert_eq!(state.profile().unwrap().id, "new");
    }
}

#[test]
fn rename_and_management_keep_saved_identity_and_never_send_draft_secret_to_remove() {
    let mut state = form();
    let saved = device("nas");
    state.select(Some(&saved), None);
    state.name.set_value("Renamed");
    state.field_changed(FieldId::DeviceName);
    assert!(!state.endpoint_changed());
    assert_eq!(state.profile().unwrap().id, saved.id);
    state.secret.set_value("draft");
    for intent in [DeviceIntent::Disconnect, DeviceIntent::Remove] {
        let (target, secret) = state.request(&intent).unwrap();
        assert_eq!(target, saved);
        assert!(secret.is_empty());
    }
    state.connected(state.profile().unwrap(), 8);
    assert!(state.secret.value.is_empty());
    assert_eq!(state.saved.as_ref().unwrap().name, "Renamed");
}

#[test]
fn changing_authentication_rebinds_secret_and_managed_keys_never_send_a_local_path() {
    let mut state = form();
    state.select(Some(&device("nas")), None);
    let uid = state.secret.uid;
    state.secret.set_value("password");
    state.set_login(Login::File);
    assert_ne!(state.secret.uid, uid);
    assert!(state.secret.value.is_empty() && state.secret.secret && !state.remember);
    assert_eq!(state.profile().unwrap_err(), messages::KEY_REQUIRED);
    state.key_path.set_value("D:/用户/my key");
    state.field_changed(FieldId::DeviceKeyPath);
    assert_eq!(state.profile().unwrap().auth, DeviceAuth::PrivateKey {
        path: PathBuf::from("D:/用户/my key"), managed_key_id: None,
    });
    state.secret.set_value("passphrase");
    state.set_login(Login::Managed("key-1".into()));
    assert!(state.key_path.value.is_empty() && state.secret.value.is_empty());
    let (profile, secret) = state.request(&DeviceIntent::Connect).unwrap();
    assert!(secret.is_empty());
    assert_eq!(profile.auth, DeviceAuth::PrivateKey {
        path: PathBuf::new(), managed_key_id: Some("key-1".into()),
    });
    state.select(Some(&profile), None);
    assert_eq!(state.login, Login::Managed("key-1".into()));
    state.secret.set_value("temporary");
    state.set_login(Login::Managed("key-2".into()));
    assert!(state.secret.value.is_empty());
    state.set_login(Login::Password);
    assert_eq!(state.request(&DeviceIntent::Connect).unwrap_err(), messages::PASSWORD_REQUIRED);
}

#[test]
fn remembering_a_password_needs_a_secret_but_browsing_can_reuse_a_live_connection() {
    let mut state = form();
    let mut saved = device("nas");
    saved.remember = false;
    state.select(Some(&saved), None);
    assert!(state.request(&DeviceIntent::Connect).is_ok());
    assert!(state.request(&DeviceIntent::Browse("/".into())).is_err());
    assert!(state.request(&state.open_intent()).is_err());
    state.remember = true;
    assert_eq!(state.request(&DeviceIntent::Connect).unwrap_err(), messages::PASSWORD_REQUIRED);
    state.secret.set_value("new");
    let (profile, _) = state.request(&DeviceIntent::Connect).unwrap();
    state.connected(profile, 9);
    assert!(state.request(&DeviceIntent::Connect).is_err());
    assert!(state.request(&DeviceIntent::Browse("/".into())).unwrap().1.is_empty());
    assert_eq!(state.request(&state.open_intent()).unwrap_err(), messages::PATH_REQUIRED);
    state.root.set_value("/work");
    assert!(state.request(&state.open_intent()).unwrap().1.is_empty());
}

#[test]
fn invalid_port_and_missing_username_do_not_reach_dispatch() {
    let mut state = form();
    state.host.set_value("host.invalid");
    assert_eq!(state.profile().unwrap_err(), messages::INVALID);
    state.username.set_value("user");
    assert_eq!(state.profile().unwrap().name, "host.invalid");
    for invalid in ["0", "65536", "-1", "", "ssh"] {
        state.port.set_value(invalid);
        assert_eq!(state.profile().unwrap_err(), messages::INVALID);
    }
}

#[test]
fn remote_path_and_parent_follow_the_device_syntax_even_on_another_platform() {
    let mut state = form();
    let profile = device("nas");
    state.select(Some(&profile), None);
    state.connected(profile, 21);
    assert_eq!(state.submit_intent(), DeviceIntent::Browse(String::new()));
    assert_eq!(parent_directory("/"), None);
    for (path, parent) in [
        ("/home", "/"), ("/home/项目/", "/home"), ("/mnt/a\\b/repo ", "/mnt/a\\b"),
        ("D:/", "/"), ("D:/repo", "D:/"), ("/D:/repo", "/D:/"),
        (r"D:\", "/"), (r"D:\work", r"D:\"), (r"d:\项目\app", r"d:\项目"),
    ] {
        assert!(absolute_remote_path(path));
        assert_eq!(parent_directory(path), Some(parent));
        state.root.set_value(path);
        assert_eq!(state.submit_intent(), DeviceIntent::Browse(path.to_owned()));
        assert_eq!(state.open_intent(), DeviceIntent::Open { path: path.to_owned(), verify_root: false });
    }
    assert!(absolute_remote_path("/"));
    for invalid in ["repo", "~/repo", "D:repo", "D:", "1:/repo", "//host/share", r"\\host\share", "/a\0b", "/a\nb"] {
        assert!(!absolute_remote_path(invalid), "{invalid:?}");
    }
}

#[test]
fn browsing_uses_the_returned_absolute_path_and_forgets_typed_secret() {
    let mut state = form();
    state.select(Some(&device("nas")), None);
    state.secret.set_value("temporary");
    let uid = state.secret.uid;
    state.connected(device("nas"), 18);
    assert!(state.secret.value.is_empty() && state.listing.is_none());
    assert_eq!(state.connection_id(), Some(18));
    state.directory_index = 8;
    let listing = DirectoryListing { path: "D:/工作区".into(), directories: vec!["D:/工作区/项目".into()] };
    state.set_listing(listing.clone());
    assert_eq!(state.root.value, listing.path);
    assert_ne!(state.secret.uid, uid);
    assert!(state.secret.secret && state.secret.value.is_empty());
    assert_eq!(state.directory_index, 0);
    assert_eq!(state.listing, Some(listing));
    for intent in [DeviceIntent::Open { path: "bad".into(), verify_root: false }, DeviceIntent::Browse("D:relative".into())] {
        assert_eq!(state.request(&intent).unwrap_err(), messages::INVALID_PATH);
    }
}

fn picker_window(cx: &mut gpui::TestAppContext) -> (gpui::Entity<RepositoryView>, &mut gpui::VisualTestContext) {
    use gpui::AppContext as _;
    use gpui_kit::base::FocusTrapElement;

    struct Picker(gpui::Entity<RepositoryView>);
    impl Render for Picker {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |view, cx| {
                div().flex().flex_col().size_full().p(px(16.0))
                    .child(view.render_device_selector(cx))
                    .child(div().w(px(320.0)).child(view.render_key_selector(cx)))
                    .focus_trap("picker-trap", &view.dialog_focus)
            })
        }
    }

    cx.update(gpui_kit::init);
    let entity = cx.new(RepositoryView::in_memory_for_test);
    let (_, cx) = cx.add_window_view(|window, cx| {
        entity.update(cx, |view, _| {
            view.active_dialog = Some(DialogState::RemoteDevice);
            view.proxy_settings.mode = khaslana::NetworkProxyMode::Disabled;
            view.device_dialog.set_login(Login::File);
            view.device_dialog.secret.set_value("draft");
            let mut saved = device("lab");
            saved.name = "测试设备 workstation ".repeat(16);
            view.remote_workspaces.devices = vec![saved];
        });
        let picker = cx.new(|_| Picker(entity.clone()));
        gpui_kit::component::Root::new(picker, window, cx).bordered(false)
    });
    cx.simulate_resize(gpui::size(px(680.0), px(300.0)));
    cx.run_until_parked();
    (entity, cx)
}

// 直接检查绘制后的菜单表面，避免只验证测量值、漏掉 Kit 按内容重新收窄的问题。
fn menu_below(cx: &mut gpui::VisualTestContext, field: gpui::Bounds<gpui::Pixels>) -> bool {
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let trigger = field.scale(window.scale_factor());
        window.painted_quads().iter().any(|quad| {
            let visible = quad.bounds.intersect(&quad.content_mask.bounds);
            visible.top() >= trigger.bottom() && visible.size.height > trigger.size.height
                && visible.left() == trigger.left() && visible.right() == trigger.right()
        })
    })
}

#[gpui::test]
fn device_menu_follows_the_field_before_and_after_selecting_a_long_name(cx: &mut gpui::TestAppContext) {
    let (entity, cx) = picker_window(cx);
    let open = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let field = cx.debug_bounds("device-profile").unwrap();
        assert_eq!(field.size.height, px(34.0));
        cx.simulate_click(field.center(), Default::default());
        assert!(menu_below(cx, field));
        field
    };
    let first = open(cx);
    assert_eq!(first.size.width, px(648.0));
    cx.simulate_click(gpui::point(first.right() - px(20.0), first.bottom() + px(50.0)), Default::default());
    cx.read(|cx| {
        let state = &entity.read(cx).device_dialog;
        assert_eq!(state.selected_device().unwrap().id, "lab");
        assert!(state.secret.value.is_empty());
    });
    let saved = open(cx);
    assert!(saved.size.width < first.size.width, "移除按钮应占用选择框右侧空间");
    cx.simulate_keystrokes("escape");
    assert!(!menu_below(cx, saved));
    cx.read(|cx| {
        let view = entity.read(cx);
        assert_eq!(view.active_dialog, Some(DialogState::RemoteDevice));
        assert_eq!(view.device_dialog.selected_device().unwrap().id, "lab");
    });
}

#[gpui::test]
fn device_menu_keyboard_restores_focus_and_uses_each_field_width(cx: &mut gpui::TestAppContext) {
    let (entity, cx) = picker_window(cx);
    cx.update(|window, cx| entity.read(cx).dialog_focus.clone().focus(window, cx));
    cx.simulate_keystrokes("tab");
    let profile = cx.debug_bounds("device-profile").unwrap();
    let key = cx.debug_bounds("device-key-source").unwrap();
    assert_eq!(key.size.width, px(320.0));
    let focus = |cx: &mut gpui::VisualTestContext| cx.update(|window, cx| window.focused(cx).unwrap());
    let profile_focus = focus(cx);
    cx.simulate_keystrokes("enter");
    assert!(menu_below(cx, profile));
    cx.simulate_keystrokes("escape");
    assert!(!menu_below(cx, profile));
    assert!(focus(cx) == profile_focus);

    cx.simulate_keystrokes("tab");
    let key_focus = focus(cx);
    assert!(key_focus != profile_focus);
    cx.simulate_keystrokes("space");
    assert!(menu_below(cx, key));
    cx.simulate_keystrokes("escape");
    assert!(!menu_below(cx, key));
    assert!(focus(cx) == key_focus);
    cx.simulate_keystrokes("shift-tab");
    assert!(focus(cx) == profile_focus);
    cx.simulate_keystrokes("space down down enter");
    assert!(!menu_below(cx, profile));
    cx.read(|cx| {
        let state = &entity.read(cx).device_dialog;
        assert_eq!(state.selected_device().unwrap().id, "lab");
        assert!(state.secret.value.is_empty());
    });
}

#[gpui::test]
fn device_menus_cannot_open_while_connecting(cx: &mut gpui::TestAppContext) {
    let (entity, cx) = picker_window(cx);
    cx.update(|window, cx| {
        entity.update(cx, |view, cx| {
            view.device_dialog.busy = true;
            view.dialog_focus.focus(window, cx);
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });
    for id in ["device-profile", "device-key-source"] {
        let field = cx.debug_bounds(id).unwrap();
        cx.simulate_click(field.center(), Default::default());
        assert!(!menu_below(cx, field));
        cx.simulate_keystrokes("tab enter");
        assert!(!menu_below(cx, field));
        cx.simulate_keystrokes("space");
        assert!(!menu_below(cx, field));
    }
    cx.read(|cx| {
        let state = &entity.read(cx).device_dialog;
        assert!(state.selected_device().is_none());
        assert_eq!(state.login, Login::File);
        assert_eq!(state.secret.value, "draft");
    });
}

fn directory_window(
    cx: &mut gpui::TestAppContext,
    directories: Vec<String>,
) -> (gpui::Entity<RepositoryView>, &mut gpui::VisualTestContext) {
    use gpui::AppContext as _;

    struct DirectoryList(gpui::Entity<RepositoryView>);
    impl Render for DirectoryList {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |view, cx| {
                div().flex().flex_col().size_full().child(view.render_directories(window, cx))
            })
        }
    }

    cx.update(gpui_kit::init);
    let entity = cx.new(RepositoryView::in_memory_for_test);
    let (_, cx) = cx.add_window_view(|window, cx| {
        entity.update(cx, |view, cx| {
            view.active_dialog = Some(DialogState::RemoteDevice);
            view.device_dialog.connected(device("test"), 1);
            view.device_dialog.set_listing(DirectoryListing { path: "/srv".into(), directories });
            window.focus(&view.device_dialog.directory_focus, cx);
        });
        DirectoryList(entity.clone())
    });
    (entity, cx)
}

#[gpui::test]
fn directory_rows_fill_the_list_width_regardless_of_name_or_selection(cx: &mut gpui::TestAppContext) {
    use gpui::size;

    let (_, cx) = directory_window(cx, vec![
        "/srv/a".into(), "/srv/项目目录".into(), format!("/srv/{}", "long-".repeat(40)),
    ]);
    // 在实际虚拟列表里测量按钮命中区，选中行和长短目录都应占满两侧边框之间的宽度。
    for width in [320.0, 646.0] {
        cx.simulate_resize(size(px(width), px(160.0)));
        cx.run_until_parked();
        cx.simulate_mouse_move(gpui::point(px(width - 64.0), px(49.0)), None, Default::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let [selected, hovered, normal] = ["device-browse-0", "device-browse-1", "device-browse-2"].map(|selector| {
            let row = cx.debug_bounds(selector).expect("目录按钮应参与布局");
            assert_eq!(row.origin.x, px(1.0));
            assert_eq!(row.size, size(px(width - 2.0), px(32.0)));
            cx.update(|window, _| {
                let bounds = row.scale(window.scale_factor());
                window.painted_quads().iter()
                    .find(|quad| quad.bounds.intersect(&quad.content_mask.bounds) == bounds)
                    .expect("行背景应覆盖完整点击区域").background
            })
        });
        // 直接比较同一帧的背景，避免其他并行测试切换强调色影响断言。
        assert_ne!(selected, normal);
        assert_ne!(hovered, normal);
    }
}

#[gpui::test]
fn directory_scrollbar_drag_and_page_keep_the_dialog_and_do_not_browse(cx: &mut gpui::TestAppContext) {
    use gpui::{MouseButton, point, size};

    let (entity, cx) = directory_window(cx, (0..50).map(|i| format!("/srv/{i}")).collect());
    cx.simulate_resize(size(px(320.0), px(160.0)));
    cx.run_until_parked();
    let offset = |cx: &App| {
        let view = entity.read(cx);
        assert_eq!(view.active_dialog, Some(DialogState::RemoteDevice));
        assert_eq!(view.device_dialog.connection_id(), Some(1));
        assert!(view.device_dialog.error.is_none() && !view.device_dialog.busy);
        assert!(view.scrollbar_drag.is_none());
        view.device_dialog.directory_scroll.0.borrow().base_handle.offset().y
    };
    let thumb = point(px(313.0), px(10.0));
    let end = point(px(313.0), px(42.0));
    cx.simulate_mouse_down(thumb, MouseButton::Left, Default::default());
    cx.simulate_mouse_move(end, MouseButton::Left, Default::default());
    cx.simulate_mouse_up(end, MouseButton::Left, Default::default());
    let dragged = cx.read(offset);
    assert!(dragged < px(0.0));

    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.simulate_click(point(px(313.0), px(120.0)), Default::default());
    assert!(cx.read(offset) < dragged);
}

#[gpui::test]
fn busy_and_confirmation_disable_changes_and_enter_while_escape_cancels_one_layer(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            view.remote_workspaces.devices = vec![device("a"), device("b")];
            view.active_dialog = Some(DialogState::RemoteDevice);
            view.select_device(Some("a"), None);
            assert!(!view.device_field_accepts_input(FieldId::DeviceRoot));
            assert!(view.device_field_accepts_input(FieldId::DeviceHost));
            for field in [FieldId::DeviceName, FieldId::DeviceHost, FieldId::DevicePort, FieldId::DeviceUsername,
                FieldId::DeviceSecret, FieldId::DeviceKeyPath, FieldId::DeviceRoot] {
                assert!(field.is_device_field());
                let uid = view.field(field).uid;
                assert_eq!(uid, view.field_mut(field).uid);
            }
            assert!(!view.device_field_accepts_input(FieldId::DeviceKeyPath));
            view.device_dialog.busy = true;
            view.select_device(Some("b"), None);
            view.device_dialog.set_login(Login::File);
            assert_eq!(view.device_dialog.login, Login::Password);
            assert_eq!(view.device_dialog.profile().unwrap().id, "a");
            assert!(!view.device_field_accepts_input(FieldId::DeviceHost));
            view.submit_focused_field(FieldId::DeviceRoot, cx);
            assert!(view.device_dialog.error.is_none());
            view.device_dialog.busy = false;
            view.device_dialog.confirming_remove = true;
            assert!(!view.device_field_accepts_input(FieldId::DeviceSecret));
            view.submit_device_dialog();
            assert!(view.device_dialog.error.is_none());
            view.close_dialog();
            assert!(!view.device_dialog.confirming_remove);
            assert_eq!(view.active_dialog, Some(DialogState::RemoteDevice));
            view.device_dialog.connected(device("a"), 12);
            assert!(view.device_field_accepts_input(FieldId::DeviceRoot));
            assert!(!view.device_field_accepts_input(FieldId::DeviceHost));
            view.device_dialog.root.set_value("bad");
            view.submit_focused_field(FieldId::DeviceRoot, cx);
            assert_eq!(ui_i18n::message_key(view.device_dialog.error.as_deref().unwrap()).as_deref(), Some(messages::INVALID_PATH.key));
            view.close_dialog();
            assert_eq!(view.active_dialog, None);
            assert!(!view.device_field_accepts_input(FieldId::DeviceRoot));
        });
    });
}

#[test]
fn proxy_switch_tracks_actual_route_and_keeps_each_devices_explicit_preference() {
    use khaslana::{NetworkProxyMode, NetworkProxySettings};
    let mut settings = NetworkProxySettings { mode: NetworkProxyMode::Custom, ..Default::default() };
    settings.custom.socks5_proxy = "socks5h://proxy.invalid:1080".into();
    settings.exclusions = "10.0.0.0/8".into();
    let mut state = form();
    state.select(Some(&device("a")), None);
    state.proxy = Some(Ok(DeviceProxy::resolve(&settings).unwrap()));
    assert_eq!(state.route().unwrap().kind(), DeviceRouteKind::Socks5h);
    assert_eq!(proxy_switch_value(DeviceRouteKind::Socks5h), Some(true));
    assert_eq!(proxy_switch_value(DeviceRouteKind::Socks5), Some(true));
    assert_eq!(proxy_switch_value(DeviceRouteKind::Disabled), None);
    assert_eq!(proxy_switch_value(DeviceRouteKind::Excluded), None);
    state.set_proxy_preference(false);
    assert_eq!(state.route().unwrap().kind(), DeviceRouteKind::Manual);
    let a = state.profile().unwrap();
    assert!(!a.use_proxy);
    state.host.set_value("10.20.30.20");
    state.field_changed(FieldId::DeviceHost);
    let route = state.route().unwrap();
    assert_eq!(route.kind(), DeviceRouteKind::Excluded);
    assert!(route_description(&route).contains("10.0.0.0/8"));
    state.set_proxy_preference(false);
    assert!(state.profile().unwrap().use_proxy);
    state.host.set_value(a.host.clone());
    state.field_changed(FieldId::DeviceHost);
    assert!(!state.profile().unwrap().use_proxy);
    state.select(Some(&device("b")), None);
    state.proxy = Some(Ok(DeviceProxy::resolve(&NetworkProxySettings::default()).unwrap()));
    assert_eq!(state.route().unwrap().kind(), DeviceRouteKind::Disabled);
    state.set_proxy_preference(false);
    assert!(state.profile().unwrap().use_proxy);
    settings.custom.socks5_proxy.clear();
    for (url, kind, message) in [
        ("http://proxy.invalid:8080", DeviceRouteKind::Http, messages::HTTP_CONNECT),
        ("https://proxy.invalid:8443", DeviceRouteKind::Https, messages::HTTPS_CONNECT),
    ] {
        settings.custom.http_proxy = url.into();
        state.select(Some(&a), None);
        state.proxy = Some(Ok(DeviceProxy::resolve(&settings).unwrap()));
        assert_eq!(state.route().unwrap().kind(), DeviceRouteKind::Manual);
        assert_eq!(proxy_switch_value(DeviceRouteKind::Manual), Some(false));
        state.set_proxy_preference(true);
        let route = state.route().unwrap();
        assert_eq!(route.kind(), kind);
        assert_eq!(proxy_switch_value(kind), Some(true));
        assert_eq!(route_description(&route), text(message));
        assert!(state.profile().unwrap().use_proxy);
        state.set_proxy_preference(false);
        assert!(!state.profile().unwrap().use_proxy);
    }
    settings.mode = NetworkProxyMode::Unavailable;
    state.proxy = Some(DeviceProxy::resolve(&settings).map_err(crate::repository_remote::error_text));
    assert!(state.route().is_err());
}

#[test]
fn reconnect_target_is_checked_only_for_the_original_identity_and_path() {
    let mut state = form();
    let saved = device("a");
    state.select(Some(&saved), Some("/known".into()));
    assert_eq!(state.submit_intent(), DeviceIntent::Connect);
    state.connected(saved, 73);
    assert_eq!(state.open_intent(), DeviceIntent::Open { path: "/known".into(), verify_root: true });
    state.root.set_value("/manual");
    state.field_changed(FieldId::DeviceRoot);
    assert_eq!(state.open_intent(), DeviceIntent::Open { path: "/manual".into(), verify_root: false });
    state.back_to_login();
    assert!(state.root.value.is_empty() && state.connection_id().is_none());
    assert_eq!(state.submit_intent(), DeviceIntent::Connect);
}

#[test]
fn device_resources_retranslate_without_reinterpreting_untrusted_labels() {
    ui_i18n::validate(messages::ALL).unwrap();
    let args = [("device", "用户 {device} · A"), ("path", "D:/代码/{path}"), ("name", "主机 {port}"),
        ("host", "host.invalid"), ("username", "dev"), ("port", "22"), ("fingerprint", "SHA256:data"),
        ("rule", "10.0.0.0/8")];
    for message in messages::ALL {
        let encoded = encode(*message, &args);
        for language in [Language::ZhCn, Language::En] {
            assert_eq!(ui_i18n::resolve_in(language, &encoded), ui_i18n::format_in(language, *message, &args));
        }
    }
    for language in [Language::ZhCn, Language::En] {
        assert!(ui_i18n::format_in(language, messages::CONFIRM_REMOVE, &args).contains("用户 {device} · A"));
        assert!(ui_i18n::format_in(language, messages::BROWSE_PATH, &args).contains("D:/代码/{path}"));
    }
    assert!(compact_form(480.0));
    assert!(compact_form(559.0));
    assert!(!compact_form(680.0));
}
