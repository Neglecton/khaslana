//! 只允许回环连接，固定使用本次测试的裸库，不接受客户端指定文件系统路径。
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::process::Stdio;
use std::thread;
use std::time::Duration;

use tempfile::TempDir;

use super::test_support::git_test_support::*;
use super::GitService;
use crate::types::{BranchName, RemoteName, RepoPath, TagName};

struct Server {
    address: std::net::SocketAddr,
    worker: Option<thread::JoinHandle<()>>,
}

#[derive(Clone, Copy)]
enum Protocol {
    Git,
    Http,
    HttpReply(&'static [u8]),
}

// 只转发 Git 的四种 smart HTTP 请求。固定 CGI 参数，测试数据均来自临时裸库。
fn http_request(root: &Path, stream: &mut TcpStream, protocol: Protocol) -> io::Result<()> {
    let mut reader = BufReader::new(&*stream);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 { return Ok(()); }
    let mut request = line.split_ascii_whitespace();
    let (method, path, query, content_type) = match (request.next(), request.next()) {
        (Some("GET"), Some("/test.git/info/refs?service=git-upload-pack")) => ("GET", "/info/refs", "service=git-upload-pack", ""),
        (Some("GET"), Some("/test.git/info/refs?service=git-receive-pack")) => ("GET", "/info/refs", "service=git-receive-pack", ""),
        (Some("POST"), Some("/test.git/git-upload-pack")) => ("POST", "/git-upload-pack", "", "application/x-git-upload-pack-request"),
        (Some("POST"), Some("/test.git/git-receive-pack")) => ("POST", "/git-receive-pack", "", "application/x-git-receive-pack-request"),
        _ => panic!("unexpected request {line:?}"),
    };
    let mut length = 0;
    let mut chunked = false;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() { break; }
        let header = line.trim().to_ascii_lowercase();
        if let Some(value) = header.strip_prefix("content-length:") { length = value.trim().parse().unwrap(); }
        if header == "transfer-encoding: chunked" { chunked = true; }
        if header == "expect: 100-continue" { (&*stream).write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?; }
    }
    let mut body = Vec::new();
    loop {
        if chunked {
            line.clear();
            reader.read_line(&mut line)?;
            length = usize::from_str_radix(line.trim(), 16).unwrap();
        }
        if length == 0 { break; }
        assert!(length <= 1024 * 1024 - body.len());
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
                    http_request(&root, &mut stream, protocol).unwrap();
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

#[test]
fn sha256_transport_clone_follows_insteadof_before_selecting_proxy() {
    use crate::proxy::{CustomProxySettings, NetworkProxyMode, NetworkProxySettings};
    const CHILD: &str = "KLADO_CLONE_REWRITE_TEST";
    if std::env::var_os(CHILD).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env(CHILD, "1")
            .args(["--exact", "git::sha256_transport::sha256_transport_clone_follows_insteadof_before_selecting_proxy"])
            .status().unwrap();
        assert!(status.success());
        return;
    }
    let config = TempDir::new().unwrap();
    // 搜索路径是进程级设置，仅在本例的独立子进程里改动。
    unsafe { git2::opts::set_search_path(git2::ConfigLevel::Global, config.path()).unwrap(); }
    write_file(config.path(), ".gitconfig", "[url \"ssh+git://git@127.0.0.1:1/\"]\n\tinsteadOf = klado-test/\n");
    let service = service().with_proxy_settings(NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        custom: CustomProxySettings {
            socks5_proxy: "socks5://127.0.0.1:1".into(),
            ..Default::default()
        },
    });
    let target = config.path().join("dest");
    let error = service.clone_repo("klado-test/source", &RepoPath::new(&target)).unwrap_err();
    assert!(error.is_message(crate::ssh_host_trust::UNSUPPORTED_PROXY.key), "{error:?}");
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

#[test]
fn sha256_transport_http() {
    for format in ["sha1", "sha256"] { exercise(format, "http"); }
}

#[test]
fn sha256_transport_smart() {
    for format in ["sha1", "sha256"] { exercise(format, "smart"); }
}
