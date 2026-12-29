//! 设备会话只保留已认证的 SSH 连接，每个操作串行借用它并独占一个信道。
#[cfg(test)]
use super::DeviceRouteKind;
use super::{
    CommandOutput, DeviceAuth, DeviceProfile, DeviceProxy, DeviceRoute, DirectoryListing,
    RemoteExecutor,
};
use crate::{
    AppStorage, GitError, Result,
    proxy::NetworkProxySettings,
    ssh_host_trust::{self, HostTrustOperationScope, HostTrustProvider, SshEndpoint},
    ui_i18n::{LocalizedMessage, UiMessage},
};
use ssh2::{ErrorCode, HostKeyType, Session};
use std::{
    io::{self, Read, Write},
    net::TcpStream,
    sync::{
        Arc, Mutex, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

mod commands;
mod directory;
mod tcp;

const STALE_ROUTE: UiMessage = UiMessage::new(
    "remote.ssh.stale_route",
    "设备或代理设置已更改，请重新确认连接。",
    "The device or proxy settings changed. Confirm the connection again.",
);
const CONNECT: UiMessage = UiMessage::new(
    "remote.ssh.connect",
    "无法连接 SSH 设备，请检查主机、端口和网络。",
    "Could not connect to the SSH device. Check the host, port and network.",
);
const HANDSHAKE: UiMessage = UiMessage::new(
    "remote.ssh.handshake",
    "SSH 握手失败，请检查设备的 SSH 服务。",
    "SSH handshake failed. Check the SSH service on the device.",
);
const AUTH: UiMessage = UiMessage::new(
    "remote.ssh.authentication",
    "SSH 认证失败，请检查用户名和凭据。",
    "SSH authentication failed. Check your username and credentials.",
);
const PRIVATE_KEY: UiMessage = UiMessage::new(
    "remote.ssh.private_key",
    "无法读取 SSH 私钥，请检查文件和权限。",
    "Could not read the SSH private key. Check the file and its permissions.",
);
const CANCELLED: UiMessage = UiMessage::new(
    "remote.ssh.cancelled",
    "SSH 连接已取消。",
    "SSH connection cancelled.",
);
const TIMEOUT: UiMessage = UiMessage::new(
    "remote.ssh.timeout",
    "SSH 操作超时。",
    "The SSH operation timed out.",
);
const DISCONNECTED: UiMessage = UiMessage::new(
    "remote.ssh.disconnected",
    "SSH 传输中断，请重新连接设备。",
    "SSH transfer interrupted. Reconnect to the device.",
);
const NO_GIT: UiMessage = UiMessage::new(
    "remote.ssh.no_git",
    "设备上无法运行 Git，请检查安装和 PATH。",
    "Could not run Git on the device. Check its installation and PATH.",
);
const NO_SHELL: UiMessage = UiMessage::new(
    "remote.ssh.no_shell",
    "无法识别设备环境，需要 POSIX sh 或 Windows PowerShell。",
    "Could not identify the device environment. POSIX sh or Windows PowerShell is required.",
);
const PROTOCOL: UiMessage = UiMessage::new(
    "remote.ssh.protocol",
    "未收到完整的远程命令结果，请重新连接设备。",
    "The remote command result was incomplete. Reconnect to the device.",
);
const INVALID_ARGUMENT: UiMessage = UiMessage::new(
    "remote.ssh.invalid_argument",
    "远程路径或 Git 参数无效或过长。",
    "The remote path or Git arguments are invalid or too long.",
);
const LIMIT: UiMessage = UiMessage::new(
    "remote.ssh.limit",
    "远程命令输出过大，请缩小操作范围后重试。",
    "Remote command output is too large. Narrow the scope and try again.",
);
const LIST_FAILED: UiMessage = UiMessage::new(
    "remote.ssh.list_failed",
    "无法列出远程目录，请检查路径和读取权限。",
    "Could not list the remote directory. Check the path and read permissions.",
);

fn error(message: UiMessage) -> GitError {
    GitError::Localized(LocalizedMessage::new(message, &[]))
}

const POLL: Duration = Duration::from_millis(8);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_OUTPUT: usize = 64 * 1024 * 1024;
const MAX_PATH: usize = 32 * 1024;

struct Deadline<'a> {
    end: Instant,
    cancel: &'a AtomicBool,
}

impl<'a> Deadline<'a> {
    fn new(cancel: &'a AtomicBool, timeout: Duration) -> Self {
        Self {
            end: Instant::now() + timeout,
            cancel,
        }
    }

    fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(error(CANCELLED));
        }
        if Instant::now() >= self.end {
            return Err(error(TIMEOUT));
        }
        Ok(())
    }

    // libssh2 的非阻塞调用必须在同一会话上以相同参数继续。所有重试共用绝对截止时间，
    // 避免持续收到少量数据时永远不会超时，也使取消覆盖握手、认证和目录枚举。
    fn retry<T>(
        &self,
        mut operation: impl FnMut() -> std::result::Result<T, ssh2::Error>,
    ) -> Result<std::result::Result<T, ssh2::Error>> {
        loop {
            self.check()?;
            match operation() {
                Err(e) if would_block(&e) => std::thread::sleep(POLL),
                result => return Ok(result),
            }
        }
    }

    fn channel<T>(
        &self,
        operation: impl FnMut() -> std::result::Result<T, ssh2::Error>,
    ) -> Result<T> {
        self.retry(operation)?.map_err(|_| error(DISCONNECTED))
    }
}

fn would_block(e: &ssh2::Error) -> bool {
    e.code() == ErrorCode::Session(libssh2_sys::LIBSSH2_ERROR_EAGAIN)
}

struct SessionHandle {
    ssh: Session,
    socket: Option<TcpStream>,
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        // 非阻塞信道在取消或超限时可能尚未完成 CLOSE。ssh2 的 Drop 不重试 EAGAIN，
        // 先中止套接字使 libssh2 能立即释放残留信道，不等设备响应，也不重发请求。
        if let Some(socket) = &self.socket {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }
}

pub struct SshConnection {
    session: Mutex<Option<SessionHandle>>,
    windows: bool,
    cancel: Arc<AtomicBool>,
}

impl SshConnection {
    pub fn connect(
        device: &DeviceProfile,
        secret: &str,
        proxy: &NetworkProxySettings,
        trust: &dyn HostTrustProvider,
        cancel: Arc<AtomicBool>,
        storage: &AppStorage,
    ) -> Result<Self> {
        if cancel.load(Ordering::Acquire) {
            return Err(error(CANCELLED));
        }
        let route = DeviceProxy::resolve(proxy)?.route(&device.host, device.use_proxy)?;
        Self::connect_with_route(device, secret, &route, trust, cancel, storage)
    }

    /// 调用方须在后台重新核对线路。
    pub fn connect_with_route(
        device: &DeviceProfile,
        secret: &str,
        route: &DeviceRoute,
        trust: &dyn HostTrustProvider,
        cancel: Arc<AtomicBool>,
        storage: &AppStorage,
    ) -> Result<Self> {
        let connect = Deadline::new(&cancel, Duration::from_secs(20));
        connect.check()?;
        let endpoint = endpoint(&device.host, device.port)?;
        if !route.matches(&device.host, device.use_proxy) {
            return Err(error(STALE_ROUTE));
        }
        // 代理只改变底层字节流。信任、密钥固定和 SSH 认证始终针对设备本身。
        let stream = tcp::open(&endpoint, route, &connect)?;
        let mut handle = SessionHandle {
            ssh: Session::new().map_err(|_| error(HANDSHAKE))?,
            socket: Some(stream.try_clone().map_err(|_| error(CONNECT))?),
        };
        let session = &mut handle.ssh;
        session.set_tcp_stream(stream);
        session.set_blocking(false);
        // ssh2 的 SFTP 句柄析构会暂时切回阻塞模式，给错误路径上的清理也设置上限。
        session.set_timeout(500);
        connect
            .retry(|| session.handshake())?
            .map_err(|_| error(HANDSHAKE))?;
        connect.check()?;
        {
            let _scope = HostTrustOperationScope::enter(Some(cancel.clone()));
            let (raw, kind) = session
                .host_key()
                .filter(|(raw, _)| !raw.is_empty())
                .ok_or_else(|| error(ssh_host_trust::MISSING_RAW_KEY))?;
            ssh_host_trust::verify(
                &endpoint,
                host_algorithm(kind)?,
                raw,
                trust,
                Duration::from_secs(120),
                Some(storage),
            )?;
        }
        // 只有信任成功后才读取私钥、发送任何用户认证信息。绝不请求 PTY、代理或端口转发。
        let auth = Deadline::new(&cancel, Duration::from_secs(30));
        auth.check()?;
        authenticate(session, device, secret, &auth)?;
        let probe = Deadline::new(&cancel, Duration::from_secs(30));
        let windows = detect_platform(session, &probe)?;
        probe.check()?;
        Ok(Self {
            session: Mutex::new(Some(handle)),
            windows,
            cancel,
        })
    }

    /// 返回上次 I/O 后的会话状态，不为 UI 查询发送探活命令。
    pub fn is_connected(&self) -> bool {
        !self.cancel.load(Ordering::Acquire)
            && match self.session.try_lock() {
                Ok(session) => session.is_some(),
                Err(TryLockError::WouldBlock) => true,
                Err(TryLockError::Poisoned(_)) => false,
            }
    }

    pub fn is_windows(&self) -> bool {
        self.windows
    }

    pub fn list(&self, path: &str) -> Result<DirectoryListing> {
        let path = directory::normalize(path, self.windows)?;
        self.with_session(|session, deadline| {
            directory::list(session, deadline, self.windows, &path)
        })
    }

    fn with_session<T>(&self, f: impl FnOnce(&Session, &Deadline<'_>) -> Result<T>) -> Result<T> {
        let deadline = Deadline::new(&self.cancel, COMMAND_TIMEOUT);
        let mut guard = loop {
            deadline.check()?;
            match self.session.try_lock() {
                Ok(guard) => break guard,
                Err(TryLockError::WouldBlock) => std::thread::sleep(POLL),
                Err(TryLockError::Poisoned(_)) => return Err(error(DISCONNECTED)),
            }
        };
        let session = guard.as_ref().ok_or_else(|| error(DISCONNECTED))?;
        let result = f(&session.ssh, &deadline);
        // 在途调用被打断时 libssh2 可能仍保存待重试的分包，绝不能复用它或自动重放命令。
        if let Err(e) = &result
            && !e.is_message(LIST_FAILED.key)
            && !e.is_message(INVALID_ARGUMENT.key)
        {
            *guard = None;
        }
        result
    }
}

impl RemoteExecutor for SshConnection {
    fn regular_file_size(&self, workdir: &str, path: &str) -> Result<Option<u64>> {
        let Some(command) = commands::size(self.windows, workdir, path) else {
            return Ok(None);
        };
        self.with_session(|session, deadline| {
            let output = execute(session, deadline, command, 16 * 1024)?;
            Ok(commands::parse_size(&output))
        })
    }

    fn regular_files(&self, workdir: &str, paths: &[&str]) -> Result<Vec<bool>> {
        self.with_session(|session, deadline| {
            let mut flags = Vec::with_capacity(paths.len());
            while flags.len() < paths.len() {
                let remaining = &paths[flags.len()..];
                let (command, count) = commands::file_checks(self.windows, workdir, remaining)?;
                let output = execute(session, deadline, command, 16 * 1024)?;
                flags.extend(commands::parse_checks(&output, count)?);
            }
            Ok(flags)
        })
    }

    fn git(&self, workdir: &str, args: &[&str], stdin: &[u8]) -> Result<CommandOutput> {
        let path = directory::normalize(workdir, self.windows)?;
        let command = commands::git(self.windows, &path, args, stdin)?;
        self.with_session(|session, deadline| {
            let output = execute(session, deadline, command, MAX_OUTPUT)?;
            if self.windows {
                commands::windows_result(output)
            } else {
                Ok(output)
            }
        })
    }
}

fn endpoint(host: &str, port: u16) -> Result<SshEndpoint> {
    let invalid = || error(ssh_host_trust::INVALID_ENDPOINT);
    if port == 0
        || host.is_empty()
        || host.contains(['@', '/', '\\', '?', '#'])
        || host.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid());
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    let authority = if host.contains(['[', ']', ':']) {
        let ip = bare.parse::<std::net::Ipv6Addr>().map_err(|_| invalid())?;
        format!("[{ip}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    SshEndpoint::from_url(&format!("ssh://{authority}/"))?.ok_or_else(invalid)
}

fn host_algorithm(kind: HostKeyType) -> Result<&'static str> {
    match kind {
        HostKeyType::Rsa => Ok("ssh-rsa"),
        HostKeyType::Dss => Ok("ssh-dss"),
        HostKeyType::Ecdsa256 => Ok("ecdsa-sha2-nistp256"),
        HostKeyType::Ecdsa384 => Ok("ecdsa-sha2-nistp384"),
        HostKeyType::Ecdsa521 => Ok("ecdsa-sha2-nistp521"),
        HostKeyType::Ed25519 => Ok("ssh-ed25519"),
        HostKeyType::Unknown => Err(error(ssh_host_trust::MISSING_RAW_KEY)),
    }
}

fn authenticate(
    session: &Session,
    device: &DeviceProfile,
    secret: &str,
    deadline: &Deadline<'_>,
) -> Result<()> {
    let user = &device.username;
    let failed = || GitError::LocalizedCredential(LocalizedMessage::new(AUTH, &[]));
    if user.is_empty() || user.contains('\0') || secret.contains('\0') {
        return Err(failed());
    }
    let result = match &device.auth {
        DeviceAuth::Password => deadline.retry(|| session.userauth_password(user, secret))?,
        DeviceAuth::PrivateKey { path, .. } => {
            // Windows 上 libssh2 的 fopen 不能可靠处理中文路径。由 Rust 有界读取，使用项目已启用
            // OpenSSL 的 libssh2-sys 内存入口，避免额外临时文件或为 ssh2 增加平台 feature。
            const MAX_KEY: usize = 1024 * 1024;
            let metadata = std::fs::metadata(path).map_err(|_| error(PRIVATE_KEY))?;
            if !metadata.is_file() || metadata.len() > MAX_KEY as u64 {
                return Err(error(PRIVATE_KEY));
            }
            let mut key = Zeroizing::new(Vec::with_capacity(metadata.len() as usize + 1));
            let file = std::fs::File::open(path).map_err(|_| error(PRIVATE_KEY))?;
            file.take(MAX_KEY as u64 + 1)
                .read_to_end(&mut key)
                .map_err(|_| error(PRIVATE_KEY))?;
            if key.is_empty() || key.len() > MAX_KEY || key.contains(&0) {
                return Err(error(PRIVATE_KEY));
            }
            let key_len = key.len();
            key.push(0);
            let mut passphrase = Zeroizing::new(Vec::with_capacity(secret.len() + 1));
            passphrase.extend_from_slice(secret.as_bytes());
            passphrase.push(0);
            deadline.retry(|| {
                // 会话锁及三个连续缓冲区覆盖整个调用与重试，用户名及密钥按显式长度读取，口令以 NUL 结束。
                let rc = unsafe {
                    libssh2_sys::libssh2_userauth_publickey_frommemory(
                        &mut *session.raw(),
                        user.as_ptr().cast(),
                        user.len(),
                        std::ptr::null(),
                        0,
                        key.as_ptr().cast(),
                        key_len,
                        passphrase.as_ptr().cast(),
                    )
                };
                if rc == 0 {
                    Ok(())
                } else {
                    Err(ssh2::Error::from_errno(ErrorCode::Session(rc)))
                }
            })?
        }
    };
    deadline.check()?;
    if result.is_err() || !session.authenticated() {
        return Err(failed());
    }
    Ok(())
}

fn detect_platform(session: &Session, deadline: &Deadline<'_>) -> Result<bool> {
    for (windows, marker) in [(false, "KLADO_POSIX"), (true, "KLADO_WINDOWS")] {
        let output = execute(session, deadline, commands::probe(windows), 16 * 1024)?;
        let text = String::from_utf8_lossy(&output.stdout);
        let mut lines = text.lines();
        if lines.next() == Some(marker) {
            if output.status == 0
                && lines
                    .next()
                    .is_some_and(|line| line.starts_with("git version "))
            {
                return Ok(windows);
            }
            return Err(error(NO_GIT));
        }
    }
    Err(error(NO_SHELL))
}

fn execute(
    session: &Session,
    deadline: &Deadline<'_>,
    command: commands::Command<'_>,
    limit: usize,
) -> Result<CommandOutput> {
    execute_with_denial(session, deadline, command, limit, DISCONNECTED)
}

fn execute_with_denial(
    session: &Session,
    deadline: &Deadline<'_>,
    command: commands::Command<'_>,
    limit: usize,
    denied: UiMessage,
) -> Result<CommandOutput> {
    let mut channel = deadline.channel(|| session.channel_session())?;
    if let Err(e) = deadline.retry(|| channel.exec(&command.exec))? {
        // 设备可单独拒绝目录命令。仅在收到明确拒绝且正常关闭该信道后，才允许保留会话。
        if e.code() == ErrorCode::Session(libssh2_sys::LIBSSH2_ERROR_CHANNEL_REQUEST_DENIED) {
            deadline.channel(|| channel.close())?;
            return Err(error(denied));
        }
        return Err(error(DISCONNECTED));
    }
    let mut stderr = channel.stderr();
    let mut out = CommandOutput {
        status: 0,
        stdout: Vec::new(),
        stderr: Vec::new(),
    };
    let mut remaining = limit;
    let mut header = command.header.as_slice();
    let mut input = command.stdin;
    let mut sent_eof = false;
    // 三条流共享 SSH 窗口。交替收发，既不能先写完大补丁，也不能等 stdout 结束才读 stderr。
    loop {
        deadline.check()?;
        let mut progress = drain(&mut channel, &mut out.stdout, &mut remaining)?;
        progress |= drain(&mut stderr, &mut out.stderr, &mut remaining)?;
        if channel.eof() {
            break;
        }
        if !sent_eof {
            let pending = if header.is_empty() {
                &mut input
            } else {
                &mut header
            };
            if pending.is_empty() {
                match channel.send_eof() {
                    Ok(()) => {
                        sent_eof = true;
                        progress = true;
                    }
                    Err(e) if would_block(&e) => {}
                    Err(_) => return Err(error(DISCONNECTED)),
                }
            } else {
                match channel.write(&pending[..pending.len().min(32 * 1024)]) {
                    Ok(n) => {
                        *pending = &pending[n..];
                        progress |= n > 0;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(_) => return Err(error(DISCONNECTED)),
                }
            }
        }
        if !progress {
            std::thread::sleep(POLL);
        }
    }
    deadline.channel(|| channel.wait_close())?;
    deadline.channel(|| channel.close())?;
    if deadline
        .channel(|| channel.exit_signal())?
        .exit_signal
        .is_some()
    {
        return Err(error(PROTOCOL));
    }
    out.status = deadline.channel(|| channel.exit_status())?;
    if out.status == 0 && (!header.is_empty() || !input.is_empty()) {
        return Err(error(PROTOCOL));
    }
    Ok(out)
}

fn drain(reader: &mut impl Read, bytes: &mut Vec<u8>, remaining: &mut usize) -> Result<bool> {
    let mut buffer = [0; 32 * 1024];
    match reader.read(&mut buffer) {
        Ok(n) => {
            *remaining = remaining.checked_sub(n).ok_or_else(|| error(LIMIT))?;
            bytes.extend_from_slice(&buffer[..n]);
            Ok(n != 0)
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(false),
        Err(_) => Err(error(DISCONNECTED)),
    }
}

#[cfg(test)]
pub(super) fn test_probe(windows: bool) -> String {
    commands::probe(windows).exec
}

#[cfg(test)]
pub(super) fn test_size_command(windows: bool, workdir: &str, path: &str) -> (String, Vec<u8>) {
    let command = commands::size(windows, workdir, path).unwrap();
    (command.exec, command.header)
}

#[cfg(test)]
pub(super) fn test_file_checks_command(windows: bool, workdir: &str, paths: &[&str]) -> (String, Vec<u8>) {
    let (command, count) = commands::file_checks(windows, workdir, paths).unwrap();
    assert_eq!(count, paths.len());
    (command.exec, command.header)
}

#[cfg(test)]
pub(super) fn test_command(
    windows: bool,
    path: &str,
    args: Option<&[&str]>,
    stdin: &[u8],
) -> (String, Vec<u8>) {
    let path = directory::normalize(path, windows).unwrap();
    let mut command = match args {
        None => commands::list(windows, &path),
        Some(args) => commands::git(windows, &path, args, stdin).unwrap(),
    };
    command.header.extend_from_slice(command.stdin);
    (command.exec, command.header)
}

#[cfg(test)]
#[path = "../tests/remote_socks.rs"]
mod socks_tests;
#[cfg(test)]
#[path = "../tests/remote_transport.rs"]
mod tests;
