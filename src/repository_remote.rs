//! 设备连接按设备复用。仓库状态、提交草稿和请求序号只属于各自的标签。
use crate::*;
use crate::device_dialog::DeviceIntent;
use crate::remote_workspace_resources as messages;
use khaslana::git::remote_workspace::{self as git, RemoteRevision, RemoteSnapshot, WriteAction};
use khaslana::remote_workspace::{
    DeviceAuth, DeviceProfile, DeviceProxy, DeviceRoute, DirectoryListing, RemoteLocation,
    SshConnection,
};
use khaslana::ui_i18n::{UiMessage, encode, encode_with_messages};
use std::sync::atomic::AtomicU64;
use zeroize::Zeroizing;

mod device;
mod operations;

#[cfg(test)]
#[path = "tests/repository_remote.rs"]
mod tests;

pub(crate) fn location_key(location: &WorkspaceLocation) -> String {
    match location {
        WorkspaceLocation::Local(path) => normalize_repo_path(path),
        WorkspaceLocation::Remote(remote) => remote.key(),
    }
}

impl RepoTabState {
    pub(crate) fn location(&self) -> Option<WorkspaceLocation> {
        if let Some(remote) = &self.remote_workspace {
            return Some(WorkspaceLocation::Remote(remote.location.clone()));
        }
        self.repo_path.clone().map(WorkspaceLocation::Local)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RemoteTab {
    pub(crate) location: RemoteLocation,
    revision: Option<RemoteRevision>,
    request: Option<u64>,
    writing: bool,
    uncertain: bool,
    diff_id: u64,
    pending_diff: Option<(String, DiffScope)>,
    files_id: u64,
    history_diff_id: u64,
}

impl RemoteTab {
    fn new(location: RemoteLocation) -> Self {
        Self {
            location,
            revision: None,
            request: None,
            writing: false,
            uncertain: false,
            diff_id: 0,
            pending_diff: None,
            files_id: 0,
            history_diff_id: 0,
        }
    }
}

trait DeviceSession: khaslana::remote_workspace::RemoteExecutor {
    fn is_connected(&self) -> bool;
    fn list(&self, path: &str) -> khaslana::Result<DirectoryListing>;
}

impl DeviceSession for SshConnection {
    fn is_connected(&self) -> bool {
        SshConnection::is_connected(self)
    }

    fn list(&self, path: &str) -> khaslana::Result<DirectoryListing> {
        SshConnection::list(self, path)
    }
}

#[derive(Clone)]
pub(crate) struct Connection {
    id: u64,
    ssh: Arc<dyn DeviceSession>,
    cancel: Arc<AtomicBool>,
    profile: DeviceProfile,
    route: DeviceRoute,
    proxy_generation: u64,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection").field("id", &self.id).finish_non_exhaustive()
    }
}

impl Connection {
    fn usable(&self, generation: u64) -> bool {
        self.proxy_generation == generation && !self.cancel.load(Ordering::Acquire) && self.ssh.is_connected()
    }

    fn matches_login(&self, profile: &DeviceProfile, route: &DeviceRoute) -> bool {
        device::login_unchanged(&self.profile, profile) && self.profile.remember == profile.remember
            && self.profile.use_proxy == profile.use_proxy && &self.route == route
    }
}

#[derive(Clone, Copy)]
struct PendingDevice {
    id: u64,
    previous_connection: Option<u64>,
}

#[derive(Default)]
pub(crate) struct RemoteWorkspaces {
    pub(crate) devices: Vec<DeviceProfile>,
    pub(crate) recent: Vec<(RemoteLocation, i64)>,
    pub(crate) encodings: HashMap<RemoteLocation, DiffEncodingChoice>,
    connections: HashMap<String, Connection>,
    proxy_generation: u64,
    // 弹窗关闭后，已提交的保存或移除仍可能在回传途中。收到结果前保持同设备写入互斥。
    pending: HashMap<String, PendingDevice>,
    dialog_connection: Option<(String, u64)>,
    dialog_task: Option<(u64, Arc<AtomicBool>)>,
    deferred_reply: Option<(u64, Result<device::DeviceReply, String>)>,
    // 不把等待 SSH 的互斥锁带到渲染线程。只串行化每台设备上的整组读写命令。
    queues: HashMap<String, std::sync::Weak<Mutex<()>>>,
}

impl RemoteWorkspaces {
    pub(crate) fn load(storage: &khaslana::AppStorage) -> Self {
        let devices = storage.list_devices().unwrap_or_else(|err| {
            tracing::warn!("读取设备列表失败：{err}");
            Vec::new()
        });
        Self {
            devices,
            recent: Vec::new(),
            encodings: storage.load_remote_diff_encodings().unwrap_or_else(|err| {
                tracing::warn!("读取远程仓库编码偏好失败：{err}");
                HashMap::new()
            }),
            connections: HashMap::new(),
            proxy_generation: 0,
            pending: HashMap::new(),
            dialog_connection: None,
            dialog_task: None,
            deferred_reply: None,
            queues: HashMap::new(),
        }
    }

    fn queue(&mut self, device_id: &str) -> Arc<Mutex<()>> {
        // 新设备首次连接也会分配临时 ID，任务结束后不长期保留互斥锁。
        self.queues.retain(|_, queue| queue.strong_count() > 0);
        if let Some(queue) = self.queues.get(device_id).and_then(std::sync::Weak::upgrade) {
            return queue;
        }
        let queue = Arc::new(Mutex::new(()));
        self.queues.insert(device_id.to_owned(), Arc::downgrade(&queue));
        queue
    }

    fn device(&self, id: &str) -> Option<&DeviceProfile> {
        self.devices.iter().find(|device| device.id == id)
    }
}

impl Drop for RemoteWorkspaces {
    fn drop(&mut self) {
        if let Some((_, flag)) = self.dialog_task.take() {
            flag.store(true, Ordering::Release);
        }
        for connection in self.connections.values() {
            connection.cancel.store(true, Ordering::Release);
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RemoteEvent {
    Device {
        id: u64,
        result: Result<device::DeviceReply, String>,
        disconnected: Option<(String, u64)>,
    },
    Repository(operations::Reply),
}

fn next_request() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn error_text(error: khaslana::GitError) -> String {
    use khaslana::types::domain_ui_resources as domain;
    match error {
        khaslana::GitError::LocalizedCredential(message) => {
            repository_operations::repository_open_error(khaslana::GitError::Localized(message))
        }
        khaslana::GitError::EmptyCommit => encode(domain::EMPTY_COMMIT, &[]),
        khaslana::GitError::EmptyCommitMessage => encode(domain::EMPTY_COMMIT_MESSAGE, &[]),
        other => repository_operations::repository_open_error(other),
    }
}

fn send_remote(tx: &async_channel::Sender<UiEvent>, event: RemoteEvent) {
    send_ui_event(tx, UiEvent::RemoteWorkspace(Box::new(event)));
}

impl RepositoryView {
    pub(crate) fn is_remote_workspace(&self) -> bool {
        self.remote_workspace.is_some()
    }

    pub(crate) fn workspace_ready(&self) -> bool {
        self.repo_path.is_some() || self.remote_workspace.as_ref().is_some_and(|remote| {
            remote.revision.is_some() && self.remote_connection(&remote.location.device_id).is_some()
        })
    }

    pub(crate) fn remote_push_url(&self, remote: &str) -> Option<&str> {
        self.remote_workspace.as_ref()?.revision.as_ref()?.push_url(remote)
    }

    pub(crate) fn pending_remote_diff(&self) -> Option<(String, DiffScope)> {
        self.remote_workspace.as_ref()?.pending_diff.clone()
    }

    pub(crate) fn remote_workspace_offline(&self) -> bool {
        self.is_remote_workspace() && !self.workspace_ready()
    }

    pub(crate) fn device_connected(&self, device_id: &str) -> bool {
        self.remote_connection(device_id).is_some()
    }

    fn remote_connection(&self, device_id: &str) -> Option<&Connection> {
        self.remote_workspaces.connections.get(device_id)
            .filter(|connection| connection.profile.id == device_id
                && connection.usable(self.remote_workspaces.proxy_generation))
    }

    pub(crate) fn remote_workspace_label(&self) -> Option<String> {
        self.remote_workspace.as_ref().map(|remote| self.remote_location_label(&remote.location))
    }

    pub(crate) fn remote_location_label(&self, location: &RemoteLocation) -> String {
        let device = self.remote_workspaces.device(&location.device_id)
            .map_or_else(|| ui_text(messages::REMOTE), |d| d.name.as_str());
        khaslana::ui_i18n::format(messages::LOCATION, &[("device", device), ("root", &location.root)])
    }

    pub(crate) fn remote_unsupported(&mut self) {
        self.last_error = Some(encode(messages::UNSUPPORTED, &[]));
    }

    pub(crate) fn remote_write_in_progress(&self, id: RepoTabId) -> bool {
        self.tab(id).and_then(|tab| tab.remote_workspace.as_ref()).is_some_and(|r| r.writing)
    }

    pub(crate) fn ensure_remote_tab(&mut self, location: RemoteLocation) -> RepoTabId {
        let previous = self.current_tab_main_mode();
        let existing = self.tabs.iter().find(|tab| {
            tab.remote_workspace.as_ref().is_some_and(|r| r.location == location)
        }).map(|tab| tab.id);
        let id = existing.unwrap_or_else(|| {
            let id = RepoTabId(self.next_tab_id);
            self.next_tab_id = self.next_tab_id.wrapping_add(1).max(1);
            let mut tab = RepoTabState::new(id, None, self.fallback_tab.commit_message.empty_sibling());
            tab.remote_workspace = Some(RemoteTab::new(location));
            tab.status = encode(messages::OFFLINE, &[]);
            self.tabs.push(tab);
            id
        });
        self.active_tab = Some(id);
        self.last_active_at = now_epoch_secs();
        self.inherit_main_mode(previous);
        id
    }

    pub(crate) fn reconnect_remote_workspace(&mut self) {
        if let Some(remote) = self.remote_workspace.as_ref() {
            self.open_remote_location(remote.location.clone());
        }
    }

    pub(crate) fn open_remote_location(&mut self, location: RemoteLocation) {
        if self.remote_workspaces.device(&location.device_id).is_none() {
            self.last_error = Some(encode(messages::UNKNOWN_DEVICE, &[]));
            return;
        }
        // 先解析真实线路，等表单确认可以快捷重连后再启动连接。
        self.open_device_dialog(Some(location.device_id), Some(location.root));
    }

    pub(crate) fn can_change_device_proxy(&self) -> bool {
        self.remote_workspaces.dialog_task.is_none() && self.remote_workspaces.pending.is_empty()
            && !self.tabs.iter().any(|tab| tab.remote_workspace.as_ref().is_some_and(|r| r.writing))
    }

    pub(crate) fn prepare_device_proxy_change(&mut self) -> bool {
        // 仅在配置持久化且内存已更新后换代。即使切回同一地址也不能复用此前建立的会话。
        if !self.can_change_device_proxy() { return false; }
        self.remote_workspaces.proxy_generation = self.remote_workspaces.proxy_generation.wrapping_add(1);
        let devices: Vec<_> = self.remote_workspaces.connections.keys().cloned().collect();
        for device in devices {
            self.disconnect_device(&device);
        }
        if self.active_dialog == Some(DialogState::RemoteDevice) {
            self.device_dialog.back_to_login();
            self.refresh_device_proxy(false);
            self.device_dialog.notice = Some(encode(messages::ROUTE_CHANGED, &[]));
            self.request_overlay_focus_restore();
        }
        true
    }

    fn disconnect_device(&mut self, id: &str) {
        if self.remote_workspace.as_ref().is_some_and(|r| r.location.device_id == id) {
            self.change_context_menu = None;
            self.file_path_context_menu = None;
            self.branch_context_menu = None;
            self.remote_context_menu = None;
            self.remote_branch_operation.refreshing = false;
        }
        if let Some(connection) = self.remote_workspaces.connections.remove(id) {
            connection.cancel.store(true, Ordering::Release);
            if self.remote_workspaces.dialog_connection.as_ref().is_some_and(|(_, owned)| *owned == connection.id) {
                self.remote_workspaces.dialog_connection = None;
            }
            if self.device_dialog.connection_id() == Some(connection.id) {
                self.device_dialog.connection_lost();
                self.device_dialog.error = Some(encode(messages::OFFLINE, &[]));
                self.request_overlay_focus_restore();
            }
        }
        for tab in &mut self.tabs {
            let Some(remote) = &mut tab.remote_workspace else { continue };
            if remote.location.device_id != id { continue; }
            remote.uncertain |= remote.writing;
            remote.writing = false;
            remote.revision = None;
            remote.request = None;
            tab.repository_load_id = tab.repository_load_id.wrapping_add(1);
            tab.history_loading = HistoryLoading::default();
            tab.loading = RepositoryLoading::default();
            tab.busy = false;
            tab.operation_blocker = OperationBlocker::None;
            tab.operation_blocker_started = None;
            tab.operation_kind = OperationKind::Local;
            tab.status = encode(messages::OFFLINE, &[]);
            if remote.uncertain { tab.last_error = Some(encode(messages::UNCERTAIN, &[])); }
        }
    }

    pub(crate) fn handle_remote_event(&mut self, event: RemoteEvent, cx: &mut Context<Self>) {
        match event {
            RemoteEvent::Device { id, result, disconnected } => {
                // 目录浏览可能复用仓库连接。即使表单已关闭，也要收尾该连接上的所有标签。
                if let Some((device, connection)) = disconnected
                    && self.remote_workspaces.connections.get(&device).is_some_and(|c| c.id == connection)
                {
                    self.disconnect_device(&device);
                }
                self.finish_device_intent(id, result, cx);
            }
            RemoteEvent::Repository(reply) => self.finish_remote_operation(reply, cx),
        }
    }
}
