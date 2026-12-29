//! 远程设备的路径只由设备解释。本机文件系统、工作流和索引器不能接收远程路径。
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

mod device_proxy;
mod transport;
pub use device_proxy::{DeviceProxy, DeviceRoute, DeviceRouteKind};
pub use transport::SshConnection;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceAuth {
    Password,
    PrivateKey {
        path: PathBuf,
        managed_key_id: Option<String>,
    },
}

/// 这里只存连接参数。密码和密钥口令由独立的 Keyring 条目管理。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceProfile {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: DeviceAuth,
    pub remember: bool,
    /// 仅保存用户主动选择的偏好，排除规则和代理可用性不改写它。
    #[serde(default = "default_use_proxy")]
    pub use_proxy: bool,
}

fn default_use_proxy() -> bool {
    true
}

impl DeviceProfile {
    pub fn same_endpoint(&self, other: &Self) -> bool {
        self.host.eq_ignore_ascii_case(&other.host)
            && self.port == other.port
            && self.username == other.username
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RemoteLocation {
    pub device_id: String,
    pub root: String,
}

impl RemoteLocation {
    pub fn key(&self) -> String {
        // 本地路径不可能含 NUL。分隔设备和工作树，保留设备端的大小写语义。
        format!("\0ssh\0{}\0{}", self.device_id, self.root)
    }

    pub fn name(&self) -> &str {
        self.root
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(&self.root)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WorkspaceLocation {
    Local(PathBuf),
    Remote(RemoteLocation),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSession {
    pub tabs: Vec<WorkspaceLocation>,
    pub active: Option<WorkspaceLocation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryListing {
    pub path: String,
    pub directories: Vec<String>,
}

#[derive(Debug)]
pub struct CommandOutput {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// Git 的退出码与连接错误分开处理。只有前者能表明远端命令已经结束。
pub trait RemoteExecutor: Send + Sync {
    fn git(&self, workdir: &str, args: &[&str], stdin: &[u8]) -> crate::Result<CommandOutput>;

    /// 预览前排除工作树中的链接和特殊文件。无法确认时不将路径作为常规文件读取。
    fn regular_file_size(&self, _workdir: &str, _path: &str) -> crate::Result<Option<u64>> {
        Ok(None)
    }

    /// 按输入顺序逐项返回结果。SSH 实现批量检查，避免每个文件都启动一次远端 shell。
    fn regular_files(&self, workdir: &str, paths: &[&str]) -> crate::Result<Vec<bool>> {
        paths.iter()
            .map(|path| self.regular_file_size(workdir, path).map(|size| size.is_some()))
            .collect()
    }
}

#[cfg(test)]
#[path = "tests/remote_workspace_integration.rs"]
mod integration;
