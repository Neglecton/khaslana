use super::*;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::time::Instant;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use crate::language::Language;
use crate::proxy::{CustomProxySettings, NetworkProxyMode};

fn settings() -> NetworkProxySettings {
    NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        custom: CustomProxySettings {
            http_proxy: "http://plain.test:3128".into(),
            https_proxy: "http://secure.test:8080".into(),
            ..Default::default()
        },
        exclusions: "*.internal.test,10.0.0.0/8".into(),
    }
}

// 用内存响应替代发送，既检查真正使用的 Agent 配置，又不访问 DNS、代理或下载站。
fn response(status: u16, location: Option<&str>) -> HttpResponse {
    let mut response = Response::builder().status(status);
    if let Some(location) = location { response = response.header(LOCATION, location); }
    response.body(ureq::Body::builder().data(Vec::new())).unwrap()
}

fn policy_error(result: HttpResult) -> GitError {
    match result.unwrap_err() {
        RequestError::Policy(error) => error,
        RequestError::Transport(error) => panic!("unexpected transport error: {error}"),
    }
}

#[test]
fn downloads_resolve_relative_urls_and_reselect_the_route_for_every_hop() {
    let mut seen = Vec::new();
    let timeout = Duration::from_secs(120);
    let result = download_with(&settings(), "http://origin.test/files/start", timeout, |agent, url| {
        let config = agent.config();
        assert_eq!(config.max_redirects(), 0);
        assert_eq!(config.timeouts().connect, Some(Duration::from_secs(30)));
        assert_eq!(config.timeouts().recv_response, Some(timeout));
        assert_eq!(config.timeouts().recv_body, Some(timeout));
        assert!(config.timeouts().global.is_none());
        seen.push((url.to_string(), config.proxy().map(|proxy| proxy.host().to_owned())));
        Ok(match seen.len() {
            1 => response(301, Some("../latest")),
            2 => response(302, Some("https://mirror.internal.test/archive")),
            3 => response(303, Some("//cdn.test/release?sig=opaque#fragment")),
            4 => response(307, Some("https://10.0.0.1/package")),
            5 => response(308, Some("https://registry.npmjs.org/package.tgz")),
            _ => response(200, None),
        })
    }).unwrap();
    assert_eq!(result.status(), 200);
    assert_eq!(seen, vec![
        ("http://origin.test/files/start".into(), Some("plain.test".into())),
        ("http://origin.test/latest".into(), Some("plain.test".into())),
        ("https://mirror.internal.test/archive".into(), None),
        ("https://cdn.test/release?sig=opaque".into(), Some("secure.test".into())),
        ("https://10.0.0.1/package".into(), None),
        ("https://registry.npmjs.org/package.tgz".into(), Some("secure.test".into())),
    ]);
}

const TIMEOUT: Duration = Duration::from_secs(5);
const ENCODED_AUTH: &str = "a%40b:p%3A%2F%25%2B+%2540";

fn listener() -> TcpListener {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn accept(listener: &TcpListener) -> TcpStream {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                stream.set_write_timeout(Some(TIMEOUT)).unwrap();
                return stream;
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("回环监听超时或失败：{error}"),
        }
    }
}

fn headers(stream: &TcpStream) -> Vec<String> {
    let mut result = Vec::new();
    for line in BufReader::new(stream).take(16 * 1024).lines() {
        let line = line.unwrap();
        if line.is_empty() { return result; }
        result.push(line);
    }
    panic!("回环请求头不完整或超限");
}

fn proxy_auth(headers: &[String]) -> impl Iterator<Item = &str> {
    headers.iter().filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("Proxy-Authorization").then(|| value.trim())
    })
}

#[test]
fn ureq_loopback_download_switches_routes_but_credentials_never_cross_origins() {
    let origin = listener();
    let proxy = listener();
    let direct = origin.local_addr().unwrap();
    // 第二个数字回环地址只用于 CONNECT 目标，代理在隧道内直接合成响应，不拨号或转发。
    let proxied = format!("127.0.0.2:{}", direct.port());
    let settings = NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        custom: CustomProxySettings {
            http_proxy: format!("http://{ENCODED_AUTH}@{}", proxy.local_addr().unwrap()), ..Default::default()
        },
        exclusions: "127.0.0.1".into(),
    };
    std::thread::scope(|scope| {
        let server = scope.spawn(|| {
            for (path, location) in [
                ("/start", Some(format!("http://{proxied}/mirror"))),
                ("/mirror", Some(format!("http://{direct}/file"))),
                ("/file", None),
                ("/account", Some(format!("http://{proxied}/blocked"))),
            ] {
                let mut socket = if path == "/mirror" {
                    let mut socket = accept(&proxy);
                    let connect = headers(&socket);
                    assert_eq!(connect[0], format!("CONNECT {proxied} HTTP/1.1"));
                    // 凭据只解码一次，保留字面加号。Basic 仅出现在 CONNECT 上。
                    let expected = format!("Basic {}", STANDARD.encode(b"a@b:p:/%++%40"));
                    assert!(proxy_auth(&connect).eq([expected.as_str()]));
                    socket.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").unwrap();
                    socket
                } else {
                    accept(&origin)
                };
                let request = headers(&socket);
                assert_eq!(request[0], format!("GET {path} HTTP/1.1"));
                assert!(proxy_auth(&request).next().is_none());
                assert_eq!(request.iter().any(|line| line.eq_ignore_ascii_case("Authorization: Bearer fixture")),
                    path == "/account");
                if let Some(location) = location {
                    write!(socket, "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
                } else {
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
                }
            }
        });
        let mut response = download(&settings, &format!("http://{direct}/start"), TIMEOUT).unwrap();
        assert_eq!(response.body_mut().read_to_string().unwrap(), "ok");
        let error = policy_error(authenticated_request(&format!("http://{direct}/account"), Method::GET, |url| {
            let agent = builder_for_target(&settings, url)?.build(|config| config.timeout_global(Some(TIMEOUT)));
            Ok(agent.get(url).header("Authorization", "Bearer fixture").call()?)
        }));
        assert!(error.is_message(messages::HTTP_BLOCKED_REDIRECT.key));
        server.join().unwrap();
        for listener in [&origin, &proxy] {
            assert!(matches!(listener.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock));
        }
    });
}

#[test]
fn proxy_markers_never_include_credentials_or_request_local_resolution() {
    for (scheme, protocol) in [
        ("http", ureq::ProxyProtocol::Http), ("https", ureq::ProxyProtocol::Https),
        ("socks5", ureq::ProxyProtocol::Socks5), ("socks5h", ureq::ProxyProtocol::Socks5h),
    ] {
        let value = format!("{scheme}://{ENCODED_AUTH}@[::1]:8080");
        let agent = agent_builder(Some(&value)).unwrap().build(|config| config);
        let marker = agent.config().proxy().unwrap();
        assert_eq!(marker.protocol(), protocol);
        assert_eq!((marker.host(), marker.port()), ("[::1]", 8080));
        assert!(!marker.resolve_target() && !marker.is_from_env());
        assert!(marker.username().is_none() && marker.password().is_none());
    }
}

#[test]
fn socks5h_loopback_sends_decoded_auth_and_the_unresolved_target_for_app_and_git() {
    let proxy = listener();
    let value = format!("socks5h://{ENCODED_AUTH}@{}", proxy.local_addr().unwrap());
    let target = "http://only-via-proxy.invalid:8123/data";
    let settings = NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        custom: CustomProxySettings { socks5_proxy: value.clone(), ..Default::default() },
        ..Default::default()
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for status in ["200 OK", "403 Forbidden"] {
                let mut socket = accept(&proxy);
                let mut hello = [0; 2];
                socket.read_exact(&mut hello).unwrap();
                assert_eq!(hello[0], 5);
                let mut methods = vec![0; hello[1] as usize];
                socket.read_exact(&mut methods).unwrap();
                assert!(methods.contains(&2));
                socket.write_all(&[5, 2]).unwrap();
                let auth = b"\x01\x03a@b\x09p:/%++%40";
                let mut received = vec![0; auth.len()];
                socket.read_exact(&mut received).unwrap();
                assert!(received.as_slice() == auth);
                socket.write_all(&[1, 0]).unwrap();

                // ATYP=3 必须携带原域名。代理直接合成响应，不解析或拨号到目标。
                let mut request = [0; 5];
                socket.read_exact(&mut request).unwrap();
                assert_eq!(&request[..4], &[5, 1, 0, 3]);
                let mut domain = vec![0; request[4] as usize];
                socket.read_exact(&mut domain).unwrap();
                assert_eq!(domain, b"only-via-proxy.invalid");
                let mut port = [0; 2];
                socket.read_exact(&mut port).unwrap();
                assert_eq!(u16::from_be_bytes(port), 8123);
                socket.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).unwrap();
                let request = headers(&socket);
                assert_eq!(request[0], "GET /data HTTP/1.1");
                assert!(proxy_auth(&request).next().is_none());
                write!(socket, "HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").unwrap();
            }
        });
        let mut response = download(&settings, target, TIMEOUT).unwrap();
        assert_eq!(response.body_mut().read_to_string().unwrap(), "ok");

        let config = ureq::Agent::config_builder().proxy(None).timeout_global(Some(TIMEOUT))
            .http_status_as_error(false).max_redirects(2).build();
        let agent = proxied_agent(Arc::new(tunnel::Proxy::parse(&value).unwrap()), config);
        assert_eq!(agent.config().max_redirects(), 2);
        assert_eq!(agent.config().timeouts().global, Some(TIMEOUT));
        assert_eq!(agent.get(target).call().unwrap().status(), 403);
    });
}

#[test]
fn tunnel_loopback_starts_tls_with_target_name_before_sending_https_headers() {
    let proxy = listener();
    let value = format!("http://{}", proxy.local_addr().unwrap());
    let agent = agent_builder(Some(&value)).unwrap().build(|config| config.timeout_global(Some(TIMEOUT)));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut socket = accept(&proxy);
            assert_eq!(headers(&socket)[0], "CONNECT tls-target.invalid:443 HTTP/1.1");
            socket.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").unwrap();
            let mut record = [0; 5];
            socket.read_exact(&mut record).unwrap();
            assert_eq!(record[0], 22);
            let mut hello = vec![0; u16::from_be_bytes([record[3], record[4]]) as usize];
            socket.read_exact(&mut hello).unwrap();
            assert_eq!(hello.first(), Some(&1));
            let name = b"tls-target.invalid";
            assert!(hello.windows(name.len()).any(|s| s == name));
            // 只观察 ClientHello，明确拒绝握手，不能降级为明文请求。
            socket.write_all(&[21, 3, 3, 0, 2, 2, 40]).unwrap();
        });
        let error = agent.get("https://tls-target.invalid/private").call().unwrap_err();
        assert!(into_tunnel_error(error).is_err());
    });
}

#[test]
fn proxy_connect_rejects_malformed_or_oversized_headers_inside_tokio() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        for response in [
            "HTTP/1.1 200 OK\r\nnot-a-header\r\n\r\n".to_owned(),
            format!("HTTP/1.1 200 OK\r\nX: {}\r\n\r\n", "a".repeat(16 * 1024)),
            format!("HTTP/1.1 200 OK\r\n{}\r\n", "X: a\r\n".repeat(97)),
        ] {
            let listener = listener();
            let value = format!("http://{}", listener.local_addr().unwrap());
            let proxy = tunnel::Proxy::parse(&value).unwrap();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let mut stream = accept(&listener);
                    assert_eq!(headers(&stream)[0], "CONNECT test.invalid:22 HTTP/1.1");
                    stream.write_all(response.as_bytes()).unwrap();
                });
                let error = tunnel::open(&proxy, "test.invalid", 22, TIMEOUT, || Ok(())).unwrap_err();
                assert!(error.is_message(messages::PROXY_TUNNEL.key), "{error:?}");
            });
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    });
}

#[test]
fn tunnel_failures_are_redacted_and_git_can_recover_the_original_error() {
    let proxy = listener();
    let target = listener();
    let value = format!("http://{ENCODED_AUTH}@{}", proxy.local_addr().unwrap());
    let url = format!("http://{}/", target.local_addr().unwrap());
    // 模拟传入配置残留另一个代理和 NO_PROXY。二者都不能覆盖调用方已经选定的隧道。
    let other = ureq::Proxy::builder(ureq::ProxyProtocol::Http).host("127.0.0.1")
        .port(target.local_addr().unwrap().port()).no_proxy("*").build().unwrap();
    let config = ureq::Agent::config_builder().proxy(Some(other)).timeout_global(Some(TIMEOUT)).build();
    let agent = proxied_agent(Arc::new(tunnel::Proxy::parse(&value).unwrap()), config);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut socket = accept(&proxy);
            assert!(headers(&socket)[0].starts_with("CONNECT "));
            socket.write_all(b"HTTP/1.1 407 sensitive-response\r\nContent-Length: 0\r\n\r\n").unwrap();
        });
        let error = agent.get(url.as_str()).call().unwrap_err();
        let text = format!("{error} {error:?} {}", safe_error(&error));
        for secret in [ENCODED_AUTH, "a@b", "p:/%", "sensitive-response"] { assert!(!text.contains(secret)); }
        assert!(into_tunnel_error(error).unwrap().is_message(messages::PROXY_AUTH.key));
        assert!(matches!(target.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock));
    });
    let unrelated = ureq::Error::Io(ErrorKind::ConnectionReset.into());
    assert!(matches!(into_tunnel_error(unrelated), Err(ureq::Error::Io(e)) if e.kind() == ErrorKind::ConnectionReset));
}

#[test]
fn tunnel_errors_preserve_deadlines_without_exporting_raw_application_details() {
    for phase in [ureq::Timeout::Connect, ureq::Timeout::Global] {
        let error = connector::tunnel_error(invalid(messages::PROXY_TIMEOUT), phase);
        assert!(matches!(RequestError::from(error), RequestError::Transport(ureq::Error::Timeout(t)) if t == phase));
    }
    let error = connector::tunnel_error(GitError::Message("private-fixture".into()), ureq::Timeout::Connect);
    assert!(!format!("{error} {error:?} {}", safe_error(&error)).contains("private-fixture"));
    assert!(matches!(RequestError::from(error), RequestError::Transport(ureq::Error::ConnectionFailed)));
}

#[test]
fn authenticated_requests_block_cross_origin_before_replaying_headers_or_body() {
    for method in [Method::POST, Method::GET] {
        for location in ["//other.test/path?key=private", "https://api.test:444/path", "http://api.test/path"] {
            let mut sends = 0;
            let error = policy_error(authenticated_request("https://api.test/path", method.clone(), |_| {
                sends += 1;
                Ok(response(307, Some(location)))
            }));
            assert_eq!(sends, 1);
            assert!(error.is_message(messages::HTTP_BLOCKED_REDIRECT.key)
                || error.is_message(messages::HTTP_INVALID_REDIRECT.key));
            for language in [Language::ZhCn, Language::En] {
                assert!(!error.display_in(language).contains("private"));
            }
        }
    }
    let error = policy_error(authenticated_request("https://api.test/", Method::POST, |_| {
        Ok(response(303, Some("/get")))
    }));
    assert!(error.is_message(messages::HTTP_BLOCKED_REDIRECT.key));
    let mut sends = 0;
    authenticated_request("https://api.test/v1/", Method::POST, |url| {
        sends += 1;
        if sends == 1 { return Ok(response(308, Some("https://API.test:443/v2"))); }
        assert_eq!(url, "https://api.test/v2");
        Ok(response(200, None))
    }).unwrap();
    assert_eq!(sends, 2);
}

#[test]
fn malformed_or_unsafe_redirects_never_become_downloads() {
    let target = "https://nodejs.org/dist/node.zip";
    for (status, location) in [
        (302, None), (302, Some("")), (302, Some("//[bad")), (302, Some("https://a:b@cdn.test/path")),
        (302, Some("file:///local")), (302, Some("http://cdn.test/x")), (302, Some("/a\\b")),
        (302, Some("https:///cdn.test/x")), (302, Some("https:cdn.test/x")), (302, Some("///cdn.test/x")),
        (302, Some("//@cdn.test/x")), (302, Some("//cdn.test:/x")),
        (304, Some("/cache")), (305, Some("https://proxy.test/")),
    ] {
        let mut calls = 0;
        let error = policy_error(request(target, RedirectPolicy::Download, |_| {
            calls += 1;
            Ok(response(status, location))
        }));
        assert_eq!(calls, 1);
        assert!(error.is_message(messages::HTTP_INVALID_REDIRECT.key));
    }
    let error = policy_error(request(target, RedirectPolicy::Download, |_| {
        let mut redirect = response(302, Some("/first"));
        redirect.headers_mut().append(LOCATION, "/second".parse().unwrap());
        Ok(redirect)
    }));
    assert!(error.is_message(messages::HTTP_INVALID_REDIRECT.key));
    let mut calls = 0;
    let error = policy_error(request(target, RedirectPolicy::Download, |_| {
        calls += 1;
        Ok(response(302, Some("/loop")))
    }));
    assert!(error.is_message(messages::HTTP_REDIRECT_LIMIT.key));
    assert_eq!(calls, MAX_REDIRECTS + 1);
}

#[test]
fn invalid_configuration_and_proxy_failures_are_terminal_and_redacted() {
    let mut bad = settings();
    bad.custom.https_proxy = "http://user:secret@proxy.test:99999".into();
    let error = policy_error(download_with(&bad, "https://a.internal.test/", Duration::from_secs(15),
        |_, _| panic!("invalid proxy must stop even for an excluded host")));
    assert!(!error.to_string().contains("secret"));
    let error = policy_error(download_with(&settings(), "https://origin.test/", Duration::from_secs(15),
        |_, _| Err(ureq::Error::ConnectProxyFailed("user:secret@proxy.test".into()))));
    assert!(error.is_message(messages::HTTP_PROXY_FAILED.key));
    for language in [Language::ZhCn, Language::En] {
        assert!(!error.display_in(language).contains("secret"));
    }
    let result = download_with(&settings(), "https://origin.test/", Duration::from_secs(15),
        |_, _| Err(ureq::Error::StatusCode(404)));
    assert!(matches!(result, Err(RequestError::Transport(ureq::Error::StatusCode(404)))));
    assert!(agent_builder(None).unwrap().build(|config| config).config().proxy().is_none());
    assert!(agent_builder(Some("not a proxy")).is_err());
}
