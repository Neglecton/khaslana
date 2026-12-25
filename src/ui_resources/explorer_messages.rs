use khaslana::ui_i18n::UiMessage;

pub const TITLE: UiMessage = UiMessage::new("settings.system.title", "系统集成", "System integration");
pub const DESCRIPTION: UiMessage = UiMessage::new(
    "settings.system.description",
    "设置从 Windows 打开 Klado 的方式。",
    "Choose how to open Klado from Windows.",
);
pub const KEYWORDS: UiMessage = UiMessage::new(
    "settings.system.keywords",
    "系统集成 资源管理器 文件夹 右键菜单 Windows Explorer",
    "System integration File Explorer folder context menu Windows",
);
pub const EXPLORER: UiMessage = UiMessage::new("settings.system.explorer", "文件资源管理器", "File Explorer");
pub const OPEN: UiMessage = UiMessage::new("explorer.open", "在Klado中打开", "Open in Klado");
pub const SWITCH: UiMessage = UiMessage::new(
    "settings.system.context_menu",
    "在右键菜单中显示“在Klado中打开”",
    "Show “Open in Klado” in the context menu",
);
pub const HINT: UiMessage = UiMessage::new(
    "settings.system.context_menu_hint",
    "右键单击文件夹或其中的空白处，用当前这份 Klado 打开。\nWindows 11 请先选择“显示更多选项”。",
    "Right-click a folder or its background to use this copy of Klado.\nOn Windows 11, choose “Show more options” first.",
);
pub const BUSY: UiMessage = UiMessage::new(
    "settings.system.checking",
    "正在同步右键菜单…",
    "Syncing the context menu…",
);
pub const MENU_FAILED: UiMessage = UiMessage::new(
    "settings.system.menu_failed",
    "无法同步资源管理器右键菜单：{error}",
    "Could not sync the File Explorer context menu: {error}",
);
pub const LAUNCH_FAILED: UiMessage = UiMessage::new(
    "explorer.launch_failed",
    "无法启动或唤起 Klado 窗口：{error}",
    "Could not start or activate Klado: {error}",
);
pub const ATTACH_FAILED: UiMessage = UiMessage::new(
    "explorer.attach_failed",
    "此窗口无法接收其他进程的打开请求：{error}",
    "This window cannot receive requests from other processes: {error}",
);
pub const INIT_TITLE: UiMessage = UiMessage::new(
    "explorer.init.title",
    "初始化 Git 仓库？",
    "Initialize a Git repository?",
);
pub const INIT_DESCRIPTION: UiMessage = UiMessage::new(
    "explorer.init.description",
    "此文件夹不属于任何 Git 仓库。要在这里初始化仓库吗？现有文件会保留，不会自动暂存或提交。",
    "This folder is outside any Git repository. Initialize one here? Existing files will be kept. Nothing will be staged or committed.",
);
pub const OBJECT_FORMAT: UiMessage = UiMessage::new("explorer.init.object_format", "对象格式", "Object format");
pub const SHA1: UiMessage = UiMessage::new("explorer.init.sha1", "SHA-1", "SHA-1");
pub const SHA256: UiMessage = UiMessage::new("explorer.init.sha256", "SHA-256（实验性）", "SHA-256 (experimental)");
pub const FORMAT_HINT: UiMessage = UiMessage::new(
    "explorer.init.format_hint",
    "与远端同步时，两端的对象格式必须一致。",
    "Choose the same object format as the remote you plan to use.",
);
pub const INIT: UiMessage = UiMessage::new("explorer.init.confirm", "初始化并打开", "Initialize and open");
pub const OPEN_FAILED: UiMessage = UiMessage::new(
    "explorer.open_failed",
    "无法打开 {path}：{error}",
    "Could not open {path}: {error}",
);
pub const INIT_FAILED: UiMessage = UiMessage::new(
    "explorer.init_failed",
    "无法在 {path} 初始化仓库：{error}",
    "Could not initialize a repository in {path}: {error}",
);

#[cfg(test)]
pub const ALL_MESSAGES: &[UiMessage] = &[
    TITLE,
    DESCRIPTION,
    KEYWORDS,
    EXPLORER,
    OPEN,
    SWITCH,
    HINT,
    BUSY,
    MENU_FAILED,
    LAUNCH_FAILED,
    ATTACH_FAILED,
    INIT_TITLE,
    INIT_DESCRIPTION,
    OBJECT_FORMAT,
    SHA1,
    SHA256,
    FORMAT_HINT,
    INIT,
    OPEN_FAILED,
    INIT_FAILED,
];

#[cfg(test)]
#[path = "../tests/view_resources.rs"]
mod tests;
