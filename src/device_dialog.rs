//! 远程设备弹窗只持有表单与目录选择。连接、凭据读写和设备任务由 repository_remote 处理。
use std::path::PathBuf;

use gpui::{
    AnyElement, App, Context, Div, FocusHandle, KeyDownEvent, ListSizingBehavior, ScrollHandle,
    ScrollStrategy, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use gpui_kit::component::{Side, menu::{DropdownMenu as _, PopupMenuItem}};
use khaslana::remote_workspace::{
    DeviceAuth, DeviceProfile, DeviceProxy, DeviceRoute, DeviceRouteKind, DirectoryListing,
};
use khaslana::ui_i18n::{self, UiMessage, encode, resolve, text};
use zeroize::{Zeroize, Zeroizing};

use crate::{
    DialogState, FieldId, RepositoryView, ScrollbarMode, TextFieldState,
    device_dialog_resources as messages, scrollable_frame_when, scrollable_uniform_frame,
    ui::{
        components::{
            MenuWidth, SettingsButtonTone, danger_callout, dialog_actions, dialog_panel_size,
            fit_menu, list_row_surface, measure_menu_field, segmented_button, settings_content_button,
            tooltip_text,
        },
        theme::{self, rgb},
    },
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DeviceIntent {
    Connect,
    Browse(String),
    Open { path: String, verify_root: bool },
    Disconnect,
    Remove,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeviceStage {
    Login,
    Repository { connection: u64 },
}

impl FieldId {
    pub(crate) fn is_device_field(self) -> bool {
        matches!(self, Self::DeviceName | Self::DeviceHost | Self::DevicePort | Self::DeviceUsername
            | Self::DeviceSecret | Self::DeviceKeyPath | Self::DeviceRoot)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Login {
    Password,
    File,
    Managed(String),
}

pub(crate) struct DeviceDialogState {
    pub(crate) name: TextFieldState,
    pub(crate) host: TextFieldState,
    pub(crate) port: TextFieldState,
    pub(crate) username: TextFieldState,
    pub(crate) secret: TextFieldState,
    pub(crate) key_path: TextFieldState,
    pub(crate) root: TextFieldState,
    pub(crate) busy: bool,
    pub(crate) error: Option<String>,
    pub(crate) notice: Option<String>,
    pub(crate) listing: Option<DirectoryListing>,
    pub(crate) proxy: Option<Result<DeviceProxy, String>>,
    pub(crate) reconnect_root: Option<String>,
    stage: DeviceStage,
    // 只记手动选择。命中排除等临时直连由 DeviceRoute 决定，不写回偏好。
    use_proxy: bool,
    new_endpoint_proxy: bool,
    saved: Option<DeviceProfile>,
    login: Login,
    remember: bool,
    confirming_remove: bool,
    progress: UiMessage,
    profile_width: MenuWidth,
    key_source_width: MenuWidth,
    form_scroll: ScrollHandle,
    directory_scroll: UniformListScrollHandle,
    directory_focus: FocusHandle,
    directory_index: usize,
}

impl DeviceDialogState {
    pub(crate) fn new(cx: &mut App) -> Self {
        Self {
            name: TextFieldState::localized(cx, messages::NAME_HINT),
            host: TextFieldState::localized(cx, messages::HOST_HINT),
            port: TextFieldState::localized(cx, messages::PORT).with_value("22"),
            username: TextFieldState::localized(cx, messages::USERNAME),
            secret: TextFieldState::localized(cx, messages::PASSWORD_HINT).secret(),
            key_path: TextFieldState::localized(cx, messages::KEY_PATH),
            root: TextFieldState::localized(cx, messages::ROOT_HINT),
            busy: false,
            error: None,
            notice: None,
            listing: None,
            proxy: None,
            reconnect_root: None,
            stage: DeviceStage::Login,
            use_proxy: true,
            new_endpoint_proxy: true,
            saved: None,
            login: Login::Password,
            remember: false,
            confirming_remove: false,
            progress: messages::CONNECTING,
            profile_width: MenuWidth::default(),
            key_source_width: MenuWidth::default(),
            form_scroll: ScrollHandle::new(),
            directory_scroll: UniformListScrollHandle::new(),
            directory_focus: cx.focus_handle().tab_stop(true),
            directory_index: 0,
        }
    }

    pub(crate) fn connection_id(&self) -> Option<u64> {
        match self.stage {
            DeviceStage::Login => None,
            DeviceStage::Repository { connection } => Some(connection),
        }
    }

    pub(crate) fn selected_device(&self) -> Option<&DeviceProfile> {
        self.saved.as_ref().filter(|_| !self.endpoint_changed())
    }

    pub(crate) fn initial_focus(&self) -> FocusHandle {
        if self.connection_id().is_some() {
            self.root.focus.clone()
        } else if self.saved.is_some() && !self.remember {
            self.secret.focus.clone()
        } else {
            self.host.focus.clone()
        }
    }

    fn proxy_preference(&self) -> bool {
        if self.endpoint_changed() { self.new_endpoint_proxy } else { self.use_proxy }
    }

    pub(crate) fn route(&self) -> Result<DeviceRoute, String> {
        match self.proxy.as_ref() {
            Some(Ok(proxy)) => proxy.route(self.host.value.trim(), self.proxy_preference())
                .map_err(crate::repository_remote::error_text),
            Some(Err(error)) => Err(error.clone()),
            None => Err(encode(messages::RESOLVING, &[])),
        }
    }

    fn set_proxy_preference(&mut self, checked: bool) {
        if self.busy || self.confirming_remove || self.stage != DeviceStage::Login
            || !self.route().is_ok_and(|route| proxy_switch_value(route.kind()).is_some()) { return; }
        if self.endpoint_changed() {
            self.new_endpoint_proxy = checked;
        } else {
            self.use_proxy = checked;
        }
        self.error = None;
        self.notice = None;
    }

    pub(crate) fn resolving_proxy(&mut self) {
        self.proxy = None;
        self.progress = messages::RESOLVING;
    }

    pub(crate) fn clear(&mut self) {
        // 整个设备变更时换 uid，拒绝旧宿主的迟到事件，也不能撤销到旧设备的输入。
        self.name = self.name.empty_sibling();
        self.host = self.host.empty_sibling();
        self.port = self.port.empty_sibling().with_value("22");
        self.username = self.username.empty_sibling();
        self.key_path = self.key_path.empty_sibling();
        self.root = self.root.empty_sibling();
        self.login = Login::Password;
        self.remember = false;
        self.saved = None;
        self.proxy = None;
        self.reconnect_root = None;
        self.stage = DeviceStage::Login;
        self.use_proxy = true;
        self.new_endpoint_proxy = true;
        self.confirming_remove = false;
        self.busy = false;
        self.error = None;
        self.notice = None;
        self.listing = None;
        self.progress = messages::CONNECTING;
        self.form_scroll.set_offset(Default::default());
        self.directory_index = 0;
        self.clear_secret();
    }

    fn select(&mut self, device: Option<&DeviceProfile>, root: Option<String>) {
        self.clear();
        let Some(device) = device else { return };
        self.reconnect_root = root;
        self.use_proxy = device.use_proxy;
        self.name.set_value(device.name.clone());
        self.host.set_value(device.host.clone());
        self.port.set_value(device.port.to_string());
        self.username.set_value(device.username.clone());
        self.login = match &device.auth {
            DeviceAuth::Password => Login::Password,
            DeviceAuth::PrivateKey { managed_key_id: Some(id), .. } => Login::Managed(id.clone()),
            DeviceAuth::PrivateKey { path, .. } => {
                self.key_path.set_value(path.to_string_lossy().into_owned());
                Login::File
            }
        };
        self.saved = Some(device.clone());
        self.remember = device.remember;
        self.update_secret_hint();
    }

    fn clear_secret(&mut self) {
        self.secret.value.zeroize();
        self.secret = self.secret.empty_sibling().secret();
        self.update_secret_hint();
    }

    fn can_reuse_secret(&self) -> bool {
        self.remember && self.saved.as_ref().is_some_and(|p| p.remember)
            && !self.endpoint_changed() && self.saved_auth_matches()
    }

    fn update_secret_hint(&mut self) {
        let hint = if self.can_reuse_secret() {
            messages::SAVED_SECRET
        } else if self.login == Login::Password {
            messages::PASSWORD_HINT
        } else {
            messages::PASSPHRASE_HINT
        };
        self.secret.set_placeholder_message(hint);
    }

    fn saved_auth_matches(&self) -> bool {
        match (&self.login, self.saved.as_ref().map(|p| &p.auth)) {
            (Login::Password, Some(DeviceAuth::Password)) => true,
            (Login::Managed(id), Some(DeviceAuth::PrivateKey { managed_key_id: Some(key), .. })) => id == key,
            (Login::File, Some(DeviceAuth::PrivateKey { path, managed_key_id: None })) => {
                path.to_string_lossy() == self.key_path.value
            }
            _ => false,
        }
    }

    fn endpoint_changed(&self) -> bool {
        self.saved.as_ref().is_some_and(|p| {
            !p.host.eq_ignore_ascii_case(self.host.value.trim())
                || p.username != self.username.value.trim()
                || self.port.value.trim().parse::<u16>() != Ok(p.port)
        })
    }

    fn set_login(&mut self, login: Login) {
        if self.login == login || self.busy || self.confirming_remove || self.stage != DeviceStage::Login { return; }
        self.login = login;
        self.key_path = self.key_path.empty_sibling();
        self.field_changed(FieldId::DeviceKeyPath);
    }

    pub(crate) fn field_changed(&mut self, field: FieldId) {
        self.error = None;
        self.notice = None;
        if matches!(field, FieldId::DeviceHost | FieldId::DevicePort | FieldId::DeviceUsername) {
            self.root = self.root.empty_sibling();
            self.reconnect_root = None;
        } else if field == FieldId::DeviceRoot {
            self.reconnect_root = None;
        }
        if matches!(field, FieldId::DeviceHost | FieldId::DevicePort | FieldId::DeviceUsername | FieldId::DeviceKeyPath) {
            // 端点或密钥一旦变动，先前输入的密码或口令不得随表单发往另一个身份。
            self.remember = false;
            self.clear_secret();
        }
    }

    pub(crate) fn connected(&mut self, profile: DeviceProfile, connection: u64) {
        self.stage = DeviceStage::Repository { connection };
        self.name.set_value(profile.name.clone());
        self.use_proxy = profile.use_proxy;
        self.new_endpoint_proxy = true;
        self.saved = Some(profile);
        self.clear_secret();
        self.listing = None;
        let path = self.reconnect_root.clone().unwrap_or_else(|| self.root.value.clone());
        self.root = self.root.empty_sibling().with_value(path);
    }

    pub(crate) fn connection_lost(&mut self) {
        // 异常断线保留同一设备的路径草稿。再次认证后只前往手填目录，不自动打开。
        self.stage = DeviceStage::Login;
        self.listing = None;
        self.notice = None;
    }

    pub(crate) fn back_to_login(&mut self) {
        self.connection_lost();
        self.reconnect_root = None;
        self.root = self.root.empty_sibling();
        self.error = None;
    }

    pub(crate) fn set_listing(&mut self, listing: DirectoryListing) {
        self.reconnect_root = None;
        self.root.set_value(listing.path.clone());
        self.directory_scroll = UniformListScrollHandle::new();
        self.directory_index = 0;
        self.listing = Some(listing);
    }

    pub(crate) fn cancel_remove(&mut self) -> bool {
        std::mem::take(&mut self.confirming_remove)
    }

    fn profile(&self) -> Result<DeviceProfile, UiMessage> {
        let host = self.host.value.trim();
        let username = self.username.value.trim();
        let name = self.name.value.trim();
        let port = self.port.value.trim().parse::<u16>().map_err(|_| messages::INVALID)?;
        if port == 0 || host.is_empty() || username.is_empty()
            || [host, username, name].iter().any(|v| v.chars().any(char::is_control))
        {
            return Err(messages::INVALID);
        }
        let auth = match &self.login {
            Login::Password => DeviceAuth::Password,
            Login::File => {
                if self.key_path.value.trim().is_empty() { return Err(messages::KEY_REQUIRED); }
                DeviceAuth::PrivateKey {
                    path: PathBuf::from(&self.key_path.value),
                    managed_key_id: None,
                }
            }
            // 只传标识。磁盘路径、文件权限和指纹由后台 SshKeyManager 核实。
            Login::Managed(id) => DeviceAuth::PrivateKey {
                path: PathBuf::new(),
                managed_key_id: Some(id.clone()),
            },
        };
        let mut profile = DeviceProfile {
            id: String::new(),
            name: if name.is_empty() { host } else { name }.to_owned(),
            host: host.to_owned(),
            port,
            username: username.to_owned(),
            auth,
            remember: self.remember,
            use_proxy: self.proxy_preference(),
        };
        if let Some(saved) = self.saved.as_ref().filter(|saved| saved.same_endpoint(&profile)) {
            profile.id = saved.id.clone();
        }
        Ok(profile)
    }

    fn submit_intent(&self) -> DeviceIntent {
        match self.stage {
            DeviceStage::Login => DeviceIntent::Connect,
            DeviceStage::Repository { .. } => DeviceIntent::Browse(self.root.value.clone()),
        }
    }

    fn open_intent(&self) -> DeviceIntent {
        DeviceIntent::Open {
            path: self.root.value.clone(),
            verify_root: self.reconnect_root.as_ref() == Some(&self.root.value),
        }
    }

    fn request(&self, intent: &DeviceIntent) -> Result<(DeviceProfile, Zeroizing<String>), UiMessage> {
        let directory = matches!(intent, DeviceIntent::Browse(_) | DeviceIntent::Open { .. });
        if directory != self.connection_id().is_some() { return Err(messages::INVALID); }
        if let DeviceIntent::Browse(path) | DeviceIntent::Open { path, .. } = intent {
            if path.is_empty() && matches!(intent, DeviceIntent::Open { .. }) {
                return Err(messages::PATH_REQUIRED);
            }
            if !path.is_empty() && !absolute_remote_path(path) { return Err(messages::INVALID_PATH); }
        }
        if *intent != DeviceIntent::Connect {
            // 第二步只使用已认证身份，既不重新读取表单口令，也不再次写入凭据。
            let saved = self.selected_device().ok_or(messages::UNKNOWN_DEVICE)?;
            return Ok((saved.clone(), Zeroizing::default()));
        }
        let profile = self.profile()?;
        if matches!(profile.auth, DeviceAuth::Password) && self.secret.value.is_empty() && !self.can_reuse_secret()
            && (profile.remember || profile.id.is_empty() || !self.saved_auth_matches())
        {
            return Err(messages::PASSWORD_REQUIRED);
        }
        Ok((profile, Zeroizing::new(self.secret.value.clone())))
    }
}

impl Drop for DeviceDialogState {
    fn drop(&mut self) {
        self.secret.value.zeroize();
    }
}

impl RepositoryView {
    pub(crate) fn open_device_dialog(&mut self, device_id: Option<String>, root: Option<String>) {
        if self.device_dialog.busy { return; }
        self.close_popups();
        self.last_error = None;
        self.active_dialog = Some(DialogState::RemoteDevice);
        self.select_device(device_id.as_deref(), root);
        self.reload_ssh_keys();
    }

    pub(crate) fn select_device(&mut self, id: Option<&str>, root: Option<String>) {
        if !self.device_form_active() || self.device_dialog.connection_id().is_some() { return; }
        self.release_idle_device_connection();
        let device = id.and_then(|id| self.remote_workspaces.devices.iter().find(|p| p.id == id));
        self.device_dialog.select(device, root);
        if id.is_some() && device.is_none() {
            self.device_dialog.error = Some(encode(messages::UNKNOWN_DEVICE, &[]));
        }
        self.request_overlay_focus_restore();
        self.refresh_device_proxy(self.device_dialog.reconnect_root.is_some());
    }

    fn device_form_active(&self) -> bool {
        self.active_dialog == Some(DialogState::RemoteDevice)
            && !self.device_dialog.busy && !self.device_dialog.confirming_remove
    }

    pub(crate) fn device_field_accepts_input(&self, field: FieldId) -> bool {
        self.device_form_active() && field.is_device_field()
            && (self.device_dialog.connection_id().is_some() == (field == FieldId::DeviceRoot))
            && (field != FieldId::DeviceKeyPath || self.device_dialog.login == Login::File)
    }

    pub(crate) fn submit_device_dialog(&mut self) {
        self.dispatch_device_intent(self.device_dialog.submit_intent());
    }

    pub(crate) fn open_selected_device_root(&mut self) {
        self.dispatch_device_intent(self.device_dialog.open_intent());
    }

    fn dispatch_device_intent(&mut self, intent: DeviceIntent) {
        if self.active_dialog != Some(DialogState::RemoteDevice) || self.device_dialog.busy
            || self.device_dialog.confirming_remove != (intent == DeviceIntent::Remove)
        {
            return;
        }
        self.device_dialog.confirming_remove = false;
        self.device_dialog.notice = None;
        match self.device_dialog.request(&intent) {
            Ok((profile, secret)) => {
                self.device_dialog.progress = match intent {
                    DeviceIntent::Connect | DeviceIntent::Disconnect => messages::CONNECTING,
                    DeviceIntent::Browse(_) => messages::BROWSING,
                    DeviceIntent::Remove => messages::REMOVING,
                    DeviceIntent::Open { .. } => messages::READING,
                };
                self.run_device_intent(intent, profile, secret);
            }
            Err(message) => self.device_dialog.error = Some(encode(message, &[])),
        }
    }
}

fn device_label(profile: &DeviceProfile) -> String {
    ui_i18n::format(messages::ENTRY, &[
        ("name", &profile.name), ("username", &profile.username), ("host", &profile.host),
        ("port", &profile.port.to_string()),
    ])
}

// 临时直连时禁用开关，不覆盖设备手动选择的偏好。
fn proxy_switch_value(kind: DeviceRouteKind) -> Option<bool> {
    match kind {
        DeviceRouteKind::Disabled | DeviceRouteKind::Excluded => None,
        DeviceRouteKind::Manual => Some(false),
        DeviceRouteKind::Http
        | DeviceRouteKind::Https
        | DeviceRouteKind::Socks5
        | DeviceRouteKind::Socks5h => Some(true),
    }
}

fn route_description(route: &DeviceRoute) -> String {
    let message = match route.kind() {
        DeviceRouteKind::Disabled => messages::DIRECT,
        DeviceRouteKind::Excluded => return ui_i18n::format(messages::EXCLUDED,
            &[("rule", route.exclusion().unwrap_or_default())]),
        DeviceRouteKind::Manual => messages::MANUAL,
        DeviceRouteKind::Http => messages::HTTP_CONNECT,
        DeviceRouteKind::Https => messages::HTTPS_CONNECT,
        DeviceRouteKind::Socks5 => messages::SOCKS5,
        DeviceRouteKind::Socks5h => messages::SOCKS5H,
    };
    text(message).to_owned()
}

// 远端与运行 Klado 的本机可能使用不同平台的路径规则。
fn drive_root_len(path: &str) -> Option<usize> {
    let drive = path.strip_prefix('/').unwrap_or(path);
    match drive.as_bytes() {
        [letter, b':', b'/' | b'\\', ..] if letter.is_ascii_alphabetic() => Some(path.len() - drive.len() + 3),
        _ => None,
    }
}

fn absolute_remote_path(path: &str) -> bool {
    !path.contains(['\0', '\r', '\n']) && !path.starts_with("//")
        && (path.starts_with('/') || drive_root_len(path).is_some())
}

fn parent_directory(path: &str) -> Option<&str> {
    if let Some(root_len) = drive_root_len(path) {
        // Windows 的虚拟根目录 / 展示可用盘符。盘符本身返回 /，第一级子目录保留盘符分隔符。
        let trimmed = path.trim_end_matches(['/', '\\']);
        if trimmed.len() < root_len { return Some("/"); }
        let index = trimmed.rfind(['/', '\\'])?;
        return Some(&path[..index.max(root_len)]);
    }
    let (parent, _) = path.trim_end_matches('/').rsplit_once('/')?;
    Some(if parent.is_empty() { "/" } else { parent })
}

fn compact_form(panel_width: f32) -> bool {
    // 为英文的密钥选择、口令开关和输入框分别留出可点击宽度。
    panel_width < 560.0
}

impl DeviceDialogState {
    pub(crate) fn reveal_field(&self, id: FieldId) {
        if self.connection_id().is_some() { return; }
        let extra = usize::from(self.login == Login::File);
        // 与 render_device_form 的直接子行一一对应，Tab 换行时将焦点带回可视区。
        let index = match id {
            FieldId::DeviceHost | FieldId::DevicePort => 0,
            FieldId::DeviceUsername | FieldId::DeviceName => 1,
            FieldId::DeviceKeyPath => 3,
            FieldId::DeviceSecret => 3 + extra,
            _ => return,
        };
        self.form_scroll.scroll_to_item(index);
    }
}

impl RepositoryView {
    pub(crate) fn render_device_dialog(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.device_dialog;
        let (width, height) = dialog_panel_size(window, 680.0, 584.0);
        if state.confirming_remove && let Some(saved) = &state.saved {
            let message = ui_i18n::format(messages::CONFIRM_REMOVE, &[("device", &device_label(saved))]);
            let handle = self.scroll_handle("device-confirm-text");
            let body = div().id("device-confirm-text").flex_1().min_h(px(0.0))
                .overflow_y_scroll().track_scroll(&handle).pr_2().child(danger_callout(message));
            return self.dialog_panel(text(messages::REMOVE), cx)
                .w(width.min(px(500.0))).h(height.min(px(230.0)))
                .child(scrollable_frame_when("device-confirm-text", ScrollbarMode::Vertical,
                    body.into_any_element(), handle, true, cx))
                .child(dialog_actions()
                    .child(self.button(text(messages::CANCEL), true, |this, _, _| this.close_dialog(), cx))
                    .child(self.danger_button(text(messages::REMOVE), !state.busy,
                        |this, _, _| this.dispatch_device_intent(DeviceIntent::Remove), cx)))
                .into_any_element();
        }

        let browsing = state.connection_id().is_some();
        let title = if browsing { messages::BROWSER } else { messages::CONNECT_DEVICE };
        let mut panel = self.dialog_panel(text(title), cx).w(width).h(height).min_h(px(0.0));
        let mut actions = dialog_actions().flex_none().flex_wrap()
            .child(self.button(text(messages::CANCEL), true, |this, _, _| this.close_dialog(), cx));
        if browsing {
            panel = panel.child(self.render_directory_header(cx))
                .child(self.device_path_row(window, cx))
                .child(self.render_directories(window, cx));
            actions = actions.child(self.primary_button(text(messages::OPEN), !state.busy && !state.root.value.is_empty(),
                |this, _, _| this.open_selected_device_root(), cx));
        } else {
            let route = state.route();
            let enabled = !state.busy && route.is_ok();
            panel = panel.child(self.render_device_selector(cx))
                .child(self.render_device_form(compact_form(width.into()), route, window, cx));
            actions = actions.child(self.primary_button(text(messages::CONNECT), enabled,
                |this, _, _| this.submit_device_dialog(), cx));
        }
        panel.children(self.device_feedback(cx)).child(actions).into_any_element()
    }

    fn device_feedback(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = &self.device_dialog;
        if state.busy {
            return Some(div().relative().flex_none().pb_2().text_size(px(theme::TYPE_BODY))
                .text_color(rgb(theme::CONTENT_SECONDARY)).child(text(state.progress))
                .child(crate::bottom_progress_bar(self.progress_phase)).into_any_element());
        }
        let value = state.error.as_deref().or(state.notice.as_deref())?;
        let message = resolve(value);
        let error = state.error.is_some();
        let handle = self.scroll_handle("device-feedback");
        // 远端错误可能有多行，保留完整内容和可滚动区域，操作行不随错误下移到窗外。
        let body = div().id("device-feedback").flex_1().min_h(px(0.0)).min_w(px(0.0))
            .overflow_y_scroll().track_scroll(&handle).pr_2().text_size(px(theme::TYPE_BODY))
            .line_height(px(18.0)).text_color(rgb(theme::CONTENT_SECONDARY))
            .when(error, |row| row.child(danger_callout(message.clone())))
            .when(!error, |row| row.child(message));
        Some(div().flex().flex_col().flex_none().h(px(if error { 56.0 } else { 20.0 }))
            .child(scrollable_frame_when("device-feedback", ScrollbarMode::Vertical,
                body.into_any_element(), handle, true, cx)).into_any_element())
    }

    fn render_device_selector(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.device_dialog;
        let mut items = vec![(None, text(messages::NEW).to_owned())];
        items.extend(self.remote_workspaces.devices.iter().map(|p| (Some(p.id.clone()), device_label(p))));
        let selected = state.saved.as_ref().map(|p| p.id.as_str());
        let picker = self.device_picker("device-profile", messages::SELECT, &state.profile_width,
            items, selected, |this, id| this.select_device(id, None), cx);
        let enabled = !state.busy;
        div().flex().flex_none().items_center().gap_2().min_w(px(0.0))
            .child(picker.flex_1())
            .when(selected.is_some() && !state.endpoint_changed(), |row| row
                .when(selected.is_some_and(|id| self.device_connected(id)), |row| row
                    .child(self.button(text(messages::DISCONNECT), enabled,
                        |this, _, _| this.dispatch_device_intent(DeviceIntent::Disconnect), cx)))
                .child(self.danger_button(text(messages::REMOVE), enabled, |this, _, _| {
                    if this.device_form_active() && this.device_dialog.saved.is_some()
                        && !this.device_dialog.endpoint_changed() {
                        this.device_dialog.confirming_remove = true;
                        this.request_overlay_focus_restore();
                    }
                }, cx)))
    }

    fn device_picker(
        &self,
        id: &'static str,
        hint: UiMessage,
        width: &MenuWidth,
        items: Vec<(Option<String>, String)>,
        selected: Option<&str>,
        choose: fn(&mut Self, Option<&str>),
        cx: &mut Context<Self>,
    ) -> Div {
        let label = items.iter().find(|(value, _)| value.as_deref() == selected)
            .map(|(_, label)| label.clone()).unwrap_or_else(|| text(hint).to_owned());
        let enabled = !self.device_dialog.busy;
        let field = measure_menu_field(div().min_w(px(0.0)).debug_selector(|| id.to_owned()), width.clone());
        let trigger = settings_content_button(id, text(hint), SettingsButtonTone::Secondary, enabled, cx)
            .w_full().min_w(px(0.0)).h(px(34.0)).dropdown_caret(true).tooltip(label.clone())
            .when(enabled, |button| button.bg(rgb(theme::WB_INPUT_SURFACE))
                .border_color(rgb(theme::BORDER_MUTED)).text_color(rgb(theme::CONTENT_PRIMARY)))
            .child(div().flex_1().min_w(px(0.0)).truncate().text_size(px(theme::TYPE_BODY))
                .child(gpui::text!(label)));
        if !enabled { return field.child(trigger); }

        let width = width.clone();
        let selected = selected.map(str::to_owned);
        let entity = cx.entity();
        let uid = self.device_dialog.name.uid;
        field.child(trigger.dropdown_menu(move |menu, window, _| {
            let mut menu = fit_menu(menu, &width, window).check_side(Side::Right)
                .scrollable(true).max_h(px(220.0));
            for (value, label) in &items {
                let value = value.clone();
                let checked = value == selected;
                let option_id = format!("{id}-{uid}-{value:?}");
                let label = gpui::SharedString::from(label.clone());
                // Kit 普通菜单项固定用 text_sm。只替换文字内容，保留菜单的整行交互和键盘导航。
                let item = PopupMenuItem::element(move |_, _| {
                    let tooltip = label.clone();
                    div().id(option_id.clone()).relative().flex_1().min_w(px(0.0))
                        .h(px(theme::ROW_HEIGHT_COMPACT)).text_size(px(theme::TYPE_BODY))
                        .line_height(px(theme::ROW_HEIGHT_COMPACT))
                        .when(checked, |row| row.text_color(rgb(theme::PRIMARY)).font_weight(gpui::FontWeight::MEDIUM))
                        .tooltip(move |_, cx| tooltip_text(tooltip.clone(), cx))
                        // 先给右侧对勾留位，再排版长名称。具名文本让读屏保留完整菜单项名称。
                        .child(div().absolute().inset_0().truncate().child(gpui::text!(label.clone())))
                }).checked(checked);
                menu = menu.item(item.on_click(window.listener_for(&entity, move |this, _, _, cx| {
                    if this.device_form_active() && this.device_dialog.name.uid == uid
                        && this.device_dialog.connection_id().is_none() {
                        choose(this, value.as_deref());
                        cx.notify();
                    }
                })));
            }
            menu
        }))
    }

    fn render_key_selector(&self, cx: &mut Context<Self>) -> Div {
        let mut items = vec![(None, text(messages::KEY_FILE).to_owned())];
        items.extend(self.ssh_ui.keys.iter().map(|key| {
            let label = ui_i18n::format(messages::KEY_ENTRY, &[("name", &key.display_name), ("fingerprint", &key.fingerprint)]);
            (Some(key.id.clone()), label)
        }));
        let selected = match &self.device_dialog.login {
            Login::Managed(id) => Some(id.as_str()),
            _ => None,
        };
        self.device_picker("device-key-source", messages::KEYS, &self.device_dialog.key_source_width,
            items, selected, |this, id| {
                this.device_dialog.set_login(id.map_or(Login::File, |id| Login::Managed(id.to_owned())));
            }, cx)
    }

    fn device_input(&self, field: FieldId, label: UiMessage, window: &Window, cx: &mut Context<Self>) -> Div {
        let input = if self.device_dialog.busy && let Some(host) = self.kit_field(field) {
            host.render(false, true, false)
        } else {
            self.input(field, false, window, cx)
        };
        div().flex().flex_col().min_w(px(0.0)).gap_1()
            .child(div().text_size(px(theme::TYPE_BODY)).text_color(rgb(theme::CONTENT_SECONDARY)).child(text(label)))
            .child(input)
    }

    fn device_path_row(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        div().flex().flex_none().min_w(px(0.0)).items_end().gap_2()
            .child(self.device_input(FieldId::DeviceRoot, messages::ROOT, window, cx).flex_1())
            .child(self.button(text(messages::GO), !self.device_dialog.busy,
                |this, _, _| this.submit_device_dialog(), cx))
    }

    fn device_proxy_row(&self, compact: bool, route: Result<DeviceRoute, String>, cx: &mut Context<Self>) -> Div {
        let state = &self.device_dialog;
        let value = route.as_ref().ok().and_then(|route| proxy_switch_value(route.kind()));
        let checked = value.unwrap_or(false);
        let disabled = state.busy || value.is_none();
        let uid = state.name.uid;
        let label = text(messages::PROXY);
        let switch = self.toggle_switch("device-use-proxy", checked, disabled, move |this, checked, _, _| {
            if this.device_form_active() && this.device_dialog.name.uid == uid {
                this.device_dialog.set_proxy_preference(checked);
            }
        }, cx).label(label).accessibility_label(label);
        let description = match &route {
            Ok(route) => route_description(route),
            Err(reason) => resolve(reason),
        };
        let failed = route.is_err() && !state.busy;
        div().flex().flex_none().gap_2().min_w(px(0.0))
            .when(compact, |row| row.flex_col()).when(!compact, |row| row.items_center())
            .child(div().flex_none().child(switch))
            .child(div().id("device-proxy-description").role(gpui::Role::Label)
                .aria_value(description.clone()).min_w(px(0.0)).when(!compact, |item| item.flex_1())
                .text_size(px(theme::TYPE_BODY)).line_height(px(18.0))
                .text_color(rgb(theme::CONTENT_SECONDARY))
                .when(failed, |item| item.child(danger_callout(description.clone())))
                .when(!failed, |item| item.child(description)))
            .when(failed, |row| row.child(self.button(text(messages::RETRY), true, move |this, _, _| {
                if this.device_form_active() && this.device_dialog.name.uid == uid {
                    this.refresh_device_proxy(false);
                }
            }, cx)))
    }

    fn render_device_form(&self, compact: bool, route: Result<DeviceRoute, String>, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.device_dialog;
        let key = state.login != Login::Password;
        let enabled = !state.busy;
        let authentication = div().flex().flex_none().gap_2().items_center()
            .children([(false, "device-login-password", messages::PASSWORD), (true, "device-login-key", messages::KEY)]
                .into_iter().map(|(private, id, label)| {
                    segmented_button(id.to_owned(), key == private, enabled)
                        .accessibility_label(text(label)).child(text(label))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.device_form_active() && private != (this.device_dialog.login != Login::Password) {
                                this.device_dialog.set_login(if private { Login::File } else { Login::Password });
                                cx.notify();
                            }
                        }))
                }));
        let secret_label = if key { messages::PASSPHRASE } else { messages::PASSWORD };
        let remember = text(if key { messages::REMEMBER_PASSPHRASE } else { messages::REMEMBER_PASSWORD });
        let uid = state.name.uid;
        let switch = self.toggle_switch("device-remember", state.remember, !enabled, move |this, checked, _, _| {
            if this.device_form_active() && this.device_dialog.name.uid == uid && this.device_dialog.connection_id().is_none() {
                this.device_dialog.remember = checked;
                this.device_dialog.update_secret_hint();
                this.device_dialog.error = None;
                this.device_dialog.notice = None;
            }
        }, cx).label(remember).accessibility_label(remember);
        let handle = state.form_scroll.clone();
        let content = div().id("device-form").flex().flex_col().flex_1().gap_3().pr_2()
            .min_w(px(0.0)).min_h(px(0.0)).overflow_y_scroll().track_scroll(&handle)
            .child(div().flex().flex_none().gap_3()
                .child(self.device_input(FieldId::DeviceHost, messages::HOST, window, cx).flex_1())
                .child(self.device_input(FieldId::DevicePort, messages::PORT, window, cx).flex_none().w(px(96.0))))
            .child(div().flex().flex_none().gap_3()
                .child(self.device_input(FieldId::DeviceUsername, messages::USERNAME, window, cx).flex_1())
                .child(self.device_input(FieldId::DeviceName, messages::NAME, window, cx).flex_1()))
            .child(div().flex().flex_none().gap_2().when(compact, |row| row.flex_col())
                .child(authentication)
                .when(key, |row| row.child(div().min_w(px(0.0)).when(!compact, |col| col.flex_1())
                    .child(self.render_key_selector(cx))
                    .when(self.ssh_ui.keys.is_empty(), |col| col.child(div().mt_1()
                        .text_size(px(theme::TYPE_META)).text_color(rgb(theme::CONTENT_SECONDARY))
                        .child(text(messages::EMPTY_KEYS)))))))
            .when(state.login == Login::File, |body| body.child(
                self.device_input(FieldId::DeviceKeyPath, messages::KEY_PATH, window, cx).flex_none()))
            .child(div().flex().flex_none().gap_2().when(compact, |row| row.flex_col())
                .when(!compact, |row| row.items_end())
                .child(self.device_input(FieldId::DeviceSecret, secret_label, window, cx)
                    .when(!compact, |col| col.flex_1()))
                .child(div().flex().flex_none().items_center().h(px(34.0)).child(switch)))
            .child(self.device_proxy_row(compact, route, cx))
            .when(state.endpoint_changed(), |form| form.child(div().flex_none()
                .text_size(px(theme::TYPE_BODY)).line_height(px(18.0)).text_color(rgb(theme::PRIMARY))
                .child(text(messages::ENDPOINT_CHANGED))))
            .child(div().flex_none().text_size(px(theme::TYPE_BODY)).line_height(px(18.0))
                .text_color(rgb(theme::CONTENT_SECONDARY)).child(text(messages::AUTO_SAVE)));
        scrollable_frame_when("device-form", ScrollbarMode::Vertical, content.into_any_element(),
            handle, true, cx).into_any_element()
    }
}

impl RepositoryView {
    fn render_directory_header(&self, cx: &mut Context<Self>) -> Div {
        let state = &self.device_dialog;
        let enabled = !state.busy;
        let device = state.saved.as_ref().map(device_label).unwrap_or_else(|| state.host.value.clone());
        let label = ui_i18n::format(messages::CONNECTED_TO, &[("device", &device)]);
        let current = state.listing.as_ref().map_or(state.root.value.as_str(), |listing| &listing.path);
        let connection = state.connection_id();
        div().flex().flex_none().items_center().gap_2().min_w(px(0.0))
            .child(div().id("device-directory-profile").flex_1().min_w(px(0.0))
                .text_size(px(theme::TYPE_BODY)).text_color(rgb(theme::CONTENT_SECONDARY))
                .truncate().child(label.clone()).tooltip(move |_, cx| tooltip_text(label.clone(), cx)))
            .child(self.button(text(messages::EDIT), enabled, move |this, _, _| {
                if this.device_form_active() && this.device_dialog.connection_id() == connection {
                    this.device_dialog.back_to_login();
                    this.request_overlay_focus_restore();
                    this.refresh_device_proxy(false);
                }
            }, cx))
            .child(self.button(text(messages::HOME), enabled, |this, _, _| {
                this.dispatch_device_intent(DeviceIntent::Browse(String::new()));
            }, cx))
            .when_some(parent_directory(current).map(str::to_owned), |row, parent| {
                row.child(self.button(text(messages::UP), enabled, move |this, _, _| {
                    if this.device_dialog.connection_id() == connection {
                        this.dispatch_device_intent(DeviceIntent::Browse(parent.clone()));
                    }
                }, cx))
            })
    }

    fn render_directories(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.device_dialog;
        let count = state.listing.as_ref().map_or(0, |listing| listing.directories.len());
        let focused = state.directory_focus.is_focused(window) && !state.busy;
        let mut frame = div().id("device-directory-frame").flex().flex_col().flex_1()
            .min_w(px(0.0)).min_h(px(0.0)).rounded(px(theme::RADIUS_SM))
            .bg(rgb(theme::SURFACE_BASE)).border_1()
            .border_color(rgb(if focused { theme::PRIMARY } else { theme::BORDER_MUTED }));
        if count == 0 {
            let hint = if state.listing.is_some() { messages::EMPTY } else { messages::MANUAL_PATH };
            return frame.justify_center().items_center().px_3().text_size(px(theme::TYPE_BODY))
                .text_color(rgb(theme::CONTENT_SECONDARY))
                .when(!state.busy, |frame| frame.child(text(hint))).into_any_element();
        }
        let handle = state.directory_scroll.clone();
        let content = uniform_list("device-directory-list", count,
            cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                range.map(|index| this.directory_row(index, focused, cx)).collect::<Vec<_>>()
            }))
            .track_scroll(&handle).with_sizing_behavior(ListSizingBehavior::Auto)
            .flex_1().min_w(px(0.0)).min_h(px(0.0));
        if !state.busy {
            frame = frame.track_focus(&state.directory_focus)
                .on_key_down(cx.listener(Self::directory_key_down));
        }
        frame.child(scrollable_uniform_frame("device-directory-list", ScrollbarMode::Vertical,
            content.into_any_element(), handle, true, cx)).into_any_element()
    }

    fn directory_row(&self, index: usize, focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.device_dialog;
        let Some(path) = state.listing.as_ref().and_then(|l| l.directories.get(index)).cloned() else {
            return div().h(px(32.0)).into_any_element();
        };
        let title = ui_i18n::format(messages::BROWSE_PATH, &[("path", &path)]);
        let name = path.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(&path).to_owned();
        let selected = focused && index == state.directory_index;
        let uid = state.name.uid;
        // uniform_list 独立布局每一行。外层铺满列表，内边距放在按钮内，让高亮和点击范围一致。
        list_row_surface(format!("device-directory-{uid}-{path}"), selected)
            .flex().flex_none().w_full().min_w(px(0.0)).h(px(32.0)).items_center()
            .child(gpui_kit::base::Button::new(format!("device-browse-{uid}-{path}"))
                .debug_selector(|| format!("device-browse-{index}"))
                // 整个虚拟列表只占一个 Tab 停靠点。
                .focusable(false).disabled(state.busy).accessibility_label(title.clone())
                .tooltip(move |_, cx| tooltip_text(title.clone(), cx))
                .flex().items_center().size_full().min_w(px(0.0)).gap_2()
                .pl_2().pr(px(theme::SPACE_4))
                .when(!state.busy, |button| button.cursor_pointer().active(|style| style.opacity(0.8)))
                .when(state.busy, |button| button.cursor_not_allowed().opacity(0.6))
                .child(crate::toolbar_icon(crate::ToolbarIcon::Open, theme::CONTENT_SECONDARY))
                .child(div().flex_1().min_w(px(0.0)).overflow_hidden().whitespace_nowrap()
                    .text_size(px(theme::TYPE_BODY)).text_color(rgb(theme::CONTENT_PRIMARY)).child(name))
                .child(crate::toolbar_icon(crate::ToolbarIcon::ChevronRight, theme::CONTENT_SECONDARY))
                .on_click(cx.listener(move |this, _, window, cx| {
                    if this.device_form_active() && this.device_dialog.name.uid == uid
                        && this.device_dialog.listing.as_ref().and_then(|l| l.directories.get(index)) == Some(&path) {
                        this.device_dialog.directory_index = index;
                        window.focus(&this.device_dialog.directory_focus, cx);
                        this.dispatch_device_intent(DeviceIntent::Browse(path.clone()));
                        cx.notify();
                    }
                }))).into_any_element()
    }

    fn directory_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.device_form_active() || !self.device_dialog.directory_focus.is_focused(window) { return; }
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.platform || modifiers.alt || modifiers.shift { return; }
        let state = &mut self.device_dialog;
        let Some(listing) = state.listing.as_ref() else { return };
        let count = listing.directories.len();
        if count == 0 { return; }
        let next = match event.keystroke.key.as_str() {
            "up" => Some(state.directory_index.saturating_sub(1)),
            "down" => Some((state.directory_index + 1).min(count - 1)),
            "home" => Some(0),
            "end" => Some(count - 1),
            "enter" | "space" | "right" => None,
            _ => return,
        };
        if let Some(next) = next {
            state.directory_index = next;
            state.directory_scroll.scroll_to_item(next, ScrollStrategy::Nearest);
        } else if let Some(path) = listing.directories.get(state.directory_index).cloned() {
            self.dispatch_device_intent(DeviceIntent::Browse(path));
        }
        cx.stop_propagation();
        cx.notify();
    }
}

#[cfg(test)]
#[path = "tests/device_dialog.rs"]
mod tests;
