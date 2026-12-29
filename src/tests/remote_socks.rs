//! 失败用例的两个端口都由本次测试持有。模拟代理只校验字节、返回固定响应，绝不转发。
use super::*;
use crate::NetworkProxyMode;
use std::net::{Ipv4Addr, TcpListener};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Failure {
    Auth,
    Refused,
    Malformed,
    Timeout,
    Cancel,
    SshHandshake,
}

fn listener() -> TcpListener {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn accept(listener: &TcpListener) -> TcpStream {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        match listener.accept() {
            Ok((client, _)) => {
                client.set_nonblocking(false).unwrap();
                client
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                client
                    .set_write_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                return client;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && Instant::now() < end => {
                std::thread::sleep(POLL);
            }
            Err(e) => panic!("未收到回环代理连接 {e}"),
        }
    }
}

fn serve(listener: &TcpListener, port: u16, failure: Failure, cancel: &AtomicBool) {
    let mut client = accept(listener);
    let mut greeting = [0; 2];
    client.read_exact(&mut greeting).unwrap();
    assert_eq!(greeting[0], 5);
    let mut methods = vec![0; greeting[1] as usize];
    client.read_exact(&mut methods).unwrap();
    if failure == Failure::Auth {
        assert!(methods.contains(&2));
        client.write_all(&[5, 2]).unwrap();
        let auth = b"\x01\x03a@b\x09sensitive";
        let mut received = vec![0; auth.len()];
        client.read_exact(&mut received).unwrap();
        assert!(received.as_slice() == auth);
        client.write_all(&[1, 1]).unwrap();
        return;
    }
    assert_eq!(methods, [0]);
    client.write_all(&[5, 0]).unwrap();
    let mut request = [0; 10];
    client.read_exact(&mut request).unwrap();
    assert_eq!(&request[..8], &[5, 1, 0, 1, 127, 0, 0, 1]);
    assert_eq!(&request[8..], &port.to_be_bytes());
    match failure {
        Failure::Auth => unreachable!(),
        Failure::Refused => client.write_all(&[5, 2, 0, 1]).unwrap(),
        Failure::Malformed => client.write_all(&[4, 0, 0, 1]).unwrap(),
        Failure::Timeout | Failure::Cancel => {
            // 先交付半个响应，确认客户端等候剩余字节时也能主动取消并释放套接字。
            client.write_all(&[5, 0]).unwrap();
            if failure == Failure::Cancel {
                cancel.store(true, Ordering::Release);
            }
            match client.read(&mut [0]) {
                Ok(0) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                    ) => {}
                other => panic!("中断后未关闭代理连接 {other:?}"),
            }
        }
        Failure::SshHandshake => {
            client.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).unwrap();
            let mut banner = [0; 4];
            client.read_exact(&mut banner).unwrap();
            assert_eq!(&banner, b"SSH-");
        }
    }
}

fn assert_no_fallback(failure: Failure, expected: UiMessage) {
    let target = listener();
    let proxy = listener();
    let device = DeviceProfile {
        id: "loopback".into(),
        name: "loopback".into(),
        host: Ipv4Addr::LOCALHOST.to_string(),
        port: target.local_addr().unwrap().port(),
        username: "sensitive-ssh-user".into(),
        auth: DeviceAuth::Password,
        remember: false,
        use_proxy: true,
    };
    let mut settings = NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        exclusions: String::new(),
        ..Default::default()
    };
    let auth = if failure == Failure::Auth {
        "a%40b:sensitive@"
    } else {
        ""
    };
    settings.custom.socks5_proxy = format!("socks5://{auth}{}", proxy.local_addr().unwrap());
    let cancel = Arc::new(AtomicBool::new(false));
    let storage = AppStorage::open_in_memory().unwrap();
    let result = std::thread::scope(|scope| {
        scope.spawn(|| serve(&proxy, device.port, failure, &cancel));
        if matches!(failure, Failure::Timeout | Failure::Cancel) {
            let route = DeviceProxy::resolve(&settings)
                .unwrap()
                .route(&device.host, true)
                .unwrap();
            let endpoint = endpoint(&device.host, device.port).unwrap();
            let limit = if failure == Failure::Timeout {
                Duration::from_millis(750)
            } else {
                Duration::from_secs(10)
            };
            tcp::open(&endpoint, &route, &Deadline::new(&cancel, limit)).map(drop)
        } else {
            SshConnection::connect(
                &device,
                "sensitive-ssh-pass",
                &settings,
                &ssh_host_trust::RejectHostTrust,
                cancel.clone(),
                &storage,
            )
            .map(drop)
        }
    });
    let failure = result.unwrap_err();
    assert!(failure.is_message(expected.key));
    assert!(!format!("{failure:?} {failure}").contains("sensitive"));
    for listener in [&target, &proxy] {
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn manual_and_excluded_routes_only_reach_the_loopback_device() {
    let target = listener();
    let proxy = listener();
    let endpoint = endpoint("127.0.0.1", target.local_addr().unwrap().port()).unwrap();
    let mut settings = NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        exclusions: String::new(),
        ..Default::default()
    };
    settings.custom.socks5_proxy = format!("socks5h://{}", proxy.local_addr().unwrap());
    let cancel = AtomicBool::new(false);
    for (enabled, exclusions, kind) in [
        (false, "", DeviceRouteKind::Manual),
        (true, "127.0.0.0/8", DeviceRouteKind::Excluded),
    ] {
        settings.exclusions = exclusions.into();
        let route = DeviceProxy::resolve(&settings)
            .unwrap()
            .route(&endpoint.host, enabled)
            .unwrap();
        assert_eq!(route.kind(), kind);
        let deadline = Deadline::new(&cancel, Duration::from_secs(2));
        let stream = tcp::open(&endpoint, &route, &deadline).unwrap();
        assert_eq!(stream.peer_addr().unwrap(), target.local_addr().unwrap());
        drop(accept(&target));
        assert_eq!(
            proxy.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn proxy_errors_and_failed_ssh_handshake_never_connect_directly() {
    assert_no_fallback(Failure::Auth, tcp::PROXY_AUTH);
    assert_no_fallback(Failure::Refused, tcp::PROXY_TUNNEL);
    assert_no_fallback(Failure::Malformed, tcp::PROXY_TUNNEL);
    assert_no_fallback(Failure::SshHandshake, HANDSHAKE);
}

#[test]
fn cancelling_or_timing_out_a_partial_socks_reply_closes_the_socket() {
    assert_no_fallback(Failure::Cancel, CANCELLED);
    assert_no_fallback(Failure::Timeout, TIMEOUT);
}
