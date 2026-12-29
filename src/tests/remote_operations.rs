use super::*;
use khaslana::remote_workspace::CommandOutput;
use std::io::Write;
use std::process::Stdio;
use std::sync::atomic::AtomicUsize;

#[allow(dead_code)]
#[path = "git/cli.rs"]
mod cli;

// 设备的 Git 在测试专用目录内执行，网络协议和宿主 Git 配置均不可用。
#[derive(Default)]
struct TestDevice {
    root: String,
    redirected_from: Option<String>,
    disconnected: AtomicBool,
    deny_listing: bool,
    listings: AtomicUsize,
    pushes: AtomicUsize,
}

impl RemoteExecutor for TestDevice {
    fn git(&self, root: &str, args: &[&str], input: &[u8]) -> khaslana::Result<CommandOutput> {
        if root != self.root && self.redirected_from.as_deref() != Some(root) {
            return Err(khaslana::GitError::Message("invalid path".into()));
        }
        let root = self.root.as_str();
        if args.contains(&"push") {
            self.pushes.fetch_add(1, Ordering::Relaxed);
        }
        let mut child = cli::git_command(std::path::Path::new(root))
            .env("GIT_ALLOW_PROTOCOL", "file")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(input)?;
        let output = child.wait_with_output()?;
        Ok(CommandOutput {
            status: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

impl DeviceSession for TestDevice {
    fn is_connected(&self) -> bool {
        !self.disconnected.load(Ordering::Acquire)
    }

    fn list(&self, _: &str) -> khaslana::Result<DirectoryListing> {
        self.listings.fetch_add(1, Ordering::Relaxed);
        if self.deny_listing {
            return Err(khaslana::GitError::Message("permission denied".into()));
        }
        self.disconnected.store(true, Ordering::Release);
        Err(khaslana::GitError::WorkflowCancelled)
    }
}

fn nas() -> DeviceProfile {
    DeviceProfile {
        id: "nas".into(), name: "nas".into(), host: "test.invalid".into(),
        username: "test".into(), port: 22, auth: DeviceAuth::Password, remember: false, use_proxy: true,
    }
}

fn connect(view: &mut RepositoryView, ssh: Arc<TestDevice>) -> u64 {
    let id = next_request();
    let profile = view.remote_workspaces.device("nas").cloned().unwrap_or_else(nas);
    let route = DeviceProxy::resolve(&view.proxy_settings).unwrap().route(&profile.host, profile.use_proxy).unwrap();
    view.remote_workspaces.connections.insert("nas".into(), Connection {
        id, ssh, cancel: Arc::new(AtomicBool::new(false)), profile, route,
        proxy_generation: view.remote_workspaces.proxy_generation,
    });
    id
}

fn wait_for_reply(view: &RepositoryView) -> RemoteEvent {
    let deadline = Instant::now() + std::time::Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Ok(UiEvent::RemoteWorkspace(event)) = view.rx.try_recv() {
            return *event;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("未收到设备任务结果");
}

#[gpui::test]
fn browsing_disconnect_only_closes_the_reused_connection(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            let profile = nas();
            view.remote_workspaces.devices.push(profile.clone());
            view.ensure_remote_tab(RemoteLocation { device_id: profile.id.clone(), root: "/repo".into() });
            let id = connect(view, Arc::new(TestDevice::default()));
            view.busy = true;
            view.history_loading.commits = true;
            view.active_dialog = Some(DialogState::RemoteDevice);
            view.select_device(Some(&profile.id), None);
            view.device_dialog.connected(profile, id);
            view.submit_device_dialog();
            let event = wait_for_reply(view);
            view.close_dialog();
            view.handle_remote_event(event.clone(), cx);
            assert!(!view.busy && !view.history_loading.commits);
            assert!(view.remote_workspaces.connections.is_empty());
            assert!(view.device_dialog.error.is_none());
            let next = connect(view, Arc::new(TestDevice::default()));
            view.handle_remote_event(event, cx);
            assert_eq!(view.remote_connection("nas").unwrap().id, next);
            assert!(view.can_change_device_proxy());
            assert_eq!(view.remote_connection("nas").unwrap().id, next);
            view.set_proxy_mode(NetworkProxyMode::Custom);
            view.proxy_socks5_url.set_value("socks5://proxy.invalid:1080");
            view.save_network_proxy_settings();
            assert!(view.remote_workspaces.connections.is_empty());
        });
    });
}

fn deliver(view: &mut RepositoryView, cx: &mut Context<RepositoryView>) {
    let event = wait_for_reply(view);
    view.handle_remote_event(event, cx);
}

#[gpui::test]
fn cancel_after_authentication_closes_only_the_new_idle_session(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            let profile = nas();
            view.remote_workspaces.devices.push(profile.clone());
            view.open_device_dialog(Some(profile.id.clone()), None);
            view.device_dialog.secret.set_value("temporary");
            let id = next_request();
            let cancel = Arc::new(AtomicBool::new(false));
            let connection = Connection {
                id, profile, cancel: cancel.clone(), route: view.device_dialog.route().unwrap(),
                proxy_generation: view.remote_workspaces.proxy_generation,
                ssh: Arc::new(TestDevice { deny_listing: true, ..Default::default() }),
            };
            view.device_dialog.busy = true;
            view.remote_workspaces.dialog_task = Some((id, cancel.clone()));
            view.remote_workspaces.pending.insert("nas".into(), PendingDevice { id, previous_connection: None });
            view.finish_device_intent(id, Ok(device::DeviceReply::Connected { connection, replaced_secret: false }), cx);
            assert!(view.device_dialog.secret.value.is_empty());
            assert_eq!(view.device_dialog.connection_id(), Some(id));
            assert!(view.device_dialog.busy && view.device_connected("nas"));
            view.close_dialog();
            assert!(cancel.load(Ordering::Acquire));
            assert!(!view.device_connected("nas"));
            view.open_device_dialog(None, None);
            view.device_dialog.host.set_value("new.invalid");
            deliver(view, cx);
            assert_eq!(view.device_dialog.host.value, "new.invalid");
            assert!(view.device_dialog.error.is_none() && view.device_dialog.listing.is_none());
            assert!(view.can_change_device_proxy());
        });
    });
}

#[gpui::test]
fn connect_persists_before_denied_home_and_manual_open_keeps_the_session(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    cli::cli_init(dir.path(), "sha1");
    cli::git(dir.path(), &["commit", "--allow-empty", "-m", "base"]);
    let root = cli::git(dir.path(), &["rev-parse", "--show-toplevel"]).trim_end().to_owned();
    let ssh = Arc::new(TestDevice { root: root.clone(), deny_listing: true, ..Default::default() });
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            let other = view.ensure_remote_tab(RemoteLocation { device_id: "other".into(), root: "/other".into() });
            let mut saved = nas();
            view.storage.save_device(&saved).unwrap();
            view.remote_workspaces.devices.push(saved.clone());
            let id = connect(view, ssh.clone());
            view.open_device_dialog(Some(saved.id.clone()), None);
            saved.name = "new name".into();
            view.device_dialog.name.set_value(saved.name.clone());
            view.submit_device_dialog();
            let event = wait_for_reply(view);
            assert!(matches!(&event, RemoteEvent::Device { result: Ok(device::DeviceReply::Connected { .. }), .. }));
            assert_eq!(ssh.listings.load(Ordering::Relaxed), 0);
            assert_eq!(view.storage.list_devices().unwrap(), [saved.clone()]);
            view.storage.save_device(&DeviceProfile { id: "other".into(), host: "other.invalid".into(), ..nas() }).unwrap();
            view.handle_remote_event(event, cx);
            assert_eq!(view.device_dialog.connection_id(), Some(id));
            assert!(view.device_dialog.secret.value.is_empty() && view.device_dialog.busy);
            deliver(view, cx);
            assert_eq!(view.device_dialog.error.as_deref(), Some("permission denied"));
            assert_eq!(view.device_dialog.connection_id(), Some(id));
            assert_eq!(ssh.listings.load(Ordering::Relaxed), 1);
            assert!(view.device_field_accepts_input(FieldId::DeviceRoot));
            view.device_dialog.root.set_value("/inaccessible");
            view.submit_focused_field(FieldId::DeviceRoot, cx);
            deliver(view, cx);
            assert_eq!(ssh.listings.load(Ordering::Relaxed), 2);
            view.open_selected_device_root();
            deliver(view, cx);
            assert!(view.device_dialog.error.is_some());
            assert_eq!(view.active_tab_id(), Some(other));
            assert_eq!(view.device_dialog.root.value, "/inaccessible");
            view.device_dialog.root.set_value(root.clone());
            // 模拟当前弹窗新建的连接，确认交给仓库后关闭弹窗不会误断。
            view.remote_workspaces.dialog_connection = Some((saved.id.clone(), id));
            view.open_selected_device_root();
            deliver(view, cx);
            assert!(view.active_dialog.is_none() && view.workspace_ready());
            assert_eq!(view.remote_workspace.as_ref().unwrap().location.root, root);
            assert_eq!(view.remote_connection("nas").unwrap().id, id);
            assert_eq!(ssh.listings.load(Ordering::Relaxed), 2);
        });
    });
}

#[gpui::test]
fn shortcut_checks_original_root_without_browsing_or_switching_on_mismatch(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    cli::cli_init(dir.path(), "sha1");
    cli::git(dir.path(), &["commit", "--allow-empty", "-m", "base"]);
    let root = cli::git(dir.path(), &["rev-parse", "--show-toplevel"]).trim_end().to_owned();
    let ssh = Arc::new(TestDevice { root: root.clone(), redirected_from: Some("/old".into()), ..Default::default() });
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            view.storage.save_device(&nas()).unwrap();
            view.remote_workspaces.devices.push(nas());
            let id = connect(view, ssh.clone());
            let tab = view.ensure_remote_tab(RemoteLocation { device_id: "nas".into(), root: "/old".into() });
            view.reconnect_remote_workspace();
            deliver(view, cx);
            assert!(view.device_dialog.busy);
            deliver(view, cx);
            assert_eq!(khaslana::ui_i18n::message_key(view.device_dialog.error.as_deref().unwrap()).as_deref(),
                Some(messages::WORKTREE_CHANGED.key));
            assert_eq!(view.active_tab_id(), Some(tab));
            assert!(view.remote_workspace_offline());
            assert_eq!(view.device_dialog.root.value, "/old");
            view.close_dialog();
            assert_eq!(view.remote_connection("nas").unwrap().id, id);
            view.open_remote_location(RemoteLocation { device_id: "nas".into(), root: root.clone() });
            deliver(view, cx);
            deliver(view, cx);
            assert!(view.workspace_ready() && view.active_dialog.is_none());
            assert_eq!(view.remote_workspace.as_ref().unwrap().location.root, root);
            assert_eq!(ssh.listings.load(Ordering::Relaxed), 0);
        });
    });
}

#[gpui::test]
fn changed_route_is_presented_before_credentials_or_session_reuse(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            view.remote_workspaces.devices.push(nas());
            view.proxy_settings.mode = NetworkProxyMode::Custom;
            view.proxy_settings.custom.socks5_proxy = "socks5://first.invalid:1080".into();
            let id = connect(view, Arc::new(TestDevice::default()));
            view.open_device_dialog(Some("nas".into()), None);
            let old_route = view.device_dialog.route().unwrap();
            // 模拟展示后系统代理变更。用两份自定义快照，避免读取宿主 Git 配置。
            view.proxy_settings.custom.socks5_proxy = "socks5://second.invalid:1080".into();
            view.submit_device_dialog();
            deliver(view, cx);
            let new_route = view.device_dialog.route().unwrap();
            assert_eq!(old_route.kind(), new_route.kind());
            assert_ne!(old_route, new_route);
            assert_eq!(khaslana::ui_i18n::message_key(view.device_dialog.notice.as_deref().unwrap()).as_deref(),
                Some(messages::ROUTE_CHANGED.key));
            assert!(!view.device_dialog.busy && view.device_dialog.connection_id().is_none());
            assert_eq!(view.remote_connection("nas").unwrap().id, id);
            assert!(view.storage.list_devices().unwrap().is_empty());
        });
    });
}

#[test]
#[ignore = "显式验证系统 Keyring，只使用本次生成的临时设备条目"]
fn remote_device_system_keyring_round_trip() {
    use khaslana::credentials::{delete_device_secret, load_device_secret};

    struct TemporaryEntry(String);
    impl Drop for TemporaryEntry {
        fn drop(&mut self) {
            let _ = delete_device_secret(&self.0);
        }
    }
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).unwrap();
    let id: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    assert!(load_device_secret(&id).unwrap().is_none());
    let _cleanup = TemporaryEntry(id.clone());
    let cx = gpui::TestAppContext::single();
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            let mut profile = DeviceProfile {
                id: id.clone(), name: "Temporary".into(), host: "test.invalid".into(),
                username: "test".into(), port: 22, auth: DeviceAuth::Password, remember: false, use_proxy: true,
            };
            view.storage.save_device(&profile).unwrap();
            view.remote_workspaces.devices.push(profile.clone());
            view.open_device_dialog(Some(id.clone()), None);
            for (secret, remember) in [("测试条目", true), ("updated", true), ("", false), ("test", true)] {
                let previous = profile.clone();
                profile.remember = remember;
                // 直接覆盖认证后调用的原子保存路径，无需向真实设备发送测试口令。
                device::persist(&view.storage, &profile, Some(&previous), secret).unwrap();
                view.remote_workspaces.devices = view.storage.list_devices().unwrap();
                assert_eq!(view.storage.list_devices().unwrap(), [profile.clone()]);
                let stored = load_device_secret(&id).unwrap();
                assert!(stored.as_ref().map(|s| s.as_str()) == remember.then_some(secret));
            }
            let mut invalid = profile.clone();
            invalid.port = 0;
            assert!(device::persist(&view.storage, &invalid, Some(&profile), "rejected").is_err());
            assert_eq!(load_device_secret(&id).unwrap().unwrap().as_str(), "test");
            view.run_device_intent(DeviceIntent::Remove, profile, Zeroizing::default());
            let event = wait_for_reply(view);
            view.handle_remote_event(event, cx);
            assert!(view.storage.list_devices().unwrap().is_empty());
            assert!(load_device_secret(&id).unwrap().is_none());
        });
    });
}

#[gpui::test]
fn changing_encoding_replaces_pending_remote_worktree_and_history_results(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    cli::cli_init(path, "sha1");
    std::fs::write(path.join("note.txt"), b"\xd6\xd0\xce\xc4\n").unwrap();
    cli::git(path, &["add", "note.txt"]);
    cli::git(path, &["commit", "-m", "base"]);
    std::fs::write(path.join("note.txt"), b"\xd6\xd0\xce\xc4 2\n").unwrap();
    cli::git(path, &["add", "note.txt"]);
    let root = path.to_str().unwrap().to_owned();
    let ssh = Arc::new(TestDevice { root: root.clone(), ..Default::default() });
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            view.storage.save_device(&nas()).unwrap();
            connect(view, ssh.clone());
            view.ensure_remote_tab(RemoteLocation { device_id: "nas".into(), root: root.clone() });
            view.apply_remote_snapshot(git::snapshot(ssh.as_ref(), &root).unwrap(), cx);
            view.choose_diff_encoding(DiffEncodingChoice::Utf8);
            view.load_diff("note.txt".into(), DiffScope::Staged);
            view.history_selected_commit = Some(cli::git(path, &["rev-parse", "HEAD"]).trim().into());
            view.select_history_file("note.txt".into());
            let old = [wait_for_reply(view), wait_for_reply(view)];
            view.toggle_encoding_menu(EncodingMenuTarget::Worktree);
            view.choose_diff_encoding(DiffEncodingChoice::Gb18030);
            assert!(view.encoding_menu_target.is_none());
            for event in old { view.handle_remote_event(event, cx); }
            assert!(view.diff.is_none() && view.history_diff.is_none());
            assert!(view.pending_remote_diff().is_some() && view.history_loading.diff);
            for _ in 0..2 {
                let event = wait_for_reply(view);
                view.handle_remote_event(event, cx);
            }
            assert!(view.pending_remote_diff().is_none() && !view.history_loading.diff);
            for diff in [&view.diff, &view.history_diff] {
                let diff = diff.as_ref().unwrap();
                assert_eq!(diff.encoding.requested, DiffEncodingChoice::Gb18030);
                assert!(diff.lines.iter().any(|line| line.content.contains("中文")));
            }
        });
    });
}

#[gpui::test]
fn pending_device_removal_and_writes_exclude_each_other_even_after_cancel(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    cli::cli_init(dir.path(), "sha1");
    cli::git(dir.path(), &["commit", "--allow-empty", "-m", "base"]);
    let root = dir.path().to_str().unwrap().to_owned();
    let ssh = Arc::new(TestDevice { root: root.clone(), ..Default::default() });
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            view.storage.save_device(&nas()).unwrap();
            view.remote_workspaces.devices.push(nas());
            connect(view, ssh.clone());
            view.ensure_remote_tab(RemoteLocation { device_id: "nas".into(), root: root.clone() });
            view.apply_remote_snapshot(git::snapshot(ssh.as_ref(), &root).unwrap(), cx);
            view.open_device_dialog(Some("nas".into()), None);
            view.remote_workspace.as_mut().unwrap().writing = true;
            for intent in [DeviceIntent::Remove, DeviceIntent::Connect, DeviceIntent::Disconnect] {
                view.run_device_intent(intent, nas(), Zeroizing::default());
                assert!(!view.device_dialog.busy && view.device_connected("nas"));
                assert_eq!(khaslana::ui_i18n::message_key(view.device_dialog.error.as_deref().unwrap()).as_deref(),
                    Some(messages::BUSY.key));
            }
            view.remote_workspace.as_mut().unwrap().writing = false;
            view.run_device_intent(DeviceIntent::Remove, nas(), Zeroizing::default());
            assert!(!view.can_change_device_proxy());
            let event = wait_for_reply(view);
            assert!(view.storage.list_devices().unwrap().is_empty());
            view.close_dialog();
            assert!(!view.can_change_device_proxy());
            view.remote_write(WriteAction::Commit("never replay".into()), None, feedback::REFRESHED);
            assert!(!view.busy && !view.remote_workspace.as_ref().unwrap().writing);
            assert_eq!(khaslana::ui_i18n::message_key(view.last_error.as_deref().unwrap()).as_deref(),
                Some(messages::BUSY.key));
            view.handle_remote_event(event.clone(), cx);
            assert!(view.tabs.is_empty() && view.can_change_device_proxy());
            assert!(!view.device_connected("nas") && view.remote_workspaces.devices.is_empty());
            view.remote_workspaces.devices.push(nas());
            let next = connect(view, ssh.clone());
            view.handle_remote_event(event, cx);
            assert_eq!(view.remote_connection("nas").unwrap().id, next);
            assert_eq!(cli::git(dir.path(), &["rev-list", "--count", "HEAD"]).trim(), "1");
        });
    });
}

#[gpui::test]
fn failed_push_commits_once_and_only_clears_the_submitted_draft(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path();
    cli::cli_init(path, "sha1");
    cli::git(path, &["commit", "--allow-empty", "-m", "base"]);
    cli::git(path, &["remote", "add", "origin", "./absent.git"]);
    let root = path.to_str().unwrap().to_owned();
    let ssh = Arc::new(TestDevice { root: root.clone(), ..Default::default() });
    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            connect(view, ssh.clone());
            view.ensure_remote_tab(RemoteLocation { device_id: "nas".into(), root: root.clone() });
            for (i, next_draft) in ["", "new draft"].into_iter().enumerate() {
                let message = format!("revision {i}");
                std::fs::write(path.join("tracked"), &message).unwrap();
                cli::git(path, &["add", "tracked"]);
                view.apply_remote_snapshot(git::snapshot(ssh.as_ref(), &root).unwrap(), cx);
                view.commit_message.set_value(message.clone());
                view.commit_and_push();
                assert!(view.busy);
                assert!(!view.prepare_device_proxy_change());
                if !next_draft.is_empty() { view.commit_message.set_value(next_draft); }
                let event = wait_for_reply(view);
                view.handle_remote_event(event, cx);
                assert!(!view.busy && view.workspace_ready());
                assert_eq!(view.commit_message.value, next_draft);
                let reason = view.last_error.as_deref().unwrap();
                assert_eq!(khaslana::ui_i18n::message_key(reason).as_deref(), Some(messages::PUSH_FAILED.key));
                assert_eq!(ssh.pushes.load(Ordering::Relaxed), i + 1);
                assert_eq!(cli::git(path, &["rev-list", "--count", "HEAD"]).trim(), (i + 2).to_string());
                assert_eq!(cli::git(path, &["log", "-1", "--format=%s"]).trim(), message);
            }
            // 用户打开拉取弹窗后设备切到了另一条本地分支，原分支仍存在也不能确认。
            let kind = RemoteBranchOperationKind::Pull;
            view.open_remote_branch_operation(kind);
            assert_eq!(view.remote_branch_operation.local_branch.as_deref(), Some("main"));
            cli::git(path, &["switch", "-c", "other"]);
            view.apply_remote_snapshot(git::snapshot(ssh.as_ref(), &root).unwrap(), cx);
            view.confirm_remote_branch_operation(kind);
            assert!(!view.busy);
            assert_eq!(view.remote_sync_dialog_blocker(kind), Some(messages::BRANCH_CHANGED));
        });
    });
}

#[test]
fn remote_results_must_match_connection_repository_generation_and_slot() {
    let cx = gpui::TestAppContext::single();
    let field = cx.update(|cx| TextFieldState::new(cx, "提交信息"));
    let location = RemoteLocation { device_id: "nas".into(), root: "/srv/project".into() };
    let mut tab = RepoTabState::new(RepoTabId(9), None, field);
    let mut remote = RemoteTab::new(location.clone());
    remote.request = Some(30);
    remote.diff_id = 10;
    remote.files_id = 11;
    remote.history_diff_id = 12;
    tab.remote_workspace = Some(remote);
    tab.history_load_seq = 20;
    tab.repository_load_id = 4;
    for (slot, id) in [(Slot::Refresh, 30), (Slot::Write, 30), (Slot::Diff, 10), (Slot::Files, 11),
        (Slot::HistoryDiff, 12), (Slot::History, 20)] {
        let request = Request { tab: tab.id, location: location.clone(), connection: 72, generation: 4, id, slot };
        tab.remote_workspace.as_mut().unwrap().writing = matches!(slot, Slot::Write);
        assert!(request.matches(&tab, 72));
        if matches!(slot, Slot::Refresh | Slot::Write) {
            let mut other = request.clone();
            other.slot = if matches!(slot, Slot::Write) { Slot::Refresh } else { Slot::Write };
            assert!(!other.matches(&tab, 72));
        }
        assert!(!request.matches(&tab, 73));
        let mut stale = request.clone();
        stale.generation -= 1;
        assert!(!stale.matches(&tab, 72));
        let mut stale = request.clone();
        stale.id -= 1;
        assert!(!stale.matches(&tab, 72));
        let mut wrong_tab = request.clone();
        wrong_tab.tab = RepoTabId(10);
        assert!(!wrong_tab.matches(&tab, 72));
        let mut wrong_device = request.clone();
        wrong_device.location.device_id = "other".into();
        assert!(!wrong_device.matches(&tab, 72));
        let mut wrong_root = request;
        wrong_root.location.root = "/srv/Project".into();
        assert!(!wrong_root.matches(&tab, 72));
    }
}
