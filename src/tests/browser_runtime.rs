use super::*;

#[test]
fn node_and_npm_stop_before_writing_when_proxy_settings_are_unavailable() {
    let settings = NetworkProxySettings { mode: crate::NetworkProxyMode::Unavailable, ..Default::default() };
    let dir = tempfile::tempdir().unwrap();
    let archive = dir.path().join("node.zip");
    let error = download_node_archive(&archive, &settings, &|_| panic!("unexpected progress")).unwrap_err();
    assert!(error.is_message(crate::types::domain_ui_resources::PROXY_UNAVAILABLE.key));
    let mut package = LockedPackage {
        version: "1.0.0".into(), resolved: Some("https://registry.npmjs.org/fixture.tgz".into()),
        integrity: Some("sha512-fixture".into()),
    };
    let error = install_locked_package(dir.path(), "fixture", &package, &settings).unwrap_err();
    assert!(error.is_message(crate::types::domain_ui_resources::PROXY_UNAVAILABLE.key));
    for (source, integrity) in [
        ("https://registry.npmjs.org.other.test/package.tgz", "sha512-fixture"),
        ("https://registry.npmjs.org/package.tgz", "sha256-fixture"),
    ] {
        package.resolved = Some(source.into());
        package.integrity = Some(integrity.into());
        let error = install_locked_package(dir.path(), "@scope/fixture", &package, &settings).unwrap_err();
        assert!(error.is_message(crate::types::domain_ui_resources::MCP_PACKAGE_INVALID_SOURCE.key));
        for language in [crate::language::Language::ZhCn, crate::language::Language::En] {
            assert!(error.display_in(language).contains("@scope/fixture"));
        }
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn cached_runtime_without_installation_remains_unchecked() {
    let dir = tempfile::tempdir().unwrap();
    let info = inspect_cached(dir.path());
    assert!(!info.system_checked);
    assert!(!info.mcp_ready);
    assert!(info.node_path.is_none());
    assert!(info.node_version.is_none());
}

fn stub_runtime(data_dir: &Path) -> PathBuf {
    let node = data_dir.join("node.exe");
    // 非可执行占位文件，只检查安装记录和命令构造，不启动外部程序。
    fs::write(&node, b"not an executable").unwrap();
    fs::create_dir_all(cli_path(data_dir).parent().unwrap()).unwrap();
    fs::write(cli_path(data_dir), b"unused").unwrap();
    let manifest = RuntimeManifest {
        node_path: node.clone(), node_version: "24.0.0".into(), mcp_version: MCP_VERSION.into(),
    };
    fs::write(runtime_dir(data_dir).join("install.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
    node
}

#[test]
fn cached_runtime_reads_installation_without_executing_node() {
    let dir = tempfile::tempdir().unwrap();
    let node = stub_runtime(dir.path());
    let info = inspect_cached(dir.path());
    assert!(info.mcp_ready);
    assert!(!info.system_checked);
    assert_eq!(info.node_path, Some(node));
    assert_eq!(info.node_version.as_deref(), Some("24.0.0"));
}

#[test]
fn edge_proxy_cancels_implicit_loopback_before_explicit_rules() {
    let server = "http://proxy.test:3128";
    let args = proxy_launch_args(server, Vec::new()).unwrap();
    assert_eq!(args, ["--proxy-server=http://proxy.test:3128", "--proxy-bypass-list=<-loopback>"]);
    let rules = ["localhost", "127.0.0.1", "::1", "10.0.0.0/8", "2001:db8::/32",
        "exact.test", "*.sub.test"].map(String::from).to_vec();
    let args = proxy_launch_args("socks5h://[::1]:1080", rules).unwrap();
    assert_eq!(args, ["--proxy-server=socks5://[::1]:1080",
        "--proxy-bypass-list=<-loopback>;localhost;127.0.0.1;[::1];10.0.0.0/8;2001:db8::/32;exact.test;*.sub.test"]);
}

#[test]
fn edge_proxy_rejects_credentials_and_invalid_endpoints_without_echoing_secrets() {
    use crate::language::Language;
    let auth = proxy_launch_args("http://user:never-print-this@proxy.test:3128", vec![]).unwrap_err();
    assert!(auth.is_message("ai.extensions.a4fe93bc52ca"));
    for language in [Language::ZhCn, Language::En] {
        assert!(!auth.display_in(language).contains("never-print-this"));
    }
    for url in ["http://", "http://proxy.test:70000", "http://proxy.test:0", "http://a,b",
        "http://a;https=b", "http://proxy.test/?option", "https://proxy.test/path"] {
        assert!(proxy_launch_args(url, vec![]).is_err(), "{url}");
    }
    let endpoint = proxy_launch_args("http://proxy.test/path", vec![]).unwrap_err();
    assert!(endpoint.is_message("workflow.browser_proxy.invalid_endpoint"));
    assert!(endpoint.display_in(Language::ZhCn).contains("代理地址"));
    assert!(endpoint.display_in(Language::En).contains("proxy address"));

    let dir = tempfile::tempdir().unwrap();
    stub_runtime(dir.path());
    let direct = direct_proxy_config(dir.path()).unwrap();
    fs::write(&direct, b"{}").unwrap();
    let modified = session_command(dir.path(), &dir.path().join("output"), &[]).unwrap_err();
    assert!(modified.is_message("workflow.browser_proxy.modified_direct_config"));
    assert!(modified.display_in(Language::ZhCn).contains("直连配置"));
    assert!(modified.display_in(Language::En).contains("direct connection configuration"));
    assert_eq!(fs::read(direct).unwrap(), b"{}");
    let resources = [auth, endpoint, modified].map(|error| {
        let GitError::Localized(message) = error else { panic!("应保留代理错误的本地化身份") };
        message.message
    });
    crate::ui_i18n::validate(&resources).unwrap();
}

#[test]
fn edge_proxy_sessions_isolate_config_output_and_environment_without_launching() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    let node = stub_runtime(data);
    let mut files = Vec::new();
    for (id, server) in [("first run", "http://a.test:8081"), ("second run", "https://b.test:8443"),
        ("direct", "")] {
        let output = data.join(id);
        let args = if server.is_empty() { vec![] } else {
            proxy_launch_args(server, vec![format!("{id}.test").replace(' ', "-")]).unwrap()
        };
        let (command, file) = session_command(data, &output, &args).unwrap();
        let command = command.as_std();
        assert_eq!(command.get_program(), node.as_os_str());
        let args: Vec<_> = command.get_args().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(args[0], cli_path(data).to_str().unwrap());
        assert_eq!(&args[1..7], ["--browser", "msedge", "--isolated", "--timeout-navigation", "25000", "--config"]);
        let path = Path::new(args[7]);
        assert_eq!(&args[8..], ["--output-dir", output.to_str().unwrap()]);
        let config: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        if server.is_empty() {
            assert!(file.is_none());
            assert_eq!(path, direct_proxy_config(data).unwrap());
            assert_eq!(config["browser"]["launchOptions"]["args"], serde_json::json!(["--no-proxy-server"]));
        } else {
            let file = file.unwrap();
            assert_eq!(path, &*file);
            assert_eq!(config["browser"]["launchOptions"]["args"], serde_json::json!([
                format!("--proxy-server={server}"),
                format!("--proxy-bypass-list=<-loopback>;{}.test", id.replace(' ', "-"))
            ]));
            files.push(file);
        }
        for name in ["HTTP_PROXY", "https_proxy", "ALL_PROXY", "NO_PROXY", "no_proxy", "npm_config_no_proxy",
            "NODE_USE_ENV_PROXY", "PLAYWRIGHT_MCP_CONFIG", "PLAYWRIGHT_MCP_PROXY_SERVER",
            "PLAYWRIGHT_MCP_PROXY_BYPASS", "PLAYWRIGHT_DISABLE_FORCED_CHROMIUM_PROXIED_LOOPBACK",
            "PLAYWRIGHT_MCP_CDP_ENDPOINT", "PLAYWRIGHT_MCP_EXECUTABLE_PATH"] {
            assert!(command.get_envs().any(|(key, value)| {
                let key = key.to_string_lossy();
                value.is_none() && if cfg!(windows) { key.eq_ignore_ascii_case(name) } else { key == name }
            }), "{name}");
        }
    }
    let first = files[0].to_path_buf();
    let second = files[1].to_path_buf();
    assert_ne!(first, second);
    drop(files.pop());
    assert!(first.is_file() && !second.exists());
    drop(files);
    assert!(!first.exists());
    assert!(runtime_dir(data).join("direct-browser.json").is_file());
}

#[cfg(windows)]
#[test]
#[ignore = "需要已安装的 Windows 系统 Edge，使用临时用户目录和本机回环原站、代理"]
fn edge_proxy_windows_headless_loopback_routes() {
    use std::io::{BufRead, BufReader, ErrorKind};
    use std::net::{Ipv4Addr, TcpListener};

    struct TestEdge(std::process::Child);
    impl Drop for TestEdge {
        fn drop(&mut self) {
            // 超时或断言失败时只回收本次启动的进程，不按名称终止其它 Edge。
            if !matches!(self.0.try_wait(), Ok(Some(_))) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }

    let edge = ["ProgramFiles(x86)", "ProgramFiles", "ProgramW6432"].into_iter()
        .filter_map(std::env::var_os)
        .map(|root| PathBuf::from(root).join("Microsoft/Edge/Application/msedge.exe"))
        .find(|path| path.is_absolute() && path.is_file())
        .expect("未找到系统安装的 Microsoft Edge，此测试不会下载浏览器");
    for (case, host, rule, expected) in [
        ("loopback", "127.0.0.1", None, "proxy"),
        ("excluded", "127.0.0.1", Some("127.0.0.1"), "origin"),
        ("root", "example.test", Some("*.example.test"), "proxy"),
        ("subdomain", "child.example.test", Some("*.example.test"), "origin"),
    ] {
        let profile = tempfile::tempdir().unwrap();
        let origin = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        origin.set_nonblocking(true).unwrap();
        proxy.set_nonblocking(true).unwrap();
        let authority = format!("{host}:{}", origin.local_addr().unwrap().port());
        let path = format!("/edge-proxy-test/{case}");
        let url = format!("http://{authority}{path}");
        let args = proxy_launch_args(&format!("http://{}", proxy.local_addr().unwrap()),
            rule.into_iter().map(str::to_owned).collect()).unwrap();
        let mut user_data = std::ffi::OsString::from("--user-data-dir=");
        user_data.push(profile.path());
        // 两个保留测试域名只解析到原站，其余名称禁止解析。代理固定为回环地址。
        let mut command = Command::new(&edge);
        command.current_dir(profile.path()).arg(user_data).args(args).args([
            "--headless=new", "--dump-dom", "--no-first-run", "--no-default-browser-check",
            "--disable-background-networking", "--disable-background-mode", "--disable-component-update",
            "--disable-default-apps", "--disable-extensions", "--disable-sync", "--disable-quic",
            "--disable-domain-reliability", "--no-pings",
            "--disable-features=HttpsUpgrades,msAutomaticHttps,UseDnsHttpsSvcbAlpn,DnsOverHttps",
            "--host-resolver-rules=MAP example.test 127.0.0.1, MAP child.example.test 127.0.0.1, MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
        ]).arg(&url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"] { command.env_remove(name); }
        let mut browser = TestEdge(command.spawn().expect("未能启动临时 Edge 实例"));
        let mut hits = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            // 原站接收相对路径，HTTP 代理接收绝对 URL。只记录本次导航，不计预连接和图标请求。
            for (route, listener, target) in [("origin", &origin, &path), ("proxy", &proxy, &url)] {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(err) if err.kind() == ErrorKind::WouldBlock => continue,
                    Err(err) => panic!("{case} 的 {route} 监听失败：{err}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
                stream.set_write_timeout(Some(Duration::from_secs(1))).unwrap();
                let headers: Vec<_> = BufReader::new(&stream).take(16 * 1024).lines()
                    .map_while(std::result::Result::ok).take_while(|line| !line.is_empty()).collect();
                let request = format!("GET {target} HTTP/1.1");
                let matches = headers.first() == Some(&request) && headers.iter().any(|line| {
                    line.split_once(':').is_some_and(|(name, value)|
                        name.eq_ignore_ascii_case("host") && value.trim() == authority)
                });
                // 代理直接合成响应，永不拨号、转发或建立 CONNECT 隧道。
                let (status, body) = if matches {
                    hits.push(route);
                    ("200 OK", "<!doctype html><link rel=icon href=data:,><p>ok</p>")
                } else {
                    ("403 Forbidden", "")
                };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
            if let Some(status) = browser.0.try_wait().unwrap() {
                assert!(status.success(), "{case} 的 Edge 异常退出：{status}，收到 {hits:?}");
                break;
            }
            assert!(Instant::now() < deadline, "{case} 的 Edge 超时，收到 {hits:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!hits.is_empty() && hits.iter().all(|&route| route == expected),
            "{case} 应只由 {expected} 收到导航请求，实际为 {hits:?}");
    }
}
