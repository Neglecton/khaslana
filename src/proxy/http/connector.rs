//! 共享隧道负责拨号、代理认证和代理 TLS。ureq 只对原始请求地址建立目标 TLS。
use std::fmt;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::Duration;

use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, RustlsConnector, Transport,
};
use ureq::{Agent, Error};

use crate::proxy::tunnel::{self, Proxy};
use crate::types::{GitError, domain_ui_resources as messages};

type StopCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// 应用请求只使用指定隧道与目标 TLS，环境代理和请求级配置均无法切换线路。
pub(crate) fn proxied_agent(proxy: Arc<Proxy>, config: Config) -> Agent {
    tunnel_agent(Some(proxy), config, None, None, false)
}

pub(crate) fn git_agent(
    proxy: Option<Arc<Proxy>>, config: Config, cancel: Option<Arc<AtomicBool>>,
) -> Agent {
    // Git 的包传输可持续数小时。限制单次读写无进展的时间，不给整个响应体设固定期限。
    let stopped = cancel.map(|flag| Arc::new(move || flag.load(Ordering::Relaxed)) as StopCheck);
    tunnel_agent(proxy, config, stopped, Some(Duration::from_secs(120)), false)
}

pub(super) fn tunnel_agent(
    proxy: Option<Arc<Proxy>>, config: Config, stopped: Option<StopCheck>, idle: Option<Duration>, poll_read: bool,
) -> Agent {
    let read_stop = if cfg!(windows) && poll_read { stopped.clone() } else { None };
    let connector = TunnelConnector { proxy, stopped, idle, read_stop }.chain(RustlsConnector::default());
    Agent::with_parts(config, connector, NoDns)
}

#[derive(Debug)]
struct NoDns;

impl Resolver for NoDns {
    fn resolve(&self, _: &Uri, _: &Config, _: NextTimeout) -> Result<ResolvedSocketAddrs, Error> {
        // 无代理标记的 Git 配置仍会调用 resolve。遵守 Resolver 的非空约定，连接器只读 URI，
        // 不使用此占位地址。SOCKS5 的本地解析与 SOCKS5H 的远端解析都只在隧道层决定。
        let mut addrs = self.empty();
        addrs.push(([0, 0, 0, 0], 0).into());
        Ok(addrs)
    }
}

// 原始错误可能含有远端返回的内容。仅显式取回时交给 Git，不向格式化或错误链暴露。
struct TunnelError {
    cause: GitError,
    phase: ureq::Timeout,
}

impl fmt::Debug for TunnelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("TunnelError") }
}

impl fmt::Display for TunnelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&Error::ConnectionFailed, f)
    }
}

impl std::error::Error for TunnelError {}

pub(super) fn tunnel_error(cause: GitError, phase: ureq::Timeout) -> Error {
    let kind = match &cause {
        GitError::Io(error) => error.kind(),
        _ if cause.is_message(messages::PROXY_TIMEOUT.key) => io::ErrorKind::TimedOut,
        _ if cause.is_message(messages::PROXY_AUTH.key) => io::ErrorKind::PermissionDenied,
        _ => io::ErrorKind::Other,
    };
    Error::Io(io::Error::new(kind, TunnelError { cause, phase }))
}

pub(super) fn tunnel_timeout(error: &Error) -> Option<ureq::Timeout> {
    let Error::Io(error) = error else { return None; };
    let tunnel = error.get_ref()?.downcast_ref::<TunnelError>()?;
    (error.kind() == io::ErrorKind::TimedOut).then_some(tunnel.phase)
}

/// 隧道建立失败时返回原始 GitError，其他 ureq 错误原样交还调用方。
pub(crate) fn into_tunnel_error(error: Error) -> Result<GitError, Error> {
    match error {
        Error::Io(error) => error.downcast::<TunnelError>().map(|e| e.cause).map_err(Error::Io),
        other => Err(other),
    }
}

struct TunnelConnector {
    proxy: Option<Arc<Proxy>>,
    stopped: Option<StopCheck>,
    read_stop: Option<StopCheck>,
    idle: Option<Duration>,
}

impl fmt::Debug for TunnelConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("TunnelConnector") }
}

impl Connector for TunnelConnector {
    type Out = TunnelTransport;

    fn connect(&self, details: &ConnectionDetails, _: Option<()>) -> Result<Option<Self::Out>, Error> {
        let uri = details.uri;
        let default_port = match uri.scheme_str() {
            Some("http") => 80,
            Some("https") => 443,
            _ => return Err(Error::BadUri(String::new())),
        };
        let host = uri.host().filter(|s| !s.is_empty()).ok_or_else(|| Error::BadUri(String::new()))?;
        let host = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host);
        let port = uri.port_u16().unwrap_or(default_port);
        let (limit, phase) = match remaining(details.timeout)? {
            Some(limit) => (limit, details.timeout.reason),
            None => (Duration::from_secs(30), ureq::Timeout::Connect),
        };
        let check = || {
            if self.stopped.as_ref().is_some_and(|stopped| stopped()) {
                return Err(crate::proxy::error(messages::CANCELLED));
            }
            Ok(())
        };
        let stream = match &self.proxy {
            Some(proxy) => tunnel::open(proxy, host, port, limit, check)
                .map_err(|error| tunnel_error(error, phase))?,
            // 仅明确选择直连时进入此分支。DNS、首包等待和持续传输同样支持取消。
            None => tunnel::wait_checked(limit, check, async {
                let socket = tokio::net::TcpStream::connect((host, port)).await?.into_std()?;
                socket.set_nonblocking(false)?;
                Ok(socket)
            }).map_err(|error| match error {
                GitError::Io(error) => Error::Io(error),
                error if error.is_message(messages::PROXY_TIMEOUT.key) => Error::Timeout(phase),
                error => tunnel_error(error, phase),
            })?,
        };
        let watch = self.stopped.clone().map(|stopped| tunnel::CancelWatch::start_when(&stream, move || stopped()))
            .transpose().map_err(|error| tunnel_error(error, phase))?;
        stream.set_nodelay(details.config.no_delay())?;
        let buffers = LazyBuffers::new(details.config.input_buffer_size(), details.config.output_buffer_size());
        Ok(Some(TunnelTransport { stream, buffers, idle: self.idle, _watch: watch, read_stop: self.read_stop.clone() }))
    }
}

fn remaining(timeout: NextTimeout) -> Result<Option<Duration>, Error> {
    if timeout.after.is_not_happening() { return Ok(None); }
    if timeout.after.is_zero() { return Err(Error::Timeout(timeout.reason)); }
    Ok(Some(*timeout.after))
}

fn io_error(error: io::Error, timeout: NextTimeout) -> Error {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout(timeout.reason),
        _ => error.into(),
    }
}

struct TunnelTransport {
    stream: TcpStream,
    buffers: LazyBuffers,
    idle: Option<Duration>,
    _watch: Option<tunnel::CancelWatch>,
    read_stop: Option<StopCheck>,
}

impl TunnelTransport {
    // Windows 上对副本调用 shutdown 不保证唤醒已阻塞的 recv。先等待可读事件，
    // 让 Wiki 在对端不读 FIN 时也能取消；不缩短正常响应的空闲超时。
    #[cfg(windows)]
    fn wait_readable(&self, stopped: &StopCheck, limit: Duration, timeout: NextTimeout) -> Result<(), Error> {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{POLLRDNORM, WSAGetLastError, WSAPOLLFD, WSAPoll};
        let mut fd = WSAPOLLFD { fd: self.stream.as_raw_socket() as _, events: POLLRDNORM, revents: 0 };
        let start = std::time::Instant::now();
        loop {
            if stopped() { return Err(Error::Timeout(timeout.reason)); }
            let left = limit.saturating_sub(start.elapsed());
            if left.is_zero() { return Err(Error::Timeout(timeout.reason)); }
            let ms = left.as_millis().clamp(1, 100) as i32;
            // fd 的生命周期由本次借用保证；只轮询一个套接字，关闭和错误交由 read 判断。
            match unsafe { WSAPoll(&mut fd, 1, ms) } {
                0 => continue,
                -1 => return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }).into()),
                _ => return Ok(()),
            }
        }
    }

    fn io_limit(&self, timeout: NextTimeout) -> Result<Option<Duration>, Error> {
        Ok(match (remaining(timeout)?, self.idle) {
            (Some(remaining), Some(idle)) => Some(remaining.min(idle)),
            (remaining, idle) => remaining.or(idle),
        })
    }
}

impl fmt::Debug for TunnelTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str("TunnelTransport") }
}

// 保持 Transport::is_tls() 默认的 false。即便代理用了 HTTPS，隧道内仍需独立校验目标。
impl Transport for TunnelTransport {
    fn buffers(&mut self) -> &mut dyn Buffers { &mut self.buffers }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        self.stream.set_write_timeout(self.io_limit(timeout)?)?;
        self.stream.write_all(&self.buffers.output()[..amount]).map_err(|e| io_error(e, timeout))
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        let limit = self.io_limit(timeout)?;
        if let Some(stopped) = &self.read_stop {
            if stopped() { return Err(Error::Timeout(timeout.reason)); }
            #[cfg(windows)]
            if let Some(limit) = limit { self.wait_readable(stopped, limit, timeout)?; }
        }
        self.stream.set_read_timeout(limit)?;
        let n = self.stream.read(self.buffers.input_append_buf()).map_err(|e| io_error(e, timeout))?;
        self.buffers.input_appended(n);
        Ok(n > 0)
    }

    fn is_open(&mut self) -> bool {
        // 复用前排除已关闭或仍有非预期输入的连接，探测不能阻塞或消费数据。
        if !self.buffers.input().is_empty() || self.stream.set_nonblocking(true).is_err() { return false; }
        let idle = matches!(self.stream.peek(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock);
        self.stream.set_nonblocking(false).is_ok() && idle
    }
}
