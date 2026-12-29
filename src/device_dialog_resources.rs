//! 设备表单的双语文案。目录名、设备名和 SSH 身份始终作为原始数据传入。
use khaslana::ui_i18n::UiMessage;

pub(crate) use crate::remote_workspace_resources::{
    CONNECT_DEVICE, CONNECTING, INVALID, PASSWORD_REQUIRED, READING, UNKNOWN_DEVICE,
};
pub(crate) use crate::ssh_ui_resources::{CANCEL, EMPTY_KEYS, KEYS, PASSPHRASE};

pub(crate) const NEW: UiMessage = UiMessage::new("device_dialog.new", "新设备", "New device");
pub(crate) const SELECT: UiMessage = UiMessage::new("device_dialog.select", "选择已保存的设备或添加设备", "Choose a saved device or add a device");
pub(crate) const ENTRY: UiMessage = UiMessage::new("device_dialog.entry", "{name} · {username}@{host}:{port}", "{name} · {username}@{host}:{port}");
pub(crate) const NAME: UiMessage = UiMessage::new("device_dialog.name", "设备名称", "Device name");
pub(crate) const NAME_HINT: UiMessage = UiMessage::new("device_dialog.name_hint", "留空使用主机名", "Use host name if blank");
pub(crate) const HOST: UiMessage = UiMessage::new("device_dialog.host", "主机", "Host");
pub(crate) const HOST_HINT: UiMessage = UiMessage::new("device_dialog.host_hint", "主机名或 IP 地址", "Host name or IP address");
pub(crate) const PORT: UiMessage = UiMessage::new("device_dialog.port", "端口", "Port");
pub(crate) const USERNAME: UiMessage = UiMessage::new("device_dialog.username", "用户名", "Username");
pub(crate) const PASSWORD: UiMessage = UiMessage::new("device_dialog.password", "密码", "Password");
pub(crate) const PASSWORD_HINT: UiMessage = UiMessage::new("device_dialog.password_hint", "SSH 登录密码", "SSH login password");
pub(crate) const KEY: UiMessage = UiMessage::new("device_dialog.key", "私钥", "Private key");
pub(crate) const KEY_FILE: UiMessage = UiMessage::new("device_dialog.key_file", "本地私钥文件", "Local private key file");
pub(crate) const KEY_PATH: UiMessage = UiMessage::new("device_dialog.key_path", "本地私钥路径", "Local private key path");
pub(crate) const KEY_REQUIRED: UiMessage = UiMessage::new("device_dialog.key_required", "请填写本地私钥路径或选择托管密钥。", "Enter a local private key path or select a managed key.");
pub(crate) const KEY_ENTRY: UiMessage = UiMessage::new("device_dialog.key_entry", "{name} · {fingerprint}", "{name} · {fingerprint}");
pub(crate) const PASSPHRASE_HINT: UiMessage = UiMessage::new("device_dialog.passphrase_hint", "私钥未加密时可留空", "Leave blank for an unencrypted key");
pub(crate) const SAVED_SECRET: UiMessage = UiMessage::new("device_dialog.saved_secret", "留空使用已保存的凭据", "Leave blank to use the saved credential");
pub(crate) const REMEMBER_PASSWORD: UiMessage = UiMessage::new("device_dialog.remember_password", "记住密码", "Remember password");
pub(crate) const REMEMBER_PASSPHRASE: UiMessage = UiMessage::new("device_dialog.remember_passphrase", "记住口令", "Remember passphrase");
pub(crate) const ENDPOINT_CHANGED: UiMessage = UiMessage::new("device_dialog.endpoint_changed", "主机、端口或用户名已变更。连接成功后将另存为新设备。", "The host, port or username changed. Connecting will save a new device.");
pub(crate) const AUTO_SAVE: UiMessage = UiMessage::new("device_dialog.auto_save", "连接成功后自动保存设备信息。只有勾选记住时，密码或口令才会存入系统 Keyring。", "Device settings are saved on connection. Passwords and passphrases are stored in the system keyring only if you choose to remember them.");
pub(crate) const CONNECT: UiMessage = UiMessage::new("device_dialog.connect", "连接", "Connect");
pub(crate) const PROXY: UiMessage = UiMessage::new("device_dialog.proxy", "通过代理连接", "Connect via proxy");
pub(crate) const RESOLVING: UiMessage = UiMessage::new("device_dialog.resolving", "正在检查设备代理设置…", "Checking device proxy settings…");
pub(crate) const RETRY: UiMessage = UiMessage::new("device_dialog.retry", "重新检查", "Check again");
pub(crate) const DIRECT: UiMessage = UiMessage::new("device_dialog.direct", "全局代理已关闭或未配置，将直接连接设备。", "The global proxy is off or not configured. SSH will connect directly.");
pub(crate) const EXCLUDED: UiMessage = UiMessage::new("device_dialog.excluded", "主机命中排除规则“{rule}”，本次直接连接。", "The host matches the exclusion “{rule}”. SSH will connect directly.");
pub(crate) const MANUAL: UiMessage = UiMessage::new("device_dialog.manual", "已为此设备关闭代理，将直接连接。", "The proxy is off for this device. SSH will connect directly.");
pub(crate) const HTTP_CONNECT: UiMessage = UiMessage::new("device_dialog.http_connect", "通过 HTTP 代理的 CONNECT 隧道连接 SSH。", "SSH will use a CONNECT tunnel through the HTTP proxy.");
pub(crate) const HTTPS_CONNECT: UiMessage = UiMessage::new("device_dialog.https_connect", "通过 HTTPS 代理的 CONNECT 隧道连接 SSH。", "SSH will use a CONNECT tunnel through the HTTPS proxy.");
pub(crate) const SOCKS5: UiMessage = UiMessage::new("device_dialog.socks5", "通过 SOCKS5 连接，在本机解析设备域名。", "SSH will use SOCKS5. This computer will resolve the device name.");
pub(crate) const SOCKS5H: UiMessage = UiMessage::new("device_dialog.socks5h", "通过 SOCKS5H 连接，由代理解析设备域名。", "SSH will use SOCKS5H. The proxy will resolve the device name.");
pub(crate) const BROWSING: UiMessage = UiMessage::new("device_dialog.browsing", "正在读取远程目录…", "Reading remote directory…");
pub(crate) const REMOVING: UiMessage = UiMessage::new("device_dialog.removing", "正在移除设备…", "Removing device…");
pub(crate) const DISCONNECT: UiMessage = UiMessage::new("device_dialog.disconnect", "断开连接", "Disconnect");
pub(crate) const REMOVE: UiMessage = UiMessage::new("device_dialog.remove", "移除设备", "Remove device");
pub(crate) const CONFIRM_REMOVE: UiMessage = UiMessage::new("device_dialog.confirm_remove", "从 Klado 移除设备“{device}”？这会删除已保存的连接设置和凭据，远程文件不会被删除。", "Remove “{device}” from Klado? This deletes its saved connection settings and credentials. Files on the device are kept.");
pub(crate) const ROOT: UiMessage = UiMessage::new("device_dialog.root", "远程目录", "Remote directory");
pub(crate) const ROOT_HINT: UiMessage = UiMessage::new("device_dialog.root_hint", "输入绝对路径，留空使用主目录", "Enter an absolute path or leave blank for the home directory");
pub(crate) const INVALID_PATH: UiMessage = UiMessage::new("device_dialog.invalid_path", "请输入远程绝对路径，例如 /home/user 或 D:/projects，或留空浏览主目录。", "Enter an absolute remote path such as /home/user or D:/projects, or leave it blank to browse home.");
pub(crate) const GO: UiMessage = UiMessage::new("device_dialog.go", "前往", "Go");
pub(crate) const BROWSER: UiMessage = UiMessage::new("device_dialog.browser", "选择远程仓库", "Choose a remote repository");
pub(crate) const CONNECTED_TO: UiMessage = UiMessage::new("device_dialog.connected_to", "已连接 · {device}", "Connected · {device}");
pub(crate) const MANUAL_PATH: UiMessage = UiMessage::new("device_dialog.manual_path", "可以直接输入仓库的绝对路径并点击“打开仓库”。", "Enter an absolute path and select Open repository to open it directly.");
pub(crate) const PATH_REQUIRED: UiMessage = UiMessage::new("device_dialog.path_required", "请输入远程仓库的绝对路径。", "Enter the absolute path to the remote repository.");
pub(crate) const BROWSE_PATH: UiMessage = UiMessage::new("device_dialog.browse_path", "浏览 {path}", "Browse {path}");
pub(crate) const EDIT: UiMessage = UiMessage::new("device_dialog.edit", "编辑连接", "Edit connection");
pub(crate) const HOME: UiMessage = UiMessage::new("device_dialog.home", "主目录", "Home");
pub(crate) const UP: UiMessage = UiMessage::new("device_dialog.up", "上一级", "Up");
pub(crate) const EMPTY: UiMessage = UiMessage::new("device_dialog.empty", "当前目录没有子目录", "This directory has no subdirectories");
pub(crate) const OPEN: UiMessage = UiMessage::new("device_dialog.open", "打开仓库", "Open repository");

#[cfg(test)]
pub(crate) const ALL: &[UiMessage] = &[
    NEW, SELECT, ENTRY, NAME, NAME_HINT, HOST, HOST_HINT, PORT, USERNAME, PASSWORD, PASSWORD_HINT,
    KEY, KEY_FILE, KEY_PATH, KEY_REQUIRED, KEY_ENTRY, PASSPHRASE_HINT, SAVED_SECRET,
    REMEMBER_PASSWORD, REMEMBER_PASSPHRASE, ENDPOINT_CHANGED, AUTO_SAVE, CONNECT, PROXY,
    RESOLVING, RETRY, DIRECT, EXCLUDED, MANUAL, HTTP_CONNECT, HTTPS_CONNECT, SOCKS5, SOCKS5H,
    BROWSING, REMOVING, DISCONNECT, REMOVE, CONFIRM_REMOVE, ROOT, ROOT_HINT, INVALID_PATH,
    GO, BROWSER, CONNECTED_TO, MANUAL_PATH, PATH_REQUIRED, BROWSE_PATH, EDIT, HOME, UP, EMPTY, OPEN,
];
