//! 代理只接管建连。返回的字节流仍由调用方按真实目标执行 SSH 握手或 HTTPS 证书校验。
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    runtime::Runtime,
    time::timeout,
};
use tokio_rustls::{TlsConnector, rustls::{self, ClientConfig, RootCertStore, pki_types::ServerName}};
use tokio_socks::{Error as SocksError, IntoTargetAddr, TargetAddr, tcp::Socks5Stream};
use zeroize::Zeroizing;

use super::{GitError, LocalizedMessage, ProxyFieldKind, Result, UiMessage, error, messages, parse_proxy};
pub(crate) use messages::{PROXY_AUTH, PROXY_CONNECT, PROXY_REJECTED, PROXY_TLS, PROXY_TUNNEL};

#[cfg(test)]
#[path = "../tests/proxy_tls.rs"]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scheme {
    Http,
    Https,
    Socks5,
    Socks5h,
}

// 不实现 Debug。连接复用时须同时匹配端点、解析方式和认证信息。
#[derive(PartialEq, Eq)]
pub(crate) struct Proxy {
    pub(crate) scheme: Scheme,
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) credentials: Option<(Zeroizing<String>, Zeroizing<String>)>,
}

impl Proxy {
    pub(crate) fn parse(value: &str) -> Result<Self> {
        let url = parse_proxy(value, ProxyFieldKind::Any)?;
        let invalid = || error(messages::INVALID_PROXY_ADDRESS);
        let scheme = match url.scheme() {
            "http" => Scheme::Http,
            "https" => Scheme::Https,
            "socks5" => Scheme::Socks5,
            "socks5h" => Scheme::Socks5h,
            _ => return Err(invalid()),
        };
        let decode = |part| percent_encoding::percent_decode_str(part).decode_utf8()
            .map(|s| Zeroizing::new(s.into_owned())).map_err(|_| invalid());
        let credentials = if url.username().is_empty() {
            None
        } else {
            Some((decode(url.username())?, decode(url.password().unwrap_or_default())?))
        };
        Ok(Self {
            host: url.host_str().ok_or_else(invalid)?.trim_matches(['[', ']']).to_owned(),
            port: url.port_or_known_default().unwrap_or(1080),
            scheme,
            credentials,
        })
    }
}

// 普通套接字完成协商就移交给请求方。只有到代理的 TLS 会话需要继续驱动，
// 因此共享有界的 I/O 执行器，不为每次 Git 操作、AI 请求或设备登录新建转发线程。
fn runtime() -> Result<&'static Runtime> {
    static RUNTIME: OnceLock<std::io::Result<Runtime>> = OnceLock::new();
    RUNTIME.get_or_init(|| tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2).max_blocking_threads(16).thread_name("klado-proxy")
        .enable_io().enable_time().build()).as_ref().map_err(|_| error(PROXY_CONNECT))
}

// 只在同步调用线程轮询当前连接。I/O、定时器和 TLS 转发始终由独立执行器驱动，
// 调用方已有 Tokio 上下文时也不会嵌套 Runtime::block_on。
pub(crate) fn wait<T>(future: impl Future<Output = Result<T>>) -> Result<T> {
    let _entered = runtime()?.enter();
    // 同步等待期间外层 Tokio 任务无法让出执行权。不能消耗它的协作预算，否则连续读取
    // CONNECT 响应时，唤醒可能被延迟到本次同步调用返回之后。只对当前建连过程解除预算。
    pollster::block_on(tokio::task::unconstrained(future))
}

// libssh2 和 ureq 等待首包时可能长时间没有进度回调。取消时只中断本次连接，
// 任务不持有套接字强引用，正常结束或异常展开时都能随传输立即释放句柄。
pub(crate) struct CancelWatch {
    _socket: Arc<std::net::TcpStream>,
    task: tokio::task::JoinHandle<()>,
}

impl CancelWatch {
    pub(crate) fn start(stream: &std::net::TcpStream, cancel: &Arc<AtomicBool>) -> Result<Self> {
        let cancel = cancel.clone();
        Self::start_when(stream, move || cancel.load(Ordering::Relaxed))
    }

    pub(super) fn start_when(stream: &std::net::TcpStream, stopped: impl Fn() -> bool + Send + 'static) -> Result<Self> {
        let socket = Arc::new(stream.try_clone().map_err(|_| error(PROXY_TUNNEL))?);
        let weak = Arc::downgrade(&socket);
        let task = runtime()?.spawn(async move {
            while !stopped() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            if let Some(stream) = weak.upgrade() {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        });
        Ok(Self { _socket: socket, task })
    }
}

impl Drop for CancelWatch {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) fn open(
    proxy: &Proxy,
    host: &str,
    port: u16,
    limit: Duration,
    check: impl Fn() -> Result<()>,
) -> Result<std::net::TcpStream> {
    // CONNECT 的 authority 只允许主机和端口，不能插入额外请求头、路径或用户信息。
    if host.is_empty() || host.chars().any(|c| c.is_control() || c.is_whitespace())
        || host.contains(['/', '\\', '?', '#', '@', '[', ']']) || port == 0
        || (host.contains(':') && host.parse::<std::net::Ipv6Addr>().is_err())
    {
        return Err(error(messages::INVALID_PROXY_TARGET));
    }
    wait_checked(limit, check, async {
        let socket = match proxy.scheme {
            Scheme::Socks5 | Scheme::Socks5h => socks(proxy, host, port).await?,
            Scheme::Http | Scheme::Https => {
                let socket = connect(proxy).await?;
                if proxy.scheme == Scheme::Https {
                    let name = ServerName::try_from(proxy.host.clone()).map_err(|_| error(PROXY_TLS))?;
                    let mut tls = tls_connector()?.connect(name, socket).await.map_err(|_| error(PROXY_TLS))?;
                    http_connect(&mut tls, proxy, host, port).await?;
                    tls_socket(tls).await.map_err(|_| error(PROXY_TUNNEL))?
                } else {
                    let mut plain = socket;
                    http_connect(&mut plain, proxy, host, port).await?;
                    plain
                }
            }
        };
        let socket = socket.into_std().map_err(|_| error(PROXY_TUNNEL))?;
        socket.set_nonblocking(false).map_err(|_| error(PROXY_TUNNEL))?;
        Ok(socket)
    })
}

pub(super) fn wait_checked<T>(
    limit: Duration,
    check: impl Fn() -> Result<()>,
    pending: impl Future<Output = Result<T>>,
) -> Result<T> {
    check()?;
    wait(async {
        // 取消、外部截止时间和协议超时共用一个 Future，绝不重发部分握手。
        let mut pending = std::pin::pin!(timeout(limit, pending));
        loop {
            let poll = timeout(Duration::from_millis(20), pending.as_mut()).await;
            check()?;
            if let Ok(result) = poll {
                return result.map_err(|_| error(messages::PROXY_TIMEOUT))?;
            }
        }
    })
}

async fn addresses(host: &str, port: u16, failure: UiMessage) -> Result<impl Iterator<Item = SocketAddr>> {
    timeout(Duration::from_secs(5), tokio::net::lookup_host((host, port))).await
        .map_err(|_| error(messages::PROXY_TIMEOUT))?.map_err(|_| error(failure))
}

async fn connect(proxy: &Proxy) -> Result<TcpStream> {
    let mut failure = PROXY_CONNECT;
    for address in addresses(&proxy.host, proxy.port, PROXY_CONNECT).await? {
        match timeout(Duration::from_secs(5), TcpStream::connect(address)).await {
            Ok(Ok(socket)) => return Ok(socket),
            Ok(Err(_)) => failure = PROXY_CONNECT,
            Err(_) => failure = messages::PROXY_TIMEOUT,
        }
    }
    Err(error(failure))
}

async fn socks(proxy: &Proxy, host: &str, port: u16) -> Result<TcpStream> {
    let targets = if proxy.scheme == Scheme::Socks5h {
        // 元组只识别 IP 字面量及域名长度。目标域名绝不交给本机 DNS。
        vec![(host, port).into_target_addr().map_err(|_| error(messages::INVALID_PROXY_TARGET))?]
    } else {
        addresses(host, port, messages::PROXY_DNS).await?.map(TargetAddr::Ip).collect()
    };
    for target in targets {
        let socket = connect(proxy).await?;
        let result = match &proxy.credentials {
            Some((user, password)) => {
                Socks5Stream::connect_with_password_and_socket(socket, target, user, password).await
            }
            None => Socks5Stream::connect_with_socket(socket, target).await,
        };
        match result {
            Ok(stream) => return Ok(stream.into_inner()),
            Err(SocksError::AuthorizationRequired | SocksError::NoAcceptableAuthMethods
                | SocksError::InvalidAuthValues(_) | SocksError::PasswordAuthFailure(_)) => return Err(error(PROXY_AUTH)),
            // 本机 DNS 的某个地址不可达时，其他地址也只能通过同一个代理尝试。
            Err(SocksError::NetworkUnreachable | SocksError::HostUnreachable
                | SocksError::AddressTypeNotSupported | SocksError::ConnectionRefused) => continue,
            Err(_) => return Err(error(PROXY_TUNNEL)),
        }
    }
    Err(error(PROXY_TUNNEL))
}

async fn http_connect(
    socket: &mut (impl AsyncRead + AsyncWrite + Unpin),
    proxy: &Proxy,
    host: &str,
    port: u16,
) -> Result<()> {
    let authority = match host.parse::<IpAddr>() {
        Ok(ip) => SocketAddr::new(ip, port).to_string(),
        Err(_) => format!("{host}:{port}"),
    };
    let mut request = Zeroizing::new(format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n"));
    if let Some((user, password)) = &proxy.credentials {
        let raw = Zeroizing::new(format!("{}:{}", user.as_str(), password.as_str()));
        request.push_str("Proxy-Authorization: Basic ");
        STANDARD.encode_string(raw.as_bytes(), &mut request);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    let invalid = |_| error(PROXY_TUNNEL);
    socket.write_all(request.as_bytes()).await.map_err(invalid)?;
    socket.flush().await.map_err(invalid)?;
    drop(request);
    // SSH 服务端可能把首个版本包和 CONNECT 响应一起送达，不能把它读进临时缓冲再丢弃。
    let mut header = Vec::with_capacity(512);
    while header.len() < 16 * 1024 {
        header.push(socket.read_u8().await.map_err(invalid)?);
        if !header.ends_with(b"\r\n\r\n") { continue; }
        let mut headers = [httparse::EMPTY_HEADER; 96];
        let mut response = httparse::Response::new(&mut headers);
        if !matches!(response.parse(&header), Ok(httparse::Status::Complete(_))) {
            break;
        }
        return match response.code {
            Some(200..=299) => Ok(()),
            Some(407) => Err(error(PROXY_AUTH)),
            Some(status @ 300..=599) => Err(GitError::Localized(LocalizedMessage::new(
                PROXY_REJECTED, &[("status", &status.to_string())],
            ))),
            _ => Err(error(PROXY_TUNNEL)),
        };
    }
    Err(error(PROXY_TUNNEL))
}

fn tls_connector() -> Result<TlsConnector> {
    static TLS: OnceLock<Option<TlsConnector>> = OnceLock::new();
    TLS.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        if roots.is_empty() { return None; }
        let config = ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions().ok()?.with_root_certificates(roots).with_no_client_auth();
        Some(TlsConnector::from(Arc::new(config)))
    }).clone().ok_or_else(|| error(PROXY_TLS))
}

// libssh2 直接读写原生套接字。只在进程内完成一次回环配对，核对两端再关闭监听，
// 绝不接收外部目标指令。任意一端关闭即终止另一个方向，包括取消后对端不再回复的情况。
async fn tls_socket(tls: tokio_rustls::client::TlsStream<TcpStream>) -> std::io::Result<TcpStream> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let client = TcpStream::connect(listener.local_addr()?).await?;
    let (peer, addr) = listener.accept().await?;
    drop(listener);
    if addr != client.local_addr()? {
        return Err(std::io::ErrorKind::ConnectionAborted.into());
    }
    peer.set_nodelay(true)?;
    client.set_nodelay(true)?;
    tokio::spawn(async move {
        let (mut from_client, mut to_client) = peer.into_split();
        let (mut from_proxy, mut to_proxy) = tokio::io::split(tls);
        tokio::select! {
            _ = tokio::io::copy(&mut from_client, &mut to_proxy) => {},
            _ = tokio::io::copy(&mut from_proxy, &mut to_client) => {},
        }
    });
    Ok(client)
}
