//! 挂载于 ssh_host_trust 的私有子模块；不调用默认存储或读取真实 known_hosts。
//! 手动运行：cargo test --lib ssh_local_integration -- --ignored --nocapture
//! 默认仅需现有 Python + paramiko；显式设置 KLADO_TEST_SSH_GIT=1 才使用 Git CLI。
//! 仅运行代理场景时把过滤词换成 ssh_local_integration_proxy。
//! 两种模式都不调用 ssh、ssh-keygen，也不访问回环以外的主机。
#[path = "ssh_proxy_fixture.rs"]
mod ssh_proxy_fixture;

use super::*;
use crate::git::test_support::{cli::{cli_init, git}, proxy_tls};
use crate::git::transport::GitRoute;
use crate::ssh_keys::{GenerateSshKeyRequest, KeyProtection, SshKeyManager};
use base64::engine::general_purpose::STANDARD;
use ssh_proxy_fixture::{Proxy, ProxyKind, Reply};
use std::{
    cell::RefCell,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, Command, Stdio},
};

struct LocalServer {
    child: Child,
    stdin: ChildStdin,
    replies: mpsc::Receiver<String>,
    port: u16,
    raw: Vec<u8>,
    events: PathBuf,
    proxy: Option<Proxy>,
}

impl LocalServer {
    fn start(public_key: &Path, events: PathBuf, git_dir: Option<&Path>, route: Option<ProxyKind>) -> Self {
        let proxy = route.map(Proxy::new);
        // 可用绝对解释器路径覆盖；PATH 不参与任何 SSH 可执行程序查找。
        let python = std::env::var_os("KHASLANA_TEST_PYTHON").unwrap_or_else(|| "python".into());
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/ssh-local-test-server.py");
        let mut command = Command::new(python);
        command.args(["-I", "-u", "-B"]).arg(script);
        if let Some(root) = git_dir {
            command.arg("--git-dir").arg(root);
        }
        command
            .arg("--authorized-key").arg(public_key)
            .arg("--events").arg(&events)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        let mut child = command.spawn().expect("需已安装 paramiko 的 Python；可设置 KHASLANA_TEST_PYTHON");
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, replies) = mpsc::channel();
        // 有界读取避免 Python 启动错误使测试一直等待；进程由 Drop 强制回收。
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() { break; }
            }
        });
        let mut server = Self { child, stdin, replies, port: 0, raw: Vec::new(), events, proxy };
        server.read_reply("ready");
        server
    }

    fn endpoint(&self) -> SshEndpoint {
        match &self.proxy {
            Some(proxy) => proxy.endpoint(),
            None => SshEndpoint { host: "127.0.0.1".into(), port: self.port },
        }
    }

    fn on_route<'repo, T>(
        &self,
        mut remote: git2::Remote<'repo>,
        operation: impl FnOnce(&mut git2::Remote<'repo>) -> crate::Result<T>,
    ) -> crate::Result<T> {
        let Some(proxy) = &self.proxy else { return operation(&mut remote) };
        // GitRoute 将传输绑定到当前线程，只有监听和转发在夹具线程执行。
        proxy.with_connection(self.port, move |settings| {
            let route = GitRoute::check(settings, &remote, remote.url()?)?;
            route.run(None, move || operation(&mut remote))
        })
    }

    fn read_reply(&mut self, expected: &str) {
        let line = self.replies.recv_timeout(Duration::from_secs(15))
            .expect("本机 SSH 测试服务未在期限内回应");
        let reply: serde_json::Value = serde_json::from_str(&line).expect("服务输出须为 JSON");
        assert_eq!(reply["event"], expected);
        assert_eq!(reply["algorithm"], "ssh-ed25519");
        let port = reply["port"].as_u64().unwrap() as u16;
        if self.port != 0 { assert_eq!(port, self.port); }
        self.port = port;
        self.raw = STANDARD.decode(reply["raw_key"].as_str().unwrap()).unwrap();
    }

    fn rotate(&mut self) {
        let previous = self.raw.clone();
        writeln!(self.stdin, "rotate").unwrap();
        self.stdin.flush().unwrap();
        self.read_reply("rotated");
        assert_ne!(self.raw, previous);
    }

    fn authenticated_connections(&self) -> usize {
        let data = std::fs::read_to_string(&self.events).unwrap_or_default();
        data.lines().filter(|line| {
            serde_json::from_str::<serde_json::Value>(line).unwrap()["event"] == "authenticated_exec"
        }).count()
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        // 即使断言 panic，也不能留下监听本地端口的辅助进程。
        let _ = writeln!(self.stdin, "stop");
        let _ = self.stdin.flush();
        // 先让服务关闭通道并回收可能仍在退出的 Git 子进程。
        for _ in 0..100 {
            if let Ok(Some(_)) = self.child.try_wait() { return; }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct DecisionRecorder {
    decision: HostTrustDecision,
    endpoint: SshEndpoint,
    fingerprint: String,
    requests: std::sync::Mutex<usize>,
}
impl DecisionRecorder {
    fn new(server: &LocalServer, decision: HostTrustDecision) -> Self {
        Self {
            decision,
            endpoint: server.endpoint(),
            fingerprint: fingerprint(&server.raw),
            requests: std::sync::Mutex::new(0),
        }
    }
    fn count(&self) -> usize { *self.requests.lock().unwrap() }
}
impl HostTrustProvider for DecisionRecorder {
    fn request(&self, request: HostTrustRequest) {
        assert_eq!(request.endpoint, self.endpoint);
        assert_eq!(request.algorithm, "ssh-ed25519");
        assert_eq!(request.fingerprint, self.fingerprint);
        assert_eq!(request.known_host_status, KnownHostStatus::Unknown);
        *self.requests.lock().unwrap() += 1;
        request.response.send(self.decision).unwrap();
    }
}

struct Attempt<T> {
    result: crate::Result<T>,
    trust_failure: Option<&'static str>,
    certificates: usize,
    credentials: usize,
}

fn connect(
    server: &LocalServer,
    storage: &AppStorage,
    private_key: &Path,
    passphrase: Option<&str>,
    provider: &dyn HostTrustProvider,
    repo: &git2::Repository,
) -> Attempt<Option<git2::Oid>> {
    with_ssh(server, storage, private_key, passphrase, provider, |url, callbacks| {
        server.on_route(repo.remote_anonymous(url)?, |remote| {
            let connection = remote.connect_auth(git2::Direction::Fetch, Some(callbacks),
                Some(git2::ProxyOptions::new()))?;
            Ok(connection.list()?.iter().find(|head| head.name() == "refs/heads/main")
                .map(|head| head.oid()))
        })
    })
}

fn with_ssh<T>(
    server: &LocalServer,
    storage: &AppStorage,
    private_key: &Path,
    passphrase: Option<&str>,
    provider: &dyn HostTrustProvider,
    operation: impl FnOnce(&str, git2::RemoteCallbacks<'_>) -> crate::Result<T>,
) -> Attempt<T> {
    let endpoint = server.endpoint();
    let certificates = RefCell::new(0usize);
    let credentials = RefCell::new(0usize);
    let trust_failure = RefCell::new(None);
    let mut callbacks = git2::RemoteCallbacks::new();
    callbacks.certificate_check(|certificate, hostname| {
        *certificates.borrow_mut() += 1;
        assert_eq!(hostname, endpoint.host);
        let key = certificate.as_hostkey().expect("必须走内置 libssh2 主机证书回调");
        let raw = key.hostkey().expect("后端须提供真实主机公钥");
        assert_eq!(raw, server.raw);
        let algorithm = key.hostkey_type().unwrap().name();
        assert_eq!(algorithm, "ssh-ed25519");
        // 空 known_hosts 输入明确代表隔离测试环境；绝不读取系统 HOME 或默认数据库。
        let system = classify_known_hosts("", &endpoint, algorithm, raw);
        assert_eq!(system, KnownHostStatus::Unknown);
        verify_with_storage(storage, &endpoint, algorithm, raw, provider,
            Duration::from_secs(2), system).map_err(|error| {
                *trust_failure.borrow_mut() = Some(if error.is_message(CHANGED.key) {
                    CHANGED.key
                } else if error.is_message(REJECTED.key) {
                    REJECTED.key
                } else {
                    panic!("非预期主机验证错误：{error}");
                });
                git2::Error::new(git2::ErrorCode::Certificate, git2::ErrorClass::Ssh,
                    "isolated SSH host verification rejected")
            })?;
        Ok(git2::CertificateCheckStatus::CertificateOk)
    });
    callbacks.credentials(|_, username, allowed| {
        let mut count = credentials.borrow_mut();
        *count += 1;
        if *count > 3 { return Err(git2::Error::from_str("test authentication retry limit")); }
        if allowed.contains(git2::CredentialType::SSH_KEY) {
            git2::Cred::ssh_key(username.unwrap_or("git"), None, private_key, passphrase)
        } else if allowed.contains(git2::CredentialType::USERNAME) {
            git2::Cred::username("git")
        } else {
            Err(git2::Error::from_str("only explicit test public-key credentials are allowed"))
        }
    });
    let url = format!("ssh://git@{}:{}/offline.git", endpoint.host, endpoint.port);
    // 各操作显式传入 ProxyOptions::new()，git2 0.21 默认是 GIT_PROXY_NONE。
    let result = operation(&url, callbacks);
    Attempt {
        result,
        trust_failure: trust_failure.into_inner(),
        certificates: certificates.into_inner(),
        credentials: credentials.into_inner(),
    }
}

fn git_round_trip(format: &str, private_key: &Path, passphrase: Option<&str>, route: Option<ProxyKind>) {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let storage = AppStorage::open(root.join("isolated.sqlite")).unwrap();
    let source = root.join("source");
    let bare = root.join("remote.git");
    let fetched = root.join("fetched.git");
    for path in [&bare, &fetched] {
        std::fs::create_dir(path).unwrap();
        git(path, &["init", "--bare", "--template=", "-b", "main", &format!("--object-format={format}")]);
    }
    std::fs::create_dir(&source).unwrap();
    cli_init(&source, format);
    std::fs::write(source.join("payload"), format!("test {format}")).unwrap();
    git(&source, &["add", "payload"]);
    git(&source, &["commit", "-m", "loopback fixture"]);
    let head = git(&source, &["rev-parse", "HEAD"]);
    let head = head.trim();
    let repo = crate::git::GitService::open_worktree(&source).unwrap();
    assert_eq!(repo.object_format().str(), format);
    let server = LocalServer::start(&private_key.with_extension("pub"),
        root.join("events.jsonl"), Some(&bare), route);
    let trust = DecisionRecorder::new(&server, HostTrustDecision::TrustAndSave);
    let push = with_ssh(&server, &storage, private_key, passphrase, &trust, |url, callbacks| {
        server.on_route(repo.remote("origin", url)?, |remote| {
            let mut options = git2::PushOptions::new();
            options.remote_callbacks(callbacks).proxy_options(git2::ProxyOptions::new());
            // 用临时 SQLite 验证主机，复用生产推送入口和逐引用确认逻辑。
            crate::git::transport::upload(remote, repo.object_format(), "refs/heads/main:refs/heads/main", &options)
        })
    });
    push.result.unwrap_or_else(|error| panic!("{format} klado_push: {error}"));
    assert!(push.certificates > 0 && push.credentials > 0);
    assert_eq!(git(&bare, &["rev-parse", "HEAD"]).trim(), head);
    let trace = std::fs::read_to_string(bare.join("receive-pack.trace")).unwrap();
    let command = trace.lines().find(|line| line.contains("receive-pack< ")
        && line.contains("refs/heads/main")).expect("Git 必须实际收到推送命令");
    assert!(command.contains(head), "{command}");
    assert_eq!(command.contains("object-format=sha256"), format == "sha256", "{command}");
    eprintln!("{format} push confirmed {command}");

    // 独立空裸库没有推送端的对象或跟踪引用。直接抓到 main，让 Git CLI 解析其 HEAD。
    let dest = crate::git::GitService::open_bare_repository(&fetched).unwrap();
    // libgit2 的 is_empty 还要求 HEAD 指向其配置的默认分支，不一定是 main。
    assert!(git(&fetched, &["for-each-ref"]).is_empty());
    let oid = repo.head().unwrap().target().unwrap();
    assert!(!dest.odb().unwrap().exists(oid));
    if route.is_some() {
        // 让空库从真正的 upload-pack 读取公告，区分探测、抓取和本地已有的引用。
        let probe = connect(&server, &storage, private_key, passphrase, &trust, &dest);
        assert_eq!(probe.result.expect("读取代理后的远端引用失败"), Some(oid));
        assert!(probe.certificates > 0 && probe.credentials > 0);
        assert_eq!(server.authenticated_connections(), 2);
        assert!(!dest.odb().unwrap().exists(oid));
    }
    let fetch = with_ssh(&server, &storage, private_key, passphrase, &trust, |url, callbacks| {
        server.on_route(dest.remote("origin", url)?, |remote| {
            let mut options = git2::FetchOptions::new();
            options.remote_callbacks(callbacks).proxy_options(git2::ProxyOptions::new());
            remote.fetch(&["+refs/heads/main:refs/heads/main"], Some(&mut options), None)?;
            Ok(())
        })
    });
    fetch.result.unwrap_or_else(|error| panic!("{format} fetch: {error}"));
    assert!(fetch.certificates > 0 && fetch.credentials > 0);
    assert_eq!(trust.count(), 1);
    assert_eq!(server.authenticated_connections(), if route.is_some() { 3 } else { 2 });
    let trace = std::fs::read_to_string(bare.join("upload-pack.trace")).unwrap();
    assert!(trace.contains(&format!("want {head}")), "{trace}");
    assert_eq!(git(&fetched, &["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(git(&fetched, &["show", "HEAD:payload"]), format!("test {format}"));
    for path in [&bare, &fetched] { git(path, &["fsck", "--full"]); }
    eprintln!("PASS {route:?} {format} encrypted={} SSH receive-pack + upload-pack HEAD={head}", passphrase.is_some());
}

// 同一标识生成测试和子进程的精确过滤词，防止重命名后隔离进程误跑零条用例。
macro_rules! ssh_test {
    ($name:ident, $route:expr, $https:expr) => {
        #[test]
        #[ignore = "离线本机集成：需现有 Python/paramiko，统一构建后显式运行"]
        fn $name() {
            run_isolated(concat!(module_path!(), "::", stringify!($name)), $route, $https);
        }
    };
}

ssh_test!(ssh_local_integration_ed25519_auth_and_host_pinning, None, false);
ssh_test!(ssh_local_integration_proxy_http_connect, Some(ProxyKind::HttpConnect), false);
ssh_test!(ssh_local_integration_proxy_https_connect, Some(ProxyKind::HttpConnect), true);
ssh_test!(ssh_local_integration_proxy_socks5, Some(ProxyKind::Socks5), false);
ssh_test!(ssh_local_integration_proxy_socks5h, Some(ProxyKind::Socks5h), false);

fn run_isolated(name: &str, route: Option<ProxyKind>, https: bool) {
    // libgit2 在证书回调之前就会查找 ~/.ssh/known_hosts。仅在运行本测试的
    // 独立子进程中设置全局搜索路径，不影响同一测试二进制中的其他用例。
    const CHILD: &str = "KLADO_SSH_TEST_CHILD";
    const DIRS: &[&str] = &["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "PROGRAMDATA",
        "XDG_CONFIG_HOME", "TEMP", "TMP", "TMPDIR"];
    if let Some(home) = std::env::var_os(CHILD) {
        for key in DIRS {
            assert_eq!(std::env::var_os(key).as_ref(), Some(&home));
        }
        assert_eq!(std::env::current_dir().unwrap().canonicalize().unwrap(),
            Path::new(&home).canonicalize().unwrap());
    } else {
        let home = tempfile::tempdir().unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args(["--ignored", "--exact", name.split_once("::").unwrap().1, "--nocapture"])
            .env_clear().env(CHILD, home.path()).current_dir(home.path());
        for key in ["PATH", "SystemRoot", "WINDIR", "PATHEXT", "KHASLANA_TEST_PYTHON", "KLADO_TEST_SSH_GIT"] {
            if let Some(value) = std::env::var_os(key) { child.env(key, value); }
        }
        for key in DIRS {
            child.env(key, home.path());
        }
        if https { proxy_tls::configure(&mut child, home.path()); }
        assert!(child.status().unwrap().success(), "隔离 SSH 测试失败");
        return;
    }
    if https {
        // 加密与未加密私钥、主机轮换及可选 Git 收发共用同一个代理 CA。
        proxy_tls::with_https(false, || run_suite(route));
    } else {
        run_suite(route);
    }
}

fn run_suite(route: Option<ProxyKind>) {
    let config = tempfile::tempdir().unwrap();
    let path = CString::new(config.path().to_str().unwrap()).unwrap();
    unsafe {
        use git2::ConfigLevel::{Global, ProgramData, System, XDG};
        for level in [Global, XDG, System, ProgramData] {
            git2::opts::set_search_path(level, config.path()).unwrap();
        }
        for option in [libgit2_sys::GIT_OPT_SET_HOMEDIR, libgit2_sys::GIT_OPT_SET_TEMPLATE_PATH] {
            assert_eq!(libgit2_sys::git_libgit2_opts(option as i32, path.as_ptr()), 0);
        }
    }
    for encrypted in [false, true] {
        let temporary = tempfile::tempdir().unwrap();
        let database = temporary.path().join("isolated.sqlite");
        let storage = Arc::new(AppStorage::open(&database).unwrap());
        let manager = SshKeyManager::new(storage.clone());
        let passphrase = encrypted.then_some("offline-test-passphrase-only");
        let key = manager.generate(GenerateSshKeyRequest {
            display_name: "offline integration".into(),
            comment: "generated disposable test key".into(),
            protection: match passphrase {
                Some(value) => KeyProtection::Passphrase(value.into()),
                None => KeyProtection::Unencrypted,
            },
        }).unwrap();
        assert_eq!(key.encrypted, encrypted);
        let private_key = manager.private_key_path(&key.id).unwrap();
        assert!(private_key.starts_with(temporary.path()));
        let mut server = LocalServer::start(&private_key.with_extension("pub"),
            temporary.path().join("server-events.jsonl"), None, route);
        let endpoint = server.endpoint();
        let repo = git2::Repository::init_bare(temporary.path().join("local.git")).unwrap();
        let reject = DecisionRecorder::new(&server, HostTrustDecision::Reject);
        let first = connect(&server, &storage, &private_key, passphrase, &reject, &repo);
        assert!(first.result.is_err(), "未知主机必须先拒绝");
        assert_eq!(first.trust_failure, Some(REJECTED.key));
        assert!(first.certificates > 0);
        assert_eq!(reject.count(), 1);
        assert_eq!(server.authenticated_connections(), 0);
        assert!(storage.load_ssh_host_pin(&endpoint.host, endpoint.port).unwrap().is_none());

        let accept = DecisionRecorder::new(&server, HostTrustDecision::TrustAndSave);
        let accepted = connect(&server, &storage, &private_key, passphrase, &accept, &repo);
        assert_eq!(accepted.result.expect("生成的 Ed25519 必须由 git2/libssh2 实际认证成功"), None);
        assert!(accepted.certificates > 0 && accepted.credentials > 0);
        assert_eq!(accept.count(), 1);
        assert_eq!(server.authenticated_connections(), 1);
        let saved = storage.load_ssh_host_pin(&endpoint.host, endpoint.port).unwrap().unwrap();
        assert_eq!(saved, ("ssh-ed25519".into(), server.raw.clone()));

        // 重开 SQLite，不能仅证明同一个连接的内存状态。
        drop(manager);
        drop(storage);
        let storage = AppStorage::open(&database).unwrap();
        let reconnect = connect(&server, &storage, &private_key, passphrase, &reject, &repo);
        assert_eq!(reconnect.result.expect("持久化 pin 后应免确认重连"), None);
        assert_eq!(reject.count(), 1, "已信任主机不应再请求确认");
        assert_eq!(server.authenticated_connections(), 2);

        if server.proxy.is_some() {
            // 已固定真实公钥、凭据也正确。拒绝必须在 SSH 握手之前生效，且目标监听器
            // 不允许出现任何 TCP 连接，包括握手失败、没有发起 Git 命令的直连尝试。
            assert!(storage.load_ssh_host_pin("127.0.0.1", server.port).unwrap().is_none());
            for reply in [Reply::DenyAuth, Reply::DenyConnect] {
                server.proxy.as_mut().unwrap().reply = reply;
                let denied = connect(&server, &storage, &private_key, passphrase, &reject, &repo);
                assert!(denied.result.is_err(), "{route:?} {reply:?} 必须阻止连接");
                assert_eq!((denied.certificates, denied.credentials), (0, 0));
                assert_eq!(denied.trust_failure, None);
                assert_eq!(server.authenticated_connections(), 2);
            }
            server.proxy.as_mut().unwrap().reply = Reply::Forward;
        }

        if encrypted {
            let wrong = connect(&server, &storage, &private_key, Some("wrong-test-passphrase"), &reject, &repo);
            assert!(wrong.result.is_err(), "错误口令不可认证成功");
            assert!(wrong.credentials > 0);
            assert_eq!(wrong.trust_failure, None);
            assert_eq!(server.authenticated_connections(), 2);
        }

        server.rotate();
        let changed = DecisionRecorder::new(&server, HostTrustDecision::TrustAndSave);
        let blocked = connect(&server, &storage, &private_key, passphrase, &changed, &repo);
        assert!(blocked.result.is_err(), "同端口替换主机密钥必须拒绝");
        assert_eq!(blocked.trust_failure, Some(CHANGED.key));
        assert_eq!(changed.count(), 0, "不能通过再次确认覆盖 pin");
        assert_eq!(server.authenticated_connections(), 2);
        assert_eq!(storage.load_ssh_host_pin(&endpoint.host, endpoint.port).unwrap().unwrap(), saved);
        eprintln!("PASS {route:?} encrypted={encrypted}: reject -> explicit save -> authenticated reconnect -> changed host rejected");
        drop(server);
        if std::env::var("KLADO_TEST_SSH_GIT").as_deref() == Ok("1") {
            for format in ["sha1", "sha256"] {
                git_round_trip(format, &private_key, passphrase, route);
            }
        }
    }
}
