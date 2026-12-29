//! 只允许回环连接，固定使用本次测试的裸库，不接受客户端指定文件系统路径。
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}};
use std::thread;
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use tempfile::TempDir;

use super::test_support::{git_test_support::*, proxy_tls};
use super::GitService;
use crate::types::{BranchName, RemoteName, RepoPath, TagName, domain_ui_resources as messages};

#[path = "../ssh_proxy_fixture.rs"]
mod ssh_proxy_fixture;
use ssh_proxy_fixture::{Proxy, ProxyKind, Reply};

const ORIGIN_USER: &str = "git-origin";
const ORIGIN_PASSWORD: &str = "origin-only-password";

struct Server {
    address: std::net::SocketAddr,
    worker: Option<thread::JoinHandle<()>>,
}

enum Protocol {
    Git,
    Http,
    HttpBasic(Arc<AtomicBool>),
    RetryBasic(Arc<AtomicUsize>),
    Moved { destination: String, followed: Arc<AtomicUsize> },
    Redirect,
    HttpReply(&'static [u8]),
}

// 只转发 Git 的四种 smart HTTP 请求。固定 CGI 参数，测试数据均来自临时裸库。
fn http_request(root: &Path, stream: &mut TcpStream, protocol: &Protocol) -> io::Result<()> {
    let mut reader = BufReader::new(&*stream);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 { return Ok(()); }
    let mut request = line.split_ascii_whitespace();
    let (verb, target) = (request.next(), request.next().unwrap());
    let mut redirect = None;
    let target = if let Protocol::Moved { destination, followed } = protocol {
        if let Some(target) = target.strip_prefix("/team") {
            followed.fetch_add(1, Ordering::SeqCst);
            target
        } else {
            assert_eq!(verb, Some("GET"), "公告跳转后不应向旧仓库 POST");
            redirect = Some(format!("{destination}{target}"));
            target
        }
    } else {
        target
    };
    let (method, path, query, content_type) = match (verb, Some(target)) {
        (Some("GET"), Some("/test.git/info/refs?service=git-upload-pack")) => ("GET", "/info/refs", "service=git-upload-pack", ""),
        (Some("GET"), Some("/test.git/info/refs?service=git-receive-pack")) => ("GET", "/info/refs", "service=git-receive-pack", ""),
        (Some("POST"), Some("/test.git/git-upload-pack")) => ("POST", "/git-upload-pack", "", "application/x-git-upload-pack-request"),
        (Some("POST"), Some("/test.git/git-receive-pack")) => ("POST", "/git-receive-pack", "", "application/x-git-receive-pack-request"),
        _ => panic!("unexpected request {line:?}"),
    };
    let mut length = 0;
    let mut chunked = false;
    let mut authorized = false;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() { break; }
        let header = line.trim().to_ascii_lowercase();
        assert!(!header.starts_with("proxy-authorization:"), "源站收到代理认证头");
        if header.starts_with("authorization:") {
            let basic = |secret: &str| format!("Basic {}", STANDARD.encode(format!("{ORIGIN_USER}:{secret}")));
            let value = line.split_once(':').unwrap().1.trim();
            assert!(!authorized);
            authorized = value == basic(ORIGIN_PASSWORD);
            if let Protocol::RetryBasic(attempts) = protocol {
                attempts.fetch_add(1, Ordering::SeqCst);
                assert!(authorized || value == basic("expired"), "收到了所选记录之外的凭据");
            } else {
                assert!(matches!(protocol, Protocol::HttpBasic(_)) && authorized, "源站收到非预期凭据");
            }
        }
        if let Some(value) = header.strip_prefix("content-length:") { length = value.trim().parse().unwrap(); }
        if header == "transfer-encoding: chunked" { chunked = true; }
        if header == "expect: 100-continue" { (&*stream).write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?; }
    }
    if let Protocol::HttpBasic(challenged) = protocol {
        challenged.store(!authorized, Ordering::SeqCst);
    }
    if !authorized && matches!(protocol, Protocol::HttpBasic(_) | Protocol::RetryBasic(_)) {
        return stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"origin\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    if let Some(location) = redirect {
        return write!(stream, "HTTP/1.1 301 Moved Permanently\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    if matches!(protocol, Protocol::Redirect) {
        // 127.0.0.1 与 localhost 是两个主机名。使用 HTTPS Location 同时覆盖 WinHTTP 的升级跳转。
        return stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: https://localhost:1/test.git/info/refs?service=git-upload-pack\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
    let mut body = Vec::new();
    loop {
        if chunked {
            line.clear();
            reader.read_line(&mut line)?;
            length = usize::from_str_radix(line.trim(), 16).unwrap();
        }
        if length == 0 { break; }
        assert!(length <= 2 * 1024 * 1024 - body.len());
        let start = body.len();
        body.resize(start + length, 0);
        reader.read_exact(&mut body[start..])?;
        if !chunked { break; }
        reader.read_exact(&mut [0; 2])?;
    }
    // 用真实公告和请求体，单独模拟只报告解包成功或按引用拒绝的服务器，不写裸库。
    if let Protocol::HttpReply(reply) = protocol && path == "/git-receive-pack" {
        stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: application/x-git-receive-pack-result\r\n\r\n000eunpack ok\n")?;
        if !reply.is_empty() {
            write!(stream, "{:04x}", reply.len() + 4)?;
            stream.write_all(reply)?;
        }
        return stream.write_all(b"0000");
    }
    let mut child = git_command(root).arg("http-backend")
        .env("GIT_HTTP_EXPORT_ALL", "1").env("GIT_PROJECT_ROOT", root)
        .env("REMOTE_USER", "test").env("REQUEST_METHOD", method).env("PATH_INFO", path)
        .env("QUERY_STRING", query).env("CONTENT_TYPE", content_type)
        .env("CONTENT_LENGTH", body.len().to_string())
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    child.stdin.take().unwrap().write_all(&body)?;
    let response = child.wait_with_output()?;
    assert!(response.status.success());
    stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n")?;
    stream.write_all(&response.stdout)
}

impl Server {
    fn start(root: &Path) -> Self { Self::listen(root, Protocol::Git) }

    fn listen(root: &Path, protocol: Protocol) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let root = root.to_owned();
        let worker = thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
                if !matches!(protocol, Protocol::Git) {
                    if stream.peek(&mut [0]).unwrap() == 0 { break; }
                    http_request(&root, &mut stream, &protocol).unwrap();
                    continue;
                }
                let mut size = [0; 4];
                if stream.read_exact(&mut size).is_err() { break }
                let size = usize::from_str_radix(std::str::from_utf8(&size).unwrap(), 16).unwrap();
                let mut request = vec![0; size - 4];
                stream.read_exact(&mut request).unwrap();
                let service = match request.split(|b| *b == 0).next().unwrap() {
                    b"git-upload-pack /test.git" => "upload-pack",
                    b"git-receive-pack /test.git" => "receive-pack",
                    _ => panic!("unexpected request {request:?}"),
                };
                let mut process = git_command(&root).args([service, "."])
                    .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit())
                    .spawn().unwrap();
                let mut input = process.stdin.take().unwrap();
                let mut reader = stream.try_clone().unwrap();
                let writer = thread::spawn(move || { let _ = io::copy(&mut reader, &mut input); });
                let _ = io::copy(&mut process.stdout.take().unwrap(), &mut stream);
                let _ = stream.shutdown(Shutdown::Both);
                writer.join().unwrap();
                process.wait().unwrap();
            }
        });
        Self { address, worker: Some(worker) }
    }

    fn url(&self) -> String { format!("git://{}/test.git", self.address) }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = TcpStream::connect(self.address);
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() { result.unwrap() }
    }
}

fn bare(format: &str) -> TempDir {
    let dir = TempDir::new().unwrap();
    git(dir.path(), &["init", "--bare", "--template=", "-b", "main", &format!("--object-format={format}")]);
    dir
}

fn exercise(format: &str, transport: &str) {
    let remote = bare(format);
    let root = remote.path();
    let server = matches!(transport, "smart" | "http").then(|| Server::listen(root, if transport == "http" { Protocol::Http } else { Protocol::Git }));
    let url = match transport {
        "path" => root.to_str().unwrap().to_owned(),
        "file" => path_url(root),
        "http" => format!("http://{}/test.git", server.as_ref().unwrap().address),
        _ => server.as_ref().unwrap().url(),
    };
    let (src, source, service) = cli_repo(format);
    write_file(src.path(), "file", "first");
    let first = commit_all(&source, "first").to_string();
    git(src.path(), &["push", root.to_str().unwrap(), "main"]);
    assert!(git(src.path(), &["-c", "protocol.version=0", "ls-remote", &url]).contains("refs/heads/main"));
    let dest = TempDir::new().unwrap();
    let path = dest.path().join("clone");
    let snapshot = service.clone_repo(&url, &RepoPath::new(&path)).unwrap();
    assert_eq!(snapshot.path.canonicalize().unwrap(), path.canonicalize().unwrap());
    let mut repo = GitService::open_worktree(&path).unwrap();
    assert_eq!(repo.object_format().str(), format);
    assert_eq!(repo.head().unwrap().target().unwrap().to_string(), first);
    let origin = RemoteName::new("origin");
    let main = BranchName::new("main");
    write_file(src.path(), "file", "next");
    let next = commit_all(&source, "next").to_string();
    git(src.path(), &["push", root.to_str().unwrap(), "main"]);
    assert!(git(src.path(), &["-c", "protocol.version=0", "ls-remote", &url]).contains("refs/heads/main"));
    service.fetch(&mut repo, &origin).unwrap();
    assert_eq!(git(&path, &["rev-parse", "origin/main"]).trim(), next);
    assert_file_text(&path, "file", "first");
    service.pull(&mut repo, &origin).unwrap();
    assert_file_text(&path, "file", "next");
    configure_user(&repo);
    write_file(&path, "file", "last");
    let last = commit_all(&repo, "last").to_string();
    service.push(&mut repo, &origin).unwrap();
    assert_eq!(git(root, &["rev-parse", "main"]).trim(), last);
    let branch = BranchName::new("another");
    service.push_branch_to(&mut repo, &origin, &main, &branch, false).unwrap();
    assert_eq!(git(root, &["rev-parse", "another"]).trim(), last);
    let tag = TagName::new("v1");
    git(&path, &["tag", "v1"]);
    service.push_tag(&mut repo, &origin, &tag).unwrap();
    assert_eq!(git(root, &["rev-parse", "v1"]).trim(), last);
    service.delete_remote_tag(&mut repo, &origin, &tag).unwrap();
    service.delete_remote_branch(&mut repo, &origin, &branch).unwrap();
    assert_eq!(git(root, &["for-each-ref", "--format=%(refname)"]).trim(), "refs/heads/main");
    for dir in [root, &path] { git(dir, &["fsck", "--full"]); }
}

#[test]
fn sha256_transport_clone_staging_respects_cancellation_and_external_targets() {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use crate::types::{OperationEvent, domain_ui_resources as messages};
    struct OnStart(Box<dyn Fn() + Send + Sync>);
    impl super::ProgressEmitter for OnStart {
        fn emit(&self, event: OperationEvent) {
            if matches!(event, OperationEvent::Started(_)) { self.0(); }
        }
    }
    for format in ["sha1", "sha256"] {
        let (src, source, mut service) = cli_repo(format);
        write_file(src.path(), "file", "original");
        commit_all(&source, "first");
        let dest = TempDir::new().unwrap();
        let target = dest.path().join("target");
        let path = RepoPath::new(&target);
        let url = path_url(src.path());
        let flag = Arc::new(AtomicBool::new(false));
        service = service.with_cancel_flag(flag.clone());
        let cancel = flag.clone();
        service.progress = Arc::new(OnStart(Box::new(move || cancel.store(true, Ordering::Relaxed))));
        assert!(service.clone_repo(&url, &path).is_err());
        assert_eq!(dest.path().read_dir().unwrap().count(), 0);
        // 传输中断及检出结束才收到取消，均不得发布半成品。
        struct CancelOnProgress(Arc<AtomicBool>, bool);
        impl super::ProgressEmitter for CancelOnProgress {
            fn emit(&self, event: OperationEvent) {
                if matches!((self.1, event), (true, OperationEvent::TransferProgress { .. }) | (false, OperationEvent::Progress(_))) {
                    self.0.store(true, Ordering::Relaxed);
                }
            }
        }
        for transfer in [true, false] {
            flag.store(false, Ordering::Relaxed);
            service.progress = Arc::new(CancelOnProgress(flag.clone(), transfer));
            let result = service.clone_repo(&url, &path);
            assert!(flag.load(Ordering::Relaxed) && result.is_err(), "{format} transfer={transfer} {result:?}");
            assert_eq!(dest.path().read_dir().unwrap().count(), 0);
        }
        flag.store(false, Ordering::Relaxed);
        let external = target.clone();
        service.progress = Arc::new(OnStart(Box::new(move || {
            std::fs::create_dir(&external).unwrap();
            write_file(&external, "sentinel", "keep");
        })));
        for _ in 0..2 {
            assert!(service.clone_repo(&url, &path).is_err_and(|e| e.is_message(messages::CLONE_DESTINATION_EXISTS.key)));
            assert_file_text(&target, "sentinel", "keep");
            assert_eq!(dest.path().read_dir().unwrap().count(), 1);
        }
        std::fs::rename(&target, dest.path().join("protected")).unwrap();
        service.progress = Arc::new(super::NoopProgress);
        std::fs::create_dir(&target).unwrap();
        assert!(service.clone_repo(&url, &path).is_err());
        assert!(target.is_dir());
        std::fs::remove_dir(&target).unwrap();
        service.clone_repo(&url, &path).unwrap();
        assert_file_text(&target, "file", "original");
        assert_file_text(&dest.path().join("protected"), "sentinel", "keep");
    }
}

fn isolated_proxy_config(test: &str, tls: bool) -> Option<TempDir> {
    const CHILD: &str = "KLADO_CLONE_REWRITE_TEST";
    if std::env::var_os(CHILD).is_none() {
        let home = TempDir::new().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.env_clear().env(CHILD, "1").current_dir(home.path())
            .arg("--exact").arg(format!("git::sha256_transport::{test}"));
        for key in ["PATH", "SystemRoot", "WINDIR", "PATHEXT"] {
            if let Some(value) = std::env::var_os(key) { child.env(key, value); }
        }
        for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "PROGRAMDATA", "XDG_CONFIG_HOME", "TEMP", "TMP", "TMPDIR"] {
            child.env(key, home.path());
        }
        if tls {
            proxy_tls::configure(&mut child, home.path());
            child.arg("--ignored");
        }
        assert!(child.status().unwrap().success());
        assert!(home.path().join("started").is_file(), "子进程未运行指定测试");
        return None;
    }
    std::fs::File::create_new("started").unwrap();
    let config = TempDir::new().unwrap();
    // 搜索路径是进程级设置，仅在本例的独立子进程里改动。
    use git2::ConfigLevel::{Global, ProgramData, System, XDG};
    for level in [Global, XDG, System, ProgramData] {
        unsafe { git2::opts::set_search_path(level, config.path()).unwrap(); }
    }
    Some(config)
}

#[test]
fn sha256_transport_clone_follows_insteadof_before_selecting_proxy() {
    let Some(config) = isolated_proxy_config("sha256_transport_clone_follows_insteadof_before_selecting_proxy", false) else { return };
    let mut proxy = Proxy::new(ProxyKind::Socks5);
    proxy.reply = Reply::DenyConnect;
    let port = proxy.endpoint().port;
    write_file(config.path(), ".gitconfig", &format!("[url \"ssh+git://git@localhost:{port}/\"]\n\tinsteadOf = klado-test/\n"));
    let target = config.path().join("dest");
    // SOCKS 在转发前拒绝请求，不需要启动 SSH 后端。
    let error = proxy.with_connection(0, |settings| {
        service().with_proxy_settings(settings.clone()).clone_repo("klado-test/source", &RepoPath::new(&target))
    }).unwrap_err();
    assert!(error.is_message(messages::PROXY_TUNNEL.key), "{error:?}");
    assert!(!target.exists());
}

#[cfg(windows)]
#[test]
fn sha256_transport_clone_short_name_at_path_limit() {
    let dest = TempDir::new().unwrap();
    let root = std::fs::canonicalize(dest.path()).unwrap();
    let base = windows_path_length(&root);
    assert!(base < 159);
    let parent = root.join("p".repeat(159 - base));
    for (format, name) in [("sha1", "a"), ("sha256", "b")] {
        let (src, repo, service) = cli_repo(format);
        write_file(src.path(), "file", "original");
        commit_all(&repo, "first");
        let path = parent.join(name);
        assert_eq!(windows_path_length(&path), 162);
        service.clone_repo(&path_url(src.path()), &RepoPath::new(&path)).unwrap();
        assert_eq!(GitService::open_worktree(&path).unwrap().object_format().str(), format);
        assert_file_text(&path, "file", "original");
    }
}

#[test]
fn sha256_transport_empty_remote_and_mismatch() {
    for format in ["sha1", "sha256"] {
        for smart in [false, true] {
            let remote = bare(format);
            let root = remote.path();
            let server = smart.then(|| Server::start(root));
            let url = server.as_ref().map(Server::url).unwrap_or_else(|| path_url(root));
            let (src, mut repo, service) = cli_repo(format);
            write_file(src.path(), "file", "first");
            let first = commit_all(&repo, "first").to_string();
            repo.remote("origin", &url).unwrap();
            let origin = RemoteName::new("origin");
            let dest = TempDir::new().unwrap();
            let path = dest.path().join("empty");
            service.clone_repo(&url, &RepoPath::new(&path)).unwrap();
            assert_eq!(GitService::open_worktree(&path).unwrap().object_format().str(), format);
            service.push(&mut repo, &origin).unwrap();
            assert_eq!(git(root, &["rev-parse", "main"]).trim(), first);
            let (other_dir, mut other, _) = cli_repo(if format == "sha1" { "sha256" } else { "sha1" });
            write_file(other_dir.path(), "file", "different");
            commit_all(&other, "different");
            other.remote("origin", &url).unwrap();
            let before = std::fs::read(other.path().join("config")).unwrap();
            for result in [service.fetch(&mut other, &origin), service.push(&mut other, &origin)] {
                let error = result.unwrap_err();
                assert!(error.is_message(crate::types::domain_ui_resources::REMOTE_OBJECT_FORMAT_MISMATCH.key), "{format} {smart} {error:?}");
            }
            assert_eq!(std::fs::read(other.path().join("config")).unwrap(), before);
            assert!(other.find_reference("refs/remotes/origin/main").is_err());
            assert_eq!(git(root, &["rev-parse", "main"]).trim(), first);
            git(root, &["fsck", "--full"]);
        }
    }
}

#[test]
fn sha256_transport_pushurl_and_post_push_failure() {
    for format in ["sha1", "sha256"] {
        let fetch = bare(format);
        let push = bare(format);
        let (src, mut repo, service) = cli_repo(format);
        write_file(src.path(), "file", "test");
        let first = commit_all(&repo, "first").to_string();
        repo.remote("origin", &path_url(fetch.path())).unwrap();
        repo.remote_set_pushurl("origin", Some(&path_url(push.path()))).unwrap();
        let origin = RemoteName::new("origin");
        let lock = repo.path().join("config.lock");
        std::fs::write(&lock, "held").unwrap();
        let error = service.push(&mut repo, &origin).unwrap_err();
        assert!(error.is_message(crate::types::domain_ui_resources::PUSH_LOCAL_UPDATE_FAILED.key), "{error:?}");
        assert!(git(fetch.path(), &["for-each-ref"]).is_empty());
        assert_eq!(git(push.path(), &["rev-parse", "main"]).trim(), first);
        std::fs::remove_file(lock).unwrap();
        service.push(&mut repo, &origin).unwrap();
        assert_eq!(git(src.path(), &["rev-parse", "@{upstream}"]).trim(), first);
        assert_eq!(repo.find_remote("origin").unwrap().url().unwrap(), path_url(fetch.path()));
    }
}

#[test]
fn sha256_transport_path_and_file() {
    for format in ["sha1", "sha256"] {
        for transport in ["path", "file"] { exercise(format, transport); }
    }
}

#[test]
fn sha256_transport_push_needs_reference_confirmation() {
    use crate::types::domain_ui_resources as messages;
    for format in ["sha1", "sha256"] {
        let dest = bare(format);
        let (src, mut repo, service) = cli_repo(format);
        write_file(src.path(), "file", "pending");
        commit_all(&repo, "first");
        let origin = RemoteName::new("origin");
        repo.remote("origin", &path_url(dest.path())).unwrap();
        for (reply, key) in [
            (b"".as_slice(), messages::PUSH_UNCONFIRMED.key),
            (b"ng refs/heads/main protected \xff\n", messages::REMOTE_REJECTED_PUSH_TO.key),
            (b"ng refs/heads/main non-fast-forward\n", messages::NON_FAST_FORWARD_PUSH.key),
        ] {
            let server = Server::listen(dest.path(), Protocol::HttpReply(reply));
            let url = format!("http://{}/test.git", server.address);
            repo.remote_set_url("origin", &url).unwrap();
            let error = service.push(&mut repo, &origin).unwrap_err();
            assert!(error.is_message(key), "{format} expected {key}: {error:?}");
            assert!(repo.find_reference("refs/remotes/origin/main").is_err());
            assert!(repo.config().unwrap().get_string("branch.main.remote").is_err());
        }
        // 非 UTF-8 拒绝不能让同一线程后续的 git2 回调失效。
        repo.remote_set_url("origin", &path_url(dest.path())).unwrap();
        service.push(&mut repo, &origin).unwrap();
    }
}

fn assert_no_credentials(text: &str) {
    let lower = text.to_ascii_lowercase();
    for part in ["fixture", "local:proxy/pass", "local%3aproxy%2fpass", ORIGIN_USER, ORIGIN_PASSWORD] {
        assert!(!lower.contains(part), "代理结果包含认证信息");
    }
    for pair in ["git@fixture:local:proxy/pass", &format!("{ORIGIN_USER}:{ORIGIN_PASSWORD}")] {
        assert!(!text.contains(&STANDARD.encode(pair)), "代理结果包含 Basic 认证信息");
    }
}

// 每次操作先拒绝认证、再拒绝建隧道，最后放行。夹具逐次核对握手并捕获绕过代理的直连。
#[track_caller]
fn through_proxy<T>(
    kind: ProxyKind, proxy: &mut Proxy, server: &Server, service: &GitService,
    mut operation: impl FnMut(&GitService) -> crate::Result<T>,
) -> T {
    let mut run = |proxy: &Proxy| proxy.with_connection(server.address.port(), |settings| {
        let mut settings = settings.clone();
        settings.exclusions = "127.0.0.1".into();
        operation(&service.clone().with_proxy_settings(settings))
    });
    let rejected = match kind {
        ProxyKind::HttpConnect => messages::PROXY_REJECTED,
        ProxyKind::Socks5 | ProxyKind::Socks5h => messages::PROXY_TUNNEL,
    };
    for (reply, expected) in [(Reply::DenyAuth, messages::PROXY_AUTH), (Reply::DenyConnect, rejected)] {
        proxy.reply = reply;
        let error = run(proxy).err().expect("代理拒绝后操作不应成功");
        assert_no_credentials(&format!("{error:?}"));
        assert!(error.is_message(expected.key), "{kind:?} {reply:?} {error:?}");
    }
    proxy.reply = Reply::Forward;
    run(proxy).unwrap()
}

fn http_proxy_round_trip(config: &Path, format: &str, kind: ProxyKind) {
    use crate::credentials::{CredentialScope, GitCredential, PromptCredentialProvider};
    let mut proxy = Proxy::new(kind);
    let port = proxy.endpoint().port;
    // 原地址命中排除，改写后的 localhost 必须经代理。两个地址都只通向夹具的直连监听器。
    let alias = format!("http://127.0.0.1:{port}/test.git");
    let scheme = if proxy_tls::wraps_origin() { "https" } else { "http" };
    let actual = format!("{scheme}://localhost:{port}/test.git");
    write_file(config, ".gitconfig", &format!("[url \"{scheme}://localhost:{port}/\"]\n\tinsteadOf = http://127.0.0.1:{port}/\n"));
    let remote = bare(format);
    let server = Server::listen(remote.path(), Protocol::Http);
    let (src, mut source, _) = cli_repo(format);
    write_file(src.path(), "file", "first");
    let first = commit_all(&source, "first");
    git(src.path(), &["push", remote.path().to_str().unwrap(), "main"]);

    // 只有源站实际发出 401 后才能取用 Git 凭据。代理的 407 和 SOCKS 认证均不能触发回调。
    let challenged = Arc::new(AtomicBool::new(false));
    let seen = challenged.clone();
    let (queries, received) = std::sync::mpsc::channel();
    let provider = PromptCredentialProvider::memory_only(move |request| {
        let allowed = seen.load(Ordering::SeqCst) && request.url.trim_end_matches('/') == actual
            && request.username_from_url.as_deref().is_none_or(str::is_empty)
            && request.allowed_types.contains(git2::CredentialType::USER_PASS_PLAINTEXT);
        queries.send(allowed).unwrap();
        Ok(allowed.then(|| GitCredential::UserPass {
            username: ORIGIN_USER.into(), secret: ORIGIN_PASSWORD.into(), display_name: None,
            save_to_keyring: false, scope: CredentialScope::RemoteUrl,
        }))
    });
    let service = GitService::new(Arc::new(provider), Arc::new(super::NoopProgress));
    let dest = TempDir::new().unwrap();
    let path = dest.path().join("clone");
    through_proxy(kind, &mut proxy, &server, &service, |git| {
        assert!(!path.exists());
        git.clone_repo(&alias, &RepoPath::new(&path))
    });
    let mut repo = GitService::open_worktree(&path).unwrap();
    assert_eq!(repo.object_format().str(), format);
    assert_eq!(repo.head().unwrap().target(), Some(first));
    assert_eq!(repo.config().unwrap().get_string("remote.origin.url").unwrap(), alias);
    let origin = RemoteName::new("origin");

    // 拉取地址是本地路径，推送必须独立展开 pushurl 并按实际 HTTP 目标选路。
    source.remote("origin", &path_url(remote.path())).unwrap();
    source.remote_set_pushurl("origin", Some(&alias)).unwrap();
    if format == "sha256" {
        // 不易压缩的内容使实际 push 请求越过内存阈值，随后再经代理取回整个对象。
        let mut bytes = vec![0; 1280 * 1024];
        getrandom::fill(&mut bytes).unwrap();
        std::fs::write(src.path().join("large.bin"), bytes).unwrap();
    }
    write_file(src.path(), "file", "next");
    let next = commit_all(&source, "next");
    through_proxy(kind, &mut proxy, &server, &service, |git| {
        assert!(source.find_reference("refs/remotes/origin/main").is_err());
        git.push(&mut source, &origin)
    });
    assert_eq!(git(remote.path(), &["rev-parse", "main"]).trim(), next.to_string());
    let probed = through_proxy(kind, &mut proxy, &server, &service, |git| {
        git.source_format(git2::Remote::create_detached(alias.as_str())?, None)
    });
    assert_eq!(probed.str(), format);
    through_proxy(kind, &mut proxy, &server, &service, |git| {
        assert_eq!(repo.refname_to_id("refs/remotes/origin/main").unwrap(), first);
        assert!(!repo.odb().unwrap().exists(next));
        git.fetch(&mut repo, &origin)
    });
    assert_eq!(repo.refname_to_id("refs/remotes/origin/main").unwrap(), next);
    assert!(repo.odb().unwrap().exists(next));
    assert_file_text(&path, "file", "first");

    let auth = Server::listen(remote.path(), Protocol::HttpBasic(challenged.clone()));
    let report = through_proxy(kind, &mut proxy, &auth, &service, |git| git.test_proxy(&repo, &origin));
    assert_eq!(received.try_iter().collect::<Vec<_>>(), [true], "仅源站 401 应请求 Git 凭据");
    assert!(!challenged.load(Ordering::SeqCst), "源站未收到带 Git 凭据的重试");
    assert_no_credentials(&report);
    assert_eq!(crate::ui_i18n::message_key(&report).as_deref(), Some(messages::USING_CUSTOM_PROXY.key));
}

#[test]
fn git_http_proxy_clone_probe_fetch_and_push() {
    let Some(config) = isolated_proxy_config("git_http_proxy_clone_probe_fetch_and_push", false) else { return };
    for kind in [ProxyKind::HttpConnect, ProxyKind::Socks5, ProxyKind::Socks5h] {
        for format in ["sha1", "sha256"] {
            http_proxy_round_trip(config.path(), format, kind);
        }
    }
}

#[test]
#[ignore = "离线 Git TLS 回环测试，需要 Git CLI、Python 3 和 cryptography"]
fn git_https_proxy_clone_probe_fetch_and_push() {
    let Some(config) = isolated_proxy_config("git_https_proxy_clone_probe_fetch_and_push", true) else { return };
    proxy_tls::with_https(true, || {
        for format in ["sha1", "sha256"] {
            // HTTPS 代理承载 HTTP 和 HTTPS。其余三种代理承载 HTTPS。
            for origin_tls in [false, true] {
                proxy_tls::with_layers(true, origin_tls, || {
                    http_proxy_round_trip(config.path(), format, ProxyKind::HttpConnect);
                });
            }
            proxy_tls::with_layers(false, true, || {
                for kind in [ProxyKind::HttpConnect, ProxyKind::Socks5, ProxyKind::Socks5h] {
                    http_proxy_round_trip(config.path(), format, kind);
                }
            });
        }
        // 代理的证书和认证均正确，源站证书却只匹配代理的 IP。夹具核对独立的 SNI。
        proxy_tls::once("origin-name", |port, _| {
            let mut settings = crate::NetworkProxySettings {
                mode: crate::NetworkProxyMode::Custom,
                ..Default::default()
            };
            settings.custom.https_proxy = format!("https://user%40fixture:proxy%2Fonly@127.0.0.1:{port}");
            let remote = git2::Remote::create_detached("https://origin.invalid/test.git").unwrap();
            let error = service().with_proxy_settings(settings).source_format(remote, None).unwrap_err();
            assert!(error.is_message(messages::GIT_HTTP_FAILED.key), "{error:?}");
            assert_no_credentials(&format!("{error:?}"));
        });
    });
}

#[test]
fn git_http_proxy_retries_origin_credentials_and_verifies_only_the_selected_record() {
    use crate::credentials::{CredentialRequest, CredentialScope, CredentialStore, GitCredential,
        MemoryCredentialStore, PromptCredentialProvider, test_credential_connection};
    let Some(_config) = isolated_proxy_config(
        "git_http_proxy_retries_origin_credentials_and_verifies_only_the_selected_record", false,
    ) else { return };
    let repo = bare("sha1");
    let attempts = Arc::new(AtomicUsize::new(0));
    let auth = Server::listen(repo.path(), Protocol::RetryBasic(attempts.clone()));
    let proxy = Proxy::new(ProxyKind::HttpConnect);
    let credential = |secret: &str| GitCredential::UserPass {
        username: ORIGIN_USER.into(), secret: secret.into(), display_name: None,
        save_to_keyring: false, scope: CredentialScope::RemoteUrl,
    };
    let (_dir, local, _) = init_repo();
    let url = format!("http://localhost:{}/test.git", proxy.endpoint().port);
    local.remote("origin", &url).unwrap();
    for recover in [true, false] {
        let (send, requests) = std::sync::mpsc::channel();
        let count = AtomicUsize::new(0);
        let provider = PromptCredentialProvider::memory_only(move |request| {
            send.send(request).unwrap();
            let index = count.fetch_add(1, Ordering::SeqCst);
            Ok(Some(credential(if recover && index == 2 { ORIGIN_PASSWORD } else { "expired" })))
        });
        let service = GitService::new(Arc::new(provider), Arc::new(super::NoopProgress));
        let result = proxy.with_connection(auth.address.port(), |settings| {
            service.with_proxy_settings(settings.clone()).test_proxy(&local, &RemoteName::new("origin"))
        });
        let requests = requests.try_iter().collect::<Vec<_>>();
        assert_eq!(requests.len(), 3);
        for request in &requests {
            assert_eq!(request.remote_name.as_deref(), Some("origin"));
            assert_eq!(request.repo_path.as_deref(), local.workdir());
            assert!(request.operation_id.is_some());
            assert_eq!(request.operation_id, requests[0].operation_id);
        }
        assert_eq!(attempts.swap(0, Ordering::SeqCst), 3);
        if recover {
            result.unwrap();
        } else {
            let error = result.unwrap_err();
            assert!(error.is_message(messages::GIT_HTTP_FAILED.key), "{error:?}");
            assert!(!format!("{error:?}").contains("expired"));
        }
    }

    // 内嵌密码与所选记录刻意相反，防止连接测试借助 URL 或匿名访问误报成功。
    let test = |url, secret| {
        let store = MemoryCredentialStore::new();
        let record = store.save_record(&CredentialRequest {
            url, username_from_url: None, allowed_types: git2::CredentialType::USER_PASS_PLAINTEXT,
            repo_path: None, remote_name: None, operation_id: None,
        }, &credential(secret)).unwrap();
        test_credential_connection(&store, &record)
    };
    test(format!("http://{ORIGIN_USER}:unused@{}/test.git", auth.address), ORIGIN_PASSWORD).unwrap();
    assert_eq!(attempts.swap(0, Ordering::SeqCst), 1);
    let error = test(format!("http://{ORIGIN_USER}:{ORIGIN_PASSWORD}@{}/test.git", auth.address), "expired").unwrap_err();
    assert!(error.is_message(messages::GIT_HTTP_FAILED.key), "{error:?}");
    assert_no_credentials(&format!("{error:?}"));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    let public = Server::listen(repo.path(), Protocol::Http);
    let error = test(format!("http://{}/test.git", public.address), ORIGIN_PASSWORD).unwrap_err();
    assert!(error.is_message(messages::CREDENTIAL_NOT_CHALLENGED.key), "{error:?}");
}

#[test]
fn git_http_proxy_redirects_preserve_repo_path_and_stop_before_route_changes() {
    use crate::proxy::{NetworkProxyMode, NetworkProxySettings};
    let Some(_config) = isolated_proxy_config(
        "git_http_proxy_redirects_preserve_repo_path_and_stop_before_route_changes", false,
    ) else { return };
    let dest = bare("sha1");
    let followed = Arc::new(AtomicUsize::new(0));
    let server = Server::listen(dest.path(), Protocol::Moved {
        destination: "/team".into(), followed: followed.clone(),
    });
    let (dir, mut repo, service) = init_repo();
    let service = service.with_proxy_settings(NetworkProxySettings {
        mode: NetworkProxyMode::System, ..Default::default()
    });
    let name = RemoteName::new("origin");
    let url = format!("http://{}/test.git", server.address);
    repo.remote("origin", &url).unwrap();
    let mut config = repo.config().unwrap();
    config.set_str("http.proxy", "").unwrap();
    let key = format!("http.http://{}/team/.proxy", server.address);
    config.set_str(&key, "http://127.0.0.1:1").unwrap();
    let error = service.test_proxy(&repo, &name).unwrap_err();
    assert!(error.is_message(messages::GIT_PROXY_REDIRECT.key), "{error:?}");
    assert_eq!(followed.load(Ordering::SeqCst), 0);
    config.remove(&key).unwrap();
    write_file(dir.path(), "file", "moved");
    let head = commit_all(&repo, "moved");
    service.push(&mut repo, &name).unwrap();
    assert_eq!(git(dest.path(), &["rev-parse", "main"]).trim(), head.to_string());
    assert!(followed.swap(0, Ordering::SeqCst) >= 2);

    let proxy = Proxy::new(ProxyKind::Socks5h);
    let proxied = format!("http://localhost:{}/test.git", proxy.endpoint().port);
    repo.remote_set_url("origin", &proxied).unwrap();
    proxy.with_connection(server.address.port(), |settings| {
        config.set_str("http.proxy", &settings.custom.socks5_proxy).unwrap();
        config.set_str(&format!("http.http://localhost:{}/team/.proxy", proxy.endpoint().port), "").unwrap();
        let error = service.test_proxy(&repo, &name).unwrap_err();
        assert!(error.is_message(messages::GIT_PROXY_REDIRECT.key), "{error:?}");
        assert_eq!(followed.load(Ordering::SeqCst), 0);
        // 同名远端的显式代理优先级高于按路径设置的代理，跳转后仍须按这个范围核验。
        config.set_str("remote.origin.proxy", &settings.custom.socks5_proxy).unwrap();
        service.test_proxy(&repo, &name).unwrap();
        let path = dir.path().join("moved");
        service.clone().with_proxy_settings(settings.clone()).clone_repo(&proxied, &RepoPath::new(&path)).unwrap();
        assert_eq!(GitService::open_worktree(&path).unwrap().head().unwrap().target(), Some(head));
    });
    assert!(followed.swap(0, Ordering::SeqCst) >= 3);

    // 主机相同但端口不同，同样必须在发出第二跳前停止。
    let other = Server::listen(dest.path(), Protocol::Moved {
        destination: format!("http://{}/team", server.address), followed: followed.clone(),
    });
    let url = format!("http://{}/test.git", other.address);
    let error = service.source_format(git2::Remote::create_detached(url).unwrap(), None).unwrap_err();
    assert!(error.is_message(messages::HTTP_BLOCKED_REDIRECT.key), "{error:?}");
    assert_eq!(followed.load(Ordering::SeqCst), 0);
}

#[test]
fn git_proxy_uses_rewritten_loopback_for_test_fetch_and_push() {
    use crate::proxy::{NetworkProxyMode, NetworkProxySettings};
    let dest = bare("sha1");
    let server = Server::listen(dest.path(), Protocol::Http);
    let (dir, mut repo, service) = init_repo();
    write_file(dir.path(), "file", "local");
    let first = commit_all(&repo, "first");
    let actual = format!("http://{}/test.git", server.address);
    let mut config = repo.config().unwrap();
    config.set_str(&format!("url.http://{}/.insteadOf", server.address), "loopback/").unwrap();
    repo.remote("origin", "loopback/test.git").unwrap();
    let origin = RemoteName::new("origin");
    let mut settings = NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        exclusions: "127.0.0.0/8".into(),
        ..Default::default()
    };
    settings.custom.http_proxy = "http://name:secret@127.0.0.1:1".into();
    let service = service.with_proxy_settings(settings.clone());
    service.push(&mut repo, &origin).unwrap();
    let report = service.test_proxy(&repo, &origin).unwrap();
    assert_eq!(report, settings.describe_for_remote(Some(&actual)));
    assert_eq!(crate::ui_i18n::message_key(&report).as_deref(), Some(crate::types::domain_ui_resources::PROXY_EXCLUDED.key));
    assert!(!report.contains("secret"));
    service.fetch(&mut repo, &origin).unwrap();
    assert_eq!(repo.refname_to_id("refs/remotes/origin/main").unwrap(), first);

    // 显式空代理覆盖仓库 http.proxy 及进程环境；系统模式应返回实际的直连提示。
    config.set_str("http.proxy", "http://127.0.0.1:1").unwrap();
    config.set_str("remote.origin.proxy", "").unwrap();
    settings.mode = NetworkProxyMode::System;
    settings.exclusions = "unrelated.test".into();
    let service = service.with_proxy_settings(settings);
    assert_eq!(service.test_proxy(&repo, &origin).unwrap(), crate::proxy::describe_system_route(None));
}

#[test]
fn git_proxy_blocks_cross_host_redirects_during_standalone_probes_and_transfers() {
    use crate::credentials::{CredentialRequest, CredentialScope, CredentialStore, GitCredential, MemoryCredentialStore};
    use crate::proxy::{NetworkProxyMode, NetworkProxySettings};
    let dest = bare("sha1");
    let server = Server::listen(dest.path(), Protocol::Redirect);
    let (dir, mut repo, service) = init_repo();
    write_file(dir.path(), "file", "seed");
    commit_all(&repo, "seed");
    let url = format!("http://{}/test.git", server.address);
    repo.remote("origin", &url).unwrap();
    repo.config().unwrap().set_bool("http.followRedirects", true).unwrap();
    let origin = RemoteName::new("origin");
    let service = service.with_proxy_settings(NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        exclusions: "127.0.0.1".into(),
        ..Default::default()
    });
    let assert_blocked = |error: crate::GitError| {
        let crate::GitError::Git(error) = error else { panic!("预期 libgit2 拒绝跳转") };
        // 核对原生错误，避免把其他连接错误（包括已经尝试连接跳转目标）误当成拦截。
        assert!(error.message().contains("cannot redirect from '127.0.0.1' to 'localhost'"), "{error:?}");
    };
    assert_blocked(service.test_proxy(&repo, &origin).unwrap_err());
    assert_blocked(service.source_format(repo.find_remote("origin").unwrap(), None).unwrap_err());
    assert_blocked(service.fetch(&mut repo, &origin).unwrap_err());
    assert_blocked(service.push(&mut repo, &origin).unwrap_err());
    assert_blocked(service.clone_repo(&url, &RepoPath::new(dir.path().join("clone"))).unwrap_err());
    let store = MemoryCredentialStore::new();
    let record = store.save_record(&CredentialRequest {
        url, username_from_url: None, allowed_types: git2::CredentialType::USER_PASS_PLAINTEXT,
        repo_path: None, remote_name: None, operation_id: None,
    }, &GitCredential::UserPass {
        username: "test".into(), secret: "never-send".into(), display_name: None,
        save_to_keyring: false, scope: CredentialScope::Host,
    }).unwrap();
    // 固定凭据即使没有配置代理排除也不能跨主机重放。
    let error = crate::credentials::test_credential_connection(&store, &record).unwrap_err();
    assert!(error.is_message(messages::HTTP_BLOCKED_REDIRECT.key), "{error:?}");
}

#[test]
fn sha256_transport_http() {
    for format in ["sha1", "sha256"] { exercise(format, "http"); }
}

#[test]
fn sha256_transport_smart() {
    for format in ["sha1", "sha256"] { exercise(format, "smart"); }
}
