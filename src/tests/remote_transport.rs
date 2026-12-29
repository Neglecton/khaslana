use super::*;
use crate::proxy::tunnel::{PROXY_AUTH, PROXY_CONNECT, PROXY_REJECTED, PROXY_TLS, PROXY_TUNNEL};
use base64::{Engine, engine::general_purpose::STANDARD};

fn decode_powershell(command: &str) -> String {
    let payload = command
        .strip_prefix("powershell.exe -NoLogo -NoProfile -NonInteractive -EncodedCommand ")
        .unwrap();
    assert!(command.len() < 8191);
    let bytes = STANDARD.decode(payload).unwrap();
    assert_eq!(bytes.len() % 2, 0);
    let words = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect::<Vec<_>>();
    String::from_utf16(&words).unwrap()
}

#[test]
fn endpoints_bind_actual_host_and_port_without_userinfo() {
    let target = endpoint("NAS.home", 2222).unwrap();
    assert_eq!(target.host, "nas.home");
    assert_eq!(target.port, 2222);
    let ip = endpoint("[2001:db8::1]", 22).unwrap();
    assert_eq!(ip.host, "2001:db8::1");
    assert_eq!(ip.port, 22);
    assert_eq!(endpoint("2001:db8::1", 22).unwrap(), ip);
    for host in [
        "",
        "user@example.org",
        "host:23",
        "[bad]",
        "a\nb",
        "a/b",
        "host?x",
        "a#b",
    ] {
        assert!(
            endpoint(host, 22)
                .unwrap_err()
                .is_message(ssh_host_trust::INVALID_ENDPOINT.key)
        );
    }
    assert!(endpoint("example.org", 0).is_err());
    assert_eq!(host_algorithm(HostKeyType::Ed25519).unwrap(), "ssh-ed25519");
    assert_eq!(
        host_algorithm(HostKeyType::Ecdsa521).unwrap(),
        "ecdsa-sha2-nistp521"
    );
    assert!(
        host_algorithm(HostKeyType::Unknown)
            .unwrap_err()
            .is_message(ssh_host_trust::MISSING_RAW_KEY.key)
    );
}

#[test]
fn posix_git_quotes_every_argument_and_keeps_stdin_binary() {
    let stdin = b"\x00\xff\n\r\x1a";
    let (command, input) = test_command(
        false,
        "/data/a'b",
        Some(&[
            "-c",
            "core.quotePath=false",
            "log",
            "--",
            "$(touch x); `x`\n\"",
            "",
        ]),
        stdin,
    );
    assert!(command.ends_with(
        "git '-C' '/data/a'\\''b' '-c' 'core.quotePath=false' 'log' '--' '$(touch x); `x`\n\"' ''"
    ));
    assert!(command.contains("GIT_TERMINAL_PROMPT=0"));
    assert!(!command.contains("--literal-pathspecs"));
    assert_eq!(input, stdin);
    let (home, _) = test_command(false, "", Some(&["--version"]), &[]);
    assert!(home.ends_with("git '--version'"));
    for windows in [false, true] {
        assert!(commands::git(windows, "", &["bad\0arg"], &[]).is_err());
        assert!(commands::git(windows, "", &[&"x".repeat(128 * 1024)], &[]).is_err());
    }
}

#[test]
fn powershell_receives_only_static_code_and_raw_bytes() {
    let path = "C:\\工作区\\a'b&%x%";
    let data = b"\x00\xff\r\n\x1a\x80";
    let (command, input) = test_command(
        true,
        path,
        Some(&["-c", "a.b=a b", "show", "", "x\"y", "q\\", "$(exit 7)"]),
        data,
    );
    let (other, _) = test_command(true, "D:/", Some(&["status"]), &[]);
    assert_eq!(command, other);
    let script = decode_powershell(&command);
    assert!(script.contains(".StandardOutput.BaseStream.CopyToAsync"));
    assert!(script.contains(".StandardError.BaseStream.CopyToAsync"));
    assert!(script.contains(".StandardInput.BaseStream"));
    assert!(!script.contains("Invoke-Expression"));
    let size = u32::from_le_bytes(input[..4].try_into().unwrap()) as usize;
    assert_eq!(
        std::str::from_utf8(&input[4..4 + size]).unwrap(),
        r#""-C" "C:/工作区/a'b&%x%" "-c" "a.b=a b" "show" "" "x\"y" "q\\" "$(exit 7)""#
    );
    assert_eq!(&input[4 + size..], data);
    assert!(commands::git(true, "", &[&"字".repeat(32_000)], &[]).is_err());
}

#[test]
fn windows_exit_frame_keeps_binary_and_rejects_incomplete_results() {
    let output = |status, stdout: &[u8]| CommandOutput {
        status,
        stdout: stdout.to_vec(),
        stderr: b"\xff\0err".to_vec(),
    };
    let parsed =
        commands::windows_result(output(0, b"\0\xffKLADO_EXIT:00000000KLADO_EXIT:00000080"))
            .unwrap();
    assert_eq!(parsed.status, 128);
    assert_eq!(parsed.stdout, b"\0\xffKLADO_EXIT:00000000");
    assert_eq!(parsed.stderr, b"\xff\0err");
    assert_eq!(
        commands::windows_result(output(0, b"KLADO_EXIT:FFFFFFFF"))
            .unwrap()
            .status,
        -1
    );
    for bad in [
        output(0, b""),
        output(0, b"KLADO_EXIT:0000000"),
        output(0, b"KLADO_EXIT:0000000x"),
        output(1, b"KLADO_EXIT:00000000"),
    ] {
        assert!(
            commands::windows_result(bad)
                .unwrap_err()
                .is_message(PROTOCOL.key)
        );
    }
}

#[test]
fn directory_fallback_uses_literal_paths_and_nul_records() {
    let (posix, data) = test_command(false, "-a'b\n$(false)", None, &[]);
    assert!(posix.ends_with("sh '-a'\\''b\n$(false)'"));
    assert!(data.is_empty());
    let (windows, data) = test_command(true, "C:\\目录\\[abc]", None, &[]);
    assert!(decode_powershell(&windows).contains("EnumerateDirectories"));
    assert_eq!(data, "C:/目录/[abc]".as_bytes());
    assert!(decode_powershell(&test_probe(true)).contains("git.exe --version"));
    assert!(test_probe(false).contains("git --version"));
    let listed =
        directory::parse(b"/home/a/\0line\nbreak\0.hidden\0a\\b\0.hidden\0", false).unwrap();
    assert_eq!(listed.path, "/home/a");
    assert_eq!(
        listed.directories,
        ["/home/a/.hidden", "/home/a/a\\b", "/home/a/line\nbreak"]
    );
    assert_eq!(
        directory::parse(b"/\0abc\0", false).unwrap().directories,
        ["/abc"]
    );
    assert!(
        directory::parse(b"/empty\0", false)
            .unwrap()
            .directories
            .is_empty()
    );
}

#[test]
fn windows_drives_and_sftp_absolute_paths_round_trip() {
    assert_eq!(directory::normalize("", true).unwrap(), "");
    assert_eq!(directory::normalize("D:", true).unwrap(), "D:/");
    let drives = directory::parse(b"/\0D:\0C:/\0", true).unwrap();
    assert_eq!(drives.directories, ["C:/", "D:/"]);
    let listed = directory::parse(b"/C:/\0Users\0work tree\0", true).unwrap();
    assert_eq!(listed.path, "C:/");
    assert_eq!(listed.directories, ["C:/Users", "C:/work tree"]);
    let child = directory::parse(b"C:\\Users\\\0new\0", true).unwrap();
    assert_eq!(child.path, "C:/Users");
    assert_eq!(child.directories, ["C:/Users/new"]);
    for path in ["X:relative", "\\\\server\\share", "C:/a:b", "/bad", "x\0y"] {
        assert!(directory::normalize(path, true).is_err());
    }
    for malformed in [
        b"bad\0".as_slice(),
        b"/missing-final-nul",
        b"/\0../x\0",
        b"/\0..\0",
        b"/\0bad\xff\0",
    ] {
        assert!(directory::parse(malformed, false).is_err());
    }
    assert!(directory::parse(b"C:/\0..\\bad\0", true).is_err());
    assert!(directory::parse(b"/\0abc\0", true).is_err());
}

#[test]
fn size_queries_reject_rooted_paths_traversal_and_windows_devices() {
    for windows in [false, true] {
        let root = if windows { "D:/repo" } else { "/home/repo" };
        for bad in [
            "",
            "..",
            ".",
            "./a",
            "dir/../file",
            "dir/",
            "/etc/passwd",
            "dir//file",
            "x\0y",
        ] {
            assert!(commands::size(windows, root, bad).is_none());
        }
        assert!(commands::size(windows, "relative", "file").is_none());
    }
    for bad in [
        "X:/abs",
        "..\\file",
        "file::$DATA",
        "nUl.txt",
        "COM2.log",
        "z/.. /a",
        "AUX",
        "LPT¹",
    ] {
        assert!(commands::size(true, "D:/repo", bad).is_none());
    }
    let (command, input) = test_size_command(true, "D:\\repo", "工作区/$x'[1]");
    assert_eq!(input, "D:/repo\0size\0工作区/$x'[1]".as_bytes());
    let code = decode_powershell(&command);
    assert!(code.contains("ReparsePoint"));
    assert!(!code.contains("工作区"));
    let (posix, input) = test_size_command(false, "/tmp/repo", "sub/a'b");
    assert!(input.is_empty());
    assert!(posix.contains("[ ! -L"));
    assert!(posix.ends_with("sh '/tmp/repo' size 'sub/a'\\''b'"));
}

#[test]
fn batched_file_checks_keep_positions_and_reject_truncated_or_malformed_replies() {
    let (cmd, input) = test_file_checks_command(true, "D:/repo", &["a", "dir/../b", "AUX.txt", "文/c"]);
    assert_eq!(input, "D:/repo\0check\0a\0\0\0文/c".as_bytes());
    assert!(!decode_powershell(&cmd).contains("文/c"));
    let (cmd, input) = test_file_checks_command(false, "/root", &["a\nb", "../bad", "sub/'$1"]);
    assert!(input.is_empty());
    assert!(cmd.ends_with("sh '/root' check 'a\nb' '' 'sub/'\\''$1'"));
    let long = "a".repeat(8192);
    let (cmd, count) = commands::file_checks(false, "/root", &[long.as_str(); 32]).unwrap();
    assert!((1..32).contains(&count) && cmd.exec.len() <= 120 * 1024);
    let (_, count) = commands::file_checks(true, "D:/repo", &["a"; 513]).unwrap();
    assert_eq!(count, 512);

    let parse = |status, data: &[u8]| commands::parse_checks(&CommandOutput {
        status, stdout: data.to_vec(), stderr: Vec::new(),
    }, 3);
    assert_eq!(parse(0, b"101").unwrap(), [true, false, true]);
    for bytes in [b"10".as_slice(), b"10x", b"1111", b"11\n"] {
        assert!(parse(0, bytes).unwrap_err().is_message(PROTOCOL.key));
    }
    assert!(parse(1, b"111").is_err());
}

#[test]
fn size_query_only_accepts_successful_decimal_metadata() {
    let parse = |status, output: &[u8]| {
        commands::parse_size(&CommandOutput {
            status,
            stdout: output.to_vec(),
            stderr: Vec::new(),
        })
    };
    assert_eq!(parse(0, b"0"), Some(0));
    assert_eq!(parse(0, b"4294967296\r\n"), Some(4294967296));
    assert_eq!(parse(1, b"123"), None);
    for invalid in [
        b"".as_slice(),
        b"-1",
        b"5 8",
        b"4\n9",
        b"18446744073709551616",
        b"\xff",
    ] {
        assert_eq!(parse(0, invalid), None);
    }
}

#[test]
fn cancelled_and_expired_operations_never_call_ssh() {
    let cancelled = AtomicBool::new(true);
    let deadline = Deadline::new(&cancelled, COMMAND_TIMEOUT);
    assert!(
        deadline
            .retry::<()>(|| panic!("已取消的任务不应调用 SSH"))
            .unwrap_err()
            .is_message(CANCELLED.key)
    );
    cancelled.store(false, Ordering::Release);
    let expired = Deadline::new(&cancelled, Duration::ZERO);
    assert!(
        expired
            .retry::<()>(|| panic!("超时的任务不应调用 SSH"))
            .unwrap_err()
            .is_message(TIMEOUT.key)
    );
    let outcome = deadline.retry::<()>(|| {
        cancelled.store(true, Ordering::Release);
        Err(ssh2::Error::from_errno(ErrorCode::Session(
            libssh2_sys::LIBSSH2_ERROR_EAGAIN,
        )))
    });
    assert!(outcome.unwrap_err().is_message(CANCELLED.key));
}

#[test]
fn directory_realpath_restores_the_session_after_retry_failure_and_cancellation() {
    let session = Session::new().unwrap();
    session.set_blocking(false);
    session.set_timeout(500);
    let cancelled = AtomicBool::new(false);
    let deadline = Deadline::new(&cancelled, COMMAND_TIMEOUT);
    let assert_restored = || {
        assert!(!session.is_blocking());
        assert_eq!(session.timeout(), 500);
    };
    let mut attempts = 0;
    let path = directory::resolve_path(&session, &deadline, || {
        assert!(session.is_blocking());
        attempts += 1;
        if attempts == 1 {
            return Err(ssh2::Error::from_errno(ErrorCode::Session(libssh2_sys::LIBSSH2_ERROR_TIMEOUT)));
        }
        assert!(session.timeout() > 500);
        Ok("/home".into())
    }).unwrap().unwrap();
    assert_eq!(path, std::path::Path::new("/home"));
    assert_eq!(attempts, 2);
    assert_restored();

    let denied = ErrorCode::SFTP(libssh2_sys::LIBSSH2_FX_PERMISSION_DENIED);
    let result = directory::resolve_path(&session, &deadline, || Err(ssh2::Error::from_errno(denied)));
    assert_eq!(result.unwrap().unwrap_err().code(), denied);
    assert_restored();

    let result = directory::resolve_path(&session, &deadline, || {
        cancelled.store(true, Ordering::Release);
        Ok("/late".into())
    });
    assert!(result.unwrap_err().is_message(CANCELLED.key));
    assert_restored();
}

#[test]
fn proxy_and_cancel_guards_precede_network_and_authentication() {
    let storage = AppStorage::open_in_memory().unwrap();
    let target = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    target.set_nonblocking(true).unwrap();
    let device = DeviceProfile {
        id: "test".into(),
        name: "offline".into(),
        host: "127.0.0.1".into(),
        port: target.local_addr().unwrap().port(),
        username: "sensitive-user".into(),
        auth: DeviceAuth::Password,
        remember: false,
        use_proxy: true,
    };
    let cancel = Arc::new(AtomicBool::new(true));
    let connect = |proxy: &NetworkProxySettings| {
        SshConnection::connect(
            &device,
            "sensitive-password",
            proxy,
            &ssh_host_trust::RejectHostTrust,
            cancel.clone(),
            &storage,
        )
        .err()
        .unwrap()
    };
    assert!(connect(&NetworkProxySettings::default()).is_message(CANCELLED.key));
    cancel.store(false, Ordering::Release);
    let mut proxy = NetworkProxySettings {
        mode: crate::proxy::NetworkProxyMode::Custom,
        exclusions: String::new(),
        ..Default::default()
    };
    proxy.custom.https_proxy = format!("https://{}", target.local_addr().unwrap());
    proxy.custom.socks5_proxy = "socks5://sensitive-proxy@127.0.0.1:0".into();
    let failure = connect(&proxy);
    assert_eq!(failure.message_key(), proxy.validate().unwrap_err().message_key());
    assert!(!format!("{failure:?}").contains("sensitive-"));

    let snapshot = DeviceProxy::resolve(&NetworkProxySettings::default()).unwrap();
    for stale in [
        snapshot.route("other.invalid", true).unwrap(),
        snapshot.route(&device.host, false).unwrap(),
    ] {
        let result = SshConnection::connect_with_route(
            &device,
            "sensitive-password",
            &stale,
            &ssh_host_trust::RejectHostTrust,
            cancel.clone(),
            &storage,
        );
        assert!(matches!(result, Err(ref e) if e.is_message(STALE_ROUTE.key)));
    }
    assert_eq!(
        target.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

#[test]
fn connect_proxy_errors_never_fall_back_or_disclose_credentials() {
    use crate::language::Language;
    use crate::remote_workspace::integration::{ProxyReply, with_connect_proxy};
    let target = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    target.set_nonblocking(true).unwrap();
    let device = DeviceProfile {
        id: "loopback".into(),
        name: "loopback".into(),
        host: "127.0.0.1".into(),
        port: target.local_addr().unwrap().port(),
        username: "sensitive-ssh-user".into(),
        auth: DeviceAuth::Password,
        remember: false,
        use_proxy: true,
    };
    let storage = AppStorage::open_in_memory().unwrap();
    for (reply, kind, expected) in [
        (ProxyReply::AuthRequired, DeviceRouteKind::Http, PROXY_AUTH),
        (ProxyReply::Forbidden, DeviceRouteKind::Http, PROXY_REJECTED),
        (ProxyReply::InvalidTls, DeviceRouteKind::Https, PROXY_TLS),
    ] {
        let failure = with_connect_proxy(device.port, reply, |settings| {
            let route = DeviceProxy::resolve(settings).unwrap().route(&device.host, true).unwrap();
            assert_eq!(route.kind(), kind);
            SshConnection::connect(
                &device,
                "sensitive-ssh-password",
                settings,
                &ssh_host_trust::RejectHostTrust,
                Arc::new(AtomicBool::new(false)),
                &storage,
            ).err().unwrap()
        });
        assert!(failure.is_message(expected.key), "{:?}", failure.message_key());
        assert!(!format!("{failure:?}").contains("sensitive-"));
        for language in [Language::ZhCn, Language::En] {
            let text = failure.display_in(language);
            assert!(!text.contains("sensitive-"));
            if expected.key == PROXY_REJECTED.key {
                assert_eq!(text, crate::ui_i18n::format_in(language, expected, &[("status", "403")]));
            }
        }
        assert_eq!(target.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }
}

#[test]
fn connection_reuses_session_except_after_interrupted_io() {
    // 不挂接 socket。只测试串行借用、取消与会话失效规则。
    let connection = SshConnection {
        session: Mutex::new(Some(SessionHandle {
            ssh: Session::new().unwrap(),
            socket: None,
        })),
        windows: false,
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let code = connection.with_session(|_, _| {
        assert!(connection.is_connected());
        Ok(128)
    });
    assert_eq!(code.unwrap(), 128);
    assert!(
        connection
            .with_session::<()>(|_, _| Err(error(LIST_FAILED)))
            .is_err()
    );
    assert!(connection.is_connected());
    assert!(
        connection
            .with_session::<()>(|_, _| Err(error(TIMEOUT)))
            .is_err()
    );
    assert!(!connection.is_connected());
    assert!(
        connection
            .with_session::<()>(|_, _| panic!("不能重用中断的会话"))
            .unwrap_err()
            .is_message(DISCONNECTED.key)
    );
    connection.cancel.store(true, Ordering::Release);
    assert!(connection.list("").unwrap_err().is_message(CANCELLED.key));
}

#[test]
fn stdout_and_stderr_share_one_byte_limit() {
    let mut remaining = 5;
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    assert!(drain(&mut &b"abc"[..], &mut stdout, &mut remaining).unwrap());
    assert!(drain(&mut &b"\x00\xff"[..], &mut stderr, &mut remaining).unwrap());
    assert!(!drain(&mut &b""[..], &mut stdout, &mut remaining).unwrap());
    assert!(
        drain(&mut &b"x"[..], &mut stderr, &mut remaining)
            .unwrap_err()
            .is_message(LIMIT.key)
    );
    assert_eq!(stdout, b"abc");
    assert_eq!(stderr, b"\x00\xff");
}

#[test]
fn all_transport_errors_are_localized_without_server_or_credential_data() {
    use crate::language::Language;
    let messages = [
        STALE_ROUTE,
        PROXY_CONNECT,
        PROXY_AUTH,
        PROXY_TUNNEL,
        PROXY_TLS,
        CONNECT,
        HANDSHAKE,
        AUTH,
        PRIVATE_KEY,
        CANCELLED,
        TIMEOUT,
        DISCONNECTED,
        NO_GIT,
        NO_SHELL,
        PROTOCOL,
        INVALID_ARGUMENT,
        LIMIT,
        LIST_FAILED,
    ];
    crate::ui_i18n::validate(&messages).unwrap();
    for message in messages {
        assert_eq!(error(message).display_in(Language::ZhCn), message.zh);
        assert_eq!(error(message).display_in(Language::En), message.en);
    }
}
