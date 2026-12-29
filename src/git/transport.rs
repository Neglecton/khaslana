//! 传输层共用的对象格式校验及 libgit2 1.9.8 智能推送适配。
use std::ffi::{CString, c_char, c_int};
use std::sync::Arc;
use crate::proxy::tunnel::Proxy;
use crate::ssh_host_trust::SshEndpoint;
use zeroize::Zeroizing;

mod http;
mod operation;
pub(super) use operation::clone_on_route;

use git2::{Binding, ObjectFormat, PushOptions, Repository};

use super::{GitService, preflight_worktree_write, submodule};
use crate::proxy::{NetworkProxyMode, NetworkProxySettings};
use crate::types::{GitError, RemoteName, Result, domain_ui_resources as messages};
use crate::ui_i18n::{LocalizedMessage, UiMessage};

unsafe extern "C" {
    fn klado_http_proxy(
        out: *mut libgit2_sys::git_buf,
        remote: *mut libgit2_sys::git_remote,
        actual_url: *const c_char,
    ) -> c_int;

    // libgit2-sys 0.18.9 尚未声明 remote.h 中的仓库查询和扩展连接入口。
    fn git_remote_owner(remote: *const libgit2_sys::git_remote) -> *mut libgit2_sys::git_repository;
    fn git_remote_connect_ext(
        remote: *mut libgit2_sys::git_remote,
        direction: libgit2_sys::git_direction,
        options: *const libgit2_sys::git_remote_connect_options,
    ) -> c_int;

    fn klado_push(
        remote: *mut libgit2_sys::git_remote,
        refspec: *mut c_char,
        options: *mut libgit2_sys::git_push_options,
        protocol: c_int,
        uploaded: *mut c_int,
    ) -> c_int;
}

fn mismatch(local: ObjectFormat, remote: ObjectFormat) -> GitError {
    GitError::Localized(LocalizedMessage::new(
        messages::REMOTE_OBJECT_FORMAT_MISMATCH,
        &[("local", local.str()), ("remote", remote.str())],
    ))
}

pub(crate) fn check_source(repo: &Repository, url: &str) -> Result<()> {
    if let Some(format) = submodule::local_source(url)?
        && format != repo.object_format()
    {
        return Err(mismatch(repo.object_format(), format));
    }
    Ok(())
}

pub(crate) fn transfer_error(error: git2::Error) -> GitError {
    // 仅转换 1.9.8 的 git_remote__ensure_oid_type 诊断，保留证书和认证错误。
    for (local, remote) in [(ObjectFormat::Sha1, ObjectFormat::Sha256), (ObjectFormat::Sha256, ObjectFormat::Sha1)] {
        if error.message() == format!("the remote uses {} object ids, but the repository uses {}", remote.str(), local.str()) {
            return mismatch(local, remote);
        }
    }
    error.into()
}

pub(super) fn after_push(error: impl std::fmt::Display) -> GitError {
    GitError::Localized(LocalizedMessage::new(
        messages::PUSH_LOCAL_UPDATE_FAILED, &[("detail", &error.to_string())],
    ))
}

// 与 smart_push.c 的子传输选择保持一致。SHA-1 和本地传输无需修改协议包。
fn push_protocol(format: ObjectFormat, url: &str) -> Result<c_int> {
    if format == ObjectFormat::Sha1 { return Ok(0); }
    let scheme = url.split_once("://").map(|(scheme, _)| scheme).unwrap_or_default();
    if scheme.eq_ignore_ascii_case("git") { return Ok(1); }
    if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") { return Ok(2); }
    if crate::ssh_host_trust::SshEndpoint::from_url(url)?.is_some() { return Ok(3); }
    Ok(0)
}

pub(crate) fn upload(
    remote: &git2::Remote<'_>,
    format: ObjectFormat,
    refspec: &str,
    options: &PushOptions<'_>,
) -> Result<()> {
    let invalid = || GitError::Localized(LocalizedMessage::new(messages::INVALID_PUSH_REQUEST, &[]));
    let (_, target) = refspec.split_once(':').ok_or_else(invalid)?;
    let protocol = if operation::managed_http() {
        if format == ObjectFormat::Sha256 { 4 } else { 5 }
    } else {
        push_protocol(format, remote.pushurl()?.unwrap_or(remote.url()?))?
    };
    let mut spec = CString::new(refspec).map_err(|_| invalid())?.into_bytes_with_nul();
    let mut uploaded = 0;
    // 回调、认证上下文、refspec 和远端句柄均覆盖这次同步调用的整个生命周期。
    let code = unsafe {
        klado_push(remote.raw(), spec.as_mut_ptr().cast(), &mut options.raw(), protocol, &mut uploaded)
    };
    if code >= 0 {
        if uploaded == 1 { return Ok(()); }
        return Err(GitError::Localized(LocalizedMessage::new(
            messages::PUSH_UNCONFIRMED, &[("reference", target)],
        )));
    }
    let error = git2::Error::last_error(code);
    if uploaded == 1 { return Err(after_push(error)); }
    let msg = error.message();
    if error.code() == git2::ErrorCode::NotFastForward
        || (uploaded == -1 && (msg.contains("non-fast-forward") || msg.contains("fetch first")))
    {
        return Err(GitError::Localized(LocalizedMessage::new(messages::NON_FAST_FORWARD_PUSH, &[])));
    }
    if uploaded == -1 {
        let name = target.strip_prefix("refs/heads/").or_else(|| target.strip_prefix("refs/tags/")).unwrap_or(target);
        return Err(GitError::Localized(LocalizedMessage::new(
            messages::REMOTE_REJECTED_PUSH_TO, &[("name", name), ("msg", msg)],
        )));
    }
    if msg == "Invalid Git receive-pack command packet" { return Err(invalid()); }
    Err(transfer_error(error))
}

pub(crate) const SYSTEM_PROXY_FAILED: UiMessage = UiMessage::new(
    "git.system_proxy_failed",
    "无法确定 Git 的系统代理，已停止连接。请检查 Git 代理设置和环境变量。",
    "Could not determine the Git system proxy. Connection stopped. Check Git proxy settings and environment variables.",
);

// 子模块的凭据上下文可能指向父仓库，代理配置必须从持有实际远端的仓库读取。
pub(crate) fn remote_config(remote: &git2::Remote<'_>) -> std::result::Result<git2::Config, git2::Error> {
    // owner 由 remote 借用，不释放。git_repository_config 返回的独立引用由 Config 回收。
    let owner = unsafe { git_remote_owner(remote.raw()) };
    if owner.is_null() {
        return git2::Config::open_default();
    }
    let mut config = std::ptr::null_mut();
    let code = unsafe { libgit2_sys::git_repository_config(&mut config, owner) };
    if code < 0 {
        return Err(git2::Error::last_error(code));
    }
    Ok(unsafe { git2::Config::from_raw(config) })
}

fn failure(message: UiMessage) -> GitError {
    GitError::Localized(LocalizedMessage::new(message, &[]))
}

fn is_http(url: &str) -> bool {
    url.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
    })
}

fn system_git_proxy(remote: &git2::Remote<'_>, url: &str) -> Result<Option<String>> {
    let failed = || failure(SYSTEM_PROXY_FAILED);
    if is_http(url) {
        let proxy = git2::Buf::new();
        let url = CString::new(url).map_err(|_| failed())?;
        // 使用拥有此远端的仓库、名称和真实 URL，含 pushurl、路径前缀、空值及 no_proxy。
        let code = unsafe { klado_http_proxy(proxy.raw(), remote.raw(), url.as_ptr()) };
        if code != 0 { return Err(failed()); }
        if proxy.is_empty() { return Ok(None); }
        return Ok(Some(proxy.as_str().map_err(|_| failed())?.to_owned()));
    }
    if SshEndpoint::from_url(url)?.is_none() { return Ok(None); }
    let config = remote_config(remote).map_err(|_| failed())?;
    let key = remote.name().map_err(|_| failed())?.map(|name| format!("remote.{name}.proxy"));
    for key in key.as_deref().into_iter().chain(["http.proxy"]) {
        match config.get_string(key) {
            Ok(value) => return Ok((!value.is_empty()).then_some(value)),
            Err(err) if err.code() == git2::ErrorCode::NotFound => {}
            Err(_) => return Err(failed()),
        }
    }
    crate::proxy::ssh_environment_proxy()
}

// 系统模式的 http.<url>.proxy 可以按路径匹配。同源跳转也要按原仓库、原远端名复核。
#[derive(Clone)]
struct SystemHttp {
    repository: Option<std::path::PathBuf>,
    remote_name: Option<String>,
}

impl SystemHttp {
    fn capture(remote: &git2::Remote<'_>) -> Result<Self> {
        // 仓库归原调用方所有。只复制路径，不把原始指针带入 clone 创建的另一个远端。
        let owner = unsafe { git_remote_owner(remote.raw()) };
        let repository = (!owner.is_null()).then(|| {
            let repo = std::mem::ManuallyDrop::new(unsafe { Repository::from_raw(owner) });
            repo.path().to_owned()
        });
        Ok(Self { repository, remote_name: remote.name()?.map(str::to_owned) })
    }

    fn verify(&self, url: &str, expected: Option<&Proxy>) -> Result<()> {
        let repo = self.repository.as_ref().map(Repository::open).transpose()?;
        let remote = match (&repo, &self.remote_name) {
            (Some(repo), Some(name)) => repo.find_remote(name)?,
            (Some(repo), None) => repo.remote_anonymous(url)?,
            (None, _) => git2::Remote::create_detached(url)?,
        };
        let value = system_git_proxy(&remote, url)?.map(Zeroizing::new);
        let selected = value.as_ref().map(|s| Proxy::parse(s)).transpose()?;
        if selected.as_ref() != expected { return Err(failure(messages::GIT_PROXY_REDIRECT)); }
        Ok(())
    }
}

// 线路在连接前确定。诊断信息保留脱敏后的快照，不在探测成功后重新读取配置。
#[derive(Clone)]
pub(crate) struct GitRoute {
    proxy: Option<Arc<Proxy>>,
    ssh: Option<SshEndpoint>,
    system_description: Option<String>,
    system_http: Option<SystemHttp>,
    fixed_http_credential: bool,
}

impl GitRoute {
    pub(crate) fn check(
        settings: &NetworkProxySettings,
        remote: &git2::Remote<'_>,
        actual_url: &str,
    ) -> Result<Self> {
        let excluded = settings.exclusion_for_target(actual_url)?.is_some();
        let system = settings.mode == NetworkProxyMode::System && !excluded;
        let value = match settings.mode {
            NetworkProxyMode::Custom if !excluded => settings.custom.proxy_for_remote(Some(actual_url)),
            NetworkProxyMode::System if !excluded => system_git_proxy(remote, actual_url)?,
            _ => None,
        }.map(Zeroizing::new);
        let value = value.as_ref().map(|v| v.as_str());
        let proxy = value.map(Proxy::parse).transpose()?.map(Arc::new);
        if proxy.is_none() && is_http(actual_url) {
            crate::proxy::ensure_git_http_direct()?;
        }
        let ssh = SshEndpoint::from_url(actual_url)?;
        if proxy.is_some() && ssh.is_none() && !is_http(actual_url) {
            return Err(failure(messages::INVALID_PROXY_TARGET));
        }
        Ok(Self {
            proxy, ssh,
            system_description: system.then(|| crate::proxy::describe_system_route(value)),
            system_http: (system && is_http(actual_url)).then(|| SystemHttp::capture(remote)).transpose()?,
            fixed_http_credential: false,
        })
    }

    pub(crate) fn for_credential_test(mut self, url: &str) -> Self {
        self.fixed_http_credential = is_http(url);
        self
    }

    pub(crate) fn describe(&self, settings: &NetworkProxySettings, actual_url: &str) -> Result<String> {
        Ok(self.system_description.clone().unwrap_or_else(|| settings.describe_for_remote(Some(actual_url))))
    }

    fn managed_http(&self) -> bool {
        self.fixed_http_credential || self.system_http.is_some() || (self.proxy.is_some() && self.ssh.is_none())
    }
}

fn restrict_redirects(settings: &NetworkProxySettings) -> bool {
    settings.mode != NetworkProxyMode::Disabled && !settings.exclusions.trim().is_empty()
}

impl GitService {
    pub(super) fn probe_fetch<T>(
        &self,
        remote: git2::Remote<'_>,
        parent: Option<&Repository>,
        inspect: impl FnOnce(&git2::Remote<'_>, &GitRoute) -> Result<T>,
    ) -> Result<T> {
        self.probe_fetch_with_scope(remote, parent, None, inspect)
    }

    pub(super) fn probe_fetch_with_scope<T>(
        &self,
        mut remote: git2::Remote<'_>,
        parent: Option<&Repository>,
        proxy_scope: Option<&git2::Remote<'_>>,
        inspect: impl FnOnce(&git2::Remote<'_>, &GitRoute) -> Result<T>,
    ) -> Result<T> {
        let actual = remote.url()?;
        let settings = &self.proxy_settings;
        let route = GitRoute::check(settings, proxy_scope.unwrap_or(&remote), actual)?;
        let callbacks = self.remote_callbacks_for_url(parent, actual);
        if route.managed_http() || restrict_redirects(settings) {
            return route.probe_same_host(remote, callbacks, Some(&self.cancelled), |remote| inspect(remote, &route));
        }
        // 没有排除规则时保留原生直连对 http.followRedirects 的默认处理。
        route.run(Some(&self.cancelled), || {
            let mut connection = remote.connect_auth(git2::Direction::Fetch, Some(callbacks), None)?;
            inspect(connection.remote(), &route)
        })
    }

    pub(crate) fn source_format(
        &self,
        remote: git2::Remote<'_>,
        parent: Option<&Repository>,
    ) -> Result<ObjectFormat> {
        if let Some(format) = submodule::local_source(remote.url()?)? {
            return Ok(format);
        }
        self.probe_fetch(remote, parent, |remote, _| Ok(remote.object_format()?))
    }

    pub(super) fn push_refspec(&self, repo: &Repository, name: &RemoteName, refspec: String) -> Result<()> {
        preflight_worktree_write(repo)?;
        let operation = self.for_remote(repo, &name.0);
        let remote = repo.find_remote(&name.0)?;
        let url = remote.pushurl()?.unwrap_or(remote.url()?);
        check_source(repo, url)?;
        let route = GitRoute::check(&self.proxy_settings, &remote, url)?;
        let mut options = PushOptions::new();
        if restrict_redirects(&self.proxy_settings) {
            options.follow_redirects(git2::RemoteRedirect::None);
        }
        options.remote_callbacks(operation.remote_callbacks_for_url(Some(repo), url));
        route.run(Some(&self.cancelled), || upload(&remote, repo.object_format(), &refspec, &options))
    }
}
