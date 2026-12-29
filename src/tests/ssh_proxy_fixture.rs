//! Git 看到的 localhost 端口只捕获绕过代理的连接。通过握手后也只转发到本次
//! Paramiko 服务的固定回环端口，绝不按客户端发来的地址解析或拨号。
use crate::{NetworkProxyMode, NetworkProxySettings, git::test_support::proxy_tls, ssh_host_trust::SshEndpoint};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::mpsc,
    thread,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(15);
const USER: &str = "git@fixture";
const PASSWORD: &str = "local:proxy/pass";

#[derive(Clone, Copy, Debug)]
pub(super) enum ProxyKind {
    HttpConnect,
    Socks5,
    Socks5h,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reply {
    Forward,
    DenyAuth,
    DenyConnect,
}

pub(super) struct Proxy {
    kind: ProxyKind,
    target: Vec<TcpListener>,
    pub(super) reply: Reply,
}

impl Proxy {
    pub(super) fn new(kind: ProxyKind) -> Self {
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = v4.local_addr().unwrap().port();
        let mut target = vec![v4];
        // localhost 可以优先解析成 ::1。禁用 IPv6 的主机仍能覆盖 IPv4。
        match TcpListener::bind((Ipv6Addr::LOCALHOST, port)) {
            Ok(v6) => target.push(v6),
            Err(e) if e.kind() == io::ErrorKind::AddrNotAvailable => {}
            Err(e) => panic!("无法监听 IPv6 回环目标 {e}"),
        }
        for socket in &target {
            socket.set_nonblocking(true).unwrap();
        }
        Self {
            kind,
            target,
            reply: Reply::Forward,
        }
    }

    pub(super) fn endpoint(&self) -> SshEndpoint {
        SshEndpoint {
            host: "localhost".into(),
            port: self.target[0].local_addr().unwrap().port(),
        }
    }

    // 每个 Git 操作独占一个代理端口，避免把上一次的成功握手算到本次。
    pub(super) fn with_connection<T>(
        &self,
        ssh_port: u16,
        operation: impl FnOnce(&NetworkProxySettings) -> T,
    ) -> T {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = format!(
            "git%40fixture:local%3Aproxy%2Fpass@{}",
            listener.local_addr().unwrap()
        );
        let mut settings = NetworkProxySettings {
            mode: NetworkProxyMode::Custom,
            exclusions: String::new(),
            ..Default::default()
        };
        match self.kind {
            ProxyKind::HttpConnect => settings.custom.http_proxy = format!("http://{address}"),
            ProxyKind::Socks5 => settings.custom.socks5_proxy = format!("socks5://{address}"),
            ProxyKind::Socks5h => settings.custom.socks5_proxy = format!("socks5h://{address}"),
        }
        let run = |settings: &NetworkProxySettings, backend| thread::scope(|scope| {
            // 即使选路在拨号前失败或测试 panic，发送端析构也会结束监听。
            let (finished, stop) = mpsc::channel::<()>();
            let worker = scope.spawn(move || {
                let mut handshakes = 0;
                let mut direct = 0;
                loop {
                    for target in &self.target {
                        if accept(target).is_some() {
                            direct += 1;
                        }
                    }
                    if let Some(client) = accept(&listener) {
                        self.serve(client, backend);
                        handshakes += 1;
                    }
                    if let Err(mpsc::RecvTimeoutError::Disconnected) =
                        stop.recv_timeout(Duration::from_millis(5))
                    {
                        break;
                    }
                }
                assert_eq!(direct, 0, "{:?} 不得尝试直连", self.kind);
                // 本机解析可能产生多个回环地址。即便重试，也必须逐次通过同一代理校验。
                assert!(handshakes > 0, "{:?} 必须经指定代理握手", self.kind);
            });
            let result = operation(settings);
            drop(finished);
            worker.join().unwrap();
            assert!(
                self.target.iter().all(|s| accept(s).is_none()),
                "检测到直连"
            );
            result
        });
        // TLS 仅包裹隔离测试指定的回环端口。拒绝 CONNECT 时无需暴露后端。
        let backend = if self.reply == Reply::Forward { ssh_port } else { 0 };
        proxy_tls::with_route(&settings, backend, run)
    }

    fn serve(&self, mut client: TcpStream, ssh_port: u16) {
        configure(&client);
        let port = self.endpoint().port;
        match self.kind {
            ProxyKind::HttpConnect => self.http_connect(&mut client, port),
            ProxyKind::Socks5 | ProxyKind::Socks5h => self.socks_connect(&mut client, port),
        }
        if self.reply != Reply::Forward {
            return;
        }
        let backend = SocketAddr::from((Ipv4Addr::LOCALHOST, ssh_port));
        let server = TcpStream::connect_timeout(&backend, TIMEOUT).unwrap();
        configure(&server);
        thread::scope(|scope| {
            scope.spawn(|| relay(&client, &server));
            relay(&server, &client);
        });
    }

    fn http_connect(&self, client: &mut TcpStream, port: u16) {
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            assert!(bytes.len() < 8192, "CONNECT 请求头过长");
            bytes.push(read::<1>(client)[0]);
        }
        let mut lines = std::str::from_utf8(&bytes).unwrap().lines();
        assert_eq!(
            lines.next().unwrap(),
            format!("CONNECT localhost:{port} HTTP/1.1")
        );
        let mut auth = lines.filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("Proxy-Authorization")
                .then(|| value.trim())
        });
        let expected = format!("Basic {}", STANDARD.encode(format!("{USER}:{PASSWORD}")));
        assert!(
            auth.next() == Some(expected.as_str()) && auth.next().is_none(),
            "代理 Basic 认证不符"
        );
        let response = match self.reply {
            Reply::Forward => "200 Connection Established\r\n\r\n",
            Reply::DenyAuth => {
                "407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\n\r\n"
            }
            Reply::DenyConnect => "403 Forbidden\r\nContent-Length: 0\r\n\r\n",
        };
        write!(client, "HTTP/1.1 {response}").unwrap();
    }

    fn socks_connect(&self, client: &mut TcpStream, port: u16) {
        assert_eq!(read::<1>(client), [5]);
        assert!(
            read_field(client).contains(&2),
            "未提供 SOCKS5 用户名密码认证"
        );
        client.write_all(&[5, 2]).unwrap();
        assert_eq!(read::<1>(client), [1]);
        assert!(
            read_field(client) == USER.as_bytes() && read_field(client) == PASSWORD.as_bytes(),
            "SOCKS5 账号或口令不符"
        );
        client
            .write_all(&[1, u8::from(self.reply == Reply::DenyAuth)])
            .unwrap();
        if self.reply == Reply::DenyAuth {
            return;
        }
        assert_eq!(read::<3>(client), [5, 1, 0]);
        match (self.kind, read::<1>(client)[0]) {
            (ProxyKind::Socks5, 1) => assert_eq!(read::<4>(client), Ipv4Addr::LOCALHOST.octets()),
            (ProxyKind::Socks5, 4) => assert_eq!(read::<16>(client), Ipv6Addr::LOCALHOST.octets()),
            (ProxyKind::Socks5h, 3) => assert_eq!(read_field(client), b"localhost"),
            (kind, atyp) => panic!("{kind:?} 目标地址类型错误 {atyp}"),
        }
        assert_eq!(read::<2>(client), port.to_be_bytes());
        let status = if self.reply == Reply::DenyConnect {
            2
        } else {
            0
        };
        client
            .write_all(&[5, status, 0, 1, 127, 0, 0, 1, 0, 0])
            .unwrap();
    }
}

fn accept(listener: &TcpListener) -> Option<TcpStream> {
    match listener.accept() {
        Ok((socket, _)) => Some(socket),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => None,
        Err(e) => panic!("回环监听失败 {e}"),
    }
}

fn configure(socket: &TcpStream) {
    socket.set_nonblocking(false).unwrap();
    socket.set_read_timeout(Some(TIMEOUT)).unwrap();
    socket.set_write_timeout(Some(TIMEOUT)).unwrap();
}

fn read<const N: usize>(client: &mut TcpStream) -> [u8; N] {
    let mut bytes = [0; N];
    client.read_exact(&mut bytes).unwrap();
    bytes
}

fn read_field(client: &mut TcpStream) -> Vec<u8> {
    let mut field = vec![0; usize::from(read::<1>(client)[0])];
    client.read_exact(&mut field).unwrap();
    field
}

fn relay(mut from: &TcpStream, mut to: &TcpStream) {
    // 主机密钥被拒时任一侧都可能先断开。成功由 Git 的引用、对象及服务端事件确认。
    let _ = io::copy(&mut from, &mut to);
    let _ = to.shutdown(Shutdown::Write);
}
