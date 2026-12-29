use std::fs;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;

use git2::{BranchType, Oid, RepositoryInitOptions, RepositoryState};
use tempfile::TempDir;
#[cfg(windows)]
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    },
};

use super::*;
use crate::git::test_support::git_test_support as git_support;
use crate::types::{CloneOptions, SubmoduleRemoteSyncStatus};

#[cfg(windows)]
#[test]
fn ssh_hostkey_preferences_support_modern_algorithms_on_windows() {
    libssh2_sys::init();
    // 每次只传一种算法，复现 known_hosts 仅保存该类主机密钥时的偏好设置。
    // 直接调用实际链接的 libssh2，避免仅检查依赖特性却遗漏构建中的算法裁剪。
    let algorithms = [
        c"ssh-ed25519",
        c"ecdsa-sha2-nistp256",
        c"ecdsa-sha2-nistp384",
        c"ecdsa-sha2-nistp521",
        c"rsa-sha2-256",
        c"rsa-sha2-512",
    ];
    // 会话不发起网络连接；在断言前释放，失败时也不泄漏会话。
    let results = unsafe {
        let session = libssh2_sys::libssh2_session_init_ex(
            None,
            None,
            None,
            std::ptr::null_mut(),
        );
        assert!(!session.is_null(), "创建 SSH 会话失败");
        let results = algorithms.map(|algorithm| {
            let result = libssh2_sys::libssh2_session_method_pref(
                session,
                libssh2_sys::LIBSSH2_METHOD_HOSTKEY,
                algorithm.as_ptr(),
            );
            (algorithm, result)
        });
        libssh2_sys::libssh2_session_free(session);
        results
    };
    for (algorithm, result) in results {
        assert_eq!(result, 0, "主机密钥算法 {algorithm:?} 不受支持");
    }
}

#[cfg(windows)]
fn lock_directory_without_delete_share(path: &Path) -> HANDLE {
    let wide_path = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    // 不共享删除权限的目录句柄，稳定模拟 VS Code、终端或语言服务对该目录的占用。
    let handle = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            FILE_LIST_DIRECTORY,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(handle, INVALID_HANDLE_VALUE);
    handle
}

fn set_gitmodules_branch(root: &Path, submodule_path: &str, branch: &str) {
    let gitmodules_path = root.join(".gitmodules");
    let mut content = fs::read_to_string(&gitmodules_path).unwrap();
    let section = format!("[submodule \"{submodule_path}\"]");
    let start = content.find(&section).unwrap();
    let next_section = content[start + section.len()..]
        .find("\n[submodule ")
        .map(|offset| start + section.len() + offset)
        .unwrap_or(content.len());
    if content[start..next_section].contains("\n\tbranch = ") {
        let section_body = content[start..next_section].to_string();
        let replaced = section_body
            .lines()
            .map(|line| {
                if line.trim_start().starts_with("branch = ") {
                    format!("\tbranch = {branch}")
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        content.replace_range(start..next_section, &replaced);
    } else {
        let insert_at = next_section;
        let prefix = if insert_at > 0 && content.as_bytes()[insert_at - 1] == b'\n' {
            ""
        } else {
            "\n"
        };
        content.insert_str(insert_at, &format!("{prefix}\tbranch = {branch}\n"));
    }
    fs::write(gitmodules_path, content).unwrap();
}

fn set_gitmodules_url(root: &Path, submodule_path: &str, url: &str) {
    let gitmodules_path = root.join(".gitmodules");
    let mut content = fs::read_to_string(&gitmodules_path).unwrap();
    let section = format!("[submodule \"{submodule_path}\"]");
    let start = content.find(&section).unwrap();
    let next_section = content[start + section.len()..]
        .find("\n[submodule ")
        .map(|offset| start + section.len() + offset)
        .unwrap_or(content.len());
    let section_body = content[start..next_section].to_string();
    let replaced = section_body
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("url = ") {
                format!("\turl = {url}")
            } else {
                line.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    content.replace_range(start..next_section, &replaced);
    fs::write(gitmodules_path, content).unwrap();
}

fn clone_repo_with_remote_feature() -> (TempDir, TempDir, std::path::PathBuf, Repository, GitService)
{
    let remote_dir = TempDir::new().unwrap();
    let mut bare_opts = RepositoryInitOptions::new();
    bare_opts.bare(true).initial_head("main");
    Repository::init_opts(remote_dir.path(), &bare_opts).unwrap();

    let (seed_dir, mut seed_repo, service) = git_support::init_repo();
    git_support::write_file(seed_dir.path(), "README.md", "seed\n");
    git_support::commit_all(&seed_repo, "seed");
    seed_repo
        .remote("origin", &git_support::path_url(remote_dir.path()))
        .unwrap();
    service
        .push(&mut seed_repo, &RemoteName::new("origin"))
        .unwrap();
    service
        .create_branch(&mut seed_repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut seed_repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(seed_dir.path(), "feature.txt", "feature\n");
    git_support::commit_all(&seed_repo, "feature");
    service
        .push(&mut seed_repo, &RemoteName::new("origin"))
        .unwrap();

    let clone_dir = TempDir::new().unwrap();
    let clone_path = clone_dir.path().join("clone");
    service
        .clone_repo(
            &git_support::path_url(remote_dir.path()),
            &RepoPath::new(&clone_path),
        )
        .unwrap();
    let clone_repo = Repository::open(&clone_path).unwrap();
    git_support::configure_user(&clone_repo);
    (remote_dir, clone_dir, clone_path, clone_repo, service)
}

fn create_bare_remote_with_seed(file_name: &str, body: &str) -> (TempDir, GitService) {
    let remote_dir = TempDir::new().unwrap();
    let mut bare_opts = RepositoryInitOptions::new();
    bare_opts.bare(true).initial_head("main");
    Repository::init_opts(remote_dir.path(), &bare_opts).unwrap();

    let (seed_dir, mut seed_repo, service) = git_support::init_repo();
    git_support::write_file(seed_dir.path(), file_name, body);
    git_support::commit_all(&seed_repo, "seed");
    seed_repo
        .remote("origin", &git_support::path_url(remote_dir.path()))
        .unwrap();
    service
        .push(&mut seed_repo, &RemoteName::new("origin"))
        .unwrap();
    (remote_dir, service)
}

// 每次操作都要完成代理握手。夹具只校验请求并拒绝，不解析或连接目标地址。
fn loopback_proxy(
    requests: usize,
    respond: impl Fn(&mut std::net::TcpStream) + Send + 'static,
) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let worker = std::thread::spawn(move || {
        for _ in 0..requests {
            let deadline = Instant::now() + Duration::from_secs(15);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(pair) => break pair,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "假代理未收到连接");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => panic!("假代理 accept 失败：{err}"),
                }
            };
            // Windows 接受的连接继承监听器的非阻塞模式，切回阻塞模式使读写超时生效。
            stream.set_nonblocking(false).unwrap();
            let timeout = Some(Duration::from_secs(5));
            stream.set_read_timeout(timeout).unwrap();
            stream.set_write_timeout(timeout).unwrap();
            respond(&mut stream);
        }
    });
    (address, worker)
}

fn rejecting_http_proxy(
    requests: usize,
    target: &'static str,
    status: &'static str,
) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    loopback_proxy(requests, move |stream| {
        let mut request = Vec::new();
        let mut buf = [0u8; 1024];
        while !request.ends_with(b"\r\n\r\n") {
            let n = stream.read(&mut buf).expect("假代理读取 CONNECT 请求失败");
            assert_ne!(n, 0, "CONNECT 请求头尚未完整，连接已关闭");
            request.extend_from_slice(&buf[..n]);
            assert!(request.len() < 64 * 1024, "CONNECT 请求头过大");
        }
        assert!(request.starts_with(format!("CONNECT {target} ").as_bytes()));
        write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n").unwrap();
    })
}

fn rejecting_socks_proxy(requests: usize) -> (std::net::SocketAddr, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    loopback_proxy(requests, |stream| {
        let mut greeting = [0; 3];
        stream.read_exact(&mut greeting).unwrap();
        assert_eq!(greeting, [5, 1, 0]);
        stream.write_all(&[5, 0]).unwrap();
        let mut request = [0; 10];
        stream.read_exact(&mut request).unwrap();
        // 仅接受指向 127.0.0.1:1 的 CONNECT，返回 SOCKS5 的连接被拒绝状态。
        assert_eq!(request, [5, 1, 0, 1, 127, 0, 0, 1, 0, 1]);
        stream.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
    })
}

#[test]
fn clone_honors_custom_proxy_settings() {
    use crate::proxy::{CustomProxySettings, NetworkProxyMode, NetworkProxySettings};
    let (proxy_addr, proxy_thread) = rejecting_http_proxy(1, "example.invalid:443", "502 Bad Gateway");
    let (_seed_dir, _seed_repo, base_service) = git_support::init_repo();
    let service = base_service.with_proxy_settings(NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        exclusions: String::new(),
        custom: CustomProxySettings {
            https_proxy: format!("http://{proxy_addr}"),
            ..Default::default()
        },
    });
    let target_dir = TempDir::new().unwrap();
    let target = target_dir.path().join("proxy-clone");
    let err = service
        .clone_repo("https://example.invalid/repo.git", &RepoPath::new(&target))
        .expect_err("假代理返回 502，克隆必须失败，不能静默成功");
    proxy_thread.join().unwrap();
    assert!(err.is_message(domain_ui_resources::PROXY_REJECTED.key));
    assert!(err.to_string().contains("502"));

    // 本地路径克隆（Other 协议）不受自定义代理影响，仍可直连成功。
    let (remote_dir, _remote_service) = create_bare_remote_with_seed("README.md", "seed\n");
    let local_target = target_dir.path().join("local-clone");
    service
        .clone_repo(
            &git_support::path_url(remote_dir.path()),
            &RepoPath::new(&local_target),
        )
        .unwrap();
    assert!(local_target.join(".git").exists() || local_target.join("HEAD").exists());
}

fn create_super_remote_with_submodule() -> (TempDir, TempDir, GitService) {
    let (sub_remote, service) = create_bare_remote_with_seed("sub.txt", "sub v1\n");
    let (super_remote, _super_service) = create_bare_remote_with_seed("README.md", "super\n");

    let work_dir = TempDir::new().unwrap();
    let work_path = work_dir.path().join("super-work");
    service
        .clone_repo(
            &git_support::path_url(super_remote.path()),
            &RepoPath::new(&work_path),
        )
        .unwrap();
    let mut repo = Repository::open(&work_path).unwrap();
    git_support::configure_user(&repo);
    {
        let mut submodule = repo
            .submodule(
                &git_support::path_url(sub_remote.path()),
                Path::new("deps/sub"),
                true,
            )
            .unwrap();
        submodule.clone(None).unwrap();
        submodule.add_finalize().unwrap();
    }
    git_support::commit_all(&repo, "add submodule");
    service.push(&mut repo, &RemoteName::new("origin")).unwrap();

    (super_remote, sub_remote, service)
}

struct SuperRemoteWithSubmodules {
    super_remote: TempDir,
    sub_remotes: Vec<TempDir>,
    service: GitService,
}

fn create_super_remote_with_named_submodules(
    modules: &[(&str, &str, Option<&str>)],
) -> SuperRemoteWithSubmodules {
    let service = git_support::service();
    let mut sub_remotes = Vec::new();
    let mut sub_urls = Vec::new();
    for (_name, initial_body, _branch) in modules {
        let remote_dir = TempDir::new().unwrap();
        let mut bare_opts = RepositoryInitOptions::new();
        bare_opts.bare(true).initial_head("main");
        Repository::init_opts(remote_dir.path(), &bare_opts).unwrap();

        let (work_dir, mut repo, _seed_service) = git_support::init_repo();
        git_support::write_file(work_dir.path(), "sub.txt", initial_body);
        git_support::commit_all(&repo, "seed submodule");
        repo.remote("origin", &git_support::path_url(remote_dir.path()))
            .unwrap();
        service.push(&mut repo, &RemoteName::new("origin")).unwrap();
        sub_urls.push(git_support::path_url(remote_dir.path()));
        sub_remotes.push(remote_dir);
    }

    let (super_remote, _super_service) = create_bare_remote_with_seed("README.md", "super\n");
    let work_dir = TempDir::new().unwrap();
    let work_path = work_dir.path().join("super-work");
    service
        .clone_repo(
            &git_support::path_url(super_remote.path()),
            &RepoPath::new(&work_path),
        )
        .unwrap();
    let mut repo = Repository::open(&work_path).unwrap();
    git_support::configure_user(&repo);
    for ((name, _initial_body, branch), url) in modules.iter().zip(sub_urls.iter()) {
        let path = format!("deps/{name}");
        {
            let mut submodule = repo.submodule(url, Path::new(&path), true).unwrap();
            submodule.clone(None).unwrap();
            submodule.add_finalize().unwrap();
        }
        if let Some(branch) = branch {
            set_gitmodules_branch(&work_path, &path, branch);
            let mut index = repo.index().unwrap();
            index.add_path(Path::new(".gitmodules")).unwrap();
            index.write().unwrap();
        }
    }
    git_support::commit_all(&repo, "add submodules");
    service.push(&mut repo, &RemoteName::new("origin")).unwrap();

    SuperRemoteWithSubmodules {
        super_remote,
        sub_remotes,
        service,
    }
}

fn create_super_remote_with_two_submodules() -> SuperRemoteWithSubmodules {
    create_super_remote_with_named_submodules(&[
        ("one", "one v1\n", None),
        ("two", "two v1\n", None),
    ])
}

fn clone_super_repo(
    fixture: &SuperRemoteWithSubmodules,
    recursive_submodules: bool,
) -> (TempDir, std::path::PathBuf, Repository) {
    let clone_dir = TempDir::new().unwrap();
    let clone_path = clone_dir.path().join("clone");
    fixture
        .service
        .clone_repo_with_options(
            &git_support::path_url(fixture.super_remote.path()),
            &RepoPath::new(&clone_path),
            CloneOptions {
                recursive_submodules,
            },
        )
        .unwrap();
    let repo = Repository::open(&clone_path).unwrap();
    git_support::configure_user(&repo);
    (clone_dir, clone_path, repo)
}

fn advance_submodule_remote(
    remote_dir: &Path,
    service: &GitService,
    body: &str,
    branch: &str,
) -> Oid {
    let work_dir = TempDir::new().unwrap();
    let work_path = work_dir.path().join("sub-remote-work");
    service
        .clone_repo(
            &git_support::path_url(remote_dir),
            &RepoPath::new(&work_path),
        )
        .unwrap();
    let mut repo = Repository::open(&work_path).unwrap();
    git_support::configure_user(&repo);
    if branch != "main" {
        service
            .create_branch(&mut repo, &BranchName::new(branch))
            .unwrap();
        service
            .checkout_branch(&mut repo, &BranchName::new(branch))
            .unwrap();
    }
    git_support::write_file(&work_path, "sub.txt", body);
    let oid = git_support::commit_all(&repo, "advance submodule");
    service
        .push_branch(
            &mut repo,
            &RemoteName::new("origin"),
            &BranchName::new(branch),
            false,
        )
        .unwrap();
    oid
}

fn submodule_head_oid(root: &Path, path: &str) -> Oid {
    let repo = Repository::open(root.join(path)).unwrap();
    repo.head().unwrap().target().unwrap()
}

fn single_submodule_remote_status(
    service: &GitService,
    repo: &Repository,
) -> SubmoduleRemoteSyncStatus {
    let statuses = service.submodule_remote_sync_statuses(repo).unwrap();
    assert_eq!(statuses.len(), 1);
    statuses[0].1.clone()
}

struct NestedSubmoduleFixture {
    super_remote: TempDir,
    _middle_remote: TempDir,
    leaf_remote: TempDir,
    service: GitService,
}

fn create_nested_submodule_fixture() -> NestedSubmoduleFixture {
    let service = git_support::service();
    let (leaf_remote, _leaf_service) = create_bare_remote_with_seed("leaf.txt", "leaf v1\n");
    let (middle_remote, _middle_service) = create_bare_remote_with_seed("middle.txt", "middle\n");

    let middle_work_dir = TempDir::new().unwrap();
    let middle_work_path = middle_work_dir.path().join("middle-work");
    service
        .clone_repo(
            &git_support::path_url(middle_remote.path()),
            &RepoPath::new(&middle_work_path),
        )
        .unwrap();
    let mut middle_repo = Repository::open(&middle_work_path).unwrap();
    git_support::configure_user(&middle_repo);
    {
        let leaf_url = git_support::path_url(leaf_remote.path());
        let mut submodule = middle_repo
            .submodule(&leaf_url, Path::new("deps/leaf"), true)
            .unwrap();
        submodule.clone(None).unwrap();
        submodule.add_finalize().unwrap();
        set_gitmodules_url(&middle_work_path, "deps/leaf", &leaf_url);
        let mut index = middle_repo.index().unwrap();
        index.add_path(Path::new(".gitmodules")).unwrap();
        index.write().unwrap();
    }
    git_support::commit_all(&middle_repo, "add nested leaf");
    service
        .push(&mut middle_repo, &RemoteName::new("origin"))
        .unwrap();

    let (super_remote, _super_service) = create_bare_remote_with_seed("README.md", "super\n");
    let super_work_dir = TempDir::new().unwrap();
    let super_work_path = super_work_dir.path().join("super-work");
    service
        .clone_repo(
            &git_support::path_url(super_remote.path()),
            &RepoPath::new(&super_work_path),
        )
        .unwrap();
    let mut super_repo = Repository::open(&super_work_path).unwrap();
    git_support::configure_user(&super_repo);
    {
        let middle_url = git_support::path_url(middle_remote.path());
        let mut submodule = super_repo
            .submodule(&middle_url, Path::new("deps/mid"), true)
            .unwrap();
        submodule.clone(None).unwrap();
        submodule.add_finalize().unwrap();
        set_gitmodules_url(&super_work_path, "deps/mid", &middle_url);
        let mut index = super_repo.index().unwrap();
        index.add_path(Path::new(".gitmodules")).unwrap();
        index.write().unwrap();
    }
    git_support::commit_all(&super_repo, "add middle submodule");
    service
        .push(&mut super_repo, &RemoteName::new("origin"))
        .unwrap();

    NestedSubmoduleFixture {
        super_remote,
        _middle_remote: middle_remote,
        leaf_remote,
        service,
    }
}

fn advance_remote_feature(remote_dir: &Path, service: &GitService) {
    let work_dir = TempDir::new().unwrap();
    let work_path = work_dir.path().join("remote-work");
    service
        .clone_repo(
            &git_support::path_url(remote_dir),
            &RepoPath::new(&work_path),
        )
        .unwrap();
    let mut repo = Repository::open(&work_path).unwrap();
    git_support::configure_user(&repo);
    service
        .fetch(&mut repo, &RemoteName::new("origin"))
        .unwrap();
    service
        .checkout_remote_branch(&mut repo, &BranchName::new("origin/feature"))
        .unwrap();
    git_support::write_file(&work_path, "feature.txt", "feature\nremote update\n");
    git_support::commit_all(&repo, "remote feature update");
    service.push(&mut repo, &RemoteName::new("origin")).unwrap();
}

fn advance_remote_main(remote_dir: &Path, service: &GitService, path: &str, body: &str) -> Oid {
    let work_dir = TempDir::new().unwrap();
    let work_path = work_dir.path().join("remote-work");
    service
        .clone_repo(
            &git_support::path_url(remote_dir),
            &RepoPath::new(&work_path),
        )
        .unwrap();
    let mut repo = Repository::open(&work_path).unwrap();
    git_support::configure_user(&repo);
    git_support::write_file(&work_path, path, body);
    let oid = git_support::commit_all(&repo, "remote main update");
    service.push(&mut repo, &RemoteName::new("origin")).unwrap();
    oid
}

#[test]
fn branch_create_rename_delete() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "README.md", "hello");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    assert!(repo.find_branch("feature", BranchType::Local).is_ok());

    service
        .rename_branch(
            &mut repo,
            &BranchName::new("feature"),
            &BranchName::new("topic"),
        )
        .unwrap();
    assert!(repo.find_branch("feature", BranchType::Local).is_err());
    assert!(repo.find_branch("topic", BranchType::Local).is_ok());

    service
        .delete_branch(&mut repo, &BranchName::new("topic"))
        .unwrap();
    assert!(repo.find_branch("topic", BranchType::Local).is_err());
}

#[test]
fn create_branch_from_uses_given_base_branch_not_head() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "README.md", "hello");
    let base_commit = git_support::commit_all(&repo, "initial");

    // 制造分叉：other 前进一个提交，HEAD 停在 main 的初始提交。
    service
        .create_branch(&mut repo, &BranchName::new("other"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("other"))
        .unwrap();
    git_support::write_file(dir.path(), "other.txt", "advance");
    let other_tip = git_support::commit_all(&repo, "on other");
    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();

    // 以 other 为基础创建 feature：应指向 other 的尖端，而非当前 HEAD。
    service
        .create_branch_from(
            &mut repo,
            &BranchName::new("feature"),
            Some(&BranchName::new("other")),
            false,
        )
        .unwrap();
    let feature_tip = repo
        .find_branch("feature", BranchType::Local)
        .unwrap()
        .into_reference()
        .peel_to_commit()
        .unwrap()
        .id();
    assert_eq!(feature_tip, other_tip);
    assert_ne!(feature_tip, base_commit);
}

#[cfg(windows)]
#[test]
fn checkout_branch_keeps_vscode_locked_directory_and_switches() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "README.md", "main\n");
    git_support::commit_all(&repo, "main");
    service
        .create_branch(&mut repo, &BranchName::new("with-directory"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("with-directory"))
        .unwrap();
    git_support::write_file(dir.path(), "opened-in-vscode/file.txt", "branch only\n");
    git_support::commit_all(&repo, "add directory");

    let opened_directory = dir.path().join("opened-in-vscode");
    let directory_handle = lock_directory_without_delete_share(&opened_directory);

    let checkout_result = service.checkout_branch(&mut repo, &BranchName::new("main"));
    unsafe {
        CloseHandle(directory_handle);
    }

    let snapshot = checkout_result.unwrap();
    assert_eq!(snapshot.head.as_deref(), Some("main"));
    assert!(!opened_directory.join("file.txt").exists());
    assert!(opened_directory.exists());
    assert!(opened_directory.read_dir().unwrap().next().is_none());
}

#[test]
fn clone_repo_with_recursive_submodules_checks_out_submodule() {
    let (super_remote, _sub_remote, service) = create_super_remote_with_submodule();
    let clone_dir = TempDir::new().unwrap();
    let clone_path = clone_dir.path().join("clone");

    service
        .clone_repo_with_options(
            &git_support::path_url(super_remote.path()),
            &RepoPath::new(&clone_path),
            CloneOptions {
                recursive_submodules: true,
            },
        )
        .unwrap();

    git_support::assert_file_text(&clone_path, "deps/sub/sub.txt", "sub v1\n");
    let repo = Repository::open(&clone_path).unwrap();
    let submodules = service.submodules(&repo).unwrap();
    assert_eq!(submodules.len(), 1);
    assert!(submodules[0].status.is_ready());
}

#[test]
fn update_submodules_initializes_non_recursive_clone() {
    let (super_remote, _sub_remote, service) = create_super_remote_with_submodule();
    let clone_dir = TempDir::new().unwrap();
    let clone_path = clone_dir.path().join("clone");

    let mut repo = Repository::open(
        service
            .clone_repo_with_options(
                &git_support::path_url(super_remote.path()),
                &RepoPath::new(&clone_path),
                CloneOptions {
                    recursive_submodules: false,
                },
            )
            .unwrap()
            .path,
    )
    .unwrap();
    assert!(!clone_path.join("deps/sub/sub.txt").exists());

    service.update_submodules(&mut repo).unwrap();

    git_support::assert_file_text(&clone_path, "deps/sub/sub.txt", "sub v1\n");
    let submodules = service.submodules(&repo).unwrap();
    assert_eq!(submodules.len(), 1);
    assert!(submodules[0].status.is_ready());
}

#[test]
fn update_submodules_rejects_dirty_submodule_worktree() {
    let (super_remote, _sub_remote, service) = create_super_remote_with_submodule();
    let clone_dir = TempDir::new().unwrap();
    let clone_path = clone_dir.path().join("clone");
    service
        .clone_repo_with_options(
            &git_support::path_url(super_remote.path()),
            &RepoPath::new(&clone_path),
            CloneOptions {
                recursive_submodules: true,
            },
        )
        .unwrap();
    let mut repo = Repository::open(&clone_path).unwrap();
    git_support::write_file(&clone_path, "deps/sub/local.txt", "local\n");

    let err = service.update_submodules(&mut repo).unwrap_err();

    assert!(err.to_string().contains("子模块"));
    assert!(err.to_string().contains("本地改动"));
}

#[test]
fn open_fast_skips_submodule_scan_for_lazy_dialog_loading() {
    let (super_remote, _sub_remote, service) = create_super_remote_with_submodule();
    let clone_dir = TempDir::new().unwrap();
    let clone_path = clone_dir.path().join("clone");
    service
        .clone_repo_with_options(
            &git_support::path_url(super_remote.path()),
            &RepoPath::new(&clone_path),
            CloneOptions {
                recursive_submodules: false,
            },
        )
        .unwrap();

    let snapshot = service.open_fast(&RepoPath::new(&clone_path)).unwrap();

    assert!(snapshot.changes.is_empty());
    let repo = Repository::open(&clone_path).unwrap();
    let submodules = service.submodules(&repo).unwrap();
    assert_eq!(submodules.len(), 1);
    assert_eq!(submodules[0].path, Path::new("deps/sub"));
}

#[test]
fn update_submodules_to_remote_latest_advances_workdir_without_parent_commit() {
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", None)]);
    let (_clone_dir, clone_path, mut repo) = clone_super_repo(&fixture, true);
    let target = advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "sub v2\n",
        "main",
    );

    fixture
        .service
        .update_submodules_to_remote_latest(&mut repo)
        .unwrap();

    let target_string = target.to_string();
    assert_eq!(submodule_head_oid(&clone_path, "deps/sub"), target);
    git_support::assert_file_text(&clone_path, "deps/sub/sub.txt", "sub v2\n");
    let submodules = fixture.service.submodules(&repo).unwrap();
    assert_eq!(submodules.len(), 1);
    assert_eq!(
        submodules[0].workdir_id.as_deref(),
        Some(target_string.as_str())
    );
    assert_ne!(submodules[0].index_id, submodules[0].workdir_id);
    assert_eq!(submodules[0].status.label(), "需更新");
    let changes = fixture.service.status(&repo).unwrap();
    assert!(
        changes
            .iter()
            .any(|change| change.path == "deps/sub"
                && change.unstaged == Some(ChangeState::Modified))
    );
}

#[test]
fn update_submodules_to_remote_latest_uses_gitmodules_branch() {
    let fixture =
        create_super_remote_with_named_submodules(&[("sub", "sub v1\n", Some("develop"))]);
    let (_clone_dir, clone_path, mut repo) = clone_super_repo(&fixture, true);
    let _main_target = advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "main v2\n",
        "main",
    );
    let develop_target = advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "develop v2\n",
        "develop",
    );

    fixture
        .service
        .update_submodules_to_remote_latest(&mut repo)
        .unwrap();

    assert_eq!(submodule_head_oid(&clone_path, "deps/sub"), develop_target);
    git_support::assert_file_text(&clone_path, "deps/sub/sub.txt", "develop v2\n");
}

#[test]
fn update_submodules_to_remote_latest_branch_dot_uses_parent_branch() {
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", Some("."))]);
    let (_clone_dir, clone_path, mut repo) = clone_super_repo(&fixture, true);
    fixture
        .service
        .create_branch(&mut repo, &BranchName::new("release"))
        .unwrap();
    fixture
        .service
        .checkout_branch(&mut repo, &BranchName::new("release"))
        .unwrap();
    let target = advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "release v2\n",
        "release",
    );

    fixture
        .service
        .update_submodules_to_remote_latest(&mut repo)
        .unwrap();

    assert_eq!(submodule_head_oid(&clone_path, "deps/sub"), target);
    git_support::assert_file_text(&clone_path, "deps/sub/sub.txt", "release v2\n");
}

#[test]
fn update_submodules_to_remote_latest_branch_dot_rejects_detached_parent() {
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", Some("."))]);
    let (_clone_dir, _clone_path, mut repo) = clone_super_repo(&fixture, true);
    let head = repo.head().unwrap().target().unwrap();
    repo.set_head_detached(head).unwrap();
    advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "release v2\n",
        "release",
    );

    let err = fixture
        .service
        .update_submodules_to_remote_latest(&mut repo)
        .unwrap_err();

    assert!(err.to_string().contains("branch = ."));
    assert!(err.to_string().contains("父仓库当前不是本地分支"));
}

#[test]
fn update_single_submodule_to_remote_latest_only_updates_named_module() {
    let fixture = create_super_remote_with_two_submodules();
    let (_clone_dir, clone_path, mut repo) = clone_super_repo(&fixture, true);
    let target_one = advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "one v2\n",
        "main",
    );
    let original_two = submodule_head_oid(&clone_path, "deps/two");
    advance_submodule_remote(
        fixture.sub_remotes[1].path(),
        &fixture.service,
        "two v2\n",
        "main",
    );

    fixture
        .service
        .update_submodule_to_remote_latest(&mut repo, "deps/one")
        .unwrap();

    assert_eq!(submodule_head_oid(&clone_path, "deps/one"), target_one);
    assert_eq!(submodule_head_oid(&clone_path, "deps/two"), original_two);
    git_support::assert_file_text(&clone_path, "deps/one/sub.txt", "one v2\n");
    git_support::assert_file_text(&clone_path, "deps/two/sub.txt", "two v1\n");
}

#[test]
fn update_submodules_to_remote_latest_rejects_dirty_submodule() {
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", None)]);
    let (_clone_dir, clone_path, mut repo) = clone_super_repo(&fixture, true);
    advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "sub v2\n",
        "main",
    );
    git_support::write_file(&clone_path, "deps/sub/local.txt", "local\n");

    let err = fixture
        .service
        .update_submodules_to_remote_latest(&mut repo)
        .unwrap_err();

    assert!(err.to_string().contains("子模块"));
    assert!(err.to_string().contains("本地改动"));
}

#[test]
fn update_submodules_to_remote_latest_rejects_non_fast_forward() {
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", None)]);
    let (_clone_dir, clone_path, mut repo) = clone_super_repo(&fixture, true);
    let subrepo = Repository::open(clone_path.join("deps/sub")).unwrap();
    git_support::configure_user(&subrepo);
    git_support::write_file(&clone_path, "deps/sub/sub.txt", "local v2\n");
    git_support::commit_all(&subrepo, "local submodule commit");
    advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "remote v2\n",
        "main",
    );

    let err = fixture
        .service
        .update_submodules_to_remote_latest(&mut repo)
        .unwrap_err();

    assert!(err.to_string().contains("不能快进到远端最新"));
}

#[test]
fn update_submodules_to_remote_latest_recurses_into_nested_submodules() {
    let fixture = create_nested_submodule_fixture();
    let clone_dir = TempDir::new().unwrap();
    let clone_path = clone_dir.path().join("clone");
    fixture
        .service
        .clone_repo_with_options(
            &git_support::path_url(fixture.super_remote.path()),
            &RepoPath::new(&clone_path),
            CloneOptions {
                recursive_submodules: true,
            },
        )
        .unwrap();
    let mut repo = Repository::open(&clone_path).unwrap();
    git_support::configure_user(&repo);
    let leaf_target = advance_submodule_remote(
        fixture.leaf_remote.path(),
        &fixture.service,
        "leaf v2\n",
        "main",
    );

    fixture
        .service
        .update_submodules_to_remote_latest(&mut repo)
        .unwrap();

    assert_eq!(
        submodule_head_oid(&clone_path, "deps/mid/deps/leaf"),
        leaf_target
    );
    git_support::assert_file_text(&clone_path, "deps/mid/deps/leaf/sub.txt", "leaf v2\n");
}

#[test]
fn submodule_remote_sync_status_reports_up_to_date() {
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", None)]);
    let (_clone_dir, _clone_path, repo) = clone_super_repo(&fixture, true);

    assert_eq!(
        single_submodule_remote_status(&fixture.service, &repo),
        SubmoduleRemoteSyncStatus::UpToDate
    );
}

#[test]
fn submodule_remote_sync_status_reports_behind() {
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", None)]);
    let (_clone_dir, _clone_path, repo) = clone_super_repo(&fixture, true);
    advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "sub v2\n",
        "main",
    );

    assert_eq!(
        single_submodule_remote_status(&fixture.service, &repo),
        SubmoduleRemoteSyncStatus::Behind(1)
    );
}

#[test]
fn submodule_remote_sync_status_reports_ahead() {
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", None)]);
    let (_clone_dir, clone_path, repo) = clone_super_repo(&fixture, true);
    let subrepo = Repository::open(clone_path.join("deps/sub")).unwrap();
    git_support::configure_user(&subrepo);
    git_support::write_file(&clone_path, "deps/sub/sub.txt", "local v2\n");
    git_support::commit_all(&subrepo, "local submodule commit");

    assert_eq!(
        single_submodule_remote_status(&fixture.service, &repo),
        SubmoduleRemoteSyncStatus::Ahead(1)
    );
}

#[test]
fn submodule_remote_sync_status_reports_diverged() {
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", None)]);
    let (_clone_dir, clone_path, repo) = clone_super_repo(&fixture, true);
    let subrepo = Repository::open(clone_path.join("deps/sub")).unwrap();
    git_support::configure_user(&subrepo);
    git_support::write_file(&clone_path, "deps/sub/sub.txt", "local v2\n");
    git_support::commit_all(&subrepo, "local submodule commit");
    advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "remote v2\n",
        "main",
    );

    assert_eq!(
        single_submodule_remote_status(&fixture.service, &repo),
        SubmoduleRemoteSyncStatus::Diverged {
            ahead: 1,
            behind: 1,
        }
    );
}

#[test]
fn submodule_remote_sync_status_uses_gitmodules_branch() {
    let fixture =
        create_super_remote_with_named_submodules(&[("sub", "sub v1\n", Some("develop"))]);
    let (_clone_dir, _clone_path, repo) = clone_super_repo(&fixture, true);
    advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "develop v2\n",
        "develop",
    );
    advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "main v2\n",
        "main",
    );
    advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "main v3\n",
        "main",
    );

    assert_eq!(
        single_submodule_remote_status(&fixture.service, &repo),
        SubmoduleRemoteSyncStatus::Behind(1)
    );
}

#[test]
fn submodule_remote_sync_status_branch_dot_uses_parent_branch() {
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", Some("."))]);
    let (_clone_dir, _clone_path, mut repo) = clone_super_repo(&fixture, true);
    fixture
        .service
        .create_branch(&mut repo, &BranchName::new("release"))
        .unwrap();
    fixture
        .service
        .checkout_branch(&mut repo, &BranchName::new("release"))
        .unwrap();
    advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "release v2\n",
        "release",
    );
    advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "main v2\n",
        "main",
    );
    advance_submodule_remote(
        fixture.sub_remotes[0].path(),
        &fixture.service,
        "main v3\n",
        "main",
    );

    assert_eq!(
        single_submodule_remote_status(&fixture.service, &repo),
        SubmoduleRemoteSyncStatus::Behind(1)
    );
}

#[test]
fn submodule_remote_sync_status_does_not_initialize_unchecked_out_submodule() {
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", None)]);
    let (_clone_dir, clone_path, repo) = clone_super_repo(&fixture, false);
    assert!(!clone_path.join("deps/sub/sub.txt").exists());

    assert!(matches!(
        single_submodule_remote_status(&fixture.service, &repo),
        SubmoduleRemoteSyncStatus::Unavailable(_)
    ));
    assert!(!clone_path.join("deps/sub/sub.txt").exists());
}

#[test]
fn stage_unstage_and_commit() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "src/lib.rs", "pub fn value() -> i32 { 1 }\n");

    service
        .stage_path(&mut repo, Path::new("src/lib.rs"))
        .unwrap();
    let changes = service.status(&repo).unwrap();
    assert_eq!(changes[0].staged, Some(ChangeState::Added));

    service
        .unstage_path(&mut repo, Path::new("src/lib.rs"))
        .unwrap();
    let changes = service.status(&repo).unwrap();
    assert_eq!(changes[0].unstaged, Some(ChangeState::Untracked));

    service
        .stage_path(&mut repo, Path::new("src/lib.rs"))
        .unwrap();
    git_support::write_file(dir.path(), "src/lib.rs", "pub fn value() -> i32 { 2 }\n");
    let changes = service.status(&repo).unwrap();
    let change = changes
        .iter()
        .find(|change| change.path == "src/lib.rs")
        .unwrap();
    assert_eq!(change.staged, Some(ChangeState::Added));
    assert_eq!(change.unstaged, Some(ChangeState::Modified));
    service
        .stage_path(&mut repo, Path::new("src/lib.rs"))
        .unwrap();
    service
        .commit(&mut repo, &CommitMessage::new("add library"))
        .unwrap();
    assert!(service.status(&repo).unwrap().is_empty());
}

#[test]
fn commit_with_nothing_staged_returns_empty_commit_error() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "initial\n");
    git_support::commit_all(&repo, "initial");
    let head_before = repo.head().unwrap().peel_to_commit().unwrap().id();

    let err = service
        .commit(&mut repo, &CommitMessage::new("nothing staged"))
        .unwrap_err();
    assert!(matches!(err, GitError::EmptyCommit));

    // 拦截后 HEAD 不得移动，也不得创建空提交。
    assert_eq!(
        repo.head().unwrap().peel_to_commit().unwrap().id(),
        head_before
    );
    let mut revwalk = repo.revwalk().unwrap();
    revwalk.push_head().unwrap();
    assert_eq!(revwalk.count(), 1);
}

#[test]
fn commit_on_unborn_branch_with_empty_index_is_rejected() {
    let (_dir, mut repo, service) = git_support::init_repo();

    let err = service
        .commit(&mut repo, &CommitMessage::new("empty root"))
        .unwrap_err();
    assert!(matches!(err, GitError::EmptyCommit));
    // HEAD 保持未出生，不得创建空根提交。
    assert!(repo.head().is_err());
}

#[test]
fn commit_on_unborn_branch_with_staged_file_creates_initial_commit() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "initial\n");
    service
        .stage_path(&mut repo, Path::new("file.txt"))
        .unwrap();

    service
        .commit(&mut repo, &CommitMessage::new("initial"))
        .unwrap();
    assert_eq!(
        repo.head().unwrap().peel_to_commit().unwrap().summary().unwrap(),
        Some("initial")
    );
    assert!(service.status(&repo).unwrap().is_empty());
}

#[test]
fn commit_and_push_with_nothing_staged_fails_without_pushing() {
    let remote_dir = TempDir::new().unwrap();
    let mut bare_opts = RepositoryInitOptions::new();
    bare_opts.bare(true).initial_head("main");
    Repository::init_opts(remote_dir.path(), &bare_opts).unwrap();

    let (seed_dir, mut seed_repo, service) = git_support::init_repo();
    git_support::write_file(seed_dir.path(), "README.md", "seed\n");
    git_support::commit_all(&seed_repo, "seed");
    seed_repo
        .remote("origin", &git_support::path_url(remote_dir.path()))
        .unwrap();
    let head_before = seed_repo.head().unwrap().peel_to_commit().unwrap().id();

    let err = service
        .commit_and_push(
            &mut seed_repo,
            &CommitMessage::new("nothing staged"),
            &RemoteName::new("origin"),
        )
        .unwrap_err();
    assert!(matches!(err, GitError::EmptyCommit));

    // 本地 HEAD 未移动，远端 bare 仓库也没有收到任何引用。
    assert_eq!(
        seed_repo.head().unwrap().peel_to_commit().unwrap().id(),
        head_before
    );
    let bare = Repository::open(remote_dir.path()).unwrap();
    assert_eq!(bare.references().unwrap().count(), 0);
}

#[test]
fn batch_stage_and_unstage_paths() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "one.txt", "one\n");
    git_support::write_file(dir.path(), "two.txt", "two\n");

    let paths = [Path::new("one.txt"), Path::new("two.txt")];
    service.stage_paths(&mut repo, paths).unwrap();
    let changes = service.status(&repo).unwrap();
    assert!(
        changes.iter().any(|change| {
            change.path == "one.txt" && change.staged == Some(ChangeState::Added)
        })
    );
    assert!(
        changes.iter().any(|change| {
            change.path == "two.txt" && change.staged == Some(ChangeState::Added)
        })
    );

    service.unstage_paths(&mut repo, paths).unwrap();
    let changes = service.status(&repo).unwrap();
    assert!(changes.iter().any(|change| {
        change.path == "one.txt" && change.unstaged == Some(ChangeState::Untracked)
    }));
    assert!(changes.iter().any(|change| {
        change.path == "two.txt" && change.unstaged == Some(ChangeState::Untracked)
    }));
}

#[test]
fn unstage_tracked_change_after_commit_keeps_worktree_change() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "initial\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "file.txt", "changed\n");

    service
        .stage_path(&mut repo, Path::new("file.txt"))
        .unwrap();
    let changes = service.status(&repo).unwrap();
    let change = changes
        .iter()
        .find(|change| change.path == "file.txt")
        .unwrap();
    assert_eq!(change.staged, Some(ChangeState::Modified));
    assert_eq!(change.unstaged, None);

    service
        .unstage_path(&mut repo, Path::new("file.txt"))
        .unwrap();
    let changes = service.status(&repo).unwrap();
    let change = changes
        .iter()
        .find(|change| change.path == "file.txt")
        .unwrap();
    assert_eq!(change.staged, None);
    assert_eq!(change.unstaged, Some(ChangeState::Modified));
    git_support::assert_file_text(dir.path(), "file.txt", "changed\n");
}

#[test]
fn batch_stage_handles_deleted_files() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "keep.txt", "keep\n");
    git_support::write_file(dir.path(), "remove.txt", "remove\n");
    git_support::commit_all(&repo, "initial");

    fs::remove_file(dir.path().join("remove.txt")).unwrap();
    git_support::write_file(dir.path(), "keep.txt", "changed\n");

    let paths = [Path::new("keep.txt"), Path::new("remove.txt")];
    service.stage_paths(&mut repo, paths).unwrap();
    let changes = service.status(&repo).unwrap();
    assert!(changes.iter().any(|change| {
        change.path == "keep.txt" && change.staged == Some(ChangeState::Modified)
    }));
    assert!(changes.iter().any(|change| {
        change.path == "remove.txt" && change.staged == Some(ChangeState::Deleted)
    }));
}

#[test]
fn discard_unstaged_keeps_staged_change() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    git_support::write_file(dir.path(), "file.txt", "staged\n");
    service
        .stage_path(&mut repo, Path::new("file.txt"))
        .unwrap();
    git_support::write_file(dir.path(), "file.txt", "worktree\n");

    service
        .discard_unstaged_path(&mut repo, Path::new("file.txt"))
        .unwrap();

    git_support::assert_file_text(dir.path(), "file.txt", "staged\n");
    let changes = service.status_full(&repo).unwrap();
    let change = changes
        .iter()
        .find(|change| change.path == "file.txt")
        .unwrap();
    assert_eq!(change.staged, Some(ChangeState::Modified));
    assert_eq!(change.unstaged, None);
}

#[test]
fn discard_all_removes_staged_and_unstaged_changes() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    git_support::write_file(dir.path(), "file.txt", "staged\n");
    service
        .stage_path(&mut repo, Path::new("file.txt"))
        .unwrap();
    git_support::write_file(dir.path(), "file.txt", "worktree\n");

    service
        .discard_all_path(&mut repo, Path::new("file.txt"))
        .unwrap();

    git_support::assert_file_text(dir.path(), "file.txt", "base\n");
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn discard_unstaged_removes_untracked_file() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "new.txt", "new\n");

    service
        .discard_unstaged_path(&mut repo, Path::new("new.txt"))
        .unwrap();

    assert!(!dir.path().join("new.txt").exists());
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn discard_all_removes_staged_added_file() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "new.txt", "new\n");
    service.stage_path(&mut repo, Path::new("new.txt")).unwrap();

    service
        .discard_all_path(&mut repo, Path::new("new.txt"))
        .unwrap();

    assert!(!dir.path().join("new.txt").exists());
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn discard_all_removes_staged_added_file_in_unborn_repo() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "new.txt", "new\n");
    service.stage_path(&mut repo, Path::new("new.txt")).unwrap();

    service
        .discard_all_path(&mut repo, Path::new("new.txt"))
        .unwrap();

    assert!(!dir.path().join("new.txt").exists());
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn discard_unstaged_restores_deleted_file() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    fs::remove_file(dir.path().join("file.txt")).unwrap();

    service
        .discard_unstaged_path(&mut repo, Path::new("file.txt"))
        .unwrap();

    git_support::assert_file_text(dir.path(), "file.txt", "base\n");
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn discard_all_restores_staged_deleted_file() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    fs::remove_file(dir.path().join("file.txt")).unwrap();
    service
        .stage_path(&mut repo, Path::new("file.txt"))
        .unwrap();

    service
        .discard_all_path(&mut repo, Path::new("file.txt"))
        .unwrap();

    git_support::assert_file_text(dir.path(), "file.txt", "base\n");
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn discard_unstaged_paths_handles_multiple_tracked_changes() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "one.txt", "one\n");
    git_support::write_file(dir.path(), "two.txt", "two\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "one.txt", "one changed\n");
    git_support::write_file(dir.path(), "two.txt", "two changed\n");

    service
        .discard_unstaged_paths(&mut repo, [Path::new("one.txt"), Path::new("two.txt")])
        .unwrap();

    git_support::assert_file_text(dir.path(), "one.txt", "one\n");
    git_support::assert_file_text(dir.path(), "two.txt", "two\n");
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn discard_unstaged_paths_removes_multiple_untracked_files() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "one.txt", "one\n");
    git_support::write_file(dir.path(), "two.txt", "two\n");

    service
        .discard_unstaged_paths(&mut repo, [Path::new("one.txt"), Path::new("two.txt")])
        .unwrap();

    assert!(!dir.path().join("one.txt").exists());
    assert!(!dir.path().join("two.txt").exists());
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn discard_all_paths_removes_multiple_staged_changes() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "modify.txt", "base\n");
    git_support::write_file(dir.path(), "delete.txt", "delete\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "modify.txt", "changed\n");
    fs::remove_file(dir.path().join("delete.txt")).unwrap();
    git_support::write_file(dir.path(), "new.txt", "new\n");
    service
        .stage_paths(
            &mut repo,
            [
                Path::new("modify.txt"),
                Path::new("delete.txt"),
                Path::new("new.txt"),
            ],
        )
        .unwrap();

    service
        .discard_all_paths(
            &mut repo,
            [
                Path::new("modify.txt"),
                Path::new("delete.txt"),
                Path::new("new.txt"),
            ],
        )
        .unwrap();

    git_support::assert_file_text(dir.path(), "modify.txt", "base\n");
    git_support::assert_file_text(dir.path(), "delete.txt", "delete\n");
    assert!(!dir.path().join("new.txt").exists());
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn discard_paths_respect_staged_and_unstaged_scope() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "same.txt", "staged\n");
    service
        .stage_path(&mut repo, Path::new("same.txt"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "worktree\n");

    service
        .discard_unstaged_paths(&mut repo, [Path::new("same.txt")])
        .unwrap();

    git_support::assert_file_text(dir.path(), "same.txt", "staged\n");
    let changes = service.status_full(&repo).unwrap();
    let change = changes
        .iter()
        .find(|change| change.path == "same.txt")
        .unwrap();
    assert_eq!(change.staged, Some(ChangeState::Modified));
    assert_eq!(change.unstaged, None);

    service
        .discard_all_paths(&mut repo, [Path::new("same.txt")])
        .unwrap();

    git_support::assert_file_text(dir.path(), "same.txt", "base\n");
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn discard_rejects_conflicted_file() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "main\n");
    git_support::commit_all(&repo, "main");

    let _ = service.merge_branch(&mut repo, &BranchName::new("feature"));
    let err = service
        .discard_unstaged_path(&mut repo, Path::new("same.txt"))
        .unwrap_err();
    assert!(err.to_string().contains("存在冲突"));
}

#[test]
fn discard_paths_reject_conflicts_before_touching_other_files() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::write_file(dir.path(), "safe.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "main\n");
    git_support::commit_all(&repo, "main");

    let _ = service.merge_branch(&mut repo, &BranchName::new("feature"));
    // 合并开始前必须保持工作区干净；进入冲突状态后再添加普通修改，验证批量回滚不会误触它。
    git_support::write_file(dir.path(), "safe.txt", "changed\n");
    let err = service
        .discard_unstaged_paths(&mut repo, [Path::new("safe.txt"), Path::new("same.txt")])
        .unwrap_err();

    assert!(err.to_string().contains("存在冲突"));
    git_support::assert_file_text(dir.path(), "safe.txt", "changed\n");
}

#[test]
fn status_fast_skips_untracked_but_keeps_tracked_and_staged_changes() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "tracked.txt", "one\n");
    git_support::write_file(dir.path(), "staged.txt", "one\n");
    git_support::commit_all(&repo, "initial");

    git_support::write_file(dir.path(), "tracked.txt", "one\ntwo\n");
    git_support::write_file(dir.path(), "staged.txt", "one\ntwo\n");
    service
        .stage_path(&mut repo, Path::new("staged.txt"))
        .unwrap();
    git_support::write_file(dir.path(), "untracked.txt", "new\n");

    let fast = service.status_fast(&repo).unwrap();
    assert!(fast.iter().any(|change| {
        change.path == "tracked.txt" && change.unstaged == Some(ChangeState::Modified)
    }));
    assert!(fast.iter().any(|change| {
        change.path == "staged.txt" && change.staged == Some(ChangeState::Modified)
    }));
    assert!(!fast.iter().any(|change| change.path == "untracked.txt"));

    let full = service.status_full(&repo).unwrap();
    assert!(full.iter().any(|change| {
        change.path == "untracked.txt" && change.unstaged == Some(ChangeState::Untracked)
    }));
}

#[test]
fn metadata_snapshot_excludes_status_changes() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "tracked.txt", "one\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "tracked.txt", "one\ntwo\n");
    git_support::write_file(dir.path(), "untracked.txt", "new\n");

    let metadata = service.snapshot_metadata(&mut repo).unwrap();
    assert_eq!(metadata.head.as_deref(), Some("main"));
    assert!(metadata.branches.iter().any(|branch| branch.name == "main"));
    assert!(metadata.changes.is_empty());

    let full = service.snapshot_details(&mut repo).unwrap();
    assert!(!full.changes.is_empty());
}

#[test]
fn merge_success() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "feature.txt", "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "main.txt", "main\n");
    git_support::commit_all(&repo, "main");
    let original_head = repo.head().unwrap().target().unwrap();

    // 无冲突的非快进合并：自动创建双父提交，不保留 merge 会话。
    let snapshot = service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    assert!(dir.path().join("feature.txt").exists());
    assert!(service.conflicts(&repo).unwrap().is_empty());
    assert!(!snapshot.merge_in_progress);
    assert_eq!(repo.state(), RepositoryState::Clean);
    assert_ne!(repo.head().unwrap().target(), Some(original_head));
    assert!(snapshot.changes.is_empty());
    assert_eq!(
        repo.head()
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .parent_count(),
        2
    );
}

#[test]
fn up_to_date_merge_does_not_create_commit() {
    let (_dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(_dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    let original_head = repo.head().unwrap().target().unwrap();

    let snapshot = service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();

    assert_eq!(repo.head().unwrap().target(), Some(original_head));
    assert!(!snapshot.merge_in_progress);
    assert_eq!(repo.state(), RepositoryState::Clean);
}

#[test]
fn fast_forward_merge_keeps_index_clean() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "feature.txt", "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    let snapshot = service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();

    assert!(dir.path().join("feature.txt").exists());
    assert!(snapshot.changes.is_empty());
    assert!(service.status_full(&repo).unwrap().is_empty());
    assert!(!snapshot.merge_in_progress);
    assert_eq!(repo.state(), RepositoryState::Clean);
    assert_eq!(
        repo.head()
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .parent_count(),
        1
    );
}

#[test]
fn merge_conflict_detection() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "main\n");
    git_support::commit_all(&repo, "main");

    let err = service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap_err();
    assert!(matches!(err, GitError::Conflicts(paths) if paths == vec!["same.txt"]));
    assert_eq!(repo.state(), RepositoryState::Merge);
    let snapshot = service.snapshot_after_operation(&mut repo).unwrap();
    assert!(snapshot.merge_in_progress);
    assert!(snapshot.merge_message.is_some());
}

#[test]
fn conflicted_merge_can_finish_as_two_parent_commit() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "feature\n");
    git_support::commit_all(&repo, "feature");
    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "main\n");
    git_support::commit_all(&repo, "main");

    service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap_err();
    let unresolved = service.finish_merge(&mut repo, &CommitMessage::new("finish merge"));
    assert!(matches!(unresolved, Err(GitError::Conflicts(_))));
    let empty = service.finish_merge(&mut repo, &CommitMessage::new("  "));
    assert!(matches!(empty, Err(GitError::EmptyCommitMessage)));

    service
        .resolve_conflict_with_side(
            &mut repo,
            Path::new("same.txt"),
            crate::ConflictResolutionSide::Ours,
        )
        .unwrap();
    let snapshot = service
        .finish_merge(&mut repo, &CommitMessage::new("finish merge"))
        .unwrap();

    assert!(!snapshot.merge_in_progress);
    assert!(snapshot.merge_message.is_none());
    assert_eq!(repo.state(), RepositoryState::Clean);
    let commit = repo.head().unwrap().peel_to_commit().unwrap();
    assert_eq!(commit.parent_count(), 2);
    assert_eq!(commit.message().unwrap(), "finish merge");
    git_support::assert_file_text(dir.path(), "same.txt", "main\n");
}

#[test]
fn reopened_merge_can_restore_message_and_finish() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "feature\n");
    git_support::commit_all(&repo, "feature");
    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "main\n");
    git_support::commit_all(&repo, "main");

    service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap_err();
    drop(repo);

    let mut reopened = Repository::open(dir.path()).unwrap();
    let restored = service.snapshot_after_operation(&mut reopened).unwrap();
    assert!(restored.merge_in_progress);
    assert!(restored.merge_message.is_some());
    service
        .resolve_conflict_with_side(
            &mut reopened,
            Path::new("same.txt"),
            crate::ConflictResolutionSide::Theirs,
        )
        .unwrap();
    service
        .finish_merge(&mut reopened, &CommitMessage::new("finish after reopen"))
        .unwrap();

    assert_eq!(reopened.state(), RepositoryState::Clean);
    assert_eq!(
        reopened
            .head()
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .parent_count(),
        2
    );
    git_support::assert_file_text(dir.path(), "same.txt", "feature\n");
}

#[test]
fn abort_merge_restores_head_index_and_worktree() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "feature\n");
    git_support::commit_all(&repo, "feature");
    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "main\n");
    git_support::commit_all(&repo, "main");
    let original_head = repo.head().unwrap().target().unwrap();

    service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap_err();
    let reopened = Repository::open(dir.path()).unwrap();
    assert_eq!(reopened.state(), RepositoryState::Merge);
    drop(reopened);

    let snapshot = service.abort_merge(&mut repo).unwrap();
    assert_eq!(repo.head().unwrap().target(), Some(original_head));
    assert_eq!(repo.state(), RepositoryState::Clean);
    assert!(!snapshot.merge_in_progress);
    assert!(service.status_full(&repo).unwrap().is_empty());
    git_support::assert_file_text(dir.path(), "same.txt", "main\n");
}

#[cfg(windows)]
#[test]
fn conflicted_merge_and_abort_keep_vscode_locked_directory_compatible() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "opened/obsolete.txt", "obsolete\n");
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    fs::remove_file(dir.path().join("opened/obsolete.txt")).unwrap();
    git_support::write_file(dir.path(), "same.txt", "feature\n");
    git_support::commit_all(&repo, "feature");
    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "main\n");
    git_support::commit_all(&repo, "main");

    let opened_directory = dir.path().join("opened");
    let directory_handle = lock_directory_without_delete_share(&opened_directory);
    let merge_result = service.merge_branch(&mut repo, &BranchName::new("feature"));
    assert!(matches!(merge_result, Err(GitError::Conflicts(_))));
    assert!(opened_directory.exists());
    assert!(!opened_directory.join("obsolete.txt").exists());

    let abort_result = service.abort_merge(&mut repo);
    unsafe {
        CloseHandle(directory_handle);
    }
    abort_result.unwrap();
    git_support::assert_file_text(dir.path(), "opened/obsolete.txt", "obsolete\n");
    git_support::assert_file_text(dir.path(), "same.txt", "main\n");
    assert_eq!(repo.state(), RepositoryState::Clean);
}

#[test]
fn merge_rejects_dirty_worktree_without_moving_head() {
    for prepare_dirty in ["unstaged", "staged", "untracked"] {
        let (dir, mut repo, service) = git_support::init_repo();
        git_support::write_file(dir.path(), "base.txt", "base\n");
        git_support::commit_all(&repo, "initial");
        service
            .create_branch(&mut repo, &BranchName::new("feature"))
            .unwrap();
        service
            .checkout_branch(&mut repo, &BranchName::new("feature"))
            .unwrap();
        git_support::write_file(dir.path(), "feature.txt", "feature\n");
        git_support::commit_all(&repo, "feature");
        service
            .checkout_branch(&mut repo, &BranchName::new("main"))
            .unwrap();
        let original_head = repo.head().unwrap().target().unwrap();

        match prepare_dirty {
            "unstaged" => git_support::write_file(dir.path(), "base.txt", "dirty\n"),
            "staged" => {
                git_support::write_file(dir.path(), "base.txt", "dirty\n");
                service
                    .stage_path(&mut repo, Path::new("base.txt"))
                    .unwrap();
            }
            "untracked" => git_support::write_file(dir.path(), "local.txt", "dirty\n"),
            _ => unreachable!(),
        }

        let err = service
            .merge_branch(&mut repo, &BranchName::new("feature"))
            .unwrap_err();
        assert!(err.to_string().contains("请先提交或贮藏"));
        assert_eq!(repo.head().unwrap().target(), Some(original_head));
        assert_eq!(repo.state(), RepositoryState::Clean);
    }
}

#[test]
fn finish_and_abort_merge_reject_clean_repository() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    let finish = service.finish_merge(&mut repo, &CommitMessage::new("merge"));
    let finish_error = finish.unwrap_err().to_string();
    assert!(
        finish_error.contains("没有正在进行的合并"),
        "{finish_error}"
    );
    let abort = service.abort_merge(&mut repo);
    let abort_error = abort.unwrap_err().to_string();
    assert!(abort_error.contains("没有正在进行的合并"), "{abort_error}");
}

#[test]
fn clone_fetch_push_against_local_bare_remote() {
    let remote_dir = TempDir::new().unwrap();
    let mut bare_opts = RepositoryInitOptions::new();
    bare_opts.bare(true).initial_head("main");
    Repository::init_opts(remote_dir.path(), &bare_opts).unwrap();

    let (seed_dir, mut seed_repo, service) = git_support::init_repo();
    git_support::write_file(seed_dir.path(), "README.md", "seed\n");
    git_support::commit_all(&seed_repo, "seed");
    seed_repo
        .remote("origin", &git_support::path_url(remote_dir.path()))
        .unwrap();
    service
        .push(&mut seed_repo, &RemoteName::new("origin"))
        .unwrap();

    let clone_dir = TempDir::new().unwrap();
    let clone_path = clone_dir.path().join("clone");
    let snapshot = service
        .clone_repo(
            &git_support::path_url(remote_dir.path()),
            &RepoPath::new(&clone_path),
        )
        .unwrap();
    assert_eq!(snapshot.head.as_deref(), Some("main"));

    let mut clone_repo = Repository::open(&clone_path).unwrap();
    git_support::configure_user(&clone_repo);
    git_support::write_file(&clone_path, "clone.txt", "clone\n");
    git_support::commit_all(&clone_repo, "clone");
    service
        .push(&mut clone_repo, &RemoteName::new("origin"))
        .unwrap();

    let other_dir = TempDir::new().unwrap();
    let other_path = other_dir.path().join("other");
    service
        .clone_repo(
            &git_support::path_url(remote_dir.path()),
            &RepoPath::new(&other_path),
        )
        .unwrap();
    assert!(other_path.join("clone.txt").exists());
}

#[test]
fn test_proxy_connects_to_current_remote_refs() {
    let remote_dir = TempDir::new().unwrap();
    let mut bare_opts = RepositoryInitOptions::new();
    bare_opts.bare(true).initial_head("main");
    Repository::init_opts(remote_dir.path(), &bare_opts).unwrap();

    let (seed_dir, mut seed_repo, service) = git_support::init_repo();
    git_support::write_file(seed_dir.path(), "README.md", "seed\n");
    git_support::commit_all(&seed_repo, "seed");
    seed_repo
        .remote("origin", &git_support::path_url(remote_dir.path()))
        .unwrap();
    service
        .push(&mut seed_repo, &RemoteName::new("origin"))
        .unwrap();

    let route = service.test_proxy(&seed_repo, &RemoteName::new("origin")).unwrap();
    assert_eq!(crate::ui_i18n::message_key(&route).as_deref(), Some(domain_ui_resources::NO_PROXY.key));
}

#[test]
fn proxy_draft_is_isolated_and_unavailable_settings_do_not_fall_back() {
    use crate::proxy::NetworkProxyMode;
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file", "seed");
    git_support::commit_all(&repo, "seed");
    let (remote, _) = create_bare_remote_with_seed("file", "remote");
    repo.remote("origin", &git_support::path_url(remote.path())).unwrap();
    let origin = RemoteName::new("origin");
    let failed = service.clone().with_proxy_settings(NetworkProxySettings {
        mode: NetworkProxyMode::Unavailable,
        ..Default::default()
    });
    let key = domain_ui_resources::PROXY_UNAVAILABLE.key;
    assert!(failed.test_proxy(&repo, &origin).unwrap_err().is_message(key));
    assert!(failed.fetch(&mut repo, &origin).unwrap_err().is_message(key));
    assert!(failed.push(&mut repo, &origin).unwrap_err().is_message(key));
    let draft = failed.clone().with_proxy_settings(NetworkProxySettings {
        mode: NetworkProxyMode::System,
        exclusions: "unrelated.test".into(),
        ..Default::default()
    });
    let description = draft.test_proxy(&repo, &origin).unwrap();
    assert_eq!(description, crate::proxy::describe_system_route(None));
    assert!(failed.test_proxy(&repo, &origin).unwrap_err().is_message(key));
    assert!(service.test_proxy(&repo, &origin).is_ok());
}

#[test]
fn git_proxy_cancellation_interrupts_handshake_and_stalled_origin() {
    use std::io::{BufRead, BufReader, Read, Write};
    use crate::proxy::NetworkProxyMode;
    for (url, established) in [
        ("http://127.0.0.1:1/test.git", false),
        ("ssh://git@127.0.0.1:1/test.git", false),
        ("http://127.0.0.1:1/test.git", true),
        ("https://127.0.0.1:1/test.git", true),
        ("ssh://git@127.0.0.1:1/test.git", true),
    ] {
        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = cancel.clone();
        let (address, worker) = loopback_proxy(1, move |stream| {
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            while !line.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            }
            assert!(line.starts_with("CONNECT 127.0.0.1:1 "));
            if established {
                reader.get_mut().write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
                // 等到业务端真正发出 HTTP、TLS 或 SSH 首包后，再模拟源站挂起。
                reader.read_exact(&mut [0]).unwrap();
            }
            let started = Instant::now();
            trigger.store(true, Ordering::Release);
            let mut buf = [0; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Err(e) if matches!(e.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted) => break,
                    Ok(_) => {}
                    Err(e) => panic!("{url} 已建连={established}，没有及时释放连接：{e}"),
                }
            }
            assert!(started.elapsed() < Duration::from_secs(3));
        });
        let mut settings = NetworkProxySettings { mode: NetworkProxyMode::Custom, ..Default::default() };
        settings.custom.http_proxy = format!("http://{address}");
        let service = git_support::service().with_proxy_settings(settings).with_cancel_flag(cancel);
        let remote = git2::Remote::create_detached(url).unwrap();
        let error = service.source_format(remote, None).unwrap_err();
        worker.join().unwrap();
        assert!(error.is_message(domain_ui_resources::CANCELLED.key), "{url} {established} {error:?}");
    }
}

#[test]
#[ignore = "离线长传输回归，需要 Git CLI，实际持续超过两分钟"]
fn git_proxy_keeps_receiving_active_response_past_idle_timeout() {
    use std::io::{BufRead, BufReader, Write};

    let (dir, repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file", "seed");
    git_support::commit_all(&repo, "seed");
    let refs = git_support::git(dir.path(), &["upload-pack", "--stateless-rpc", "--advertise-refs", "."]);
    let body = format!("001e# service=git-upload-pack\n0000{refs}");
    let (address, worker) = loopback_proxy(1, move |stream| {
        let mut reader = BufReader::new(stream);
        for prefix in ["CONNECT 127.0.0.1:1 ", "GET /test.git/info/refs?service=git-upload-pack "] {
            let mut request = String::new();
            while !request.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut request).unwrap(), 0);
            }
            assert!(request.starts_with(prefix));
            if prefix.starts_with("CONNECT") {
                reader.get_mut().write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
            }
        }
        write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: application/x-git-upload-pack-advertisement\r\nContent-Length: {}\r\n\r\n", body.len()).unwrap();
        // 真实公告分四段到达。总时长超过空闲上限，每次读取的等待时间都在上限内。
        for (i, part) in body.as_bytes().chunks(body.len().div_ceil(4)).enumerate() {
            if i > 0 { std::thread::sleep(Duration::from_secs(41)); }
            reader.get_mut().write_all(part).unwrap();
        }
    });
    let mut settings = NetworkProxySettings { mode: crate::proxy::NetworkProxyMode::Custom, ..Default::default() };
    settings.custom.http_proxy = format!("http://{address}");
    repo.remote("origin", "http://127.0.0.1:1/test.git").unwrap();
    let start = Instant::now();
    let result = service.with_proxy_settings(settings).test_proxy(&repo, &RemoteName::new("origin"));
    let elapsed = start.elapsed();
    worker.join().unwrap();
    result.unwrap();
    assert!(elapsed > Duration::from_secs(120));
}

#[test]
fn git_proxy_concurrent_repositories_keep_routes_and_cancellation_separate() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::sync::atomic::AtomicUsize;
    use crate::proxy::NetworkProxyMode;

    // 同一服务的克隆同时收到直连取消、两种代理拒绝、两个源站 401。每次取证必须仍指向自己的仓库。
    const COUNT: usize = 5;
    let (send, requests) = std::sync::mpsc::channel();
    let provider = crate::credentials::PromptCredentialProvider::memory_only(move |request| {
        send.send(request).unwrap();
        Ok(None)
    });
    let service = GitService::new(Arc::new(provider), Arc::new(NoopProgress));
    let ready = Arc::new(AtomicUsize::new(0));
    let mut paths = Vec::new();
    std::thread::scope(|scope| {
        for index in 0..COUNT {
            let service = service.clone();
            let ready = ready.clone();
            let (dir, repo, _) = git_support::init_repo();
            paths.push(repo.workdir().unwrap().to_owned());
            scope.spawn(move || {
                let _dir = dir;
                let cancel = Arc::new(AtomicBool::new(false));
                let trigger = cancel.clone();
                let (address, worker) = loopback_proxy(1, move |stream| {
                    let mut reader = BufReader::new(stream);
                    let mut request = String::new();
                    while !request.ends_with("\r\n\r\n") {
                        assert_ne!(reader.read_line(&mut request).unwrap(), 0);
                    }
                    if index != 0 {
                        assert!(request.starts_with(&format!("CONNECT 127.0.0.1:{index} ")));
                    }
                    if index >= 3 {
                        reader.get_mut().write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
                        request.clear();
                        while !request.ends_with("\r\n\r\n") {
                            assert_ne!(reader.read_line(&mut request).unwrap(), 0);
                        }
                    }
                    if index == 0 || index >= 3 {
                        assert!(request.starts_with("GET /test.git/info/refs?service=git-upload-pack "));
                    }
                    ready.fetch_add(1, Ordering::SeqCst);
                    let start = Instant::now();
                    while ready.load(Ordering::SeqCst) != COUNT {
                        assert!(start.elapsed() < Duration::from_secs(8));
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    if index == 0 {
                        trigger.store(true, Ordering::Release);
                        let closed = reader.read(&mut [0]);
                        assert!(matches!(closed, Ok(0)) || closed.is_err_and(|e| matches!(e.kind(),
                            std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted)));
                    } else if index >= 3 {
                        reader.get_mut().write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"origin\"\r\nContent-Length: 0\r\n\r\n").unwrap();
                    } else {
                        let status = if index == 1 { 403 } else { 407 };
                        write!(reader.get_mut(), "HTTP/1.1 {status} Denied\r\n\r\n").unwrap();
                    }
                });
                let port = if index == 0 { address.port() as usize } else { index };
                let name = format!("origin{index}");
                repo.remote(&name, &format!("http://127.0.0.1:{port}/test.git")).unwrap();
                let proxy = if index == 0 { String::new() } else { format!("http://{address}") };
                repo.config().unwrap().set_str(&format!("remote.{name}.proxy"), &proxy).unwrap();
                let settings = NetworkProxySettings { mode: NetworkProxyMode::System, ..Default::default() };
                let error = service.with_cancel_flag(cancel).with_proxy_settings(settings)
                    .test_proxy(&repo, &RemoteName::new(name)).unwrap_err();
                worker.join().unwrap();
                let errors = [domain_ui_resources::CANCELLED, domain_ui_resources::PROXY_REJECTED,
                    domain_ui_resources::PROXY_AUTH];
                if let Some(expected) = errors.get(index) {
                    assert!(error.is_message(expected.key), "{index} {error:?}");
                }
            });
        }
    });
    let mut requests = requests.try_iter().collect::<Vec<_>>();
    requests.sort_by(|left, right| left.url.cmp(&right.url));
    assert_eq!(requests.len(), 2);
    for (index, request) in (3..COUNT).zip(&requests) {
        assert_eq!(request.url.trim_end_matches('/'), format!("http://127.0.0.1:{index}/test.git"));
        assert_eq!(request.remote_name, Some(format!("origin{index}")));
        assert_eq!(request.repo_path.as_ref(), Some(&paths[index]));
        assert!(request.operation_id.is_some());
    }
    assert!(service.remote_context.is_none());
    assert_ne!(requests[0].operation_id, requests[1].operation_id);
}

#[test]
fn git_proxy_checks_fetch_push_and_probe_after_rewrites() {
    use crate::proxy::NetworkProxyMode;
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file", "seed");
    git_support::commit_all(&repo, "seed");
    // 仅排除重写前的地址。探测、抓取、来源格式和两种推送都必须连接重写后的 SSH 目标。
    let (address, proxy) = rejecting_http_proxy(5, "127.0.0.1:1", "407 Proxy Authentication Required");
    let mut settings = NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        exclusions: "127.0.0.2".into(),
        ..Default::default()
    };
    settings.custom.http_proxy = format!("http://{address}");
    let service = service.with_proxy_settings(settings);
    let mut config = repo.config().unwrap();
    config.set_str("url.ssh://git@127.0.0.1:1/.insteadOf", "https://127.0.0.2:1/").unwrap();
    repo.remote("origin", "https://127.0.0.2:1/repo").unwrap();
    let origin = RemoteName::new("origin");
    let key = domain_ui_resources::PROXY_AUTH.key;
    assert!(service.test_proxy(&repo, &origin).unwrap_err().is_message(key));
    assert!(service.fetch(&mut repo, &origin).unwrap_err().is_message(key));
    let source = repo.remote_anonymous("https://127.0.0.2:1/repo").unwrap();
    assert!(service.source_format(source, Some(&repo)).unwrap_err().is_message(key));

    let (fetch, _) = create_bare_remote_with_seed("file", "remote");
    let url = git_support::path_url(fetch.path());
    repo.remote_set_url("origin", &url).unwrap();
    config.set_str("url.ssh://git@127.0.0.1:1/push.pushInsteadOf", &url).unwrap();
    assert!(service.test_proxy(&repo, &origin).is_ok());
    assert!(service.push(&mut repo, &origin).unwrap_err().is_message(key));
    config.remove("url.ssh://git@127.0.0.1:1/push.pushInsteadOf").unwrap();
    repo.remote_set_pushurl("origin", Some("https://127.0.0.2:1/publish")).unwrap();
    assert!(service.push(&mut repo, &origin).unwrap_err().is_message(key));
    proxy.join().unwrap();
    assert!(service.fetch(&mut repo, &origin).is_ok());
}

#[test]
fn git_system_proxy_respects_remote_and_url_precedence_and_redacts_secrets() {
    use crate::git::transport::GitRoute;
    use crate::proxy::NetworkProxyMode;
    let (_dir, repo, service) = git_support::init_repo();
    let mut config = repo.config().unwrap();
    let proxy = tokio::net::TcpSocket::new_v4().unwrap();
    proxy.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let socks = format!("socks5h://{}", proxy.local_addr().unwrap());
    config.set_str("http.proxy", &socks).unwrap();
    config.set_str("http.https://mirror.test/team/.proxy", "http://url:secret@127.0.0.1:8080").unwrap();
    config.set_str("url.https://mirror.test/.insteadOf", "example/").unwrap();
    let remote = repo.remote("origin", "example/team/repo").unwrap();
    config.set_str("remote.origin.proxy", "http://user:private@127.0.0.1:7980").unwrap();
    let settings = NetworkProxySettings { mode: NetworkProxyMode::System, ..Default::default() };
    let url = remote.url().unwrap();
    assert_eq!(url, "https://mirror.test/team/repo");
    let check_route = |expected: &str| {
        let route = GitRoute::check(&settings, &remote, url).unwrap();
        let description = route.describe(&settings, url).unwrap();
        assert_eq!(description, crate::proxy::describe_system_route(Some(expected)));
        assert!(!description.contains("secret") && !description.contains("private"));
    };
    check_route("http://127.0.0.1:7980");
    config.remove("remote.origin.proxy").unwrap();
    check_route("http://127.0.0.1:8080");
    config.remove("http.https://mirror.test/team/.proxy").unwrap();
    check_route(&socks);
    let service = service.with_proxy_settings(settings);
    let error = service.test_proxy(&repo, &RemoteName::new("origin")).unwrap_err();
    assert!(error.is_message(domain_ui_resources::PROXY_CONNECT.key));
    config.set_str("http.proxy", "http://user:neverlog@127.0.0.1:0").unwrap();
    let error = service.test_proxy(&repo, &RemoteName::new("origin")).unwrap_err();
    assert!(error.is_message(domain_ui_resources::INVALID_PROXY_ADDRESS.key));
    assert!(!error.to_string().contains("neverlog"));
    crate::ui_i18n::validate(&[transport::SYSTEM_PROXY_FAILED, submodule::SUBMODULE_SOURCE_CHANGED]).unwrap();
}

#[test]
fn git_ssh_system_proxy_checks_the_repository_that_owns_the_remote() {
    use crate::git::transport::GitRoute;
    use crate::proxy::NetworkProxyMode;
    let (_dir, repo, _) = git_support::init_repo();
    let mut config = repo.config().unwrap();
    let url = "ssh://git@127.0.0.1:1/repo";
    let remote = repo.remote("origin", url).unwrap();
    let probe = repo.remote_anonymous(url).unwrap();
    let mut settings = NetworkProxySettings { mode: NetworkProxyMode::System, ..Default::default() };
    let describe = |target: &git2::Remote<'_>| -> Result<String> {
        GitRoute::check(&settings, target, url)?.describe(&settings, url)
    };
    let http = "http://127.0.0.1:7890";
    config.set_str("http.proxy", http).unwrap();
    for target in [&remote, &probe] {
        assert_eq!(describe(target).unwrap(), crate::proxy::describe_system_route(Some(http)));
    }
    config.set_str("remote.origin.proxy", "https://user:hidden@127.0.0.1:8443").unwrap();
    assert_eq!(describe(&remote).unwrap(), crate::proxy::describe_system_route(Some("https://127.0.0.1:8443")));
    assert_eq!(describe(&probe).unwrap(), crate::proxy::describe_system_route(Some(http)));
    config.set_str("remote.origin.proxy", "").unwrap();
    assert_eq!(describe(&remote).unwrap(), crate::proxy::describe_system_route(None));
    config.set_str("remote.origin.proxy", "http://user:hidden@127.0.0.1:0").unwrap();
    let error = describe(&remote).unwrap_err();
    assert!(error.is_message(domain_ui_resources::INVALID_PROXY_ADDRESS.key));
    assert!(!error.to_string().contains("hidden"));
    config.set_str("http.proxy", "http://127.0.0.1:0").unwrap();
    assert!(describe(&probe).unwrap_err().is_message(domain_ui_resources::INVALID_PROXY_ADDRESS.key));
    settings.exclusions = "127.0.0.0/8".into();
    let route = GitRoute::check(&settings, &remote, url).unwrap();
    assert_eq!(route.describe(&settings, url).unwrap(),
        crate::ui_i18n::encode(domain_ui_resources::PROXY_EXCLUDED, &[("rule", "127.0.0.0/8")]));
}

#[test]
fn submodule_source_probe_uses_named_proxy_before_sync() {
    use crate::proxy::NetworkProxyMode;
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", None)]);
    let (_dir, path, _) = clone_super_repo(&fixture, true);
    let child = Repository::open(path.join("deps/sub")).unwrap();
    let mut config = child.config().unwrap();
    let original = config.get_string("remote.origin.url").unwrap();
    let original_head = child.head().unwrap().target();
    let (address, proxy) = rejecting_socks_proxy(1);
    config.set_str("http.proxy", "http://127.0.0.1:0").unwrap();
    config.set_str("remote.origin.proxy", &format!("socks5h://{address}")).unwrap();
    set_gitmodules_url(&path, "deps/sub", "http://127.0.0.1:1/new");
    let mut repo = Repository::open(&path).unwrap();
    let parent_url = repo.config().unwrap().get_string("submodule.deps/sub.url").unwrap();
    let service = fixture.service.with_proxy_settings(NetworkProxySettings {
        mode: NetworkProxyMode::System,
        ..Default::default()
    });
    let error = service.update_submodule_to_remote_latest(&mut repo, "deps/sub").unwrap_err();
    proxy.join().unwrap();
    assert!(error.is_message(domain_ui_resources::PROXY_TUNNEL.key));
    assert_eq!(repo.config().unwrap().get_string("submodule.deps/sub.url").unwrap(), parent_url);
    assert_eq!(config.get_string("remote.origin.url").unwrap(), original);
    assert_eq!(child.head().unwrap().target(), original_head);
}

#[test]
fn submodule_probe_and_fetch_check_the_childs_rewritten_remote() {
    use crate::proxy::NetworkProxyMode;
    let fixture = create_super_remote_with_named_submodules(&[("sub", "sub v1\n", None)]);
    let (_dir, path, repo) = clone_super_repo(&fixture, true);
    let child = Repository::open(path.join("deps/sub")).unwrap();
    child.remote_set_url("origin", "https://127.0.0.2:1/sub").unwrap();
    child.config().unwrap().set_str("url.ssh://git@127.0.0.1:1/.insteadOf", "https://127.0.0.2:1/").unwrap();
    let (address, proxy) = rejecting_socks_proxy(2);
    let mut settings = NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        exclusions: "127.0.0.2".into(),
        ..Default::default()
    };
    settings.custom.socks5_proxy = format!("socks5://{address}");
    let service = fixture.service.with_proxy_settings(settings);
    // 显式准备缓存的默认分支，删除后再验证需要独立连接探测的路径。
    child.reference_symbolic(
        "refs/remotes/origin/HEAD", "refs/remotes/origin/main", true, "test default branch",
    ).unwrap();
    for probe in [false, true] {
        if probe {
            child.find_reference("refs/remotes/origin/HEAD").unwrap().delete().unwrap();
        }
        // 状态查询仅对主机信任错误整体失败，其他传输错误保留在对应子模块上。
        assert_eq!(
            single_submodule_remote_status(&service, &repo),
            SubmoduleRemoteSyncStatus::Unavailable(crate::ui_i18n::text(domain_ui_resources::PROXY_TUNNEL).into()),
        );
    }
    proxy.join().unwrap();
}

#[test]
fn commit_and_push_pushes_new_commit() {
    let remote_dir = TempDir::new().unwrap();
    let mut bare_opts = RepositoryInitOptions::new();
    bare_opts.bare(true).initial_head("main");
    Repository::init_opts(remote_dir.path(), &bare_opts).unwrap();

    let (seed_dir, mut seed_repo, service) = git_support::init_repo();
    git_support::write_file(seed_dir.path(), "README.md", "seed\n");
    git_support::commit_all(&seed_repo, "seed");
    seed_repo
        .remote("origin", &git_support::path_url(remote_dir.path()))
        .unwrap();
    service
        .push(&mut seed_repo, &RemoteName::new("origin"))
        .unwrap();

    git_support::write_file(seed_dir.path(), "next.txt", "next\n");
    service
        .stage_path(&mut seed_repo, Path::new("next.txt"))
        .unwrap();
    let snapshot = service
        .commit_and_push(
            &mut seed_repo,
            &CommitMessage::new("next"),
            &RemoteName::new("origin"),
        )
        .unwrap()
        .unwrap();

    assert!(snapshot.changes.is_empty());
    let status = service
        .branch_sync_status(&seed_repo, &RemoteName::new("origin"))
        .unwrap()
        .unwrap();
    assert_eq!(status.ahead, 0);
    assert_eq!(status.behind, 0);

    let other_dir = TempDir::new().unwrap();
    let other_path = other_dir.path().join("other");
    service
        .clone_repo(
            &git_support::path_url(remote_dir.path()),
            &RepoPath::new(&other_path),
        )
        .unwrap();
    assert!(other_path.join("next.txt").exists());
}

#[test]
fn commit_and_push_keeps_local_commit_when_push_fails() {
    let remote_dir = TempDir::new().unwrap();
    let mut bare_opts = RepositoryInitOptions::new();
    bare_opts.bare(true).initial_head("main");
    Repository::init_opts(remote_dir.path(), &bare_opts).unwrap();

    let (seed_dir, mut seed_repo, service) = git_support::init_repo();
    git_support::write_file(seed_dir.path(), "README.md", "seed\n");
    git_support::commit_all(&seed_repo, "seed");
    seed_repo
        .remote("origin", &git_support::path_url(remote_dir.path()))
        .unwrap();
    service
        .push(&mut seed_repo, &RemoteName::new("origin"))
        .unwrap();
    fs::remove_dir_all(remote_dir.path()).unwrap();

    git_support::write_file(seed_dir.path(), "local.txt", "local\n");
    service
        .stage_path(&mut seed_repo, Path::new("local.txt"))
        .unwrap();
    let result = service
        .commit_and_push(
            &mut seed_repo,
            &CommitMessage::new("local only"),
            &RemoteName::new("origin"),
        )
        .unwrap();

    let Err((snapshot, err)) = result else {
        panic!("push should fail");
    };
    assert!(err.to_string().contains("Git 错误"));
    assert!(snapshot.changes.is_empty());
    assert_eq!(
        seed_repo
            .head()
            .unwrap()
            .peel_to_commit()
            .unwrap()
            .summary()
            .unwrap(),
        Some("local only")
    );
    let status = service
        .branch_sync_status(&seed_repo, &RemoteName::new("origin"))
        .unwrap()
        .unwrap();
    assert_eq!(status.ahead, 1);
    assert_eq!(status.behind, 0);
}

#[test]
fn open_fast_lists_only_local_branches() {
    let (_remote_dir, _clone_dir, clone_path, mut repo, service) = clone_repo_with_remote_feature();
    service
        .fetch(&mut repo, &RemoteName::new("origin"))
        .unwrap();

    let fast = service.open_fast(&RepoPath::new(&clone_path)).unwrap();
    assert!(
        fast.branches
            .iter()
            .all(|branch| branch.kind == BranchKind::Local)
    );
    assert!(fast.branches.iter().any(|branch| branch.name == "main"));
    assert!(fast.remotes.is_empty());
    assert!(fast.changes.is_empty());
    assert!(fast.tags.is_empty());
    assert!(fast.stashes.is_empty());

    let details = service.snapshot_details(&mut repo).unwrap();
    assert!(details.remotes.iter().any(|remote| remote.name == "origin"));
    assert!(
        details
            .branches
            .iter()
            .any(|branch| { branch.kind == BranchKind::Remote && branch.name == "origin/feature" })
    );
}

#[test]
fn branch_sync_status_reports_local_ahead_commits() {
    let (_remote_dir, clone_dir, _clone_path, repo, service) = clone_repo_with_remote_feature();
    git_support::write_file(
        clone_dir.path().join("clone").as_path(),
        "local.txt",
        "local\n",
    );
    let oid = git_support::commit_all(&repo, "local ahead");

    let status = service
        .branch_sync_status(&repo, &RemoteName::new("origin"))
        .unwrap()
        .unwrap();

    assert_eq!(status.branch, "main");
    assert_eq!(status.ahead, 1);
    assert_eq!(status.behind, 0);
    assert_eq!(status.unpushed_oids, vec![oid.to_string()]);
    assert!(!status.unpushed_oids_truncated);
}

#[test]
fn branch_sync_status_caps_unpushed_oid_list() {
    let (_remote_dir, clone_dir, _clone_path, repo, service) = clone_repo_with_remote_feature();
    for index in 0..(BRANCH_SYNC_UNPUSHED_OID_LIMIT + 1) {
        git_support::write_file(
            clone_dir.path().join("clone").as_path(),
            "local.txt",
            &format!("local {index}\n"),
        );
        git_support::commit_all(&repo, &format!("local ahead {index}"));
    }

    let status = service
        .branch_sync_status(&repo, &RemoteName::new("origin"))
        .unwrap()
        .unwrap();

    assert_eq!(status.ahead, BRANCH_SYNC_UNPUSHED_OID_LIMIT + 1);
    assert_eq!(status.behind, 0);
    assert_eq!(status.unpushed_oids.len(), BRANCH_SYNC_UNPUSHED_OID_LIMIT);
    assert!(status.unpushed_oids_truncated);
}

#[test]
fn branch_sync_status_reports_remote_behind_commits() {
    let (remote_dir, _clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();
    advance_remote_main(remote_dir.path(), &service, "remote.txt", "remote\n");
    service
        .fetch(&mut repo, &RemoteName::new("origin"))
        .unwrap();

    let status = service
        .branch_sync_status(&repo, &RemoteName::new("origin"))
        .unwrap()
        .unwrap();

    assert_eq!(status.ahead, 0);
    assert_eq!(status.behind, 1);
    assert!(status.unpushed_oids.is_empty());
    assert!(!status.unpushed_oids_truncated);
}

#[test]
fn local_branch_metadata_reports_ahead_and_behind_counts() {
    let (remote_dir, clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();
    git_support::write_file(
        clone_dir.path().join("clone").as_path(),
        "local.txt",
        "local\n",
    );
    git_support::commit_all(&repo, "local ahead");
    advance_remote_main(remote_dir.path(), &service, "remote.txt", "remote\n");
    service
        .fetch(&mut repo, &RemoteName::new("origin"))
        .unwrap();

    let main = service
        .local_branches(&repo)
        .unwrap()
        .into_iter()
        .find(|branch| branch.name == "main")
        .unwrap();

    assert_eq!(main.ahead, Some(1));
    assert_eq!(main.behind, Some(1));
}

#[test]
fn branch_sync_status_reports_diverged_branch() {
    let (remote_dir, clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();
    git_support::write_file(
        clone_dir.path().join("clone").as_path(),
        "local.txt",
        "local\n",
    );
    let local_oid = git_support::commit_all(&repo, "local ahead");
    advance_remote_main(remote_dir.path(), &service, "remote.txt", "remote\n");
    service
        .fetch(&mut repo, &RemoteName::new("origin"))
        .unwrap();

    let status = service
        .branch_sync_status(&repo, &RemoteName::new("origin"))
        .unwrap()
        .unwrap();

    assert_eq!(status.ahead, 1);
    assert_eq!(status.behind, 1);
    assert_eq!(status.unpushed_oids, vec![local_oid.to_string()]);
    assert!(!status.unpushed_oids_truncated);
}

#[test]
fn branch_sync_status_falls_back_to_remote_tracking_name() {
    let (_remote_dir, _clone_dir, _clone_path, repo, service) = clone_repo_with_remote_feature();
    let mut branch = repo.find_branch("main", BranchType::Local).unwrap();
    branch.set_upstream(None).unwrap();

    let status = service
        .branch_sync_status(&repo, &RemoteName::new("origin"))
        .unwrap()
        .unwrap();

    assert_eq!(status.branch, "main");
    assert_eq!(status.upstream.as_deref(), Some("origin/main"));
    assert_eq!(status.ahead, 0);
    assert_eq!(status.behind, 0);
}

#[test]
fn fetch_prunes_deleted_remote_branch_and_clears_sync_status() {
    let (remote_dir, _clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();
    service
        .checkout_remote_branch(&mut repo, &BranchName::new("origin/feature"))
        .unwrap();

    let remote_repo = Repository::open_bare(remote_dir.path()).unwrap();
    remote_repo
        .find_reference("refs/heads/feature")
        .unwrap()
        .delete()
        .unwrap();
    service
        .fetch(&mut repo, &RemoteName::new("origin"))
        .unwrap();

    assert!(
        repo.find_branch("origin/feature", BranchType::Remote)
            .is_err()
    );
    assert!(
        service
            .branch_sync_status(&repo, &RemoteName::new("origin"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn refresh_with_remote_prunes_deleted_current_upstream() {
    let (remote_dir, _clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();
    service
        .checkout_remote_branch(&mut repo, &BranchName::new("origin/feature"))
        .unwrap();

    let remote_repo = Repository::open_bare(remote_dir.path()).unwrap();
    remote_repo
        .find_reference("refs/heads/feature")
        .unwrap()
        .delete()
        .unwrap();
    let snapshot = service
        .refresh(&mut repo, Some(&RemoteName::new("origin")))
        .unwrap();

    assert!(
        !snapshot
            .branches
            .iter()
            .any(|branch| { branch.kind == BranchKind::Remote && branch.name == "origin/feature" })
    );
    assert!(
        service
            .branch_sync_status(&repo, &RemoteName::new("origin"))
            .unwrap()
            .is_none()
    );
}

#[test]
fn branch_sync_status_is_unknown_for_detached_head() {
    let (_remote_dir, _clone_dir, _clone_path, repo, service) = clone_repo_with_remote_feature();
    let oid = repo.head().unwrap().target().unwrap();
    repo.set_head_detached(oid).unwrap();

    let status = service
        .branch_sync_status(&repo, &RemoteName::new("origin"))
        .unwrap();

    assert!(status.is_none());
}

#[test]
fn add_remote_returns_name_and_url() {
    let (dir, mut repo, service) = git_support::init_repo();
    let remote_dir = TempDir::new().unwrap();
    let snapshot = service
        .add_remote(
            &mut repo,
            &RemoteName::new("upstream"),
            &git_support::path_url(remote_dir.path()),
        )
        .unwrap();

    let remote = snapshot
        .remotes
        .iter()
        .find(|remote| remote.name == "upstream")
        .unwrap();
    assert_eq!(remote.url, git_support::path_url(remote_dir.path()));
    assert!(dir.path().join(".git").exists());
}

#[test]
fn update_remote_renames_and_updates_fetch_and_push_url() {
    let (_dir, mut repo, service) = git_support::init_repo();
    let old_dir = TempDir::new().unwrap();
    let new_dir = TempDir::new().unwrap();
    service
        .add_remote(
            &mut repo,
            &RemoteName::new("origin"),
            &git_support::path_url(old_dir.path()),
        )
        .unwrap();

    let snapshot = service
        .update_remote(
            &mut repo,
            &RemoteName::new("origin"),
            &RemoteName::new("upstream"),
            &git_support::path_url(new_dir.path()),
        )
        .unwrap();

    assert!(snapshot.remotes.iter().any(|remote| {
        remote.name == "upstream" && remote.url == git_support::path_url(new_dir.path())
    }));
    assert!(
        snapshot
            .remotes
            .iter()
            .all(|remote| remote.name != "origin")
    );
    let remote = repo.find_remote("upstream").unwrap();
    assert_eq!(remote.url().unwrap(), git_support::path_url(new_dir.path()));
    assert_eq!(
        remote.pushurl().unwrap(),
        Some(git_support::path_url(new_dir.path()).as_str())
    );
}

#[test]
fn delete_remote_removes_it_from_snapshot() {
    let (_dir, mut repo, service) = git_support::init_repo();
    let remote_dir = TempDir::new().unwrap();
    service
        .add_remote(
            &mut repo,
            &RemoteName::new("origin"),
            &git_support::path_url(remote_dir.path()),
        )
        .unwrap();

    let snapshot = service
        .delete_remote(&mut repo, &RemoteName::new("origin"))
        .unwrap();

    assert!(
        snapshot
            .remotes
            .iter()
            .all(|remote| remote.name != "origin")
    );
    assert!(repo.find_remote("origin").is_err());
}

#[test]
fn remote_validation_rejects_empty_url_and_duplicate_name() {
    let (_dir, mut repo, service) = git_support::init_repo();
    let remote_dir = TempDir::new().unwrap();

    assert!(
        service
            .add_remote(&mut repo, &RemoteName::new("origin"), "")
            .unwrap_err()
            .to_string()
            .contains("远端地址不能为空")
    );

    service
        .add_remote(
            &mut repo,
            &RemoteName::new("origin"),
            &git_support::path_url(remote_dir.path()),
        )
        .unwrap();
    assert!(
        service
            .add_remote(
                &mut repo,
                &RemoteName::new("origin"),
                &git_support::path_url(remote_dir.path()),
            )
            .unwrap_err()
            .to_string()
            .contains("远端名称已存在")
    );
}

#[test]
fn checkout_remote_branch_creates_tracks_and_switches() {
    let (_remote_dir, _clone_dir, _clone_path, mut repo, service) =
        clone_repo_with_remote_feature();
    service
        .fetch(&mut repo, &RemoteName::new("origin"))
        .unwrap();

    let snapshot = service
        .checkout_remote_branch(&mut repo, &BranchName::new("origin/feature"))
        .unwrap();

    assert_eq!(snapshot.head.as_deref(), Some("feature"));
    assert!(repo.find_branch("feature", BranchType::Local).is_ok());
    let branch = repo.find_branch("feature", BranchType::Local).unwrap();
    let upstream = branch.upstream().unwrap();
    assert_eq!(upstream.name().unwrap(), Some("origin/feature"));
    assert!(repo.workdir().unwrap().join("feature.txt").exists());
    assert!(snapshot.changes.is_empty());
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn checkout_remote_branch_reuses_existing_local_branch() {
    let (_remote_dir, _clone_dir, _clone_path, mut repo, service) =
        clone_repo_with_remote_feature();
    service
        .fetch(&mut repo, &RemoteName::new("origin"))
        .unwrap();
    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();

    let snapshot = service
        .checkout_remote_branch(&mut repo, &BranchName::new("origin/feature"))
        .unwrap();

    assert_eq!(snapshot.head.as_deref(), Some("feature"));
    let branch = repo.find_branch("feature", BranchType::Local).unwrap();
    let upstream = branch.upstream().unwrap();
    assert_eq!(upstream.name().unwrap(), Some("origin/feature"));
    assert!(snapshot.changes.is_empty());
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn set_branch_upstream_tracks_existing_remote_branch() {
    let (_remote_dir, _clone_dir, _clone_path, mut repo, service) =
        clone_repo_with_remote_feature();
    service
        .create_branch(&mut repo, &BranchName::new("topic"))
        .unwrap();

    let snapshot = service
        .set_branch_upstream(
            &mut repo,
            &BranchName::new("topic"),
            &RemoteName::new("origin"),
            &BranchName::new("feature"),
        )
        .unwrap();

    let branch = repo.find_branch("topic", BranchType::Local).unwrap();
    assert_eq!(
        branch.upstream().unwrap().name().unwrap(),
        Some("origin/feature")
    );
    assert!(snapshot.branches.iter().any(|branch| {
        branch.kind == BranchKind::Local
            && branch.name == "topic"
            && branch.upstream.as_deref() == Some("origin/feature")
    }));
}

#[test]
fn set_branch_upstream_rejects_missing_remote_branch() {
    let (_remote_dir, _clone_dir, _clone_path, mut repo, service) =
        clone_repo_with_remote_feature();

    let err = service
        .set_branch_upstream(
            &mut repo,
            &BranchName::new("main"),
            &RemoteName::new("origin"),
            &BranchName::new("missing"),
        )
        .unwrap_err();

    assert!(err.to_string().contains("远端分支不存在"));
}

#[test]
fn delete_remote_branch_removes_remote_ref_and_tracking_branch() {
    let (remote_dir, _clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();

    let snapshot = service
        .delete_remote_branch(
            &mut repo,
            &RemoteName::new("origin"),
            &BranchName::new("feature"),
        )
        .unwrap();

    let remote_repo = Repository::open_bare(remote_dir.path()).unwrap();
    assert!(remote_repo.find_reference("refs/heads/feature").is_err());
    assert!(
        repo.find_branch("origin/feature", BranchType::Remote)
            .is_err()
    );
    assert!(
        !snapshot
            .branches
            .iter()
            .any(|branch| { branch.kind == BranchKind::Remote && branch.name == "origin/feature" })
    );
}

#[test]
fn fast_forward_pull_keeps_index_clean_after_branch_switch() {
    let (remote_dir, _clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();
    service
        .fetch(&mut repo, &RemoteName::new("origin"))
        .unwrap();
    service
        .checkout_remote_branch(&mut repo, &BranchName::new("origin/feature"))
        .unwrap();

    advance_remote_feature(remote_dir.path(), &service);

    let snapshot = service.pull(&mut repo, &RemoteName::new("origin")).unwrap();

    assert_eq!(snapshot.head.as_deref(), Some("feature"));
    assert!(
        fs::read_to_string(repo.workdir().unwrap().join("feature.txt"))
            .unwrap()
            .contains("remote update")
    );
    assert!(snapshot.changes.is_empty());
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[cfg(windows)]
#[test]
fn fast_forward_pull_keeps_vscode_locked_directory_and_updates() {
    let (remote_dir, _clone_dir, clone_path, mut repo, service) = clone_repo_with_remote_feature();
    git_support::write_file(&clone_path, "opened-in-vscode/file.txt", "tracked\n");
    git_support::commit_all(&repo, "add opened directory");
    service.push(&mut repo, &RemoteName::new("origin")).unwrap();

    let remote_work_dir = TempDir::new().unwrap();
    let remote_work_path = remote_work_dir.path().join("remote-work");
    service
        .clone_repo(
            &git_support::path_url(remote_dir.path()),
            &RepoPath::new(&remote_work_path),
        )
        .unwrap();
    let mut remote_repo = Repository::open(&remote_work_path).unwrap();
    git_support::configure_user(&remote_repo);
    fs::remove_file(remote_work_path.join("opened-in-vscode/file.txt")).unwrap();
    let mut remote_index = remote_repo.index().unwrap();
    remote_index
        .remove_path(Path::new("opened-in-vscode/file.txt"))
        .unwrap();
    remote_index.write().unwrap();
    drop(remote_index);
    git_support::commit_all(&remote_repo, "remove opened directory");
    service
        .push(&mut remote_repo, &RemoteName::new("origin"))
        .unwrap();

    let opened_directory = clone_path.join("opened-in-vscode");
    let directory_handle = lock_directory_without_delete_share(&opened_directory);
    let pull_result = service.pull(&mut repo, &RemoteName::new("origin"));
    unsafe {
        CloseHandle(directory_handle);
    }

    let snapshot = pull_result.unwrap();
    assert_eq!(snapshot.head.as_deref(), Some("main"));
    assert!(!opened_directory.join("file.txt").exists());
    assert!(opened_directory.exists());
    assert!(opened_directory.read_dir().unwrap().next().is_none());
    assert!(snapshot.changes.is_empty());
}

#[test]
fn pull_branch_fetches_and_merges_selected_remote_branch() {
    let (remote_dir, _clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();
    advance_remote_feature(remote_dir.path(), &service);

    let snapshot = service
        .pull_branch(
            &mut repo,
            &RemoteName::new("origin"),
            &BranchName::new("feature"),
        )
        .unwrap();

    assert_eq!(snapshot.head.as_deref(), Some("main"));
    assert!(
        fs::read_to_string(repo.workdir().unwrap().join("feature.txt"))
            .unwrap()
            .contains("remote update")
    );
    assert!(snapshot.changes.is_empty());
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn pull_branch_reports_missing_remote_branch_in_chinese() {
    let (_remote_dir, _clone_dir, _clone_path, mut repo, service) =
        clone_repo_with_remote_feature();

    let err = service
        .pull_branch(
            &mut repo,
            &RemoteName::new("origin"),
            &BranchName::new("missing"),
        )
        .unwrap_err();

    assert!(err.to_string().contains("远端分支不存在"));
}

#[test]
fn pull_local_branch_fast_forwards_selected_non_current_branch() {
    let (remote_dir, _clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();
    service
        .fetch(&mut repo, &RemoteName::new("origin"))
        .unwrap();
    service
        .checkout_remote_branch(&mut repo, &BranchName::new("origin/feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    advance_remote_feature(remote_dir.path(), &service);

    let snapshot = service
        .pull_local_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();

    assert_eq!(snapshot.head.as_deref(), Some("main"));
    let local_oid = repo
        .find_branch("feature", BranchType::Local)
        .unwrap()
        .get()
        .target();
    let remote_oid = repo
        .find_branch("origin/feature", BranchType::Remote)
        .unwrap()
        .get()
        .target();
    assert_eq!(local_oid, remote_oid);
}

#[test]
fn push_branch_to_creates_different_remote_branch_and_sets_upstream() {
    let (remote_dir, clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();
    git_support::write_file(
        clone_dir.path().join("clone").as_path(),
        "local.txt",
        "local\n",
    );
    git_support::commit_all(&repo, "local branch content");

    let snapshot = service
        .push_branch_to(
            &mut repo,
            &RemoteName::new("origin"),
            &BranchName::new("main"),
            &BranchName::new("published/main"),
            true,
        )
        .unwrap();

    assert!(snapshot.changes.is_empty());
    let branch = repo.find_branch("main", BranchType::Local).unwrap();
    assert_eq!(
        branch.upstream().unwrap().name().unwrap(),
        Some("origin/published/main")
    );
    let remote_repo = Repository::open_bare(remote_dir.path()).unwrap();
    assert!(
        remote_repo
            .find_reference("refs/heads/published/main")
            .is_ok()
    );
}

#[test]
fn credential_provider_is_called_when_required() {
    struct CountingProvider(Arc<std::sync::atomic::AtomicUsize>);

    impl CredentialProvider for CountingProvider {
        fn credential_for(
            &self,
            _request: CredentialRequest,
        ) -> Result<Option<crate::credentials::GitCredential>> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(None)
        }
    }

    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let service = GitService::new(
        Arc::new(CountingProvider(count.clone())),
        Arc::new(NoopProgress),
    );
    let result = credential_for_remote(
        None,
        service.credential_provider.as_ref(),
        "https://example.invalid/repo.git",
        None,
        CredentialType::USER_PASS_PLAINTEXT,
        None,
    );
    assert!(result.is_err());
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn credential_provider_and_error_do_not_receive_embedded_passwords() {
    let (send, requests) = std::sync::mpsc::channel();
    let provider = crate::credentials::PromptCredentialProvider::memory_only(move |request| {
        send.send(request).unwrap();
        Ok(None)
    });
    for (url, expected, display, kind) in [
        ("https://alice:p%40ss@host.invalid:8443/Team/Repo.git?account=one#part",
         "https://host.invalid:8443/Team/Repo.git?account=one#part",
         "https://host.invalid:8443/Team/Repo.git", CredentialType::USER_PASS_PLAINTEXT),
        ("ssh://alice:p%40ss@[::1]:2222/team/repo.git", "ssh://alice@[::1]:2222/team/repo.git",
         "ssh://[::1]:2222/team/repo.git", CredentialType::SSH_KEY),
        ("alice@host.invalid:team/a@b.git", "alice@host.invalid:team/a@b.git",
         "alice@host.invalid:team/a@b.git", CredentialType::SSH_KEY),
    ] {
        let error = credential_for_remote(None, &provider, url, Some("alice"), kind, None).err().unwrap();
        let request = requests.try_recv().unwrap();
        assert_eq!(request.url, expected);
        assert_eq!(request.username_from_url.as_deref(), Some("alice"));
        assert_eq!(error.message(), crate::ui_i18n::format(
            domain_ui_resources::AUTHENTICATION_IS_REQUIRED_TO_ACCESS, &[("url", display)],
        ));
    }
}

#[test]
fn credential_provider_credential_is_used_before_external_fallbacks() {
    struct StaticProvider;

    impl CredentialProvider for StaticProvider {
        fn credential_for(
            &self,
            request: CredentialRequest,
        ) -> Result<Option<crate::credentials::GitCredential>> {
            Ok(Some(crate::credentials::GitCredential::UserPass {
                username: request.username_from_url.unwrap_or_else(|| "git".into()),
                secret: "token".into(),
                display_name: None,
                save_to_keyring: false,
                scope: crate::credentials::CredentialScope::RemoteUrl,
            }))
        }
    }

    let result = credential_for_remote(
        None,
        &StaticProvider,
        "https://example.invalid/repo.git",
        Some("alice"),
        CredentialType::USER_PASS_PLAINTEXT | CredentialType::DEFAULT,
        None,
    );

    assert!(result.is_ok());
}

#[test]
fn diff_for_staged_file() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "file.txt", "one\ntwo\n");
    service
        .stage_path(&mut repo, Path::new("file.txt"))
        .unwrap();

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("file.txt"),
            DiffScope::Staged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    let added = diff
        .lines
        .iter()
        .find(|line| line.kind == DiffLineKind::Added && line.content.contains("two"))
        .unwrap();
    assert_eq!(added.old_lineno, None);
    assert_eq!(added.new_lineno, Some(2));
}

#[test]
fn diff_reports_file_sizes_for_text_and_binary() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    git_support::commit_all(&repo, "initial");

    // 修改后的文本文件：两侧大小都存在（0 字节也是合法大小，不能用 0 判断缺失）
    git_support::write_file(dir.path(), "file.txt", "one\ntwo\n");
    service
        .stage_path(&mut repo, Path::new("file.txt"))
        .unwrap();
    let diff = service
        .diff_for_path(
            &repo,
            Path::new("file.txt"),
            DiffScope::Staged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(!diff.is_binary);
    assert_eq!(diff.old_size, Some("one\n".len() as u64));
    assert_eq!(diff.new_size, Some("one\ntwo\n".len() as u64));

    // 新增的二进制文件（含 NUL 字节）：旧侧 None、新侧有大小且带二进制标记
    let binary_body: &[u8] = &[0x89, 0x50, 0x4E, 0x47, 0x00, 0x0D, 0x0A];
    git_support::write_bytes(dir.path(), "image.bin", binary_body);
    service
        .stage_path(&mut repo, Path::new("image.bin"))
        .unwrap();
    let binary_diff = service
        .diff_for_path(
            &repo,
            Path::new("image.bin"),
            DiffScope::Staged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(binary_diff.is_binary);
    assert_eq!(binary_diff.old_size, None);
    assert_eq!(binary_diff.new_size, Some(binary_body.len() as u64));

    // 未跟踪的二进制文件（如新建的 docx，ZIP 头内含 NUL）：include_untracked
    // 不加载内容，靠嗅探判定；旧侧无文件、新侧大小来自 stat。
    let docx_body: &[u8] = &[0x50, 0x4B, 0x03, 0x04, 0x00, 0x00, 0x08, 0x00];
    git_support::write_bytes(dir.path(), "notes.docx", docx_body);
    let untracked_diff = service
        .diff_for_path(
            &repo,
            Path::new("notes.docx"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(untracked_diff.is_binary);
    assert_eq!(untracked_diff.old_size, None);
    assert_eq!(untracked_diff.new_size, Some(docx_body.len() as u64));

    // 空的 .docx（右键新建未写入内容，0 字节）：内容检测无 NUL 可查，
    // 暂存与否都靠扩展名兜底判定为二进制（用户实测场景）。
    git_support::write_bytes(dir.path(), "empty.docx", &[]);
    service
        .stage_path(&mut repo, Path::new("empty.docx"))
        .unwrap();
    let empty_staged_diff = service
        .diff_for_path(
            &repo,
            Path::new("empty.docx"),
            DiffScope::Staged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(empty_staged_diff.is_binary);
    assert_eq!(empty_staged_diff.old_size, None);
    assert_eq!(empty_staged_diff.new_size, Some(0));

    git_support::write_bytes(dir.path(), "empty_untracked.docx", &[]);
    let empty_untracked_diff = service
        .diff_for_path(
            &repo,
            Path::new("empty_untracked.docx"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(empty_untracked_diff.is_binary);
    assert_eq!(empty_untracked_diff.old_size, None);
    assert_eq!(empty_untracked_diff.new_size, Some(0));
}

#[test]
fn binary_extension_fallback_matches_known_binary_formats() {
    use crate::git::path_has_binary_extension;
    for path in [
        "a.docx",
        "A.DOCX",
        "assets/logo.png",
        "lib.dll",
        "archive.tar.gz",
    ] {
        assert!(
            path_has_binary_extension(path),
            "{path} 应判定为二进制扩展名"
        );
    }
    // svg 是文本格式，txt/md/rs 是普通文本，无扩展名不做兜底
    for path in ["icon.svg", "a.txt", "a.md", "a.rs", "noext"] {
        assert!(
            !path_has_binary_extension(path),
            "{path} 不应判定为二进制扩展名"
        );
    }
}

#[test]
fn diff_uses_three_context_lines() {
    let (dir, mut repo, service) = git_support::init_repo();
    let original = (1..=12)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    git_support::write_file(dir.path(), "file.txt", &original);
    git_support::commit_all(&repo, "initial");

    let modified = (1..=12)
        .map(|line| {
            if line == 8 {
                "line 8 changed\n".to_string()
            } else {
                format!("line {line}\n")
            }
        })
        .collect::<String>();
    git_support::write_file(dir.path(), "file.txt", &modified);
    service
        .stage_path(&mut repo, Path::new("file.txt"))
        .unwrap();

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("file.txt"),
            DiffScope::Staged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    let body = diff
        .lines
        .iter()
        .filter(|line| line.kind != DiffLineKind::Header)
        .map(|line| line.content.as_str())
        .collect::<Vec<_>>();

    assert!(body.iter().any(|line| line.contains("line 5")));
    assert!(body.iter().any(|line| line.contains("line 11")));
    assert!(!body.iter().any(|line| line.contains("line 4")));
    assert!(!body.iter().any(|line| line.contains("line 12")));
}

#[test]
fn diff_full_context_includes_entire_file() {
    let (dir, mut repo, service) = git_support::init_repo();
    let original = (1..=12)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    git_support::write_file(dir.path(), "file.txt", &original);
    git_support::commit_all(&repo, "initial");

    let modified = (1..=12)
        .map(|line| {
            if line == 8 {
                "line 8 changed\n".to_string()
            } else {
                format!("line {line}\n")
            }
        })
        .collect::<String>();
    git_support::write_file(dir.path(), "file.txt", &modified);
    service
        .stage_path(&mut repo, Path::new("file.txt"))
        .unwrap();

    // 全文上下文应包含远离改动的整段未改行（紧凑 3 行上下文会排除它们）。
    let diff = service
        .diff_for_path(
            &repo,
            Path::new("file.txt"),
            DiffScope::Staged,
            true,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    let body: Vec<&str> = diff
        .lines
        .iter()
        .filter(|line| line.kind != DiffLineKind::Header)
        .map(|line| line.content.as_str())
        .collect();

    // "line 01" 这种独占前缀的断言避免与 "line 1X" 子串混淆。
    assert!(body.iter().any(|line| *line == "line 1"));
    assert!(body.iter().any(|line| *line == "line 12"));
    // 改动行依旧按 Added/Removed 高亮。
    assert!(
        diff.lines
            .iter()
            .any(|line| { line.kind == DiffLineKind::Removed && line.content == "line 8" })
    );
    assert!(
        diff.lines
            .iter()
            .any(|line| { line.kind == DiffLineKind::Added && line.content == "line 8 changed" })
    );
}

#[test]
fn diff_full_context_rejects_oversized_file() {
    let (dir, mut repo, service) = git_support::init_repo();
    // 生成一个超过全文阈值的文件并提交，再做一处改动后暂存。
    let big = "a".repeat((FULL_FILE_MAX_BYTES + 1024) as usize) + "\n";
    git_support::write_file(dir.path(), "big.txt", &big);
    git_support::commit_all(&repo, "initial");
    let mut modified = big.clone();
    modified.push_str("tail change\n");
    git_support::write_file(dir.path(), "big.txt", &modified);
    service.stage_path(&mut repo, Path::new("big.txt")).unwrap();

    // 全文视图应被字节预检拦截。
    let err = service
        .diff_for_path(
            &repo,
            Path::new("big.txt"),
            DiffScope::Staged,
            true,
            DiffEncodingChoice::Auto,
        )
        .unwrap_err();
    assert!(err.to_string().contains(FULL_FILE_TOO_LARGE_MESSAGE));

    // 紧凑差异在该文件上仍可正常生成。
    let compact = service
        .diff_for_path(
            &repo,
            Path::new("big.txt"),
            DiffScope::Staged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(
        compact
            .lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Added && line.content.contains("tail change"))
    );
}

#[test]
fn diff_auto_detects_gb18030_text() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_bytes(dir.path(), "cn.txt", b"hello\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_bytes(dir.path(), "cn.txt", &[0xc4, 0xe3, 0xba, 0xc3, b'\n']);
    service.stage_path(&mut repo, Path::new("cn.txt")).unwrap();

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("cn.txt"),
            DiffScope::Staged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();

    assert_eq!(diff.encoding.requested, DiffEncodingChoice::Auto);
    assert_eq!(diff.encoding.resolved, DiffEncodingChoice::Gb18030);
    assert!(
        diff.lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Added && line.content.contains("你好"))
    );
}

#[test]
fn diff_auto_detection_uses_bounded_sample_for_large_diff() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_bytes(dir.path(), "large-cn.txt", b"seed\n");
    git_support::commit_all(&repo, "initial");
    let mut body = Vec::new();
    for _ in 0..(DIFF_ENCODING_SAMPLE_LIMIT / 4) {
        body.extend_from_slice(&[0xc4, 0xe3, 0xba, 0xc3, b'\n']);
    }
    body.extend_from_slice(&[0xc4, 0xe3, 0xba, 0xc3, b'\n']);
    git_support::write_bytes(dir.path(), "large-cn.txt", &body);
    service
        .stage_path(&mut repo, Path::new("large-cn.txt"))
        .unwrap();

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("large-cn.txt"),
            DiffScope::Staged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();

    assert_eq!(diff.encoding.resolved, DiffEncodingChoice::Gb18030);
    assert!(diff.lines.iter().any(|line| line.content.contains("你好")));
}

#[test]
fn diff_manual_big5_decodes_text() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_bytes(dir.path(), "big5.txt", b"hello\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_bytes(dir.path(), "big5.txt", &[0xa7, 0x41, 0xa6, 0x6e, b'\n']);
    service
        .stage_path(&mut repo, Path::new("big5.txt"))
        .unwrap();

    let utf8_diff = service
        .diff_for_path(
            &repo,
            Path::new("big5.txt"),
            DiffScope::Staged,
            false,
            DiffEncodingChoice::Utf8,
        )
        .unwrap();
    assert!(utf8_diff.encoding.lossy);

    let big5_diff = service
        .diff_for_path(
            &repo,
            Path::new("big5.txt"),
            DiffScope::Staged,
            false,
            DiffEncodingChoice::Big5,
        )
        .unwrap();

    assert_eq!(big5_diff.encoding.resolved, DiffEncodingChoice::Big5);
    assert!(
        big5_diff
            .lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Added && line.content.contains("你好"))
    );
}

#[test]
fn commit_history_pages_and_commit_diff() {
    let (dir, repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "root.txt", "root\n");
    let root_oid = git_support::commit_all(&repo, "root commit");
    git_support::write_file(dir.path(), "file.txt", "one\n");
    git_support::commit_all(&repo, "add file");
    git_support::write_file(dir.path(), "file.txt", "one\ntwo\n");
    git_support::commit_all(&repo, "modify file");

    let first_page = service
        .commit_history(&repo, HistoryScope::CurrentBranch, 0, 2)
        .unwrap();
    assert_eq!(first_page.len(), 2);
    assert_eq!(first_page[0].summary, "modify file");
    assert_eq!(first_page[1].summary, "add file");

    let second_page = service
        .commit_history(&repo, HistoryScope::CurrentBranch, 2, 2)
        .unwrap();
    assert_eq!(second_page.len(), 1);
    assert_eq!(second_page[0].summary, "root commit");
    assert_ne!(first_page[1].oid, second_page[0].oid);

    let files = service.commit_files(&repo, &first_page[0].oid).unwrap();
    assert!(
        files
            .iter()
            .any(|file| { file.path == "file.txt" && file.status == ChangeState::Modified })
    );
    let diff = service
        .commit_file_diff(
            &repo,
            &first_page[0].oid,
            Path::new("file.txt"),
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(diff.lines.iter().any(|line| {
        line.kind == DiffLineKind::Added
            && line.content.contains("two")
            && line.new_lineno == Some(2)
    }));

    let root_files = service.commit_files(&repo, &root_oid.to_string()).unwrap();
    assert!(
        root_files
            .iter()
            .any(|file| { file.path == "root.txt" && file.status == ChangeState::Added })
    );
    let root_diff = service
        .commit_file_diff(
            &repo,
            &root_oid.to_string(),
            Path::new("root.txt"),
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(
        root_diff
            .lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Added && line.content.contains("root"))
    );
}

#[test]
fn commit_history_scope_current_branch_excludes_other_branch_commits() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "base");
    service
        .create_branch(&mut repo, &BranchName::new("side"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("side"))
        .unwrap();
    git_support::write_file(dir.path(), "side.txt", "side\n");
    git_support::commit_all(&repo, "side only");
    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();

    let current = service
        .commit_history(&repo, HistoryScope::CurrentBranch, 0, 20)
        .unwrap();
    let all = service
        .commit_history(&repo, HistoryScope::AllRefs, 0, 20)
        .unwrap();

    assert!(!current.iter().any(|commit| commit.summary == "side only"));
    assert!(all.iter().any(|commit| commit.summary == "side only"));
}

#[test]
fn commit_history_with_refs_reuses_reference_cache_for_pagination() {
    let (dir, repo, service) = git_support::init_repo();
    for index in 0..5 {
        git_support::write_file(dir.path(), "file.txt", &format!("value {index}\n"));
        git_support::commit_all(&repo, &format!("commit {index}"));
    }
    let head_oid = repo.head().unwrap().target().unwrap();
    repo.tag_lightweight(
        "v-head",
        repo.find_commit(head_oid).unwrap().as_object(),
        false,
    )
    .unwrap();

    let (first_page, refs_cache) = service
        .commit_history_with_refs(&repo, HistoryScope::CurrentBranch, 0, 2, None)
        .unwrap();
    let (second_page, reused_cache) = service
        .commit_history_with_refs(&repo, HistoryScope::CurrentBranch, 2, 2, Some(&refs_cache))
        .unwrap();
    let baseline_second_page = service
        .commit_history(&repo, HistoryScope::CurrentBranch, 2, 2)
        .unwrap();

    assert_eq!(first_page.len(), 2);
    assert_eq!(second_page, baseline_second_page);
    assert_eq!(reused_cache.starts, refs_cache.starts);
    assert_eq!(reused_cache.refs_by_oid, refs_cache.refs_by_oid);
}

#[test]
fn commit_graph_lists_all_branch_reachable_commits_and_refs() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "root.txt", "root\n");
    let root_oid = git_support::commit_all(&repo, "root commit");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "feature.txt", "feature\n");
    let feature_oid = git_support::commit_all(&repo, "feature commit");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "main.txt", "main\n");
    let main_oid = git_support::commit_all(&repo, "main commit");

    repo.reference("refs/remotes/origin/feature", feature_oid, true, "test")
        .unwrap();
    let feature_commit = repo.find_commit(feature_oid).unwrap();
    repo.tag_lightweight("v-feature", feature_commit.as_object(), false)
        .unwrap();
    drop(feature_commit);

    let commits = service.commit_graph(&repo, 0, 20).unwrap();
    let summaries = commits
        .iter()
        .map(|commit| commit.summary.as_str())
        .collect::<Vec<_>>();
    assert!(summaries.contains(&"main commit"));
    assert!(summaries.contains(&"feature commit"));
    assert!(summaries.contains(&"root commit"));

    let feature = commits
        .iter()
        .find(|commit| commit.oid == feature_oid.to_string())
        .unwrap();
    assert!(feature.parents.contains(&root_oid.to_string()));
    assert!(feature.refs.iter().any(|reference| {
        reference.kind == CommitRefKind::LocalBranch && reference.name == "feature"
    }));
    assert!(feature.refs.iter().any(|reference| {
        reference.kind == CommitRefKind::RemoteBranch && reference.name == "origin/feature"
    }));
    assert!(feature.refs.iter().any(|reference| {
        reference.kind == CommitRefKind::Tag && reference.name == "v-feature"
    }));

    let main = commits
        .iter()
        .find(|commit| commit.oid == main_oid.to_string())
        .unwrap();
    assert!(
        main.refs
            .iter()
            .any(|reference| reference.kind == CommitRefKind::Head)
    );
}

#[test]
fn commit_graph_records_merge_parents() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "feature.txt", "feature\n");
    let feature_oid = git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "main.txt", "main\n");
    let main_oid = git_support::commit_all(&repo, "main");

    service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    let merge_oid = repo.head().unwrap().target().unwrap();

    let commits = service.commit_graph(&repo, 0, 20).unwrap();
    let merge = commits
        .iter()
        .find(|commit| commit.oid == merge_oid.to_string())
        .unwrap();
    assert_eq!(merge.parents.len(), 2);
    assert!(merge.parents.contains(&main_oid.to_string()));
    assert!(merge.parents.contains(&feature_oid.to_string()));
}

#[test]
fn commit_graph_paginates_without_duplicates() {
    let (dir, repo, service) = git_support::init_repo();
    for index in 0..5 {
        git_support::write_file(dir.path(), "file.txt", &format!("{index}\n"));
        git_support::commit_all(&repo, &format!("commit {index}"));
    }

    let first_page = service.commit_graph(&repo, 0, 3).unwrap();
    let second_page = service.commit_graph(&repo, 3, 3).unwrap();
    assert_eq!(first_page.len(), 3);
    assert_eq!(second_page.len(), 2);
    let first_oids = first_page
        .iter()
        .map(|commit| commit.oid.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    for commit in second_page {
        assert!(!first_oids.contains(commit.oid.as_str()));
    }
}

#[test]
fn commit_graph_empty_repo_returns_empty() {
    let (_dir, repo, service) = git_support::init_repo();
    let commits = service.commit_graph(&repo, 0, 20).unwrap();
    assert!(commits.is_empty());
}

#[test]
fn reset_to_commit_soft_keeps_changes_staged() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    let first_oid = git_support::commit_all(&repo, "one");
    git_support::write_file(dir.path(), "file.txt", "two\n");
    git_support::commit_all(&repo, "two");

    service
        .reset_to_commit(&mut repo, &first_oid.to_string(), ResetMode::Soft)
        .unwrap();

    assert_eq!(repo.head().unwrap().target(), Some(first_oid));
    let changes = service.status_full(&repo).unwrap();
    let file = changes
        .iter()
        .find(|change| change.path == "file.txt")
        .unwrap();
    assert_eq!(file.staged, Some(ChangeState::Modified));
    assert_eq!(file.unstaged, None);
}

#[test]
fn reset_to_commit_mixed_keeps_changes_unstaged() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    let first_oid = git_support::commit_all(&repo, "one");
    git_support::write_file(dir.path(), "file.txt", "two\n");
    git_support::commit_all(&repo, "two");

    service
        .reset_to_commit(&mut repo, &first_oid.to_string(), ResetMode::Mixed)
        .unwrap();

    assert_eq!(repo.head().unwrap().target(), Some(first_oid));
    let changes = service.status_full(&repo).unwrap();
    let file = changes
        .iter()
        .find(|change| change.path == "file.txt")
        .unwrap();
    assert_eq!(file.staged, None);
    assert_eq!(file.unstaged, Some(ChangeState::Modified));
}

#[test]
fn reset_to_commit_hard_updates_head_and_worktree() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    let first_oid = git_support::commit_all(&repo, "one");
    git_support::write_file(dir.path(), "file.txt", "two\n");
    git_support::commit_all(&repo, "two");

    service
        .reset_to_commit(&mut repo, &first_oid.to_string(), ResetMode::Hard)
        .unwrap();

    assert_eq!(repo.head().unwrap().target(), Some(first_oid));
    assert_eq!(
        fs::read_to_string(dir.path().join("file.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "one\n"
    );
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn reset_to_commit_rejects_detached_head() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    let first_oid = git_support::commit_all(&repo, "one");
    repo.set_head_detached(first_oid).unwrap();

    let error = service
        .reset_to_commit(&mut repo, &first_oid.to_string(), ResetMode::Mixed)
        .unwrap_err()
        .to_string();
    assert!(error.contains("detached HEAD"));
}

#[test]
fn uncommit_to_staged_soft_resets_head_commit() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    let first_oid = git_support::commit_all(&repo, "one");
    git_support::write_file(dir.path(), "file.txt", "two\n");
    let second_oid = git_support::commit_all(&repo, "two");

    service
        .uncommit_to_staged(&mut repo, &second_oid.to_string())
        .unwrap();

    assert_eq!(repo.head().unwrap().target(), Some(first_oid));
    let changes = service.status_full(&repo).unwrap();
    let file = changes
        .iter()
        .find(|change| change.path == "file.txt")
        .unwrap();
    assert_eq!(file.staged, Some(ChangeState::Modified));
    assert_eq!(file.unstaged, None);
    git_support::assert_file_text(dir.path(), "file.txt", "two\n");
}

#[test]
fn uncommit_to_staged_rejects_non_head_commit() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    let first_oid = git_support::commit_all(&repo, "one");
    git_support::write_file(dir.path(), "file.txt", "two\n");
    let second_oid = git_support::commit_all(&repo, "two");

    let error = service
        .uncommit_to_staged(&mut repo, &first_oid.to_string())
        .unwrap_err()
        .to_string();

    assert!(error.contains("只能将当前最新提交还原到暂存区"));
    assert_eq!(repo.head().unwrap().target(), Some(second_oid));
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn uncommit_to_staged_rejects_initial_commit() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    let first_oid = git_support::commit_all(&repo, "one");

    let error = service
        .uncommit_to_staged(&mut repo, &first_oid.to_string())
        .unwrap_err()
        .to_string();

    assert!(error.contains("初始提交暂不支持还原到暂存区"));
    assert_eq!(repo.head().unwrap().target(), Some(first_oid));
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn uncommit_to_staged_rejects_merge_commit() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "shared.txt", "base\n");
    git_support::commit_all(&repo, "base");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "feature.txt", "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "main.txt", "main\n");
    git_support::commit_all(&repo, "main");

    service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    let merge_oid = repo.head().unwrap().target().unwrap();

    let error = service
        .uncommit_to_staged(&mut repo, &merge_oid.to_string())
        .unwrap_err()
        .to_string();

    assert!(error.contains("合并提交暂不支持还原到暂存区"));
    assert_eq!(repo.head().unwrap().target(), Some(merge_oid));
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn revert_commit_creates_new_commit_and_restores_content() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    git_support::commit_all(&repo, "one");
    git_support::write_file(dir.path(), "file.txt", "two\n");
    let second_oid = git_support::commit_all(&repo, "two");

    service
        .revert_commit(&mut repo, &second_oid.to_string())
        .unwrap();

    let head = repo.head().unwrap().peel_to_commit().unwrap();
    assert_ne!(head.id(), second_oid);
    assert!(head.summary().unwrap().unwrap().contains("Revert"));
    assert_eq!(
        fs::read_to_string(dir.path().join("file.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "one\n"
    );
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn revert_commit_rejects_dirty_worktree() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    git_support::commit_all(&repo, "one");
    git_support::write_file(dir.path(), "file.txt", "two\n");
    let second_oid = git_support::commit_all(&repo, "two");
    git_support::write_file(dir.path(), "scratch.txt", "dirty\n");

    let error = service
        .revert_commit(&mut repo, &second_oid.to_string())
        .unwrap_err()
        .to_string();
    assert!(error.contains("工作区修改"));
}

#[test]
fn revert_commit_rejects_merge_commit() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "feature.txt", "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "main.txt", "main\n");
    git_support::commit_all(&repo, "main");

    service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    let merge_oid = repo.head().unwrap().target().unwrap();

    let error = service
        .revert_commit(&mut repo, &merge_oid.to_string())
        .unwrap_err()
        .to_string();
    assert!(error.contains("合并提交"));
}

#[test]
fn revert_merge_commit_with_first_parent_creates_revert_commit() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "feature.txt", "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "main.txt", "main\n");
    git_support::commit_all(&repo, "main");

    service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    let merge_oid = repo.head().unwrap().target().unwrap();

    let snapshot = service
        .revert_merge_commit(&mut repo, &merge_oid.to_string())
        .unwrap();

    let head = repo.head().unwrap().peel_to_commit().unwrap();
    assert_ne!(head.id(), merge_oid);
    assert!(head.summary().unwrap().unwrap().contains("Revert"));
    assert!(!dir.path().join("feature.txt").exists());
    git_support::assert_file_text(dir.path(), "main.txt", "main\n");
    assert!(snapshot.conflicts.is_empty());
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn revert_merge_commit_rejects_non_merge_commit() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    let oid = git_support::commit_all(&repo, "one");

    let error = service
        .revert_merge_commit(&mut repo, &oid.to_string())
        .unwrap_err()
        .to_string();

    assert!(error.contains("不是合并提交"));
    assert_eq!(repo.head().unwrap().target(), Some(oid));
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn revert_merge_commit_rejects_dirty_worktree() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "feature.txt", "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "main.txt", "main\n");
    git_support::commit_all(&repo, "main");
    service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    let merge_oid = repo.head().unwrap().target().unwrap();
    git_support::write_file(dir.path(), "scratch.txt", "dirty\n");

    let error = service
        .revert_merge_commit(&mut repo, &merge_oid.to_string())
        .unwrap_err()
        .to_string();

    assert!(error.contains("工作区修改"));
    assert_eq!(repo.head().unwrap().target(), Some(merge_oid));
}

#[test]
fn revert_merge_commit_reports_conflicts() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "main.txt", "main\n");
    git_support::commit_all(&repo, "main");
    service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    let merge_oid = repo.head().unwrap().target().unwrap();

    git_support::write_file(dir.path(), "same.txt", "main after merge\n");
    git_support::commit_all(&repo, "main after merge");

    let err = service
        .revert_merge_commit(&mut repo, &merge_oid.to_string())
        .unwrap_err();

    match err {
        GitError::Conflicts(paths) => assert_eq!(paths, vec!["same.txt"]),
        other => panic!("unexpected error: {other:?}"),
    }
    let snapshot = service.snapshot_after_operation(&mut repo).unwrap();
    assert_eq!(snapshot.conflicts, vec!["same.txt"]);
}

#[test]
fn merge_commit_files_use_first_parent_diff() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "feature.txt", "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "main.txt", "main\n");
    git_support::commit_all(&repo, "main");

    let snapshot = service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    assert!(!snapshot.merge_in_progress);
    assert_eq!(snapshot.head.as_deref(), Some("main"));

    let merge_oid = repo.head().unwrap().target().unwrap().to_string();
    let commit = repo
        .find_commit(git2::Oid::from_str(&merge_oid).unwrap())
        .unwrap();
    assert_eq!(commit.parent_count(), 2);

    let files = service.commit_files(&repo, &merge_oid).unwrap();
    assert!(
        files
            .iter()
            .any(|file| { file.path == "feature.txt" && file.status == ChangeState::Added })
    );
    assert!(!files.iter().any(|file| file.path == "main.txt"));
}

#[test]
fn snapshot_lists_tags_and_stashes() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    git_support::commit_all(&repo, "initial");

    let head = repo.head().unwrap().peel_to_commit().unwrap();
    repo.tag_lightweight("v1.0.0", head.as_object(), false)
        .unwrap();
    drop(head);

    git_support::write_file(dir.path(), "scratch.txt", "stash me\n");
    let signature = signature(&repo).unwrap();
    repo.stash_save(
        &signature,
        "work in progress",
        Some(git2::StashFlags::INCLUDE_UNTRACKED),
    )
    .unwrap();

    let snapshot = service.snapshot(&mut repo).unwrap();
    assert!(snapshot.tags.iter().any(|tag| tag.name == "v1.0.0"));
    assert_eq!(snapshot.stashes.len(), 1);
    assert_eq!(snapshot.stashes[0].index, 0);
    assert!(snapshot.stashes[0].message.contains("work in progress"));
}

#[test]
fn checkout_tag_detaches_head_and_updates_worktree() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "one\n");
    git_support::commit_all(&repo, "one");
    let first = repo.head().unwrap().peel_to_commit().unwrap();
    repo.tag_lightweight("v1", first.as_object(), false)
        .unwrap();
    drop(first);

    git_support::write_file(dir.path(), "file.txt", "two\n");
    git_support::commit_all(&repo, "two");

    service
        .checkout_tag(&mut repo, &TagName::new("v1"))
        .unwrap();

    assert!(repo.head_detached().unwrap());
    assert_eq!(
        fs::read_to_string(dir.path().join("file.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "one\n"
    );
}

#[test]
fn stash_apply_keeps_entry_and_pop_removes_it() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    git_support::write_file(dir.path(), "file.txt", "applied\n");
    let sig = signature(&repo).unwrap();
    repo.stash_save(&sig, "change file", None).unwrap();
    assert_eq!(service.stashes(&mut repo).unwrap().len(), 1);

    service.apply_stash(&mut repo, 0).unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join("file.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "applied\n"
    );
    assert_eq!(service.stashes(&mut repo).unwrap().len(), 1);

    let (pop_dir, mut pop_repo, pop_service) = git_support::init_repo();
    git_support::write_file(pop_dir.path(), "file.txt", "base\n");
    git_support::commit_all(&pop_repo, "initial");
    git_support::write_file(pop_dir.path(), "file.txt", "popped\n");
    let sig = signature(&pop_repo).unwrap();
    pop_repo.stash_save(&sig, "pop file", None).unwrap();

    pop_service.pop_stash(&mut pop_repo, 0).unwrap();
    assert_eq!(
        fs::read_to_string(pop_dir.path().join("file.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "popped\n"
    );
    assert!(pop_service.stashes(&mut pop_repo).unwrap().is_empty());
}

#[cfg(windows)]
#[test]
fn apply_stash_keeps_vscode_locked_directory_and_applies_deletion() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "opened-in-vscode/tracked.txt", "tracked\n");
    git_support::commit_all(&repo, "initial");
    fs::remove_file(dir.path().join("opened-in-vscode/tracked.txt")).unwrap();
    service
        .save_stash(&mut repo, "delete tracked file", false, false)
        .unwrap();

    let opened_directory = dir.path().join("opened-in-vscode");
    let directory_handle = lock_directory_without_delete_share(&opened_directory);
    let apply_result = service.apply_stash(&mut repo, 0);
    unsafe {
        CloseHandle(directory_handle);
    }

    let snapshot = apply_result.unwrap();
    assert!(!opened_directory.join("tracked.txt").exists());
    assert!(opened_directory.exists());
    assert!(opened_directory.read_dir().unwrap().next().is_none());
    assert_eq!(snapshot.stashes.len(), 1);
}

#[cfg(windows)]
#[test]
fn save_stash_keeps_vscode_locked_directory_and_cleans_worktree() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "README.md", "base\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "opened-in-vscode/staged.txt", "staged\n");
    let mut index = repo.index().unwrap();
    index
        .add_path(Path::new("opened-in-vscode/staged.txt"))
        .unwrap();
    index.write().unwrap();
    drop(index);

    let opened_directory = dir.path().join("opened-in-vscode");
    let directory_handle = lock_directory_without_delete_share(&opened_directory);
    let stash_result = service.save_stash(&mut repo, "locked directory", false, false);
    unsafe {
        CloseHandle(directory_handle);
    }

    let snapshot = stash_result.unwrap();
    assert!(!opened_directory.join("staged.txt").exists());
    assert!(opened_directory.exists());
    assert!(opened_directory.read_dir().unwrap().next().is_none());
    assert!(snapshot.changes.is_empty());
    assert_eq!(snapshot.stashes.len(), 1);
}

#[test]
fn save_stash_stashes_tracked_changes_and_lists_diff_files() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    git_support::write_file(dir.path(), "file.txt", "changed\n");
    let snapshot = service
        .save_stash(&mut repo, "tracked work", false, false)
        .unwrap();

    assert!(snapshot.changes.is_empty());
    git_support::assert_file_text(dir.path(), "file.txt", "base\n");
    assert_eq!(snapshot.stashes.len(), 1);
    assert!(snapshot.stashes[0].message.contains("tracked work"));

    let files = service
        .stash_files(&repo, &snapshot.stashes[0].oid)
        .unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, "file.txt");
    assert_eq!(files[0].status, ChangeState::Modified);

    let diff = service
        .stash_file_diff(
            &repo,
            &snapshot.stashes[0].oid,
            Path::new("file.txt"),
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(
        diff.lines
            .iter()
            .any(|line| line.content.contains("changed"))
    );
}

#[test]
fn save_stash_include_untracked_records_untracked_files() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "new.txt", "new\n");

    let err = service
        .save_stash(&mut repo, "skip untracked", false, false)
        .unwrap_err();
    assert!(err.to_string().contains("包含未跟踪文件"));
    assert!(dir.path().join("new.txt").exists());

    let snapshot = service
        .save_stash(&mut repo, "with untracked", true, false)
        .unwrap();
    assert!(!dir.path().join("new.txt").exists());
    let files = service
        .stash_files(&repo, &snapshot.stashes[0].oid)
        .unwrap();
    assert!(
        files
            .iter()
            .any(|file| file.path == "new.txt" && file.status == ChangeState::Untracked)
    );

    let diff = service
        .stash_file_diff(
            &repo,
            &snapshot.stashes[0].oid,
            Path::new("new.txt"),
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(diff.lines.iter().any(|line| line.content.contains("new")));
}

#[test]
fn save_stash_keep_index_preserves_staged_content() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "file.txt", "staged\n");
    service
        .stage_path(&mut repo, Path::new("file.txt"))
        .unwrap();
    git_support::write_file(dir.path(), "file.txt", "worktree\n");

    service
        .save_stash(&mut repo, "keep staged", false, true)
        .unwrap();

    git_support::assert_file_text(dir.path(), "file.txt", "staged\n");
    let changes = service.status_full(&repo).unwrap();
    let change = changes
        .iter()
        .find(|change| change.path == "file.txt")
        .unwrap();
    assert_eq!(change.staged, Some(ChangeState::Modified));
    assert_eq!(change.unstaged, None);
}

#[test]
fn drop_stash_removes_entry() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "file.txt", "changed\n");

    service
        .save_stash(&mut repo, "to drop", false, false)
        .unwrap();
    assert_eq!(service.stashes(&mut repo).unwrap().len(), 1);

    let snapshot = service.drop_stash(&mut repo, 0).unwrap();
    assert!(snapshot.stashes.is_empty());
    assert!(service.stashes(&mut repo).unwrap().is_empty());
}

// ── 切换分支自动携带未提交修改 ──

#[test]
fn checkout_branch_checked_blocks_and_keeps_worktree() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("other", &head_commit, false).unwrap();
    drop(head_commit);
    service
        .checkout_branch(&mut repo, &BranchName::new("other".to_string()))
        .unwrap();
    git_support::write_file(dir.path(), "file.txt", "target\n");
    git_support::commit_all(&repo, "other change");
    service
        .checkout_branch(&mut repo, &BranchName::new("main".to_string()))
        .unwrap();
    git_support::write_file(dir.path(), "file.txt", "local\n");

    let attempt = service
        .checkout_branch_checked(&mut repo, &BranchName::new("other".to_string()))
        .unwrap();
    assert!(matches!(attempt, CheckoutAttempt::BlockedByLocalChanges));

    // 被阻止时工作区与 HEAD 均未改动，修改不丢失，也不产生贮藏。
    git_support::assert_file_text(dir.path(), "file.txt", "local\n");
    assert_eq!(repo.head().unwrap().shorthand().unwrap(), "main");
    assert!(service.stashes(&mut repo).unwrap().is_empty());
}

#[test]
fn checkout_branch_carrying_changes_restores_edits_and_conflicts() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "keep.txt", "keep base\n");
    git_support::write_file(dir.path(), "clash.txt", "clash base\n");
    git_support::commit_all(&repo, "initial");

    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("other", &head_commit, false).unwrap();
    drop(head_commit);
    service
        .checkout_branch(&mut repo, &BranchName::new("other".to_string()))
        .unwrap();
    git_support::write_file(dir.path(), "clash.txt", "target\n");
    git_support::commit_all(&repo, "other change");
    service
        .checkout_branch(&mut repo, &BranchName::new("main".to_string()))
        .unwrap();

    // keep.txt 目标分支未动（可无缝恢复）；clash.txt 目标分支也改（恢复必然冲突）。
    git_support::write_file(dir.path(), "keep.txt", "keep local\n");
    git_support::write_file(dir.path(), "clash.txt", "clash local\n");

    let attempt = service
        .checkout_branch_checked(&mut repo, &BranchName::new("other".to_string()))
        .unwrap();
    assert!(matches!(attempt, CheckoutAttempt::BlockedByLocalChanges));

    let outcome = service
        .checkout_branch_carrying_changes(&mut repo, &BranchName::new("other".to_string()), true)
        .unwrap();

    // 切换成功，无冲突的修改跟随到新分支。
    assert_eq!(repo.head().unwrap().shorthand().unwrap(), "other");
    git_support::assert_file_text(dir.path(), "keep.txt", "keep local\n");
    // 冲突文件留下冲突标记；原修改保留在贮藏，并带有明确提示。
    let clash = fs::read_to_string(dir.path().join("clash.txt")).unwrap();
    assert!(clash.contains("<<<<<<<"));
    assert_eq!(service.stashes(&mut repo).unwrap().len(), 1);
    assert!(outcome.notice.is_some());
    assert!(!outcome.snapshot.conflicts.is_empty());
}

#[test]
fn checkout_branch_carrying_changes_round_trips_staged_index() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "staged.txt", "base\n");
    git_support::write_file(dir.path(), "clash.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("other", &head_commit, false).unwrap();
    drop(head_commit);
    service
        .checkout_branch(&mut repo, &BranchName::new("other".to_string()))
        .unwrap();
    git_support::write_file(dir.path(), "clash.txt", "target\n");
    git_support::commit_all(&repo, "other change");
    service
        .checkout_branch(&mut repo, &BranchName::new("main".to_string()))
        .unwrap();

    // staged.txt 的修改进入暂存区；clash.txt 制造切换冲突以触发携带流程。
    git_support::write_file(dir.path(), "staged.txt", "staged local\n");
    {
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("staged.txt")).unwrap();
        index.write().unwrap();
    }
    git_support::write_file(dir.path(), "clash.txt", "clash local\n");

    let outcome = service
        .checkout_branch_carrying_changes(&mut repo, &BranchName::new("other".to_string()), true)
        .unwrap();

    assert_eq!(repo.head().unwrap().shorthand().unwrap(), "other");
    git_support::assert_file_text(dir.path(), "staged.txt", "staged local\n");
    // reinstantiate_index 生效：暂存区划分被还原，已暂存内容不会掉成未暂存。
    let staged_change = outcome
        .snapshot
        .changes
        .iter()
        .find(|change| change.path == "staged.txt")
        .expect("staged.txt 应仍在变更列表中");
    assert!(staged_change.staged.is_some());
}

#[test]
fn checkout_branch_carrying_changes_moves_untracked_file() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("other", &head_commit, false).unwrap();
    drop(head_commit);
    service
        .checkout_branch(&mut repo, &BranchName::new("other".to_string()))
        .unwrap();
    // 目标分支把 new.txt 纳入管理，内容与本地未跟踪文件不同。
    git_support::write_file(dir.path(), "new.txt", "tracked in other\n");
    git_support::commit_all(&repo, "add new.txt");
    service
        .checkout_branch(&mut repo, &BranchName::new("main".to_string()))
        .unwrap();

    git_support::write_file(dir.path(), "new.txt", "untracked local\n");

    let attempt = service
        .checkout_branch_checked(&mut repo, &BranchName::new("other".to_string()))
        .unwrap();
    assert!(matches!(attempt, CheckoutAttempt::BlockedByLocalChanges));

    let outcome = service
        .checkout_branch_carrying_changes(&mut repo, &BranchName::new("other".to_string()), true)
        .unwrap();

    // 切换成功；未跟踪内容不丢失：目标分支有同名文件时，libgit2 的恢复会
    // 写入冲突标记（与手动「应用贮藏」行为一致），双方内容都在。
    assert_eq!(repo.head().unwrap().shorthand().unwrap(), "other");
    let new_file = fs::read_to_string(dir.path().join("new.txt")).unwrap();
    assert!(new_file.contains("untracked local"));
    assert!(new_file.contains("tracked in other"));
    // 该型冲突无索引阶段，靠工作区标记识别：纳入冲突列表（UI 进入冲突
    // 工作台）并保留贮藏条目兜底。
    assert_eq!(outcome.snapshot.conflicts, vec!["new.txt".to_string()]);
    assert_eq!(service.snapshot(&mut repo).unwrap().conflicts, vec!["new.txt"]);
    assert_eq!(service.stashes(&mut repo).unwrap().len(), 1);
    assert!(outcome.notice.is_some());
    let view = service
        .conflict_file_view(&repo, Path::new("new.txt"))
        .unwrap();
    assert_eq!(view.kind, crate::ConflictFileKind::WorktreeOnly);
    assert!(view.fallback_reason.is_some());
    git_support::write_file(dir.path(), "new.txt", "resolved content\n");
    assert!(service.snapshot(&mut repo).unwrap().conflicts.is_empty());
}

#[test]
fn checkout_branch_carrying_changes_without_auto_apply_keeps_stash() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "keep.txt", "keep base
");
    git_support::write_file(dir.path(), "clash.txt", "clash base
");
    git_support::commit_all(&repo, "initial");

    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("other", &head_commit, false).unwrap();
    drop(head_commit);
    service
        .checkout_branch(&mut repo, &BranchName::new("other".to_string()))
        .unwrap();
    git_support::write_file(dir.path(), "clash.txt", "target
");
    git_support::commit_all(&repo, "other change");
    service
        .checkout_branch(&mut repo, &BranchName::new("main".to_string()))
        .unwrap();
    git_support::write_file(dir.path(), "keep.txt", "keep local
");
    git_support::write_file(dir.path(), "clash.txt", "clash local
");

    let outcome = service
        .checkout_branch_carrying_changes(
            &mut repo,
            &BranchName::new("other".to_string()),
            false,
        )
        .unwrap();

    // 切换成功但不自动恢复：工作区是目标分支的干净内容，没有冲突标记，
    // 未提交修改整体留在贮藏列表第一条。
    assert_eq!(repo.head().unwrap().shorthand().unwrap(), "other");
    git_support::assert_file_text(dir.path(), "keep.txt", "keep base
");
    git_support::assert_file_text(dir.path(), "clash.txt", "target
");
    assert!(outcome.snapshot.conflicts.is_empty());
    assert_eq!(service.stashes(&mut repo).unwrap().len(), 1);
    assert!(outcome.notice.is_some());
}

#[test]
fn pop_stash_keeps_entry_and_reports_conflict_when_restore_conflicts() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base
");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "file.txt", "stashed
");
    let sig = signature(&repo).unwrap();
    repo.stash_save(&sig, "s", None).unwrap();
    git_support::write_file(dir.path(), "file.txt", "target
");
    git_support::commit_all(&repo, "target change");

    let snapshot = service.pop_stash(&mut repo, 0).unwrap();

    // 冲突时保留贮藏条目（git 命令行语义），且冲突进入快照让 UI 打开冲突
    // 工作台；工作区留下冲突标记。
    assert_eq!(snapshot.conflicts, vec!["file.txt".to_string()]);
    assert_eq!(service.stashes(&mut repo).unwrap().len(), 1);
    let file = fs::read_to_string(dir.path().join("file.txt")).unwrap();
    assert!(file.contains("<<<<<<<"));
}

#[test]
fn pop_stash_does_not_treat_existing_markers_as_a_new_conflict() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "base.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    let content = "<<<<<<< example\nours\n=======\ntheirs\n>>>>>>> example\n";
    git_support::write_file(dir.path(), "sample.txt", content);
    service.save_stash(&mut repo, "sample", true, false).unwrap();

    let snapshot = service.pop_stash(&mut repo, 0).unwrap();

    assert!(snapshot.conflicts.is_empty());
    assert!(service.stashes(&mut repo).unwrap().is_empty());
    git_support::assert_file_text(dir.path(), "sample.txt", content);
}

#[test]
fn checkout_branch_checked_blocks_when_target_lacks_locally_modified_file() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "other.txt", "base
");
    git_support::commit_all(&repo, "initial");

    let head_commit = repo.head().unwrap().peel_to_commit().unwrap();
    repo.branch("other", &head_commit, false).unwrap();
    drop(head_commit);
    service
        .checkout_branch(&mut repo, &BranchName::new("other".to_string()))
        .unwrap();
    // other 分支引入 file.txt；main 上没有该文件。
    git_support::write_file(dir.path(), "file.txt", "in other
");
    git_support::commit_all(&repo, "add file.txt");
    // 在 other 上本地修改 file.txt 后尝试切回 main：目标分支没有该文件，
    // 切换意味着删除它，与命令行 git 一样属于会丢修改的操作。
    git_support::write_file(dir.path(), "file.txt", "local edit
");

    let attempt = service
        .checkout_branch_checked(&mut repo, &BranchName::new("main".to_string()))
        .unwrap();
    assert!(matches!(attempt, CheckoutAttempt::BlockedByLocalChanges));
    git_support::assert_file_text(dir.path(), "file.txt", "local edit
");

    // 确认携带后：修改跟随到目标分支（该分支没有此文件，恢复后为未跟踪）。
    let outcome = service
        .checkout_branch_carrying_changes(
            &mut repo,
            &BranchName::new("main".to_string()),
            true,
        )
        .unwrap();
    // 切换成功且修改跟随到目标分支：该分支没有此文件，恢复后为未跟踪状态；
    // 「贮藏新增、目标分支没有」型冲突被自动落定，不误报、不留贮藏。
    assert_eq!(repo.head().unwrap().shorthand().unwrap(), "main");
    git_support::assert_file_text(dir.path(), "file.txt", "local edit
");
    assert!(outcome.snapshot.conflicts.is_empty());
    // 操作快照走 status_fast，不含未跟踪文件；完整状态应保留原未暂存属性。
    assert!(service.status_full(&repo).unwrap().iter().any(|change| {
        change.path == "file.txt"
            && change.staged.is_none()
            && change.unstaged == Some(ChangeState::Untracked)
    }));
    assert!(outcome.notice.is_none());
    assert!(service.stashes(&mut repo).unwrap().is_empty());
}

#[test]
fn checkout_branch_checked_propagates_non_conflict_errors() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base\n");
    git_support::commit_all(&repo, "initial");
    git_support::write_file(dir.path(), "file.txt", "local\n");

    let result = service.checkout_branch_checked(&mut repo, &BranchName::new("missing".to_string()));
    assert!(result.is_err());

    // 非冲突错误不触发携带流程，工作区与贮藏均未动。
    git_support::assert_file_text(dir.path(), "file.txt", "local\n");
    assert!(service.stashes(&mut repo).unwrap().is_empty());
}

#[test]
fn checkout_tag_carrying_changes_detaches_and_restores() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "file.txt", "base\n");
    let c1 = git_support::commit_all(&repo, "c1");
    git_support::write_file(dir.path(), "file.txt", "tagged\n");
    let c2 = git_support::commit_all(&repo, "c2");
    repo.tag_lightweight("v1", &repo.find_object(c2, None).unwrap(), false)
        .unwrap();
    // 回到 c1 所在分支，制造本地修改后检出标签。
    repo.branch("at-c1", &repo.find_commit(c1).unwrap(), false).unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("at-c1".to_string()))
        .unwrap();
    git_support::write_file(dir.path(), "file.txt", "local\n");

    let attempt = service
        .checkout_tag_checked(&mut repo, &TagName::new("v1".to_string()))
        .unwrap();
    assert!(matches!(attempt, CheckoutAttempt::BlockedByLocalChanges));

    let outcome = service
        .checkout_tag_carrying_changes(&mut repo, &TagName::new("v1".to_string()), true)
        .unwrap();

    assert!(repo.head_detached().unwrap());
    assert_eq!(service.stashes(&mut repo).unwrap().len(), 1);
    assert!(outcome.notice.is_some());
    let file = fs::read_to_string(dir.path().join("file.txt")).unwrap();
    assert!(file.contains("<<<<<<<"));
}

/// 构造开发者 A/B 分叉场景：裸远端含 main（seed 提交）；
/// A 已克隆、提交 a.txt 并推送；B（返回的工作仓库）已本地提交 b.txt 但未拉取/推送。
fn diverged_dev_pair() -> (TempDir, TempDir, Repository, GitService) {
    let (remote_dir, service) = create_bare_remote_with_seed("README.md", "seed\n");

    let clone_to = |parent: &TempDir, name: &str| -> Repository {
        let path = parent.path().join(name);
        service
            .clone_repo(
                &git_support::path_url(remote_dir.path()),
                &RepoPath::new(&path),
            )
            .unwrap();
        let repo = Repository::open(&path).unwrap();
        git_support::configure_user(&repo);
        repo
    };

    // 开发者 B：克隆到与远端同步的基线，随后本地提交。
    let b_dir = TempDir::new().unwrap();
    let b_repo = clone_to(&b_dir, "b");
    git_support::write_file(b_repo.workdir().unwrap(), "b.txt", "from B\n");
    git_support::commit_all(&b_repo, "B 的提交");

    // 开发者 A：克隆、提交并推送（B 未拉取）。
    let a_dir = TempDir::new().unwrap();
    let mut a_repo = clone_to(&a_dir, "a");
    git_support::write_file(a_repo.workdir().unwrap(), "a.txt", "from A\n");
    git_support::commit_all(&a_repo, "A 的提交");
    service
        .push(&mut a_repo, &RemoteName::new("origin"))
        .unwrap();

    (remote_dir, b_dir, b_repo, service)
}

// 推送被远端按引用拒绝（non-fast-forward）必须显式报错并引导拉取；
// 修复前 push_update_reference 未注册，此场景静默返回 Ok。
#[test]
fn push_rejected_by_remote_surfaces_non_fast_forward_error() {
    let (_remote_dir, _b_dir, mut b_repo, service) = diverged_dev_pair();

    let error = service
        .push(&mut b_repo, &RemoteName::new("origin"))
        .unwrap_err()
        .to_string();

    assert!(
        error.contains("non-fast-forward"),
        "应包含 non-fast-forward 原因，实际：{error}"
    );
    assert!(error.contains("请先拉取"), "应包含拉取引导，实际：{error}");
}

// B 的完整恢复路径：拉取的非快进干净合并自动提交双父提交（不留待确认会话，
// 用户不会再看到"完成合并/中止合并"界面），随后推送成功。
#[test]
fn pull_clean_merge_auto_commits_and_push_succeeds() {
    let (_remote_dir, b_dir, mut b_repo, service) = diverged_dev_pair();

    let snapshot = service
        .pull(&mut b_repo, &RemoteName::new("origin"))
        .unwrap();

    assert!(!snapshot.merge_in_progress, "干净合并不应留下合并会话");
    assert!(snapshot.conflicts.is_empty());
    let parent_count = b_repo
        .head()
        .unwrap()
        .peel_to_commit()
        .unwrap()
        .parent_count();
    assert_eq!(parent_count, 2, "拉取的干净合并应自动提交双父提交");
    // 双方改动都进入工作区。
    git_support::assert_file_text(b_dir.path(), "b/a.txt", "from A\n");
    git_support::assert_file_text(b_dir.path(), "b/b.txt", "from B\n");

    service
        .push(&mut b_repo, &RemoteName::new("origin"))
        .unwrap();
}

// commit_history 返回完整提交信息与作者/提交者签名（提交详情区数据来源）。
#[test]
fn commit_history_returns_full_message_and_signature_details() {
    let (dir, repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "a.txt", "a\n");
    git_support::commit_all(&repo, "feat: 示例标题\n\n多行正文第一行\n多行正文第二行");

    let commits = service
        .commit_history(&repo, HistoryScope::CurrentBranch, 0, 1)
        .unwrap();

    let commit = &commits[0];
    assert_eq!(commit.summary, "feat: 示例标题");
    assert_eq!(
        commit.message,
        "feat: 示例标题\n\n多行正文第一行\n多行正文第二行"
    );
    assert_eq!(commit.author, "Test User");
    assert_eq!(commit.author_email.as_deref(), Some("test@example.invalid"));
    assert_eq!(commit.committer, "Test User");
    assert_eq!(
        commit.committer_email.as_deref(),
        Some("test@example.invalid")
    );
}

// ── amend（修补最后一次提交）──────────────────────────────────────

fn commit_with_author(repo: &Repository, message: &str, author: &git2::Signature<'_>) -> Oid {
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"].iter(), git2::IndexAddOption::DEFAULT, None)
        .unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let committer = repo.signature().unwrap();
    // 容错未出生 HEAD（初始提交）。
    let parent_commits = repo
        .head()
        .ok()
        .and_then(|head| head.peel_to_commit().ok())
        .map(|commit| vec![commit])
        .unwrap_or_default();
    let parents = parent_commits.iter().collect::<Vec<_>>();
    repo.commit(Some("HEAD"), author, &committer, message, &tree, &parents)
        .unwrap()
}

#[test]
fn amend_updates_message_keeps_tree_parents_and_author() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(
        dir.path(),
        "a.txt",
        "v1
",
    );
    let original_author = git2::Signature::new(
        "原作者",
        "author@example.invalid",
        &git2::Time::new(1600000000, 480),
    )
    .unwrap();
    commit_with_author(&repo, "原始提交信息", &original_author);
    let before = repo.head().unwrap().peel_to_commit().unwrap();
    let before_tree = before.tree_id();
    let before_parent = before.parent_id(0);
    drop(before);

    service
        .amend_commit(&mut repo, Some(&CommitMessage::new("改写后的提交信息")))
        .unwrap();

    let after = repo.head().unwrap().peel_to_commit().unwrap();
    assert_eq!(after.summary().unwrap(), Some("改写后的提交信息"));
    assert_eq!(after.tree_id(), before_tree, "无新暂存内容时树不变");
    assert_eq!(after.parent_id(0), before_parent);
    assert_eq!(after.author().name().ok(), Some("原作者"));
    assert_eq!(after.author().when().seconds(), 1600000000);
    assert_eq!(after.committer().name().ok(), Some("Test User"));
}

#[test]
fn amend_without_message_keeps_original_message() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(
        dir.path(),
        "a.txt",
        "v1
",
    );
    git_support::commit_all(&repo, "只补文件不改信息");

    git_support::write_file(
        dir.path(),
        "extra.txt",
        "补充
",
    );
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("extra.txt")).unwrap();
    index.write().unwrap();

    service.amend_commit(&mut repo, None).unwrap();

    let head = repo.head().unwrap().peel_to_commit().unwrap();
    assert_eq!(head.summary().unwrap(), Some("只补文件不改信息"));
    git_support::assert_file_text(
        dir.path(),
        "extra.txt",
        "补充
",
    );
}

#[test]
fn amend_preserves_merge_commit_parents() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(
        dir.path(),
        "base.txt",
        "base
",
    );
    git_support::commit_all(&repo, "base");
    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(
        dir.path(),
        "feature.txt",
        "feature
",
    );
    git_support::commit_all(&repo, "feature");
    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(
        dir.path(),
        "main.txt",
        "main
",
    );
    git_support::commit_all(&repo, "main");
    service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    let merged_parent_count = repo
        .head()
        .unwrap()
        .peel_to_commit()
        .unwrap()
        .parent_count();
    assert_eq!(merged_parent_count, 2);

    service
        .amend_commit(&mut repo, Some(&CommitMessage::new("合并提交改写信息")))
        .unwrap();

    let amended = repo.head().unwrap().peel_to_commit().unwrap();
    assert_eq!(amended.parent_count(), 2, "修补合并提交应保留双亲");
}

#[test]
fn head_commit_message_returns_full_message_or_none() {
    let (dir, repo, service) = git_support::init_repo();
    // 空仓库：未出生 HEAD 返回 None。
    assert_eq!(service.head_commit_message(&repo).unwrap(), None);
    git_support::write_file(dir.path(), "a.txt", "v1\n");
    git_support::commit_all(&repo, "feat: 标题\n\n多行正文");
    assert_eq!(
        service.head_commit_message(&repo).unwrap(),
        Some("feat: 标题\n\n多行正文".to_string())
    );
}

#[test]
fn amend_rejects_detached_head() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(
        dir.path(),
        "a.txt",
        "v1
",
    );
    git_support::commit_all(&repo, "c1");
    let head_oid = repo.head().unwrap().target().unwrap();
    repo.set_head_detached(head_oid).unwrap();

    let error = service
        .amend_commit(&mut repo, Some(&CommitMessage::new("x")))
        .unwrap_err()
        .to_string();
    assert!(error.contains("detached HEAD"), "实际错误：{error}");
}

#[test]
fn head_is_pushed_reflects_upstream_state() {
    let (remote_dir, service) = create_bare_remote_with_seed("README.md", "seed\n");
    let clone_dir = TempDir::new().unwrap();
    let clone_path = clone_dir.path().join("clone");
    service
        .clone_repo(
            &git_support::path_url(remote_dir.path()),
            &RepoPath::new(&clone_path),
        )
        .unwrap();
    let mut repo = Repository::open(&clone_path).unwrap();
    git_support::configure_user(&repo);

    // 克隆完成即与远端同步：视为已推送。
    assert!(service.head_is_pushed(&repo));

    // 新本地提交后：未推送。
    git_support::write_file(&clone_path, "b.txt", "b\n");
    git_support::commit_all(&repo, "c2");
    assert!(!service.head_is_pushed(&repo));

    // 推送后恢复已推送状态。
    service
        .push_branch(
            &mut repo,
            &RemoteName::new("origin"),
            &BranchName::new("main"),
            true,
        )
        .unwrap();
    assert!(service.head_is_pushed(&repo));
}

// ── cherry-pick（拣选提交）──────────────────────────────────────

fn cherry_pick_setup() -> (TempDir, Repository, Oid, GitService) {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(repo.workdir().unwrap(), "base.txt", "base\n");
    git_support::commit_all(&repo, "base");
    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    let pick_author = git2::Signature::new(
        "拣选作者",
        "picker@example.invalid",
        &git2::Time::new(1700000000, 480),
    )
    .unwrap();
    git_support::write_file(repo.workdir().unwrap(), "picked.txt", "被拣选的改动\n");
    let picked_oid = commit_with_author(&repo, "feat: 被拣选提交", &pick_author);
    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(repo.workdir().unwrap(), "main-side.txt", "主线改动\n");
    git_support::commit_all(&repo, "主线提交");
    (dir, repo, picked_oid, service)
}

#[test]
fn cherry_pick_creates_commit_with_original_author_and_message() {
    let (dir, mut repo, picked_oid, service) = cherry_pick_setup();
    let main_head = repo.head().unwrap().target().unwrap();

    service
        .cherry_pick_commit(&mut repo, &picked_oid.to_string())
        .unwrap();

    let head = repo.head().unwrap().peel_to_commit().unwrap();
    assert_eq!(head.summary().unwrap(), Some("feat: 被拣选提交"));
    // 保留原作者与时间戳，提交者为当前用户。
    assert_eq!(head.author().name().ok(), Some("拣选作者"));
    assert_eq!(head.author().when().seconds(), 1700000000);
    assert_eq!(head.committer().name().ok(), Some("Test User"));
    // 新提交以拣选前的 HEAD 为唯一父提交。
    assert_eq!(head.parent_count(), 1);
    assert_eq!(head.parent_id(0).ok(), Some(main_head));
    // 双方改动都在工作区，且工作区干净。
    git_support::assert_file_text(dir.path(), "picked.txt", "被拣选的改动\n");
    git_support::assert_file_text(dir.path(), "main-side.txt", "主线改动\n");
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn cherry_pick_conflicts_report_and_resolve_via_commit() {
    // 双方修改同一文件产生冲突：返回 Conflicts 错误，索引保留冲突，
    // 解决并暂存后走普通提交完成拣选。
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "base");
    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "feature 版本\n");
    let picked_oid = git_support::commit_all(&repo, "feature 修改");
    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "main 版本\n");
    git_support::commit_all(&repo, "main 修改");

    let error = service
        .cherry_pick_commit(&mut repo, &picked_oid.to_string())
        .unwrap_err();
    match error {
        GitError::Conflicts(paths) => assert_eq!(paths, vec!["same.txt".to_string()]),
        other => panic!("期待冲突错误，实际：{other}"),
    }

    // 手动解决并暂存，普通提交完成拣选。
    git_support::write_file(dir.path(), "same.txt", "解决后的版本\n");
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("same.txt")).unwrap();
    index.write().unwrap();
    service
        .commit(&mut repo, &CommitMessage::new("feat: feature 修改"))
        .unwrap();

    let head = repo.head().unwrap().peel_to_commit().unwrap();
    assert_eq!(head.parent_count(), 1);
    git_support::assert_file_text(dir.path(), "same.txt", "解决后的版本\n");
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn cherry_pick_rejects_dirty_worktree_and_merge_commit() {
    let (dir, mut repo, picked_oid, service) = cherry_pick_setup();

    // 脏工作区拒绝。
    git_support::write_file(dir.path(), "scratch.txt", "脏文件\n");
    let error = service
        .cherry_pick_commit(&mut repo, &picked_oid.to_string())
        .unwrap_err()
        .to_string();
    assert!(error.contains("工作区修改"), "实际错误：{error}");
    fs::remove_file(dir.path().join("scratch.txt")).unwrap();

    // 合并提交拒绝。
    service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    let merge_oid = repo.head().unwrap().target().unwrap();
    let error = service
        .cherry_pick_commit(&mut repo, &merge_oid.to_string())
        .unwrap_err()
        .to_string();
    assert!(error.contains("合并提交"), "实际错误：{error}");
}

#[test]
fn cherry_pick_rejects_empty_result() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "a.txt", "v1\n");
    let oid = git_support::commit_all(&repo, "已应用的提交");

    // 拣选 HEAD 自身：改动已在当前分支，结果为空。
    let error = service
        .cherry_pick_commit(&mut repo, &oid.to_string())
        .unwrap_err()
        .to_string();
    assert!(error.contains("拣选结果为空"), "实际错误：{error}");
}

// ── 标签管理 ──────────────────────────────────────────────────

#[test]
fn create_tag_lightweight_and_annotated() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "a.txt", "v1\n");
    git_support::commit_all(&repo, "c1");
    let head_oid = repo.head().unwrap().target().unwrap();

    // 轻量标签：直接指向 HEAD 提交。
    service
        .create_tag(&mut repo, &TagName::new("v-light"), None, None)
        .unwrap();
    let light_target_id = repo
        .find_reference("refs/tags/v-light")
        .unwrap()
        .peel_to_commit()
        .unwrap()
        .id();
    assert_eq!(light_target_id, head_oid);

    // 附注标签：标签对象带 tagger 与信息，peel 后指向同一提交。
    service
        .create_tag(
            &mut repo,
            &TagName::new("v-annotated"),
            Some(&head_oid.to_string()),
            Some("发布版本 1.0"),
        )
        .unwrap();
    let tag = repo
        .find_reference("refs/tags/v-annotated")
        .unwrap()
        .peel_to_tag()
        .unwrap();
    assert_eq!(tag.message().unwrap(), Some("发布版本 1.0"));
    let tagger_name = tag
        .tagger()
        .and_then(|tagger| tagger.name().ok().map(str::to_string))
        .unwrap_or_default();
    assert_eq!(tagger_name, "Test User");
    assert_eq!(tag.target_id(), head_oid);
    drop(tag);

    // 指定历史提交作为目标。
    git_support::write_file(dir.path(), "a.txt", "v2\n");
    let c2 = git_support::commit_all(&repo, "c2");
    service
        .create_tag(
            &mut repo,
            &TagName::new("v-c1"),
            Some(&c2.to_string()),
            None,
        )
        .unwrap();
    assert!(repo.find_reference("refs/tags/v-c1").is_ok());
}

#[test]
fn create_tag_rejects_duplicate_and_invalid_names() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "a.txt", "v1\n");
    git_support::commit_all(&repo, "c1");
    service
        .create_tag(&mut repo, &TagName::new("v1"), None, None)
        .unwrap();

    let error = service
        .create_tag(&mut repo, &TagName::new("v1"), None, None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("标签已存在"), "实际错误：{error}");

    for invalid in ["", "带 空格", "-start", "a..b", "bad~name"] {
        let error = service
            .create_tag(&mut repo, &TagName::new(invalid), None, None)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("标签名称无效"),
            "名称 {invalid:?} 实际错误：{error}"
        );
    }
}

#[test]
fn delete_tag_removes_local_reference() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "a.txt", "v1\n");
    git_support::commit_all(&repo, "c1");
    service
        .create_tag(&mut repo, &TagName::new("v1"), None, None)
        .unwrap();

    service.delete_tag(&mut repo, &TagName::new("v1")).unwrap();
    assert!(repo.find_reference("refs/tags/v1").is_err());

    let error = service
        .delete_tag(&mut repo, &TagName::new("v1"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("标签不存在"), "实际错误：{error}");
}

#[test]
fn push_tag_and_delete_remote_tag_sync_remote() {
    let (remote_dir, service) = create_bare_remote_with_seed("README.md", "seed\n");
    let clone_dir = TempDir::new().unwrap();
    let clone_path = clone_dir.path().join("clone");
    service
        .clone_repo(
            &git_support::path_url(remote_dir.path()),
            &RepoPath::new(&clone_path),
        )
        .unwrap();
    let mut repo = Repository::open(&clone_path).unwrap();
    git_support::configure_user(&repo);
    service
        .create_tag(
            &mut repo,
            &TagName::new("v1.0.0"),
            None,
            Some("首个发布版本"),
        )
        .unwrap();

    // 推送标签：bare 远端出现 refs/tags/v1.0.0。
    service
        .push_tag(
            &mut repo,
            &RemoteName::new("origin"),
            &TagName::new("v1.0.0"),
        )
        .unwrap();
    let bare = Repository::open_bare(remote_dir.path()).unwrap();
    assert!(bare.find_reference("refs/tags/v1.0.0").is_ok());

    // 删除远端标签：bare 远端引用消失，本地标签保留。
    service
        .delete_remote_tag(
            &mut repo,
            &RemoteName::new("origin"),
            &TagName::new("v1.0.0"),
        )
        .unwrap();
    assert!(bare.find_reference("refs/tags/v1.0.0").is_err());
    assert!(repo.find_reference("refs/tags/v1.0.0").is_ok());

    // 推送不存在的本地标签报中文错误。
    let error = service
        .push_tag(
            &mut repo,
            &RemoteName::new("origin"),
            &TagName::new("v-nope"),
        )
        .unwrap_err()
        .to_string();
    assert!(error.contains("本地标签不存在"), "实际错误：{error}");
}

// 未跟踪文件：diff 输出整份文件内容（SourceTree 式），标记 untracked，
// 行 kind 仍为 Added（渲染侧按白底显示）。
#[test]
fn diff_for_untracked_file_shows_full_content() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "tracked.txt", "base\n");
    git_support::commit_all(&mut repo, "initial");
    git_support::write_file(dir.path(), "new.txt", "hello\nworld\n");

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("new.txt"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();

    assert!(!diff.is_binary);
    assert!(diff.untracked);
    assert_eq!(diff.old_size, None);
    assert_eq!(diff.new_size, Some("hello\nworld\n".len() as u64));
    // 整份文件作为正文行输出（含行号），不再是只有文件头的空差异
    let body: Vec<&DiffLine> = diff
        .lines
        .iter()
        .filter(|line| line.kind == DiffLineKind::Added)
        .collect();
    let contents: Vec<&str> = body.iter().map(|line| line.content.as_str()).collect();
    assert_eq!(contents, vec!["hello", "world"]);
    assert_eq!(body[0].new_lineno, Some(1));
    assert_eq!(body[1].new_lineno, Some(2));

    // 对照：普通修改文件的 diff 不标记 untracked
    git_support::write_file(dir.path(), "tracked.txt", "base\nmore\n");
    let tracked_diff = service
        .diff_for_path(
            &repo,
            Path::new("tracked.txt"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(!tracked_diff.untracked);
}

// ── Office 文档（docx/xlsx/pptx）文本化差异 ─────────────────────────────────

/// 构造最小可用 docx（zip + word/document.xml，段落 = 行）。
fn office_docx_bytes(paragraphs: &[&str]) -> Vec<u8> {
    let body: String = paragraphs
        .iter()
        .map(|p| format!("<w:p><w:r><w:t>{p}</w:t></w:r></w:p>"))
        .collect();
    let xml = format!(
        "<w:document xmlns:w=\"http://example.com/w\"><w:body>{body}</w:body></w:document>"
    );
    office_zip_bytes(&[("word/document.xml", xml.as_bytes().to_vec())])
}

fn office_zip_bytes(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    use std::io::Write as _;
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let options = zip::write::SimpleFileOptions::default();
        for (name, content) in entries {
            zip.start_file(*name, options).unwrap();
            zip.write_all(content).unwrap();
        }
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

#[test]
fn untracked_docx_diff_shows_extracted_text_lines() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "tracked.txt", "base\n");
    git_support::commit_all(&mut repo, "initial");
    git_support::write_bytes(
        dir.path(),
        "新建 Microsoft Word 文档.docx",
        &office_docx_bytes(&["第一段", "第二段"]),
    );

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("新建 Microsoft Word 文档.docx"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();

    // is_binary 保持 true（沿用二进制门控：部分暂存/编码/追溯），
    // 但 lines 携带提取文本 → 渲染层显示文本行而非占位卡。
    assert!(diff.is_binary);
    assert!(diff.untracked);
    let body: Vec<&DiffLine> = diff
        .lines
        .iter()
        .filter(|line| line.kind == DiffLineKind::Added)
        .collect();
    let contents: Vec<&str> = body.iter().map(|line| line.content.as_str()).collect();
    assert_eq!(contents, vec!["第一段", "第二段"]);
    assert_eq!(body[0].new_lineno, Some(1));
    assert_eq!(body[1].new_lineno, Some(2));
    // 合成文件头含真实路径
    assert!(
        diff.lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Header
                && line.content.contains("新建 Microsoft Word 文档.docx"))
    );
}

#[test]
fn modified_docx_diff_compares_extracted_text_both_sides() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_bytes(
        dir.path(),
        "doc.docx",
        &office_docx_bytes(&["保留段", "旧段"]),
    );
    git_support::commit_all(&mut repo, "initial");
    git_support::write_bytes(
        dir.path(),
        "doc.docx",
        &office_docx_bytes(&["保留段", "新段"]),
    );

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("doc.docx"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();

    assert!(diff.is_binary);
    let removed: Vec<&str> = diff
        .lines
        .iter()
        .filter(|line| line.kind == DiffLineKind::Removed)
        .map(|line| line.content.as_str())
        .collect();
    let added: Vec<&str> = diff
        .lines
        .iter()
        .filter(|line| line.kind == DiffLineKind::Added)
        .map(|line| line.content.as_str())
        .collect();
    assert_eq!(removed, vec!["旧段"]);
    assert_eq!(added, vec!["新段"]);
}

#[test]
fn corrupt_docx_diff_falls_back_to_binary_placeholder_path() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "tracked.txt", "base\n");
    git_support::commit_all(&mut repo, "initial");
    // 只有 zip 魔法的截断字节：提取失败 → lines 为空 → 渲染层走二进制占位卡
    git_support::write_bytes(
        dir.path(),
        "bad.docx",
        &[0x50, 0x4B, 0x03, 0x04, 0x00, 0x00, 0x08],
    );

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("bad.docx"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();

    assert!(diff.is_binary);
    assert!(
        diff.lines
            .iter()
            .all(|line| line.kind == DiffLineKind::Header)
    );
}

#[test]
fn xlsx_and_pptx_untracked_diffs_show_extracted_lines() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "tracked.txt", "base\n");
    git_support::commit_all(&mut repo, "initial");

    let sheet = "<worksheet><sheetData>\
        <row><c t=\"s\"><v>0</v></c><c><v>1</v></c></row>\
        </sheetData></worksheet>";
    let shared = "<sst><si><t>标题</t></si></sst>";
    git_support::write_bytes(
        dir.path(),
        "table.xlsx",
        &office_zip_bytes(&[
            ("xl/sharedStrings.xml", shared.as_bytes().to_vec()),
            ("xl/worksheets/sheet1.xml", sheet.as_bytes().to_vec()),
        ]),
    );
    let slide = "<p:sld><p:txBody><a:p><a:r><a:t>幻灯内容</a:t></a:r></a:p></p:txBody></p:sld>";
    git_support::write_bytes(
        dir.path(),
        "deck.pptx",
        &office_zip_bytes(&[("ppt/slides/slide1.xml", slide.as_bytes().to_vec())]),
    );

    let xlsx_diff = service
        .diff_for_path(
            &repo,
            Path::new("table.xlsx"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(xlsx_diff.is_binary);
    let added: Vec<&str> = xlsx_diff
        .lines
        .iter()
        .filter(|line| line.kind == DiffLineKind::Added)
        .map(|line| line.content.as_str())
        .collect();
    assert_eq!(added, vec!["标题\t1"]);

    let pptx_diff = service
        .diff_for_path(
            &repo,
            Path::new("deck.pptx"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(pptx_diff.is_binary);
    let added: Vec<&str> = pptx_diff
        .lines
        .iter()
        .filter(|line| line.kind == DiffLineKind::Added)
        .map(|line| line.content.as_str())
        .collect();
    assert_eq!(added, vec!["── 幻灯片 1 ──", "幻灯内容"]);
}

// ── 子目录未跟踪文件的内容展示 ─────────────────────────────────────────────
// 回归：diff_for_path 的 pathspec 会把迭代器限定到文件完整路径，索引侧对
// 未跟踪路径产出为空；若不带 recurse_untracked_dirs，libgit2 对祖先目录
// 条目不下钻（contains_oitem=false 且目录路径匹配不上 pathspec），整个
// 子树被跳过 → 零 delta →「没有可显示的文本差异」。根目录未跟踪文件不受
// 影响（无祖先目录条目）。

#[test]
fn diff_for_untracked_file_in_subdirectory_shows_full_content() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "tracked.txt", "base\n");
    // 同目录里有已跟踪文件：证明「目录含已跟踪内容」救不了 pathspec 限定的场景
    git_support::write_file(dir.path(), "src/keep.txt", "keep\n");
    git_support::commit_all(&mut repo, "initial");
    git_support::write_file(dir.path(), "src/deep/nested/new.rs", "fn main() {\n}\n");

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("src/deep/nested/new.rs"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();

    assert!(!diff.is_binary);
    assert!(diff.untracked, "子目录未跟踪文件应带 untracked 标记");
    let body: Vec<&DiffLine> = diff
        .lines
        .iter()
        .filter(|line| line.kind == DiffLineKind::Added)
        .collect();
    let contents: Vec<&str> = body.iter().map(|line| line.content.as_str()).collect();
    assert_eq!(
        contents,
        vec!["fn main() {", "}"],
        "整份文件作为 Added 行输出"
    );
    assert_eq!(body[0].new_lineno, Some(1));
}

#[test]
fn diff_for_untracked_binary_in_subdirectory_marks_binary() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "tracked.txt", "base\n");
    git_support::commit_all(&mut repo, "initial");
    git_support::write_bytes(dir.path(), "assets/logo.bin", &[0x00, 0x01, 0x02, 0x00]);

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("assets/logo.bin"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();

    assert!(diff.is_binary, "NUL 嗅探应把子目录未跟踪二进制标为 binary");
}

#[test]
fn diff_for_untracked_docx_in_subdirectory_shows_extracted_lines() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "tracked.txt", "base\n");
    git_support::commit_all(&mut repo, "initial");
    git_support::write_bytes(
        dir.path(),
        "docs/report.docx",
        &office_docx_bytes(&["深层文档段落"]),
    );

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("docs/report.docx"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();

    assert!(diff.is_binary);
    assert!(diff.untracked);
    let added: Vec<&str> = diff
        .lines
        .iter()
        .filter(|line| line.kind == DiffLineKind::Added)
        .map(|line| line.content.as_str())
        .collect();
    assert_eq!(
        added,
        vec!["深层文档段落"],
        "office 提取钩子需要 delta 存在——子目录未跟踪 docx 也应提取出文本"
    );
}

#[test]
fn oversized_office_file_falls_back_without_loading() {
    // >3MB 的 docx（含不可压缩随机条目撑大体积）：先检后载守卫应在
    // 读文件前就用 stat 尺寸拒绝，回退二进制占位路径（无提取行）。
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "tracked.txt", "base\n");
    git_support::commit_all(&mut repo, "initial");

    // LCG 伪随机字节：不可压缩，确保 zip 文件本体超 3MB。
    let mut noise = Vec::with_capacity(4 * 1024 * 1024);
    let mut state: u64 = 0x2545F4914F6CDD1D;
    for _ in 0..4 * 1024 * 1024 {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        noise.push((state >> 33) as u8);
    }
    let mut entries = vec![(
        "word/document.xml",
        "<w:document><w:body><w:p><w:r><w:t>巨大文档</w:t></w:r></w:p></w:body></w:document>"
            .as_bytes()
            .to_vec(),
    )];
    entries.push(("assets/noise.bin", noise));
    let bytes = office_zip_bytes(
        &entries
            .iter()
            .map(|(name, content)| (*name, content.clone()))
            .collect::<Vec<_>>(),
    );
    assert!(
        bytes.len() as u64 > 3 * 1024 * 1024,
        "测试前提：zip 本体需超 3MB，实际 {}",
        bytes.len()
    );
    git_support::write_bytes(dir.path(), "big.docx", &bytes);

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("big.docx"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert!(diff.is_binary);
    assert!(
        diff.lines
            .iter()
            .all(|line| line.kind == DiffLineKind::Header),
        "超限文件不应有提取行（占位卡路径）"
    );
}

// ── Tab 展开供显示（gpui 文本管线无 tab 宽度，Tab 缩进文件会顶格）──

#[test]
fn expand_tabs_for_display_matrix() {
    // 无 tab：借用快速路径，原样
    assert_eq!(expand_tabs_for_display("    let x = 1;"), "    let x = 1;");
    // 行首单个 tab → 4 列
    assert_eq!(expand_tabs_for_display("\tlet x = 1;"), "    let x = 1;");
    // 行首两个 tab → 8 列
    assert_eq!(expand_tabs_for_display("\t\t}"), "        }");
    // 行中 tab 按当前列对齐到 4 的倍数："ab\t" → 列 2，补 2 格
    assert_eq!(expand_tabs_for_display("ab\tcd"), "ab  cd");
    // 多字节字符按 1 列计："中\t" → 列 1，补 3 格
    assert_eq!(expand_tabs_for_display("中\t文"), "中   文");
    // 连续 tab：列 0 的 tab 补 4，落列 4 的 tab 再补 4
    assert_eq!(expand_tabs_for_display("\t\tx"), "        x");
    // 仅 tab
    assert_eq!(expand_tabs_for_display("\t"), "    ");
}

#[test]
fn diff_of_tab_indented_file_expands_tabs_for_display() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "tracked.txt", "base\n");
    git_support::commit_all(&mut repo, "initial");
    git_support::write_file(
        dir.path(),
        "Tab.java",
        "class A {\n\tpublic void run() {\n\t\tint x = 1;\n\t}\n}\n",
    );

    let diff = service
        .diff_for_path(
            &repo,
            Path::new("Tab.java"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    let added: Vec<&str> = diff
        .lines
        .iter()
        .filter(|line| line.kind == DiffLineKind::Added)
        .map(|line| line.content.as_str())
        .collect();
    assert_eq!(
        added,
        vec![
            "class A {",
            "    public void run() {",
            "        int x = 1;",
            "    }",
            "}",
        ],
        "Tab 缩进的 diff 行应展开为空格显示"
    );
}

#[test]
fn blame_of_tab_indented_file_expands_tabs_in_view_lines() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(
        dir.path(),
        "Tab.java",
        "class A {\n\tpublic void run() {\n\t}\n}\n",
    );
    git_support::commit_all(&mut repo, "initial");
    let view = service
        .blame_file(&repo, Path::new("Tab.java"), DiffEncodingChoice::Auto)
        .unwrap();
    assert_eq!(
        view.lines,
        vec!["class A {", "    public void run() {", "    }", "}"],
        "追溯视图行应展开 Tab"
    );
}

#[test]
fn browse_content_of_tab_indented_file_expands_tabs() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(
        dir.path(),
        "Tab.java",
        "class A {\n\tpublic void run() {\n\t}\n}\n",
    );
    git_support::commit_all(&mut repo, "initial");
    let head_oid = repo.head().unwrap().target().unwrap().to_string();
    let content = service
        .browse_file_content(
            &repo,
            &head_oid,
            Path::new("Tab.java"),
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    assert_eq!(
        content.lines,
        vec!["class A {", "    public void run() {", "    }", "}"]
    );
}

// 部分暂存回归：Tab 展开只在显示层，暂存进仓库的内容必须保留原始 Tab。
#[test]
fn partial_stage_of_tab_file_stages_original_bytes() {
    let (dir, mut repo, service) = git_support::init_repo();
    // 旧版无缩进方法，工作区加上 Tab 缩进的新方法 → 未暂存改动可按行暂存
    //（未跟踪文件没有 index 基线，不支持部分暂存）。
    git_support::write_file(dir.path(), "Tab.java", "class A {\n}\n");
    git_support::commit_all(&mut repo, "initial");
    git_support::write_file(
        dir.path(),
        "Tab.java",
        "class A {\n\tpublic void run() {\n\t\tint x = 1;\n\t}\n}\n",
    );

    // 按块暂存整个文件（选中全部 Added 行）
    let diff = service
        .diff_for_path(
            &repo,
            Path::new("Tab.java"),
            DiffScope::Unstaged,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap();
    let mut selection = LineSelection::new();
    for line in &diff.lines {
        if line.kind == DiffLineKind::Added
            && let Some(lineno) = line.new_lineno
        {
            selection.insert(SelectedDiffLine {
                side: SelectionSide::Added,
                lineno,
            });
        }
    }
    service
        .stage_lines(&mut repo, Path::new("Tab.java"), &selection)
        .unwrap_or_else(|err| panic!("Tab 文件按行暂存应成功：{err}"));

    // 暂存区内容必须仍是原始 Tab（显示层展开不得污染暂存链路）
    let index_text = {
        let r = git2::Repository::open(dir.path()).unwrap();
        let index_tree = r.index().unwrap().write_tree().unwrap();
        let obj = r
            .find_tree(index_tree)
            .unwrap()
            .get_path(Path::new("Tab.java"))
            .unwrap()
            .to_object(&r)
            .unwrap();
        let blob = obj.into_blob().unwrap();
        String::from_utf8(blob.content().to_vec()).unwrap()
    };
    assert!(
        index_text.contains("\t\tint x = 1;") && index_text.contains("\tpublic void run()"),
        "暂存区必须保留原始 Tab 缩进，实际：{index_text:?}"
    );
}

#[test]
fn pull_local_branch_fetches_only_target_remote_branch() {
    let (remote_dir, _clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();
    service
        .checkout_remote_branch(&mut repo, &BranchName::new("origin/feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();

    let old_origin_main = repo
        .find_reference("refs/remotes/origin/main")
        .unwrap()
        .target()
        .unwrap();
    let new_remote_main = advance_remote_main(remote_dir.path(), &service, "main-only.txt", "v2\n");
    advance_remote_feature(remote_dir.path(), &service);

    service
        .pull_local_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();

    // 目标分支 origin/feature 与本地 feature 均应更新；未指定的 origin/main 不应被顺带拉取。
    let local_feature = repo
        .find_branch("feature", BranchType::Local)
        .unwrap()
        .get()
        .target()
        .unwrap();
    let origin_feature = repo
        .find_reference("refs/remotes/origin/feature")
        .unwrap()
        .target()
        .unwrap();
    let current_origin_main = repo
        .find_reference("refs/remotes/origin/main")
        .unwrap()
        .target()
        .unwrap();
    assert_eq!(local_feature, origin_feature);
    assert_eq!(current_origin_main, old_origin_main);
    assert_ne!(current_origin_main, new_remote_main);
}

#[test]
fn pull_branch_fetches_only_selected_branch_and_prunes_deleted_target_only() {
    let (remote_dir, _clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();
    let old_origin_main = repo
        .find_reference("refs/remotes/origin/main")
        .unwrap()
        .target()
        .unwrap();
    let new_remote_main = advance_remote_main(remote_dir.path(), &service, "main-only.txt", "v2\n");
    advance_remote_feature(remote_dir.path(), &service);

    service
        .pull_branch(
            &mut repo,
            &RemoteName::new("origin"),
            &BranchName::new("feature"),
        )
        .unwrap();

    assert_eq!(
        repo.find_reference("refs/remotes/origin/main")
            .unwrap()
            .target()
            .unwrap(),
        old_origin_main
    );
    assert_ne!(old_origin_main, new_remote_main);

    // 远端删除 feature 后，仅裁剪目标分支 origin/feature 并报错，不得误删其他跟踪分支。
    {
        let bare = Repository::open_bare(remote_dir.path()).unwrap();
        bare.find_reference("refs/heads/feature")
            .unwrap()
            .delete()
            .unwrap();
    }
    let err = service
        .pull_branch(
            &mut repo,
            &RemoteName::new("origin"),
            &BranchName::new("feature"),
        )
        .unwrap_err();
    assert!(err.is_message(domain_ui_resources::REMOTE_BRANCH_DOES_NOT_EXIST_2.key));
    assert!(repo.find_reference("refs/remotes/origin/feature").is_err());
    assert!(repo.find_reference("refs/remotes/origin/main").is_ok());
}

#[test]
fn pull_uses_upstream_branch_name_and_fetches_only_that_branch() {
    let (remote_dir, _clone_dir, _clone_path, mut repo, service) = clone_repo_with_remote_feature();
    // 本地分支名与 upstream 远端分支名不同：local-work -> origin/feature
    let feature_oid = repo
        .find_reference("refs/remotes/origin/feature")
        .unwrap()
        .target()
        .unwrap();
    let feature_commit = repo.find_commit(feature_oid).unwrap();
    {
        let mut local = repo.branch("local-work", &feature_commit, false).unwrap();
        local.set_upstream(Some("origin/feature")).unwrap();
    }
    drop(feature_commit);
    service
        .checkout_branch(&mut repo, &BranchName::new("local-work"))
        .unwrap();

    let old_origin_main = repo
        .find_reference("refs/remotes/origin/main")
        .unwrap()
        .target()
        .unwrap();
    advance_remote_main(remote_dir.path(), &service, "main-only.txt", "v2\n");
    advance_remote_feature(remote_dir.path(), &service);

    let snapshot = service
        .pull(&mut repo, &RemoteName::new("origin"))
        .unwrap();

    assert_eq!(snapshot.head.as_deref(), Some("local-work"));
    assert!(
        fs::read_to_string(repo.workdir().unwrap().join("feature.txt"))
            .unwrap()
            .contains("remote update")
    );
    assert_eq!(
        repo.find_reference("refs/remotes/origin/main")
            .unwrap()
            .target()
            .unwrap(),
        old_origin_main
    );
}

#[test]
fn pull_branch_rebase_fetches_only_target_remote_branch() {
    let (remote_dir, _clone_dir, clone_path, mut repo, service) = clone_repo_with_remote_feature();
    let old_origin_feature = repo
        .find_reference("refs/remotes/origin/feature")
        .unwrap()
        .target()
        .unwrap();
    advance_remote_feature(remote_dir.path(), &service);
    advance_remote_main(remote_dir.path(), &service, "remote-main.txt", "from-remote\n");

    git_support::write_file(&clone_path, "local-main.txt", "from-local\n");
    git_support::commit_all(&repo, "local commit");

    let snapshot = service
        .pull_branch_rebase(
            &mut repo,
            &RemoteName::new("origin"),
            &BranchName::new("main"),
        )
        .unwrap();

    assert_eq!(snapshot.head.as_deref(), Some("main"));
    assert!(clone_path.join("remote-main.txt").exists());
    assert!(clone_path.join("local-main.txt").exists());
    assert_eq!(
        repo.find_reference("refs/remotes/origin/feature")
            .unwrap()
            .target()
            .unwrap(),
        old_origin_feature
    );
}

#[test]
fn transfer_progress_tracker_throttles_and_reports_delta_resolution_in_both_languages() {
    use crate::language::Language;
    use crate::ui_i18n::{message_key, resolve_in};

    let base = Instant::now();
    let mut tracker = TransferProgressTracker::new(Duration::from_millis(100));

    // 空统计不发噪音事件。
    assert!(tracker.update(0, 0, 0, 0, base).is_none());

    // 接收阶段首条立即发出，并支持中英文解析。
    let first = tracker.update(1, 100, 0, 0, base).unwrap();
    assert_eq!(message_key(&first).as_deref(), Some(domain_ui_resources::RECEIVED_OBJECTS.key));
    assert_eq!(resolve_in(Language::ZhCn, &first), "已接收 1/100 个对象");
    assert_eq!(resolve_in(Language::En, &first), "Received 1/100 objects");

    // 节流窗口内的中间进度被抑制。
    assert!(
        tracker
            .update(25, 100, 0, 0, base + Duration::from_millis(40))
            .is_none()
    );
    assert!(
        tracker
            .update(49, 100, 0, 0, base + Duration::from_millis(99))
            .is_none()
    );

    // 超过节流间隔放行一次。
    let mid = tracker
        .update(50, 100, 0, 0, base + Duration::from_millis(100))
        .unwrap();
    assert_eq!(resolve_in(Language::ZhCn, &mid), "已接收 50/100 个对象");

    // 接收完成立即放行（不受 100ms 限制），相同值重复回调去重。
    let recv_done = tracker
        .update(100, 100, 0, 0, base + Duration::from_millis(110))
        .unwrap();
    assert_eq!(resolve_in(Language::ZhCn, &recv_done), "已接收 100/100 个对象");
    assert!(
        tracker
            .update(100, 100, 0, 0, base + Duration::from_millis(120))
            .is_none()
    );

    // 切换到 delta 解析阶段立即放行，中英文均正确显示。
    let delta_first = tracker
        .update(100, 100, 1, 50, base + Duration::from_millis(125))
        .unwrap();
    assert_eq!(message_key(&delta_first).as_deref(), Some(domain_ui_resources::RESOLVING_DELTAS.key));
    assert_eq!(resolve_in(Language::ZhCn, &delta_first), "正在解析增量 1/50");
    assert_eq!(resolve_in(Language::En, &delta_first), "Resolving deltas 1/50");

    // delta 解析阶段同样按 100ms 节流，完成立即放行并去重。
    assert!(
        tracker
            .update(100, 100, 20, 50, base + Duration::from_millis(180))
            .is_none()
    );
    let delta_mid = tracker
        .update(100, 100, 30, 50, base + Duration::from_millis(225))
        .unwrap();
    assert_eq!(resolve_in(Language::ZhCn, &delta_mid), "正在解析增量 30/50");

    let delta_done = tracker
        .update(100, 100, 50, 50, base + Duration::from_millis(240))
        .unwrap();
    assert_eq!(resolve_in(Language::ZhCn, &delta_done), "正在解析增量 50/50");
    assert_eq!(resolve_in(Language::En, &delta_done), "Resolving deltas 50/50");
    assert!(
        tracker
            .update(100, 100, 50, 50, base + Duration::from_millis(500))
            .is_none()
    );
}
