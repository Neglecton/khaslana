//! libgit2 的标准流工厂没有 payload。仅在同步操作期间绑定当前线程的目标与代理，
//! 独立线程、嵌套操作和异常展开都不能继承其他仓库的线路。
use std::{
    cell::{OnceCell, RefCell},
    ffi::{CStr, c_char, c_int, c_void},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    ptr,
    sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}},
    time::Duration,
};

use git2::{Binding, FetchOptions, IntoCString, Remote, Repository, build::CheckoutBuilder};
use libgit2_sys as raw;
use scoped_tls::scoped_thread_local;

use super::{GitRoute, GitService, GitError, Result, failure, git_remote_connect_ext, http, is_http, messages, restrict_redirects, submodule, transfer_error};
use crate::proxy::tunnel;

struct Operation {
    route: OnceCell<GitRoute>,
    error: RefCell<Option<GitError>>,
    cancel: Option<Arc<AtomicBool>>,
    ssh_watch: RefCell<Option<tunnel::CancelWatch>>,
}

scoped_thread_local!(static ACTIVE: Operation);

#[cfg(test)]
#[path = "../../tests/git/transport_operation.rs"]
mod tests;

pub(super) fn cancel_flag() -> Option<Arc<AtomicBool>> {
    ACTIVE.with(|op| op.cancel.clone())
}

pub(super) fn check_cancel() -> Result<()> {
    if ACTIVE.is_set() && ACTIVE.with(|op| op.cancel.as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed))) {
        Err(failure(messages::CANCELLED))
    } else {
        Ok(())
    }
}

fn invalid() -> GitError { failure(messages::INVALID_PROXY_TARGET) }

// C 层只返回失败码，Rust 调用方在退出作用域时取回原始的结构化错误。
pub(super) fn callback(f: impl FnOnce() -> Result<()>) -> c_int {
    let result = catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(failure(messages::PROXY_TUNNEL)));
    if let Err(error) = result {
        if ACTIVE.is_set() {
            ACTIVE.with(|op| { op.error.borrow_mut().get_or_insert(error); });
        }
        return raw::GIT_EUSER as c_int;
    }
    0
}

fn scoped<T>(route: OnceCell<GitRoute>, cancel: Option<&Arc<AtomicBool>>, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let op = Operation {
        route,
        error: RefCell::new(None),
        cancel: cancel.cloned(),
        ssh_watch: RefCell::new(None),
    };
    ACTIVE.set(&op, || {
        check_cancel()?;
        let result = f();
        let result = op.error.take().map_or(result, Err);
        // shutdown 会表现为 EOF 或底层 I/O 错误。已有成功回执的推送仍须报告其真实结果。
        if let Err(error) = &result
            && op.route.get().is_some_and(|r| r.proxy.is_some() || r.managed_http())
            && !error.is_message(messages::PUSH_LOCAL_UPDATE_FAILED.key)
        {
            check_cancel()?;
        }
        result
    })
}

unsafe extern "C" {
    fn klado_register_socket() -> c_int;
    fn git_transport_new(out: *mut *mut raw::git_transport, remote: *mut raw::git_remote, url: *const c_char) -> c_int;
}

impl GitRoute {
    fn prepare(&self) -> Result<()> {
        // 此时已经持有 Remote，libgit2 已初始化。仅首次需要 SSH 代理时注册一次。
        static REGISTERED: OnceLock<bool> = OnceLock::new();
        if self.proxy.is_some() && self.ssh.is_some()
            && !*REGISTERED.get_or_init(|| unsafe { klado_register_socket() == 0 })
        {
            return Err(failure(messages::PROXY_UNAVAILABLE));
        }
        Ok(())
    }

    pub(crate) fn run<T>(&self, cancel: Option<&Arc<AtomicBool>>, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.prepare()?;
        scoped(OnceCell::from(self.clone()), cancel, f)
    }

    pub(crate) fn probe_same_host<T>(
        &self,
        remote: Remote<'_>,
        callbacks: git2::RemoteCallbacks<'_>,
        cancel: Option<&Arc<AtomicBool>>,
        inspect: impl FnOnce(&Remote<'_>) -> Result<T>,
    ) -> Result<T> {
        self.run(cancel, || {
            let callbacks = Box::new(callbacks);
            let mut options = raw::git_remote_connect_options {
                version: 1,
                callbacks: callbacks.raw(),
                proxy_opts: git2::ProxyOptions::new().raw(),
                follow_redirects: raw::GIT_REMOTE_REDIRECT_NONE,
                custom_headers: raw::git_strarray { strings: ptr::null_mut(), count: 0 },
            };
            if self.managed_http() { options.callbacks.transport = Some(http_transport); }
            // 先释放远端及其传输对象，再释放回调 payload。固定凭据的探测禁止更换主机。
            let connection = remote;
            let code = unsafe { git_remote_connect_ext(connection.raw(), raw::GIT_DIRECTION_FETCH, &options) };
            if code != 0 { return Err(git2::Error::last_error(code).into()); }
            inspect(&connection)
        })
    }
}

#[cfg(windows)]
type Socket = usize;
#[cfg(unix)]
type Socket = c_int;

// 仅明确的非代理操作才允许原生 connect。代理目标与 libgit2 解析结果不一致时中止。
#[unsafe(no_mangle)]
extern "C" fn klado_ssh_socket(out: *mut Socket, host: *const c_char, port: *const c_char, timeout: c_int) -> c_int {
    if !ACTIVE.is_set() || ACTIVE.with(|op| op.route.get().is_some_and(|r| r.proxy.is_none())) {
        return raw::GIT_PASSTHROUGH as c_int;
    }
    callback(|| ACTIVE.with(|op| {
        let route = op.route.get().ok_or_else(invalid)?;
        let endpoint = route.ssh.as_ref().ok_or_else(invalid)?;
        let proxy = route.proxy.as_deref().ok_or_else(invalid)?;
        // 参数由 proxy_socket.c 分配，直到本次 connect 返回始终有效。
        if host.is_null() || port.is_null() { return Err(invalid()); }
        let host = unsafe { CStr::from_ptr(host) }.to_str().map_err(|_| invalid())?;
        let port = unsafe { CStr::from_ptr(port) }.to_str().ok().and_then(|s| s.parse::<u16>().ok());
        if !host.trim_matches(['[', ']']).eq_ignore_ascii_case(&endpoint.host) || port != Some(endpoint.port) {
            return Err(invalid());
        }
        let limit = if timeout > 0 { Duration::from_millis(timeout as u64) } else { Duration::from_secs(30) };
        let stream = tunnel::open(proxy, &endpoint.host, endpoint.port, limit, check_cancel)?;
        if let Some(cancel) = &op.cancel {
            op.ssh_watch.replace(Some(tunnel::CancelWatch::start(&stream, cancel)?));
        }
        #[cfg(windows)]
        let socket = std::os::windows::io::IntoRawSocket::into_raw_socket(stream) as Socket;
        #[cfg(unix)]
        let socket = std::os::fd::IntoRawFd::into_raw_fd(stream);
        // 所有权从此属于 libgit2 的 socket_close，SSH 仍按原始 URL 校验主机和认证。
        unsafe { *out = socket; }
        Ok(())
    }))
}

pub(super) fn managed_http() -> bool {
    ACTIVE.is_set() && ACTIVE.with(|op| op.route.get().is_some_and(GitRoute::managed_http))
}

pub(super) fn http_route() -> Result<GitRoute> {
    if !managed_http() { return Err(invalid()); }
    ACTIVE.with(|op| op.route.get().cloned().ok_or_else(invalid))
}

// clone 创建 origin 前尚不知道仓库专属代理。只有不需要逐跳核验的直连才使用原生 HTTP。
extern "C" fn http_transport(out: *mut *mut raw::git_transport, remote: *mut raw::git_remote, _: *mut c_void) -> c_int {
    if !ACTIVE.is_set() { return raw::GIT_EUSER as c_int; }
    ACTIVE.with(|op| {
        let Some(route) = op.route.get() else { return raw::GIT_EUSER as c_int; };
        if !route.managed_http() {
            if route.proxy.is_some() { return raw::GIT_EUSER as c_int; }
            return unsafe { git_transport_new(out, remote, raw::git_remote_url(remote)) };
        }
        let mut def = raw::git_smart_subtransport_definition {
            callback: Some(http::klado_git_http), rpc: 1, param: ptr::null_mut(),
        };
        unsafe { raw::git_transport_smart(out, remote, ptr::from_mut(&mut def).cast()) }
    })
}

impl GitService {
    pub(crate) fn fetch_on_route(
        &self, parent: Option<&Repository>, remote: Remote<'_>, refs: &[&str], log: Option<&str>, prune: bool,
    ) -> Result<()> {
        let url = remote.url()?;
        let route = GitRoute::check(&self.proxy_settings, &remote, url)?;
        let mut options = FetchOptions::new();
        options.remote_callbacks(self.remote_callbacks_for_url(parent, url));
        if prune { options.prune(git2::FetchPrune::On); }
        if restrict_redirects(&self.proxy_settings) { options.follow_redirects(git2::RemoteRedirect::None); }
        route.run(Some(&self.cancelled), || {
            let mut remote = remote;
            if !route.managed_http() {
                return remote.fetch(refs, Some(&mut options), log).map_err(transfer_error);
            }
            // git2 没有公开 callbacks.transport 的 setter。所有指针只借用到同步 fetch 返回。
            let refs = refs.iter().map(|s| s.into_c_string()).collect::<std::result::Result<Vec<_>, _>>()?;
            let mut pointers: Vec<_> = refs.iter().map(|s| s.as_ptr().cast_mut()).collect();
            let specs = raw::git_strarray { strings: pointers.as_mut_ptr(), count: pointers.len() };
            let log = log.map(IntoCString::into_c_string).transpose()?;
            let mut opts = options.raw();
            opts.callbacks.transport = Some(http_transport);
            let code = unsafe { raw::git_remote_fetch(remote.raw(), &specs, &opts, log.as_ref().map_or(ptr::null(), |s| s.as_ptr())) };
            if code != 0 { return Err(transfer_error(git2::Error::last_error(code))); }
            Ok(())
        })
    }
}

struct CloneSource<'a> {
    service: &'a GitService,
    expected: &'a str,
}

extern "C" fn create_origin(
    out: *mut *mut raw::git_remote, repo: *mut raw::git_repository, name: *const c_char,
    url: *const c_char, payload: *mut c_void,
) -> c_int {
    callback(|| {
        let source = unsafe { &*payload.cast::<CloneSource<'_>>() };
        let mut origin = ptr::null_mut();
        let code = unsafe { raw::git_remote_create(&mut origin, repo, name, url) };
        if code != 0 { return Err(git2::Error::last_error(code).into()); }
        let remote = unsafe { Remote::from_raw(origin) };
        let actual = remote.url()?;
        // clone 会把相对本地路径转成绝对路径。条件配置改变网络目标时不能沿用旧的认证上下文。
        if submodule::local_source(actual)?.is_none() && actual != source.expected {
            return Err(failure(messages::CLONE_SOURCE_CHANGED));
        }
        let route = GitRoute::check(&source.service.proxy_settings, &remote, actual)?;
        route.prepare()?;
        ACTIVE.with(|op| op.route.set(route).map_err(|_| invalid()))?;
        // 失败时由 Remote 析构，只有成功返回后才转交给 git_clone。
        unsafe { *out = std::mem::ManuallyDrop::new(remote).raw(); }
        Ok(())
    })
}

pub(in crate::git) fn clone_on_route(
    service: &GitService, parent: Option<&Repository>, url: &str, expected: &str, staging: &Path,
    mut checkout: CheckoutBuilder<'_>,
) -> Result<Repository> {
    let mut source = CloneSource { service, expected };
    let mut fetch = FetchOptions::new();
    fetch.remote_callbacks(service.remote_callbacks_for_url(parent, expected));
    if restrict_redirects(&service.proxy_settings) { fetch.follow_redirects(git2::RemoteRedirect::None); }
    let url = url.into_c_string()?;
    let path = staging.into_c_string()?;
    scoped(OnceCell::new(), Some(&service.cancelled), || {
        // 与 RepoBuilder 相同的默认选项和 checkout 回调，只补入每次操作的传输工厂。
        // libgit2 会复制 origin，因此不能把代理状态仅挂在 create_origin 返回的句柄上。
        let mut opts = unsafe { std::mem::zeroed() };
        let code = unsafe { raw::git_clone_init_options(&mut opts, raw::GIT_CLONE_OPTIONS_VERSION) };
        if code != 0 { return Err(git2::Error::last_error(code).into()); }
        unsafe { checkout.configure(&mut opts.checkout_opts); }
        opts.remote_cb = Some(create_origin);
        opts.remote_cb_payload = ptr::from_mut(&mut source).cast();
        opts.fetch_opts = fetch.raw();
        if is_http(expected) { opts.fetch_opts.callbacks.transport = Some(http_transport); }
        let mut repo = ptr::null_mut();
        let code = unsafe { raw::git_clone(&mut repo, url.as_ptr(), path.as_ptr(), &opts) };
        if code != 0 { return Err(transfer_error(git2::Error::last_error(code))); }
        Ok(unsafe { Repository::from_raw(repo) })
    })
}
