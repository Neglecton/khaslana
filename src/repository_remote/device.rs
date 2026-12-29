use super::*;
use khaslana::credentials::{delete_device_secret, load_device_secret, save_device_secret};

#[derive(Clone, Debug)]
pub(crate) enum DeviceReply {
    Proxy { result: Result<DeviceProxy, String>, reconnect: bool },
    RouteChanged(Result<DeviceProxy, String>),
    Connected { connection: Connection, replaced_secret: bool },
    Removed(String),
    Browsed(u64, DirectoryListing),
    Opened(u64, RemoteLocation, Box<RemoteSnapshot>),
}

struct DeviceRequest {
    id: u64,
    profile: DeviceProfile,
    previous: Option<DeviceProfile>,
    secret: Zeroizing<String>,
    intent: DeviceIntent,
    connection: Option<Connection>,
    route: Option<DeviceRoute>,
    proxy: NetworkProxySettings,
    proxy_generation: u64,
    storage: Arc<khaslana::AppStorage>,
    cancel: Arc<AtomicBool>,
}

fn same_auth(a: &DeviceAuth, b: &DeviceAuth) -> bool {
    match (a, b) {
        (DeviceAuth::PrivateKey { managed_key_id: Some(a), .. },
         DeviceAuth::PrivateKey { managed_key_id: Some(b), .. }) => a == b,
        _ => a == b,
    }
}

pub(super) fn login_unchanged(previous: &DeviceProfile, profile: &DeviceProfile) -> bool {
    previous.id == profile.id && previous.same_endpoint(profile)
        && same_auth(&previous.auth, &profile.auth)
}

// 只在 SSH 认证和 Git 探测都已通过后调用。复用旧密文不产生新的写入。
pub(super) fn persist(
    storage: &khaslana::AppStorage,
    profile: &DeviceProfile,
    previous: Option<&DeviceProfile>,
    secret: &str,
) -> Result<(), String> {
    if previous == Some(profile) && secret.is_empty() { return Ok(()); }
    let save = profile.remember && !secret.is_empty();
    let forget = previous.is_some_and(|p| p.remember && (!profile.remember || !login_unchanged(p, profile)));
    // 单独改名或更新代理偏好不触碰 Keyring，也不让回滚重写未变更的口令。
    if !save && !forget { return storage.save_device(profile).map_err(error_text); }
    let old_secret = if previous.is_some_and(|p| p.remember) {
        load_device_secret(&profile.id).map_err(error_text)?
    } else {
        None
    };
    if save {
        save_device_secret(&profile.id, secret).map_err(error_text)?;
    } else if old_secret.is_some() {
        delete_device_secret(&profile.id).map_err(error_text)?;
    }
    if let Err(error) = storage.save_device(profile) {
        // 两种存储不能共用事务，资料未提交时恢复原先的密文绑定。
        if let Some(old) = old_secret {
            save_device_secret(&profile.id, &old).map_err(error_text)?;
        } else if save {
            delete_device_secret(&profile.id).map_err(error_text)?;
        }
        return Err(error_text(error));
    }
    Ok(())
}

impl DeviceRequest {
    fn check_active(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(encode(messages::OFFLINE, &[]));
        }
        Ok(())
    }

    fn connect(mut self, tx: &Sender<UiEvent>) -> Result<DeviceReply, String> {
        // 排队和点击期间系统代理可能变化。比较完整线路（含地址及认证），不能只比较类型。
        let proxy = match DeviceProxy::resolve(&self.proxy) {
            Ok(proxy) => proxy,
            Err(error) => return Ok(DeviceReply::RouteChanged(Err(error_text(error)))),
        };
        let route = match proxy.route(&self.profile.host, self.profile.use_proxy) {
            Ok(route) if Some(&route) == self.route.as_ref() => route,
            _ => return Ok(DeviceReply::RouteChanged(Ok(proxy))),
        };
        self.check_active()?;
        let mut connection = if let Some(connection) = self.connection.take() {
            if !connection.usable(self.proxy_generation) || !connection.matches_login(&self.profile, &route) {
                return Err(encode(messages::OFFLINE, &[]));
            }
            connection
        } else {
            let mut login = self.profile.clone();
            if let DeviceAuth::PrivateKey { path, managed_key_id: Some(key_id) } = &mut login.auth {
                *path = khaslana::ssh_keys::SshKeyManager::new(self.storage.clone())
                    .private_key_path(key_id).map_err(error_text)?;
            }
            let stored = if self.secret.is_empty() && self.previous.as_ref().is_some_and(|p| {
                login.remember && p.remember && login_unchanged(p, &login)
            }) {
                load_device_secret(&login.id).map_err(error_text)?
            } else { None };
            let secret = stored.as_ref().unwrap_or(&self.secret);
            if matches!(login.auth, DeviceAuth::Password) && secret.is_empty() {
                return Err(encode(messages::PASSWORD_REQUIRED, &[]));
            }
            let trust = repository_ssh_ui::TabHostTrustProvider { tx: tx.clone(), tab_id: None };
            let ssh = SshConnection::connect_with_route(&login, secret, &route, &trust,
                self.cancel.clone(), &self.storage).map_err(error_text)?;
            Connection {
                id: self.id, ssh: Arc::new(ssh), cancel: self.cancel.clone(),
                profile: self.profile.clone(), route, proxy_generation: self.proxy_generation,
            }
        };
        self.check_active()?;
        persist(&self.storage, &self.profile, self.previous.as_ref(), &self.secret)?;
        let replaced_secret = self.profile.remember && !self.secret.is_empty();
        connection.profile = self.profile;
        Ok(DeviceReply::Connected { connection, replaced_secret })
    }

    fn run(self, tx: &Sender<UiEvent>) -> Result<DeviceReply, String> {
        self.check_active()?;
        if matches!(self.intent, DeviceIntent::Remove) {
            let prior = self.previous.as_ref().ok_or_else(|| encode(messages::UNKNOWN_DEVICE, &[]))?;
            let old = if prior.remember { load_device_secret(&prior.id).map_err(error_text)? } else { None };
            self.check_active()?;
            if old.is_some() { delete_device_secret(&prior.id).map_err(error_text)?; }
            if let Err(error) = self.storage.delete_device(&prior.id) {
                if let Some(value) = old { save_device_secret(&prior.id, &value).map_err(error_text)?; }
                return Err(error_text(error));
            }
            return Ok(DeviceReply::Removed(prior.id.clone()));
        }
        if self.intent == DeviceIntent::Connect { return self.connect(tx); }
        // 目录操作只能在指定的现有会话上进行，不能重新登录、改线或再次写入凭据。
        let connection = self.connection.as_ref().filter(|c| c.usable(self.proxy_generation))
            .ok_or_else(|| encode(messages::OFFLINE, &[]))?;
        match &self.intent {
            DeviceIntent::Browse(path) => {
                let listing = connection.ssh.list(path).map_err(error_text)?;
                Ok(DeviceReply::Browsed(connection.id, listing))
            }
            DeviceIntent::Open { path, verify_root } => {
                let root = git::open(connection.ssh.as_ref(), path).map_err(error_text)?;
                if *verify_root && root != *path { return Err(encode(messages::WORKTREE_CHANGED, &[])); }
                self.check_active()?;
                let snapshot = git::snapshot(connection.ssh.as_ref(), &root).map_err(error_text)?;
                let location = RemoteLocation { device_id: self.profile.id.clone(), root };
                Ok(DeviceReply::Opened(connection.id, location, Box::new(snapshot)))
            }
            _ => Err(encode(messages::INVALID, &[])),
        }
    }
}

impl RepositoryView {
    pub(crate) fn refresh_device_proxy(&mut self, reconnect: bool) {
        if self.active_dialog != Some(DialogState::RemoteDevice) || self.device_dialog.busy { return; }
        self.device_dialog.resolving_proxy();
        if self.proxy_settings.mode != NetworkProxyMode::System {
            let result = DeviceProxy::resolve(&self.proxy_settings).map_err(error_text);
            self.finish_device_proxy(result, reconnect);
            return;
        }
        // 只有系统模式需要读取 Git 配置。沿用设备任务代际和确认浮层的暂存逻辑。
        let id = next_request();
        let cancel = Arc::new(AtomicBool::new(false));
        self.remote_workspaces.dialog_task = Some((id, cancel.clone()));
        self.device_dialog.busy = true;
        let settings = self.proxy_settings.clone();
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Remote, move || {
            if cancel.load(Ordering::Acquire) { return; }
            let result = std::panic::catch_unwind(|| DeviceProxy::resolve(&settings).map_err(error_text))
                .unwrap_or_else(|_| Err(encode(messages::FAILED, &[])));
            send_remote(&tx, RemoteEvent::Device {
                id, result: Ok(DeviceReply::Proxy { result, reconnect }), disconnected: None,
            });
        });
    }

    fn finish_device_proxy(&mut self, result: Result<DeviceProxy, String>, reconnect: bool) {
        self.device_dialog.proxy = Some(result);
        if !reconnect || self.device_dialog.reconnect_root.is_none() { return; }
        let Some(profile) = self.device_dialog.selected_device() else { return };
        let Ok(route) = self.device_dialog.route() else { return };
        let connection = self.remote_connection(&profile.id);
        if connection.is_some_and(|c| !c.matches_login(profile, &route)) {
            self.device_dialog.notice = Some(encode(messages::ROUTE_CHANGED, &[]));
            return;
        }
        if connection.is_some() || profile.remember || matches!(profile.auth, DeviceAuth::PrivateKey { .. }) {
            self.submit_device_dialog();
        }
    }

    pub(crate) fn run_device_intent(&mut self, intent: DeviceIntent, mut profile: DeviceProfile, secret: Zeroizing<String>) {
        if self.active_dialog != Some(DialogState::RemoteDevice) || self.device_dialog.busy { return; }
        let mut previous = self.remote_workspaces.device(&profile.id).cloned();
        if previous.is_none() && (!profile.id.is_empty() || intent != DeviceIntent::Connect) {
            self.device_dialog.error = Some(encode(messages::UNKNOWN_DEVICE, &[]));
            return;
        }
        if self.remote_workspaces.pending.contains_key(&profile.id) || self.tabs.iter().any(|tab| {
            tab.remote_workspace.as_ref().is_some_and(|r| r.location.device_id == profile.id && r.writing)
        }) {
            self.device_dialog.error = Some(encode(messages::BUSY, &[]));
            return;
        }
        self.device_dialog.notice = None;
        self.device_dialog.error = None;
        if intent == DeviceIntent::Disconnect {
            self.disconnect_device(&profile.id);
            self.select_device(Some(&profile.id), None);
            self.device_dialog.notice = Some(encode(messages::OFFLINE, &[]));
            return;
        }
        let mut route = None;
        let mut connection = None;
        if intent == DeviceIntent::Connect {
            if profile.port == 0 || [&profile.host, &profile.username, &profile.name].iter()
                .any(|s| s.trim().is_empty() || s.chars().any(char::is_control)) {
                self.device_dialog.error = Some(encode(messages::INVALID, &[]));
                return;
            }
            let selected = match self.device_dialog.route() {
                Ok(route) => route,
                Err(error) => {
                    self.device_dialog.error = Some(error);
                    return;
                }
            };
            if previous.as_ref().is_none_or(|old| !old.same_endpoint(&profile)) {
                let mut id = [0u8; 16];
                if getrandom::fill(&mut id).is_err() {
                    self.device_dialog.error = Some(encode(messages::FAILED, &[]));
                    return;
                }
                profile.id = id.iter().map(|n| format!("{n:02x}")).collect();
                previous = None;
            }
            if secret.is_empty() {
                connection = self.remote_connection(&profile.id).filter(|c| c.matches_login(&profile, &selected)).cloned();
            }
            route = Some(selected);
        } else if matches!(intent, DeviceIntent::Browse(_) | DeviceIntent::Open { .. }) {
            connection = self.remote_connection(&profile.id).filter(|c| {
                Some(c.id) == self.device_dialog.connection_id() && c.profile == profile
            }).cloned();
            if connection.is_none() {
                self.device_dialog.connection_lost();
                self.device_dialog.error = Some(encode(messages::OFFLINE, &[]));
                self.request_overlay_focus_restore();
                return;
            }
        }
        let id = next_request();
        let cancel = Arc::new(AtomicBool::new(false));
        let queue = self.remote_workspaces.queue(&profile.id);
        let previous_connection = self.remote_workspaces.connections.get(&profile.id).map(|c| c.id);
        self.remote_workspaces.pending.insert(profile.id.clone(), PendingDevice { id, previous_connection });
        let request = DeviceRequest {
            id, intent, profile, previous, secret, connection, route, cancel: cancel.clone(),
            storage: self.storage.clone(), proxy: self.proxy_settings.clone(),
            proxy_generation: self.remote_workspaces.proxy_generation,
        };
        self.remote_workspaces.dialog_task = Some((id, cancel));
        self.device_dialog.busy = true;
        let tx = self.tx.clone();
        self.tasks.spawn(TaskKind::Remote, move || {
            let _guard = queue.lock().unwrap_or_else(|p| p.into_inner());
            let reused = request.connection.as_ref().map(|connection| {
                (request.profile.id.clone(), connection.id, connection.ssh.clone())
            });
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| request.run(&tx)))
                .unwrap_or_else(|_| Err(encode(messages::FAILED, &[])));
            let disconnected = reused.and_then(|(device, connection, ssh)| {
                (!ssh.is_connected()).then_some((device, connection))
            });
            send_remote(&tx, RemoteEvent::Device { id, result, disconnected });
        });
    }

    pub(crate) fn release_idle_device_connection(&mut self) {
        let Some((device, id)) = self.remote_workspaces.dialog_connection.take() else { return };
        if self.remote_workspaces.connections.get(&device).is_some_and(|c| c.id == id)
            && !self.tabs.iter().any(|tab| tab.remote_workspace.as_ref().is_some_and(|r| {
                r.location.device_id == device && (r.revision.is_some() || r.request.is_some())
            }))
        {
            self.disconnect_device(&device);
        }
    }

    pub(crate) fn cancel_device_dialog_task(&mut self) {
        if let Some((id, _)) = self.remote_workspaces.deferred_reply.take() {
            self.remote_workspaces.pending.retain(|_, task| task.id != id);
        }
        if let Some((_, cancel)) = self.remote_workspaces.dialog_task.take() {
            cancel.store(true, Ordering::Release);
        }
        self.release_idle_device_connection();
    }

    // 取消可能晚于 SQLite 提交。仅同步本次任务已持久化的设备和关联标签，
    // 不借此激活连接、重开弹窗或覆盖下一次输入。
    fn apply_device_record(&mut self, id: u64, reply: &DeviceReply) -> bool {
        let device = match reply {
            DeviceReply::Connected { connection, .. } => &connection.profile.id,
            DeviceReply::Removed(device) => device,
            _ => return true,
        };
        let Some(task) = self.remote_workspaces.pending.get(device).filter(|task| task.id == id) else { return false };
        if self.remote_workspaces.connections.get(device).is_some_and(|c| Some(c.id) != task.previous_connection) {
            return false;
        }
        if let DeviceReply::Connected { connection, replaced_secret } = reply {
            let profile = &connection.profile;
            if *replaced_secret || self.remote_workspaces.device(device).is_some_and(|old| {
                !login_unchanged(old, profile) || old.use_proxy != profile.use_proxy || old.remember != profile.remember
            }) {
                self.disconnect_device(device);
            }
            if let Some(old) = self.remote_workspaces.devices.iter_mut().find(|p| &p.id == device) {
                *old = profile.clone();
            } else {
                self.remote_workspaces.devices.push(profile.clone());
            }
        } else {
            self.disconnect_device(device);
            self.remote_workspaces.devices.retain(|profile| &profile.id != device);
            self.remote_workspaces.recent.retain(|(loc, _)| &loc.device_id != device);
            self.remote_workspaces.encodings.retain(|loc, _| &loc.device_id != device);
            let closed: Vec<_> = self.tabs.iter().filter(|tab| tab.remote_workspace.as_ref()
                .is_some_and(|remote| &remote.location.device_id == device)).map(|tab| tab.id).collect();
            let restoring = std::mem::replace(&mut self.restoring_session, true);
            for tab_id in closed { self.close_removed_device_tab(tab_id); }
            self.restoring_session = restoring;
            self.save_session();
        }
        true
    }

    fn register_connection(&mut self, request: u64, connection: Connection) {
        let profile = connection.profile.clone();
        let id = connection.id;
        if id == request {
            self.release_idle_device_connection();
            if self.remote_workspaces.connections.contains_key(&profile.id) {
                self.disconnect_device(&profile.id);
            }
            self.remote_workspaces.dialog_connection = Some((profile.id.clone(), id));
        }
        self.remote_workspaces.connections.insert(profile.id.clone(), connection);
        self.device_dialog.connected(profile, id);
    }

    pub(super) fn finish_device_intent(&mut self, id: u64, mut result: Result<DeviceReply, String>, cx: &mut Context<Self>) {
        if self.remote_workspaces.deferred_reply.as_ref().is_some_and(|(current, _)| *current == id) { return; }
        if let Ok(reply) = &result && !self.apply_device_record(id, reply) {
            result = Err(encode(messages::OFFLINE, &[]));
        }
        if self.remote_workspaces.dialog_task.as_ref().is_none_or(|(current, _)| *current != id) {
            self.remote_workspaces.pending.retain(|_, task| task.id != id);
            return;
        }
        // 关闭确认、主机指纹确认会临时覆盖表单。覆盖期间不切换仓库，也不丢弃完成结果。
        if matches!(self.active_dialog, Some(DialogState::ConfirmWindowClose | DialogState::VerifySshHost { .. })) {
            self.remote_workspaces.deferred_reply = Some((id, result));
            return;
        }
        self.present_device_reply(id, result, cx);
    }

    pub(crate) fn resume_device_reply(&mut self, cx: &mut Context<Self>) {
        if self.active_dialog == Some(DialogState::RemoteDevice)
            && let Some((id, result)) = self.remote_workspaces.deferred_reply.take()
            && self.remote_workspaces.dialog_task.as_ref().is_some_and(|(current, _)| *current == id)
        {
            self.present_device_reply(id, result, cx);
            cx.notify();
        }
    }

    fn current_directory_session(&mut self, id: u64) -> bool {
        if self.device_dialog.connection_id() != Some(id) { return false; }
        if self.device_dialog.selected_device().is_some_and(|profile| {
            self.remote_connection(&profile.id).is_some_and(|c| c.id == id && c.profile == *profile)
        }) { return true; }
        self.device_dialog.connection_lost();
        self.device_dialog.error = Some(encode(messages::OFFLINE, &[]));
        self.request_overlay_focus_restore();
        false
    }

    fn present_device_reply(&mut self, id: u64, result: Result<DeviceReply, String>, cx: &mut Context<Self>) {
        self.remote_workspaces.dialog_task = None;
        let pending = self.remote_workspaces.pending.values().find(|task| task.id == id).copied();
        self.remote_workspaces.pending.retain(|_, task| task.id != id);
        self.device_dialog.busy = false;
        if self.active_dialog != Some(DialogState::RemoteDevice) { return; }
        let reply = match result {
            Ok(reply) => reply,
            Err(error) => {
                self.device_dialog.error = Some(error);
                self.request_overlay_focus_restore();
                return;
            }
        };
        match reply {
            DeviceReply::Proxy { result, reconnect } => {
                self.finish_device_proxy(result, reconnect);
                self.request_overlay_focus_restore();
            }
            DeviceReply::RouteChanged(result) => {
                self.device_dialog.proxy = Some(result);
                self.device_dialog.notice = Some(encode(messages::ROUTE_CHANGED, &[]));
                self.request_overlay_focus_restore();
            }
            DeviceReply::Connected { connection, .. } => {
                // 指纹确认、关闭确认期间会话可能失效，尤其不能把断开的复用连接重新注册。
                let current = self.remote_workspaces.connections.get(&connection.profile.id).map(|c| c.id);
                if !connection.usable(self.remote_workspaces.proxy_generation)
                    || current.is_some() && current != pending.and_then(|task| task.previous_connection)
                    || connection.id != id && current != Some(connection.id)
                {
                    self.device_dialog.error = Some(encode(messages::OFFLINE, &[]));
                    return;
                }
                self.register_connection(id, connection);
                self.request_overlay_focus_restore();
                if self.device_dialog.reconnect_root.is_some() {
                    self.open_selected_device_root();
                } else {
                    self.submit_device_dialog();
                }
            }
            DeviceReply::Removed(_) => {
                self.select_device(None, None);
                self.device_dialog.notice = Some(encode(messages::REMOVED, &[]));
            }
            DeviceReply::Browsed(connection, listing) => {
                if !self.current_directory_session(connection) { return; }
                self.device_dialog.set_listing(listing);
                self.request_overlay_focus_restore();
            }
            DeviceReply::Opened(connection, location, snapshot) => {
                if !self.current_directory_session(connection)
                    || !self.device_dialog.selected_device().is_some_and(|p| p.id == location.device_id)
                { return; }
                // 先将会话交给即将打开的仓库，避免 close_dialog 清理本次连接。
                self.remote_workspaces.dialog_connection = None;
                self.close_dialog();
                self.close_popups();
                self.code_selection.clear();
                if let Err(error) = self.storage.upsert_remote_recent(&location) {
                    self.notify_error(error_text(error), cx);
                }
                self.ensure_remote_tab(location);
                self.apply_remote_snapshot(*snapshot, cx);
                self.save_session();
            }
        }
    }
}
