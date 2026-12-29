//! 仅用于独立测试进程。代理与 Git HTTPS 均从该进程的 SSL_CERT_FILE 读取临时信任根。
use std::{
    cell::RefCell,
    env, fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};

use crate::NetworkProxySettings;

// Git 同步操作留在调用线程，夹具监听线程不应继承控制管道。
scoped_tls::scoped_thread_local!(static ACTIVE: Fixture);
scoped_tls::scoped_thread_local!(static LAYERS: (bool, bool));

pub(crate) fn configure(child: &mut Command, home: &Path) {
    child
        .env_remove("SSL_CERT_DIR")
        .env("SSL_CERT_FILE", home.join("tls").join("roots.pem"));
    if let Some(python) = env::var_os("KHASLANA_TEST_PYTHON") {
        child.env("KHASLANA_TEST_PYTHON", python);
    }
}

/// 每个隔离进程只启动一次，保证多次 SSH 重连或 Git 请求共用同一套临时根。
pub(crate) fn with_https<T>(https_origin: bool, run: impl FnOnce() -> T) -> T {
    let mut fixture = Fixture::start(https_origin);
    let result = ACTIVE.set(&fixture, || with_layers(true, https_origin, run));
    let child = fixture.child.get_mut();
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    result
}

/// 同一组根证书下分别验证代理、源站和双层 TLS。只包装回环的固定后端。
pub(crate) fn with_layers<T>(proxy: bool, origin: bool, run: impl FnOnce() -> T) -> T {
    assert!(!origin || ACTIVE.with(|fixture| fixture.https_origin));
    LAYERS.set(&(proxy, origin), run)
}

pub(crate) fn wraps_origin() -> bool {
    LAYERS.is_set() && LAYERS.with(|layers| layers.1)
}

/// 继续使用调用方的 HTTP 代理校验 CONNECT、认证和真实目标。禁止从网络输入选择后端。
/// backend 为 0 表示代理应拒绝请求，不能启动源站转发。
pub(crate) fn with_route<T>(
    settings: &NetworkProxySettings,
    backend: u16,
    operation: impl FnOnce(&NetworkProxySettings, u16) -> T,
) -> T {
    if !ACTIVE.is_set() {
        return operation(settings, backend);
    }
    ACTIVE.with(|fixture| {
        let mut url = LAYERS.with(|layers| layers.0.then(|| {
            let url = url::Url::parse(&settings.custom.http_proxy).unwrap();
            assert_eq!(url.scheme(), "http");
            assert_eq!(url.host_str(), Some("127.0.0.1"));
            url
        }));
        let proxy = url.as_ref().and_then(url::Url::port).unwrap_or(0);
        let origin = if wraps_origin() { backend } else { 0 };
        if proxy == 0 && origin == 0 {
            return operation(settings, backend);
        }
        fixture.send(&format!("wrap {proxy} {origin}"));
        let ports = fixture.event();
        let (proxy_port, origin_port) = ports.split_once(' ').unwrap();
        let proxy_port = proxy_port.parse::<u16>().unwrap();
        let origin_port = origin_port.parse::<u16>().unwrap();
        assert_eq!(proxy_port == 0, proxy == 0);
        assert_eq!(origin_port == 0, origin == 0);
        let mut settings = settings.clone();
        if let Some(url) = url.as_mut() {
            url.set_scheme("https").unwrap();
            url.set_port(Some(proxy_port)).unwrap();
            settings.custom.http_proxy = url.to_string();
        }
        let result = operation(&settings, if origin == 0 { backend } else { origin_port });
        fixture.send("stop");
        assert_eq!(fixture.event(), "ok", "TLS 转发未完成");
        result
    })
}

pub(crate) fn once(mode: &str, test: impl FnOnce(u16, &mpsc::Receiver<String>)) {
    ACTIVE.with(|fixture| {
        fixture.send(mode);
        let port = fixture.event().parse().unwrap();
        test(port, &fixture.events);
        assert_eq!(fixture.event(), "ok", "代理未完成预期操作 {mode}");
    });
}

struct Fixture {
    child: RefCell<Child>,
    events: mpsc::Receiver<String>,
    https_origin: bool,
}

impl Fixture {
    fn start(https_origin: bool) -> Self {
        let home = PathBuf::from(env::var_os("HOME").unwrap());
        let dir = home.join("tls");
        assert_eq!(
            env::current_dir().unwrap().canonicalize().unwrap(),
            home.canonicalize().unwrap()
        );
        assert_eq!(
            env::var_os("SSL_CERT_FILE").unwrap(),
            dir.join("roots.pem").into_os_string()
        );
        assert!(env::var_os("SSL_CERT_DIR").is_none());
        assert!(!dir.exists(), "须在新建的隔离测试目录中启动 TLS 夹具");
        let python = env::var_os("KHASLANA_TEST_PYTHON")
            .unwrap_or_else(|| if cfg!(windows) { "python" } else { "python3" }.into());
        let mut child = Command::new(python)
            .args(["-I", "-B", "-u"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/proxy-tls-fixture.py"))
            .arg(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("需要含 cryptography 的 Python，可设置 KHASLANA_TEST_PYTHON");
        let stdout = child.stdout.take().unwrap();
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let fixture = Self {
            child: RefCell::new(child),
            events,
            https_origin,
        };
        assert_eq!(fixture.event(), "ready");
        // 两个生产入口都缓存首次加载的根，必须先准备好完整证书文件再放行测试。
        let mut roots = fs::read(dir.join("proxy-ca.pem")).unwrap();
        if https_origin {
            roots.extend(fs::read(dir.join("origin-ca.pem")).unwrap());
        }
        fs::write(dir.join("roots.pem"), roots).unwrap();
        fixture
    }

    fn send(&self, command: &str) {
        writeln!(self.child.borrow_mut().stdin.as_mut().unwrap(), "{command}").unwrap();
    }

    fn event(&self) -> String {
        self.events
            .recv_timeout(Duration::from_secs(15))
            .expect("TLS 回环夹具退出或超时")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        // 断言失败时也不能遗留监听进程或打开的临时文件。
        let child = self.child.get_mut();
        let _ = child.kill();
        let _ = child.wait();
    }
}
