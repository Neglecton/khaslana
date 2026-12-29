use crate::ui_i18n::UiMessage;

pub(super) const ROOT: UiMessage = UiMessage::new(
    "remote_workspace.git.root",
    "无法确认设备端工作树的根目录，请重新打开非裸仓库。",
    "Could not verify the working tree root on the device. Reopen a non-bare repository.",
);
pub(super) const FAILED: UiMessage = UiMessage::new(
    "remote_workspace.git.failed",
    "设备端 Git 命令失败，退出码为 {status}。请刷新并检查设备端仓库状态。",
    "Git on the device exited with status {status}. Refresh and check the repository on the device.",
);
pub(super) const SYNC_FAILED: UiMessage = UiMessage::new(
    "remote_workspace.git.sync_failed",
    "设备端 Git 同步失败，退出码为 {status}。请检查远端地址、分支、网络和设备端的非交互凭据，刷新后确认结果。",
    "Git sync on the device exited with status {status}. Check the remote URL, branch, network, and non-interactive credentials on the device, then refresh to verify the result.",
);
pub(super) const AUTH: UiMessage = UiMessage::new(
    "remote_workspace.git.credentials",
    "设备端 Git 无法访问远端。请在设备上配置可非交互使用的 Git 凭据或 SSH 密钥，并确认仓库权限。",
    "Git on the device could not access the remote. Configure non-interactive Git credentials or an SSH key on the device and verify repository access.",
);
pub(super) const COMMIT_FAILED: UiMessage = UiMessage::new(
    "remote_workspace.git.commit_failed",
    "设备端提交失败，退出码为 {status}。请在设备上检查 Git 的 user.name、user.email、签名和提交钩子设置，再刷新确认。",
    "Git commit on the device exited with status {status}. Check user.name, user.email, signing, and commit hooks on the device, then refresh to verify the result.",
);
pub(super) const IDENTITY: UiMessage = UiMessage::new(
    "remote_workspace.git.identity",
    "请先在设备上为此仓库配置 Git 的 user.name 和 user.email，再提交。",
    "Set Git user.name and user.email for this repository on the device before committing.",
);
pub(super) const REJECTED: UiMessage = UiMessage::new(
    "remote_workspace.git.rejected",
    "远端拒绝了推送。请先获取并检查远端提交，再处理分支差异或检查推送权限。",
    "The remote rejected the push. Fetch and review the remote commits, then reconcile the branches or check push permissions.",
);
pub(super) const SPECIAL: UiMessage = UiMessage::new(
    "remote_workspace.git.special_file",
    "无法确认所选路径是工作树内的普通文件。请在设备上处理符号链接或特殊文件。",
    "Could not verify that the path is a regular file inside the working tree. Handle symlinks and special files on the device.",
);
pub(super) const MALFORMED: UiMessage = UiMessage::new(
    "remote_workspace.git.malformed",
    "设备端 Git 返回的数据不完整或格式无效，请刷新后重试。",
    "Git returned incomplete or invalid data on the device. Refresh and try again.",
);
pub(super) const ENCODING: UiMessage = UiMessage::new(
    "remote_workspace.git.encoding",
    "设备端文件名或引用无法无损转换为 UTF-8，请在设备上处理。",
    "A path or reference cannot be converted to UTF-8 losslessly. Handle it on the device.",
);
pub(super) const PATH: UiMessage = UiMessage::new(
    "remote_workspace.git.path",
    "无法精确定位所选文件，请刷新并重新选择文件。",
    "Could not identify the exact files. Refresh and select the files again.",
);
pub(super) const REMOTE: UiMessage = UiMessage::new(
    "remote_workspace.git.remote",
    "所选远端无效或未配置，请检查设备端仓库的远端设置。",
    "The selected remote is invalid or missing. Check the remote settings on the device.",
);
pub(super) const UNSAFE_TRACKING: UiMessage = UiMessage::new(
    "remote_workspace.git.unsafe_tracking",
    "此远端的跟踪引用可能改写其他分支，请在设备上检查 fetch 映射和符号引用后再推送。",
    "Tracking this remote could update another branch. Check the fetch mappings and symbolic references on the device before pushing.",
);
pub(super) const SUBMODULE: UiMessage = UiMessage::new(
    "remote_workspace.git.submodule",
    "请在设备上暂存子模块的提交变更，然后刷新仓库。",
    "Stage submodule commit changes on the device, then refresh the repository.",
);
pub(super) const STALE: UiMessage = UiMessage::new(
    "remote_workspace.git.stale",
    "设备端仓库、引用、暂存区或工作区已变化，请刷新后重试。",
    "The repository, references, index, or working tree changed on the device. Refresh and try again.",
);
pub(super) const BUSY: UiMessage = UiMessage::new(
    "remote_workspace.git.busy",
    "设备端存在未完成的 Git 操作或索引锁，请先在设备上处理。",
    "Finish the pending Git operation or resolve the index lock on the device first.",
);
pub(super) const DIRTY: UiMessage = UiMessage::new(
    "remote_workspace.git.dirty",
    "请先保存或清理设备端工作区和暂存区的改动，再切换分支或拉取。",
    "Save or clear working tree and index changes on the device before switching branches or pulling.",
);
pub(super) const LOCAL: UiMessage = UiMessage::new(
    "remote_workspace.git.local",
    "此操作需要设备端已有的本地分支，请检查当前分支和目标分支。",
    "This operation requires an existing local branch on the device. Check the current and target branches.",
);
pub(super) const NOT_FF: UiMessage = UiMessage::new(
    "remote_workspace.git.not_fast_forward",
    "已获取远端提交，但分支已分叉，无法快进。请在设备端处理。",
    "The remote commits were fetched, but the branches have diverged. Resolve this on the device.",
);
pub(super) const DIFF_LIMIT: UiMessage = UiMessage::new(
    "remote_workspace.git.diff_limit",
    "设备端差异过大，请在设备上查看该文件。",
    "The diff is too large. View the file on the device.",
);

#[cfg(test)]
pub(super) const ALL: &[UiMessage] = &[
    ROOT,
    FAILED,
    MALFORMED,
    ENCODING,
    PATH,
    REMOTE,
    UNSAFE_TRACKING,
    SUBMODULE,
    STALE,
    BUSY,
    DIRTY,
    LOCAL,
    NOT_FF,
    DIFF_LIMIT,
    AUTH,
    SYNC_FAILED,
    IDENTITY,
    COMMIT_FAILED,
    REJECTED,
    SPECIAL,
];
