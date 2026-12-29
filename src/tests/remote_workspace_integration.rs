//! cargo test --lib remote_workspace_integration_loopback -- --ignored --nocapture
//! 需本机 Git、Python 3 + Paramiko。KHASLANA_TEST_PYTHON 可指定解释器绝对路径。
//! Windows 默认走 cmd / PowerShell；可另设 KLADO_TEST_POSIX_SHELL 为 Git Bash 的 sh.exe 绝对路径。
use super::transport::{test_command, test_file_checks_command, test_probe, test_size_command};
use super::{
    CommandOutput, DeviceAuth, DeviceProfile, DeviceProxy, DeviceRouteKind, RemoteExecutor,
    SshConnection,
};
use crate::git::remote_workspace::{self as remote, RemoteSnapshot, WriteAction};
use crate::git::test_support::{cli::{cli_init, git}, proxy_tls};
use crate::proxy::{NetworkProxyMode, NetworkProxySettings};
use crate::ssh_host_trust::{
    HostTrustDecision, HostTrustProvider, HostTrustRequest, KnownHostStatus, fingerprint,
    is_security_error,
};
use crate::ssh_keys::{GenerateSshKeyRequest, KeyProtection, SshKeyManager};
use crate::{AppStorage, ChangeState, DiffEncodingChoice, DiffLineKind, DiffScope, HistoryScope};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

const HOME: &str = "KLADO_REMOTE_WORKSPACE_TEST_HOME";
const HOST: &str = "127.0.0.1";
const FILE: &str = "tracked file's.txt";
const UNTRACKED: &str = "nested/草稿 'a' [1].txt";

#[test]
#[ignore = "显式离线 SSH 回环测试，需要 Python/Paramiko 和本机 Git"]
fn remote_workspace_integration_loopback() {
    // 独立测试进程避免并行用例观察到 HOME 或 Git 配置变化。只传启动所需的环境，
    // 不继承代理、凭据助手、SSH agent、GIT_DIR、GIT_CONFIG_* 或编辑器设置。
    let dirs = [
        HOME,
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "PROGRAMDATA",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "TEMP",
        "TMP",
        "TMPDIR",
    ];
    if let Some(home) = env::var_os(HOME) {
        for key in dirs {
            assert_eq!(env::var_os(key).as_ref(), Some(&home));
        }
        let root = Path::new(&home);
        assert_eq!(
            env::current_dir().unwrap().canonicalize().unwrap(),
            root.canonicalize().unwrap()
        );
        assert!(root.read_dir().unwrap().next().is_none());
        run_isolated(root);
        return;
    }
    let home = tempfile::Builder::new()
        .prefix("klado-ssh-")
        .tempdir()
        .unwrap();
    let name = concat!(module_path!(), "::remote_workspace_integration_loopback");
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args([
            "--ignored",
            "--exact",
            name.split_once("::").unwrap().1,
            "--nocapture",
        ])
        .current_dir(home.path())
        .env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "PATHEXT",
        "COMSPEC",
        "KHASLANA_TEST_PYTHON",
        "KLADO_TEST_POSIX_SHELL",
    ] {
        if let Some(value) = env::var_os(key) {
            child.env(key, value);
        }
    }
    for key in dirs {
        child.env(key, home.path());
    }
    proxy_tls::configure(&mut child, home.path());
    assert!(child.status().unwrap().success(), "隔离回环测试失败");
}

struct Server {
    child: Child,
    pipe: Mutex<(ChildStdin, mpsc::Receiver<String>)>,
}

impl Server {
    fn start(home: &Path) -> Self {
        let python = env::var_os("KHASLANA_TEST_PYTHON")
            .unwrap_or_else(|| if cfg!(windows) { "python" } else { "python3" }.into());
        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tests/remote_workspace_server.py");
        let mut child = Command::new(python)
            .args(["-I", "-B", "-u"])
            .arg(script)
            .current_dir(home.join("browse"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("需要含 Paramiko 的 Python，可设置 KHASLANA_TEST_PYTHON");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, recv) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            pipe: Mutex::new((stdin, recv)),
        }
    }

    fn request(&self, message: Value) -> Value {
        let mut pipe = self.pipe.lock().unwrap();
        writeln!(pipe.0, "{message}").unwrap();
        pipe.0.flush().unwrap();
        let line = pipe
            .1
            .recv_timeout(Duration::from_secs(15))
            .expect("回环测试端未响应");
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["op"], message["op"]);
        reply
    }

    fn permit(&self, (command, input): (String, Vec<u8>)) {
        self.request(json!({"op": "permit", "command": command, "input": STANDARD.encode(input)}));
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // 断言失败也先让服务回收通道与 Git 子进程，超时再强制终止。
        let pipe = self.pipe.get_mut().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(pipe.0, "{}", json!({"op": "stop"}));
        for _ in 0..100 {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Trust {
    host: &'static str,
    port: u16,
    raw: Vec<u8>,
    prompts: AtomicUsize,
}

impl HostTrustProvider for Trust {
    fn request(&self, request: HostTrustRequest) {
        assert_eq!(request.endpoint.host, self.host);
        assert_eq!(request.endpoint.port, self.port);
        assert_eq!(request.algorithm, "ssh-ed25519");
        assert_eq!(request.fingerprint, fingerprint(&self.raw));
        assert_eq!(request.known_host_status, KnownHostStatus::Unknown);
        let decision = match self.prompts.fetch_add(1, Ordering::SeqCst) {
            0 => HostTrustDecision::Reject,
            1 => HostTrustDecision::TrustAndSave,
            _ => panic!("保存主机密钥后不应再请求信任"),
        };
        request.response.send(decision).unwrap();
    }
}

fn secret() -> String {
    let mut bytes = [0; 24];
    getrandom::fill(&mut bytes).unwrap();
    STANDARD.encode(bytes)
}

fn connect(
    device: &DeviceProfile,
    secret: &str,
    trust: &Trust,
    db: &AppStorage,
) -> crate::Result<SshConnection> {
    SshConnection::connect(
        device,
        secret,
        &NetworkProxySettings::default(),
        trust,
        Arc::new(AtomicBool::new(false)),
        db,
    )
}

fn run_isolated(home: &Path) {
    let bare = home.join("upstream.git");
    let work = home.join("browse/work tree");
    fs::create_dir(&bare).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::write(home.join("browse/ignore.txt"), "file").unwrap();
    git(&bare, &["init", "--bare", "--template=", "-b", "main"]);
    cli_init(&work, "sha1");
    fs::write(work.join(FILE), "before\n").unwrap();
    git(&work, &["add", "--", FILE]);
    git(&work, &["commit", "-m", "seed"]);
    git(&work, &["branch", "topic"]);
    git(&work, &["remote", "add", "origin", "../../upstream.git"]);
    git(&work, &["push", "-u", "origin", "main"]);
    fs::write(work.join(FILE), "after 修改\n").unwrap();
    let root = git(&work, &["rev-parse", "--show-toplevel"]);
    let root = root.trim_end();
    let git_bash = cfg!(windows) && env::var_os("KLADO_TEST_POSIX_SHELL").is_some();
    let windows = cfg!(windows) && !git_bash;
    // Git Bash 的 pwd 是 /c/...，而同一环境中的 git.exe --show-toplevel 返回 C:/...。
    let listed = if git_bash {
        assert_eq!(root.as_bytes().get(1..3), Some(&b":/"[..]));
        format!("/{}{}", root[..1].to_ascii_lowercase(), &root[2..])
    } else {
        root.to_owned()
    };
    let (parent, _) = listed.rsplit_once('/').unwrap();

    let database = home.join("isolated.sqlite3");
    let db = Arc::new(AppStorage::open(&database).unwrap());
    let manager = SshKeyManager::new(db.clone());
    let passphrase = secret();
    let key = manager
        .generate(GenerateSshKeyRequest {
            display_name: "loopback".into(),
            comment: "temporary".into(),
            protection: KeyProtection::Passphrase(passphrase.clone()),
        })
        .unwrap();
    let path = manager.private_key_path(&key.id).unwrap();
    assert!(key.encrypted && path.starts_with(home));
    drop(manager);
    let username = format!("ws{:016x}", getrandom::u64().unwrap());
    let password = secret();
    let server = Server::start(home);
    // 身份、临时密码和授权仅经匿名管道传给子进程，不进入参数、环境、日志或 Keyring。
    let mut probes = vec![test_probe(false)];
    if windows {
        probes.push(test_probe(true));
    }
    let proxy_user = format!("proxy@{}", secret());
    let proxy_password = format!("密:+%#{}", secret());
    let ready = server.request(
        json!({"op": "ready", "username": username, "password": password,
        "proxy_user": proxy_user, "proxy_password": proxy_password,
        "public": key.public_key.split_whitespace().nth(1).unwrap(), "probes": probes}),
    );
    let trust = Trust {
        host: HOST,
        port: u16::try_from(ready["port"].as_u64().unwrap()).unwrap(),
        raw: STANDARD.decode(ready["key"].as_str().unwrap()).unwrap(),
        prompts: AtomicUsize::new(0),
    };
    let mut device = DeviceProfile {
        id: username.clone(),
        name: "loopback".into(),
        host: HOST.into(),
        port: trust.port,
        username,
        auth: DeviceAuth::Password,
        remember: false,
        use_proxy: true,
    };
    let rejected = connect(&device, &password, &trust, &db);
    assert!(matches!(rejected, Err(ref e) if is_security_error(e)));
    assert_eq!(server.request(json!({"op":"stats"}))["attempts"], 0);
    assert!(db.load_ssh_host_pin(HOST, trust.port).unwrap().is_none());
    let password_conn = connect(&device, &password, &trust, &db).unwrap();
    assert_eq!(password_conn.is_windows(), windows);
    // 模拟仅允许 Git 的设备。未启用 SFTP 且拒绝执行目录命令时，仍可用同一会话访问已知仓库。
    let denied = password_conn.list("").unwrap_err();
    assert!(denied.is_message("remote.ssh.list_failed"), "{denied}");
    assert!(password_conn.is_connected());
    server.permit(test_command(windows, root, Some(&["rev-parse", "--show-toplevel"]), &[]));
    let output = password_conn.git(root, &["rev-parse", "--show-toplevel"], &[]).unwrap();
    assert_eq!(output.status, 0);
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim_end(), root);
    server.permit(test_command(windows, parent, None, &[]));
    let listing = password_conn.list(parent).unwrap();
    assert_eq!(listing.path, parent);
    assert_eq!(listing.directories, [listed.as_str()]);
    // 再开启只提供固定目录的 SFTP 子系统。不授权 shell 后备，确认空路径、盘符、
    // UTF-8 名称及普通文件过滤都由同一 SSH 连接上的 SFTP 完成。
    let home_path = if windows { "C:/Home" } else { "/home/test" };
    // 主目录的输入只有一个点，服务端返回的规范路径仍可能超过 ssh2 初始的 128 字节。
    // 依次验证主目录、直接进入长路径、同一连接返回短路径。
    let long_home = format!("{home_path}/{}", "项目".repeat(32));
    for home in [long_home.as_str(), home_path] {
        let wire_path = if windows { format!("/{home}") } else { home.to_owned() };
        server.request(json!({"op":"sftp", "home":wire_path}));
        for path in ["", home] {
            let sftp = password_conn.list(path).unwrap();
            assert_eq!(sftp.path, home);
            assert_eq!(sftp.directories, [format!("{home}/work 'dir"), format!("{home}/项目")]);
        }
    }
    // 已认证也不能执行未经本次管道授权的 Git 请求。
    assert!(password_conn.git(root, &["--version"], &[]).is_err());
    drop(password_conn);
    drop(db);

    let db = AppStorage::open(&database).unwrap();
    let pin = db.load_ssh_host_pin(HOST, trust.port).unwrap().unwrap();
    assert_eq!(pin, ("ssh-ed25519".to_owned(), trust.raw.clone()));
    let proxy_port = u16::try_from(ready["proxy_port"].as_u64().unwrap()).unwrap();
    let encode = |value: &str| {
        percent_encoding::utf8_percent_encode(value, percent_encoding::NON_ALPHANUMERIC).to_string()
    };
    let authority = format!(
        "{}:{}@{HOST}:{proxy_port}",
        encode(&proxy_user),
        encode(&proxy_password)
    );
    proxy_round_trip(
        &server, &db, &device, &password, &trust, &authority, windows,
    );
    assert!(db.load_ssh_host_pin(HOST, proxy_port).unwrap().is_none());
    assert!(connect(&device, &secret(), &trust, &db).is_err());
    device.auth = DeviceAuth::PrivateKey {
        path,
        managed_key_id: Some(key.id),
    };
    assert!(connect(&device, &secret(), &trust, &db).is_err());
    let conn = connect(&device, &passphrase, &trust, &db).unwrap();
    assert_eq!(conn.is_windows(), windows);
    let mut exec = Loopback {
        conn: &conn,
        server: &server,
        root: &listing.directories[0],
        shell_root: &listed,
    };
    let opened = remote::open(&exec, exec.root).unwrap();
    assert_eq!(opened, root);
    exec.root = &opened;
    git_round_trip(&exec, &opened, &work, &bare);
    drop(conn);
    let before = server.request(json!({"op":"stats"}));
    assert_eq!(before["methods"], json!(["password", "publickey"]));
    let rotated = server.request(json!({"op":"rotate"}));
    assert_ne!(rotated["key"], ready["key"]);
    let changed = connect(&device, &passphrase, &trust, &db);
    assert!(matches!(changed, Err(ref e) if is_security_error(e)));
    assert_eq!(
        server.request(json!({"op":"stats"}))["attempts"],
        before["attempts"]
    );
    assert_eq!(trust.prompts.load(Ordering::SeqCst), 2);
    assert_eq!(
        db.load_ssh_host_pin(HOST, trust.port).unwrap().unwrap(),
        pin
    );
}

#[derive(Clone, Copy)]
pub(super) enum ProxyReply {
    Forward,
    AuthRequired,
    Forbidden,
    InvalidTls,
}

// 只放行本次测试指定的回环端口，绝不按 CONNECT 请求提供的地址拨号。
pub(super) fn with_connect_proxy<T>(
    port: u16,
    reply: ProxyReply,
    operation: impl FnOnce(&NetworkProxySettings) -> T,
) -> T {
    let listener = TcpListener::bind((HOST, 0)).unwrap();
    let backup = TcpListener::bind((HOST, 0)).unwrap();
    for socket in [&listener, &backup] {
        socket.set_nonblocking(true).unwrap();
    }
    let mut settings = NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        ..Default::default()
    };
    let password = format!("sensitive-{:016x}", getrandom::u64().unwrap());
    let scheme = if matches!(reply, ProxyReply::InvalidTls) { "https" } else { "http" };
    settings.custom.http_proxy = format!("{scheme}://user%40proxy:{password}@{}", listener.local_addr().unwrap());
    settings.custom.https_proxy = format!("http://{}", backup.local_addr().unwrap());
    let result = std::thread::scope(|scope| {
        scope.spawn(|| {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let mut client = loop {
                match listener.accept() {
                    Ok((client, _)) => break client,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock && std::time::Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(e) => panic!("未收到设备代理连接 {e}"),
                }
            };
            let timeout = Some(Duration::from_secs(10));
            client.set_nonblocking(false).unwrap();
            client.set_read_timeout(timeout).unwrap();
            client.set_write_timeout(timeout).unwrap();
            if matches!(reply, ProxyReply::InvalidTls) {
                // HTTPS 代理必须先发 TLS ClientHello，不能以明文发送 CONNECT 或认证。
                let mut record = [0; 5];
                client.read_exact(&mut record).unwrap();
                assert_eq!(&record[..2], &[0x16, 0x03]);
                let size = u16::from_be_bytes([record[3], record[4]]) as usize;
                let mut hello = vec![0; size];
                client.read_exact(&mut hello).unwrap();
                assert_eq!(hello.first(), Some(&1));
                client.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").unwrap();
                return;
            }
            let mut header = Vec::new();
            while !header.ends_with(b"\r\n\r\n") {
                assert!(header.len() < 8192);
                let mut byte = [0];
                client.read_exact(&mut byte).unwrap();
                header.push(byte[0]);
            }
            let header = std::str::from_utf8(&header).unwrap();
            assert!(header.starts_with(&format!("CONNECT {HOST}:{port} HTTP/1.1\r\n")));
            let auth = format!("Basic {}", STANDARD.encode(format!("user@proxy:{password}")));
            assert!(header.lines().any(|line| line.split_once(':').is_some_and(|(key, value)| {
                key.eq_ignore_ascii_case("Proxy-Authorization") && value.trim() == auth
            })));
            match reply {
                ProxyReply::AuthRequired => client.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n").unwrap(),
                ProxyReply::Forbidden => client.write_all(b"HTTP/1.1 403 sensitive-detail\r\nContent-Length: 0\r\n\r\n").unwrap(),
                ProxyReply::InvalidTls => unreachable!(),
                ProxyReply::Forward => {
                    let server = TcpStream::connect((HOST, port)).unwrap();
                    server.set_read_timeout(timeout).unwrap();
                    server.set_write_timeout(timeout).unwrap();
                    client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").unwrap();
                    let relay = |mut from: &TcpStream, mut to: &TcpStream| {
                        let _ = io::copy(&mut from, &mut to);
                        let _ = to.shutdown(Shutdown::Write);
                    };
                    std::thread::scope(|scope| {
                        scope.spawn(|| relay(&client, &server));
                        relay(&server, &client);
                    });
                }
            }
        });
        operation(&settings)
    });
    for socket in [&listener, &backup] {
        assert_eq!(socket.accept().unwrap_err().kind(), io::ErrorKind::WouldBlock);
    }
    result
}

fn proxy_round_trip(
    server: &Server,
    db: &AppStorage,
    device: &DeviceProfile,
    password: &str,
    direct: &Trust,
    authority: &str,
    windows: bool,
) {
    let mut settings = NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        exclusions: String::new(),
        ..Default::default()
    };
    let mut login = device.clone();
    let cancel = || Arc::new(AtomicBool::new(false));
    let stats = || server.request(json!({"op": "stats"}));
    let check_connect = |kind| {
        with_connect_proxy(device.port, ProxyReply::Forward, |settings| {
            proxy_tls::with_route(settings, device.port, |proxy, _| {
                let route = DeviceProxy::resolve(proxy).unwrap().route(HOST, true).unwrap();
                assert_eq!(route.kind(), kind);
                // 通过 CONNECT 后仍须命中此前为设备保存的主机密钥。
                let conn = SshConnection::connect(device, password, proxy, direct, cancel(), db).unwrap();
                assert_eq!(conn.is_windows(), windows);
                assert_eq!(direct.prompts.load(Ordering::SeqCst), 2);
                assert!(db.load_ssh_host_pin(HOST, route.proxy().unwrap().port).unwrap().is_none());
                server.permit(test_command(windows, "", Some(&["--version"]), &[]));
                let output = conn.git("", &["--version"], &[]).unwrap();
                assert_eq!(output.status, 0);
                assert!(output.stdout.starts_with(b"git version "));
            });
        });
    };
    check_connect(DeviceRouteKind::Http);
    proxy_tls::with_https(false, || check_connect(DeviceRouteKind::Https));
    settings.custom.https_proxy = format!("https://{authority}");
    login.use_proxy = false;
    let route = DeviceProxy::resolve(&settings).unwrap().route(HOST, login.use_proxy).unwrap();
    assert_eq!(route.kind(), DeviceRouteKind::Manual);
    let direct_conn = SshConnection::connect_with_route(&login, password, &route, direct, cancel(), db).unwrap();
    assert_eq!(direct_conn.is_windows(), windows);
    drop(direct_conn);
    assert_eq!(stats()["tunnels"], json!([]));
    login.use_proxy = true;

    let mut observed = Vec::new();
    for (scheme, host, dns) in [
        ("socks5", "localhost", "local"),
        ("socks5h", "device.invalid", "remote"),
    ] {
        settings.custom.socks5_proxy = format!("{scheme}://{authority}");
        login.host = host.into();
        let trust = Trust {
            host,
            port: login.port,
            raw: direct.raw.clone(),
            prompts: AtomicUsize::new(0),
        };
        let before = stats();
        let rejected = SshConnection::connect(&login, password, &settings, &trust, cancel(), db);
        assert!(matches!(rejected, Err(ref e) if is_security_error(e)));
        observed.push(dns);
        let after = stats();
        assert_eq!(after["tunnels"], json!(observed));
        assert_eq!(after["attempts"], before["attempts"]);
        assert!(db.load_ssh_host_pin(host, login.port).unwrap().is_none());

        let route = DeviceProxy::resolve(&settings)
            .unwrap()
            .route(host, true)
            .unwrap();
        let conn =
            SshConnection::connect_with_route(&login, password, &route, &trust, cancel(), db)
                .unwrap();
        assert_eq!(conn.is_windows(), windows);
        assert_eq!(trust.prompts.load(Ordering::SeqCst), 2);
        assert_eq!(
            db.load_ssh_host_pin(host, login.port).unwrap().unwrap(),
            ("ssh-ed25519".to_owned(), direct.raw.clone())
        );
        observed.push(dns);
        assert_eq!(stats()["tunnels"], json!(observed));
        server.permit(test_command(windows, "", Some(&["--version"]), &[]));
        let result = conn.git("", &["--version"], &[]).unwrap();
        assert_eq!(result.status, 0);
        assert!(result.stdout.starts_with(b"git version "));
    }
}

// 只放行此次业务调用的精确命令和 stdin，包含 Windows 参数头。响应、退出码和所有
// Git 读写均由真实 SSH 连接完成；服务端不会把其他 SSH 客户端的命令传给系统 shell。
struct Loopback<'a> {
    conn: &'a SshConnection,
    server: &'a Server,
    root: &'a str,
    shell_root: &'a str,
}

impl RemoteExecutor for Loopback<'_> {
    fn git(&self, workdir: &str, args: &[&str], stdin: &[u8]) -> crate::Result<CommandOutput> {
        assert_eq!(workdir, self.root);
        self.server.permit(test_command(
            self.conn.is_windows(),
            workdir,
            Some(args),
            stdin,
        ));
        self.conn.git(workdir, args, stdin)
    }

    fn regular_file_size(&self, workdir: &str, path: &str) -> crate::Result<Option<u64>> {
        assert_eq!((workdir, path), (self.root, FILE));
        // 仅 Git Bash 兼容模式的 shell 与 git.exe 有两种根路径写法，stat 要求 POSIX 绝对路径。
        self.server.permit(test_size_command(
            self.conn.is_windows(),
            self.shell_root,
            path,
        ));
        self.conn.regular_file_size(self.shell_root, path)
    }

    fn regular_files(&self, workdir: &str, paths: &[&str]) -> crate::Result<Vec<bool>> {
        assert_eq!(workdir, self.root);
        assert!(paths.iter().all(|&p| matches!(p, FILE | UNTRACKED | "nested" | "absent")));
        self.server.permit(test_file_checks_command(
            self.conn.is_windows(),
            self.shell_root,
            paths,
        ));
        self.conn.regular_files(self.shell_root, paths)
    }
}

fn git_round_trip(exec: &dyn RemoteExecutor, root: &str, work: &Path, bare: &Path) {
    let initial = remote::snapshot(exec, root).unwrap();
    assert_eq!(initial.snapshot.head.as_deref(), Some("main"));
    assert!(initial.snapshot.branches.iter().any(|b| b.name == "topic"));
    assert_eq!(initial.snapshot.changes.len(), 1);
    let change = &initial.snapshot.changes[0];
    assert_eq!(change.path, FILE);
    assert_eq!(change.unstaged, Some(ChangeState::Modified));
    let check_diff = |scope| {
        let diff = remote::diff(
            exec,
            root,
            FILE,
            scope,
            false,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
        assert_eq!(diff.new_size, Some("after 修改\n".len() as u64));
        assert!(
            diff.lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Added && l.content.contains("after 修改"))
        );
    };
    check_diff(DiffScope::Unstaged);
    let apply = |before: &RemoteSnapshot, action| {
        remote::write(exec, root, &before.revision, &action).unwrap();
        remote::snapshot(exec, root).unwrap()
    };
    let staged = apply(&initial, WriteAction::Stage(vec![FILE.into()]));
    assert_eq!(
        staged.snapshot.changes[0].staged,
        Some(ChangeState::Modified)
    );
    check_diff(DiffScope::Staged);
    let unstage = WriteAction::Unstage(vec![FILE.into()]);
    assert!(remote::write(exec, root, &initial.revision, &unstage).is_err());
    let unstaged = apply(&staged, unstage);
    assert_eq!(unstaged.snapshot.changes, initial.snapshot.changes);
    let staged = apply(&unstaged, WriteAction::Stage(vec![FILE.into()]));
    let message = "回环提交 'quoted' & $HOME\n\nsecond line";
    let committed = apply(&staged, WriteAction::Commit(message.into()));
    assert!(committed.snapshot.changes.is_empty());
    assert_eq!(committed.sync.as_ref().unwrap().ahead, 1);
    let head = git(work, &["rev-parse", "HEAD"]);
    assert_eq!(
        git(work, &["show", "-s", "--format=%B", "HEAD"]).trim_end(),
        message
    );
    let log = remote::history(exec, root, HistoryScope::CurrentBranch, None, 0, 10).unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].oid, head.trim());
    assert_eq!(log[0].summary, message.lines().next().unwrap());
    let topic = apply(&committed, WriteAction::Checkout("topic".into()));
    assert_eq!(topic.snapshot.head.as_deref(), Some("topic"));
    assert_eq!(fs::read_to_string(work.join(FILE)).unwrap(), "before\n");
    let main = apply(&topic, WriteAction::Checkout("main".into()));
    assert_eq!(main.snapshot.head.as_deref(), Some("main"));
    remote::push_after_commit(
        exec,
        root,
        &staged.revision,
        &WriteAction::Push {
            remote: "origin".into(),
            local: "main".into(),
            branch: "main".into(),
        },
    ).unwrap();
    let pushed = remote::snapshot(exec, root).unwrap();
    assert_eq!(git(bare, &["rev-parse", "HEAD"]), head);

    // 第二个临时工作树产生真实的上游提交。分别验证 fetch 只推进跟踪引用、pull 再更新文件。
    let peer = bare.with_file_name("peer");
    fs::create_dir(&peer).unwrap();
    cli_init(&peer, "sha1");
    git(&peer, &["remote", "add", "origin", "../upstream.git"]);
    git(&peer, &["pull", "--ff-only", "origin", "main"]);
    fs::write(peer.join(FILE), "from peer\n").unwrap();
    git(&peer, &["commit", "-am", "peer update"]);
    git(&peer, &["push", "origin", "main"]);
    let latest = git(&peer, &["rev-parse", "HEAD"]);
    assert_ne!(head, latest);
    let fetched = apply(&pushed, WriteAction::Fetch("origin".into()));
    assert_eq!(fetched.sync.as_ref().unwrap().behind, 1);
    assert_eq!(git(work, &["rev-parse", "origin/main"]), latest);
    assert_eq!(git(work, &["rev-parse", "HEAD"]), head);
    let pulled = apply(
        &fetched,
        WriteAction::Pull {
            remote: "origin".into(),
            branch: "main".into(),
        },
    );
    assert!(pulled.snapshot.changes.is_empty());
    assert_eq!(pulled.sync.as_ref().unwrap().behind, 0);
    assert_eq!(git(work, &["rev-parse", "HEAD"]), latest);
    assert_eq!(fs::read_to_string(work.join(FILE)).unwrap(), "from peer\n");

    fs::create_dir(work.join("nested")).unwrap();
    fs::write(work.join(UNTRACKED), b"draft A").unwrap();
    let flags = exec.regular_files(root, &[FILE, "nested", "absent", UNTRACKED]).unwrap();
    assert_eq!(flags, [true, false, false, true]);
    let before = remote::snapshot(exec, root).unwrap();
    fs::write(work.join(UNTRACKED), b"draft B").unwrap();
    let stage = WriteAction::Stage(vec![UNTRACKED.into()]);
    let err = remote::write(exec, root, &before.revision, &stage).unwrap_err();
    assert!(err.is_message("remote_workspace.git.stale"));
    assert!(git(work, &["diff", "--cached", "--name-only"]).is_empty());
}
