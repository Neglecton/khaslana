use khaslana::ui_i18n::UiMessage;

pub(crate) const CONNECT_DEVICE: UiMessage = UiMessage::new("workspace.connect_device", "连接远程设备", "Connect to device");
pub(crate) const RECONNECT: UiMessage = UiMessage::new("workspace.reconnect", "重新连接", "Reconnect");
pub(crate) const OFFLINE: UiMessage = UiMessage::new("workspace.offline", "远程设备已断开", "Device disconnected");
pub(crate) const UNSUPPORTED: UiMessage = UiMessage::new("workspace.unsupported", "远程工作区暂不支持此操作", "This action is unavailable in remote workspaces");
pub(crate) const REMOTE: UiMessage = UiMessage::new("workspace.remote", "远程设备", "Remote device");
pub(crate) const LOCATION: UiMessage = UiMessage::new("workspace.location", "{device} · {root}", "{device} · {root}");
pub(crate) const STATUS: UiMessage = UiMessage::new("workspace.status", "{target} · {status}", "{target} · {status}");
pub(crate) const CONFLICT_HELP: UiMessage = UiMessage::new("workspace.conflict", "请在远程设备上完成冲突处理、合并或变基，然后刷新。", "Resolve conflicts or finish the merge or rebase on the device, then refresh.");
pub(crate) const CONNECTING: UiMessage = UiMessage::new("workspace.connecting", "正在连接远程设备…", "Connecting to device…");
pub(crate) const FF_ONLY: UiMessage = UiMessage::new("workspace.ff_only", "仅允许快进拉取。分支分叉时请在设备上处理。", "Pull allows fast-forward updates only. Resolve divergent branches on the device.");
pub(crate) const ROUTE_CHANGED: UiMessage = UiMessage::new("workspace.route_changed", "设备连接线路已变化。请核对当前代理设置后重新点击连接。", "The connection route changed. Check the current proxy settings and select Connect again.");
pub(crate) const REMOVED: UiMessage = UiMessage::new("workspace.removed", "已从 Klado 移除设备", "Device removed from Klado");
pub(crate) const UNKNOWN_DEVICE: UiMessage = UiMessage::new("workspace.unknown_device", "找不到已保存的设备，请重新添加。", "Saved device not found. Add it again.");
pub(crate) const BUSY: UiMessage = UiMessage::new("workspace.busy", "设备上的仓库操作尚未完成，请稍后再试。", "Wait for the repository operation on the device to finish.");
pub(crate) const PASSWORD_REQUIRED: UiMessage = UiMessage::new("workspace.password_required", "请输入设备登录密码。", "Enter the device login password.");
pub(crate) const INVALID: UiMessage = UiMessage::new("workspace.invalid", "请检查设备名称、主机、端口和用户名。", "Check the device name, host, port and username.");
pub(crate) const FAILED: UiMessage = UiMessage::new("workspace.failed", "设备任务异常退出，请刷新并核对仓库状态。", "The device task stopped unexpectedly. Refresh and verify the repository state.");
pub(crate) const DIFF_OPTIONS: UiMessage = UiMessage::new("workspace.diff_options", "差异选项 · {encoding}", "Diff options · {encoding}");
pub(crate) const READING: UiMessage = UiMessage::new("workspace.reading", "正在读取远程仓库", "Reading remote repository");
pub(crate) const WRITING: UiMessage = UiMessage::new("workspace.writing", "正在更新远程仓库 {target}", "Updating remote repository {target}");
pub(crate) const UNCERTAIN: UiMessage = UiMessage::new("workspace.uncertain", "未收到设备确认，操作可能已经生效。请重新连接，核对工作区、提交记录和上游状态后再操作。", "The device did not confirm the result. Reconnect and check changes, history and upstream before trying again.");
pub(crate) const CHECK_RESULT: UiMessage = UiMessage::new("workspace.check_result", "上次操作未收到确认，已重新读取仓库。请核对提交和上游状态。", "The last operation was not confirmed. Repository reloaded. Check history and upstream.");
pub(crate) const RELOAD_FAILED: UiMessage = UiMessage::new("workspace.reload_failed", "操作已完成，但刷新失败。请重新加载仓库。{reason}", "Operation complete, but the refresh failed. Reload the repository. {reason}");
pub(crate) const PUSH_FAILED: UiMessage = UiMessage::new("workspace.push_failed", "提交已完成，推送未成功确认。{reason}", "Commit created. Push was not confirmed. {reason}");
pub(crate) const DIRTY: UiMessage = UiMessage::new("workspace.dirty", "请先在设备上提交或处理所有变更，再切换分支或拉取。", "Commit or clear all changes on the device before switching branches or pulling.");
pub(crate) const BRANCH_CHANGED: UiMessage = UiMessage::new("workspace.branch_changed", "设备上的当前分支已变更，请关闭此窗口并重新选择同步分支。", "The current branch on the device changed. Close this dialog and select the branch again.");
pub(crate) const WORKTREE_CHANGED: UiMessage = UiMessage::new("workspace.worktree_changed", "工作树路径已变更，请重新选择仓库。", "The working tree path changed. Select the repository again.");

#[cfg(test)]
#[path = "tests/remote_workspace_resources.rs"]
mod tests;
