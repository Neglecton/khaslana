//! 代理和固定凭据探测共用 Git Smart HTTP，避免 WinHTTP 把 SOCKS 地址当作直连，
//! 或在重定向后沿用原站凭据。libgit2 继续处理 pkt-line、协商、pack 和引用回执。
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    io::{Read, Seek, Write},
    ptr,
    sync::OnceLock,
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use git2::Binding;
use libgit2_sys as raw;
use ureq::{http::{Method, Request, header}, tls::{Certificate, RootCerts, TlsConfig}};
use url::Url;
use zeroize::Zeroizing;

use super::{GitError, GitRoute, LocalizedMessage, Result, failure, messages, operation::{callback, cancel_flag, check_cancel, http_route}};
use crate::proxy::http::{self, RequestError};

unsafe extern "C" {
    fn klado_git_userpass(
        out: *mut *mut raw::git_cred, owner: *mut raw::git_transport, hint: *const c_char,
        user: *mut *const c_char, password: *mut *const c_char,
    ) -> c_int;
}

fn failed(reason: &str) -> GitError {
    GitError::Localized(LocalizedMessage::new(messages::GIT_HTTP_FAILED, &[("reason", reason)]))
}

fn http_error(error: ureq::Error) -> GitError {
    match http::into_tunnel_error(error) {
        Ok(cause) => cause,
        Err(error) => failed(&http::safe_error(&error)),
    }
}

fn basic(user: &[u8], password: &[u8]) -> Zeroizing<String> {
    let mut pair = Zeroizing::new(user.to_vec());
    pair.push(b':');
    pair.extend_from_slice(password);
    let mut header = Zeroizing::new(String::from("Basic "));
    STANDARD.encode_string(&pair, &mut header);
    header
}

// Git HTTPS 使用系统根证书，始终按真实源站的主机名建立独立 TLS 会话。
fn tls_config() -> TlsConfig {
    static CONFIG: OnceLock<TlsConfig> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let roots = rustls_native_certs::load_native_certs();
        let roots = roots.certs.iter().map(|der| Certificate::from_der(der).to_owned());
        TlsConfig::builder().root_certs(RootCerts::from(roots)).build()
    }).clone()
}

#[repr(C)]
struct Http {
    base: raw::git_smart_subtransport,
    owner: *mut raw::git_transport,
    route: GitRoute,
    auth: Option<Zeroizing<String>>,
    redirected_base: Option<Url>,
}

impl Http {
    fn credentials(&self, url: &Url) -> Result<Zeroizing<String>> {
        let user = percent_encoding::percent_decode_str(url.username()).collect::<Vec<_>>();
        if !self.route.fixed_http_credential && self.auth.is_none() && let Some(password) = url.password() {
            let password = Zeroizing::new(percent_encoding::percent_decode_str(password).collect::<Vec<_>>());
            return Ok(basic(&user, &password));
        }
        let user = CString::new(user).map_err(|_| failure(messages::INVALID_PROXY_TARGET))?;
        let hint = if user.as_bytes().is_empty() { ptr::null() } else { user.as_ptr() };
        let (mut cred, mut name, mut secret) = (ptr::null_mut(), ptr::null(), ptr::null());
        // 智能传输仍持有真实远端 URL 和本次 Git 回调。凭据归 Cred 所有，字符串仅在释放前借用。
        let code = unsafe { klado_git_userpass(&mut cred, self.owner, hint, &mut name, &mut secret) };
        let _cred = (!cred.is_null()).then(|| unsafe { git2::Cred::from_raw(cred) });
        if code != 0 && code != raw::GIT_PASSTHROUGH as c_int {
            return Err(git2::Error::last_error(code).into());
        }
        if name.is_null() || secret.is_null() { return Err(failed("HTTP 401")); }
        Ok(unsafe { basic(CStr::from_ptr(name).to_bytes(), CStr::from_ptr(secret).to_bytes()) })
    }
}

#[repr(C)]
struct Rpc {
    base: raw::git_smart_subtransport_stream,
    url: Url,
    service: &'static str,
    listing: bool,
    body: tempfile::SpooledTempFile,
    response: Option<ureq::BodyReader<'static>>,
}

impl Rpc {
    fn send(&mut self) -> Result<ureq::BodyReader<'static>> {
        let invalid = || failure(messages::INVALID_PROXY_TARGET);
        // 公告和后续 RPC 属于同一传输。仓库路径发生同源跳转时，POST 必须跟随最终基址。
        let transport = unsafe { &mut *self.base.subtransport.cast::<Http>() };
        let mut url = transport.redirected_base.as_ref().unwrap_or(&self.url).clone();
        url.set_password(None).map_err(|_| invalid())?;
        url.set_username("").map_err(|_| invalid())?;
        url.set_fragment(None);
        let path = url.path().trim_end_matches('/');
        let method = if self.listing {
            url.set_path(&format!("{path}/info/refs"));
            url.query_pairs_mut().append_pair("service", self.service);
            Method::GET
        } else {
            url.set_path(&format!("{path}/{}", self.service));
            Method::POST
        };
        let accept = format!("application/x-{}-{}", self.service, if self.listing { "advertisement" } else { "result" });
        let size = self.body.stream_position()?;
        let mut config = ureq::Agent::config_builder()
            .proxy(None).max_redirects(0).http_status_as_error(false)
            .user_agent("git/2.0 (Klado)").accept_encoding("identity")
            .timeout_connect(Some(Duration::from_secs(30)));
        if url.scheme() == "https" { config = config.tls_config(tls_config()); }
        let agent = http::git_agent(transport.route.proxy.clone(), config.build(), cancel_flag());
        // 代理的 407 在隧道层处理。只有源站 401 可以请求 Git 凭据，普通操作允许原凭据
        // 提供者淘汰连续被拒的记录，固定凭据测试只尝试一次。
        let mut attempts = 0;
        let response = http::authenticated_request(url.as_str(), method.clone(), |target| {
            if target != url.as_str() {
                let mut base = http::target_url(target)?;
                if self.listing {
                    let path = base.path().strip_suffix("/info/refs").ok_or_else(invalid)?.to_owned();
                    base.set_path(&path);
                    base.set_query(self.url.query());
                }
                if let Some(scope) = &transport.route.system_http {
                    scope.verify(base.as_str(), transport.route.proxy.as_deref())?;
                }
                if self.listing { transport.redirected_base = Some(base); }
            }
            loop {
                check_cancel()?;
                let mut request = Request::builder().method(method.clone()).uri(target)
                    .header(header::ACCEPT, &accept).header(header::CACHE_CONTROL, "no-cache");
                if let Some(auth) = &transport.auth {
                    let mut value = header::HeaderValue::from_str(auth).map_err(|_| failed("HTTP 401"))?;
                    value.set_sensitive(true);
                    request = request.header(header::AUTHORIZATION, value);
                }
                let response = if self.listing {
                    agent.run(request.body(()).map_err(|_| invalid())?)
                } else {
                    self.body.rewind().map_err(GitError::from)?;
                    let request = request.header(header::CONTENT_TYPE, format!("application/x-{}-request", self.service))
                        .header(header::CONTENT_LENGTH, size)
                        .body(ureq::SendBody::from_reader(&mut self.body)).map_err(|_| invalid())?;
                    agent.run(request)
                }.map_err(http_error)?;
                if response.status() != 401 || attempts >= 3
                    || (transport.route.fixed_http_credential && transport.auth.is_some())
                {
                    return Ok(response);
                }
                let basic = response.headers().get_all(header::WWW_AUTHENTICATE).iter().any(|value| {
                    value.to_str().ok().and_then(|s| s.split_ascii_whitespace().next())
                        .is_some_and(|s| s.eq_ignore_ascii_case("Basic"))
                });
                if !basic { return Ok(response); }
                drop(response);
                attempts += 1;
                transport.auth = Some(transport.credentials(&self.url)?);
            }
        }).map_err(|error| match error {
            RequestError::Policy(error) => error,
            RequestError::Transport(error) => http_error(error),
        })?;
        if response.status() != 200 {
            return Err(failed(&format!("HTTP {}", response.status().as_u16())));
        }
        let content = response.headers().get(header::CONTENT_TYPE).and_then(|h| h.to_str().ok())
            .and_then(|s| s.split(';').next()).unwrap_or_default();
        if !content.trim().eq_ignore_ascii_case(&accept) { return Err(failed("Content-Type")); }
        Ok(response.into_body().into_reader())
    }
}

// libgit2 管理操作顺序。两个 #[repr(C)] 对象都以原生接口开头，返回后各自只由 free 回收。
#[unsafe(no_mangle)]
pub(super) extern "C" fn klado_git_http(
    out: *mut *mut raw::git_smart_subtransport, owner: *mut raw::git_transport, _: *mut c_void,
) -> c_int {
    callback(|| {
        let transport = Box::new(Http {
            base: raw::git_smart_subtransport { action: Some(action), close: Some(close), free: Some(free) },
            owner, route: http_route()?, auth: None, redirected_base: None,
        });
        unsafe { *out = Box::into_raw(transport).cast(); }
        Ok(())
    })
}

extern "C" fn action(
    out: *mut *mut raw::git_smart_subtransport_stream, transport: *mut raw::git_smart_subtransport,
    url: *const c_char, service: raw::git_smart_service_t,
) -> c_int {
    callback(|| {
        let (service, listing) = match service {
            raw::GIT_SERVICE_UPLOADPACK_LS => ("git-upload-pack", true),
            raw::GIT_SERVICE_UPLOADPACK => ("git-upload-pack", false),
            raw::GIT_SERVICE_RECEIVEPACK_LS => ("git-receive-pack", true),
            raw::GIT_SERVICE_RECEIVEPACK => ("git-receive-pack", false),
            _ => return Err(failure(messages::INVALID_PROXY_TARGET)),
        };
        let url = unsafe { CStr::from_ptr(url) }.to_str().ok().and_then(|s| Url::parse(s).ok())
            .filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
            .ok_or_else(|| failure(messages::INVALID_PROXY_TARGET))?;
        let stream = Box::new(Rpc {
            base: raw::git_smart_subtransport_stream {
                subtransport: transport, read: Some(read), write: Some(write), free: Some(free_stream),
            },
            url, service, listing,
            // libgit2 先交付完整的请求，再读取响应。大包转入匿名临时文件，401 重试可回绕。
            body: tempfile::spooled_tempfile(1024 * 1024), response: None,
        });
        unsafe { *out = Box::into_raw(stream).cast(); }
        Ok(())
    })
}

extern "C" fn read(stream: *mut raw::git_smart_subtransport_stream, data: *mut c_char, size: usize, n: *mut usize) -> c_int {
    callback(|| {
        check_cancel()?;
        let rpc = unsafe { &mut *stream.cast::<Rpc>() };
        if rpc.response.is_none() { rpc.response = Some(rpc.send()?); }
        let mut buffer = [0; 16384];
        let limit = size.min(buffer.len());
        let read = rpc.response.as_mut().unwrap().read(&mut buffer[..limit])
            .map_err(|e| failed(&e.kind().to_string()))?;
        unsafe {
            if read > 0 { ptr::copy_nonoverlapping(buffer.as_ptr(), data.cast(), read); }
            *n = read;
        }
        Ok(())
    })
}

extern "C" fn write(stream: *mut raw::git_smart_subtransport_stream, data: *const c_char, size: usize) -> c_int {
    callback(|| {
        check_cancel()?;
        if size > 0 {
            let rpc = unsafe { &mut *stream.cast::<Rpc>() };
            let bytes = unsafe { std::slice::from_raw_parts(data.cast(), size) };
            rpc.body.write_all(bytes)?;
        }
        Ok(())
    })
}

extern "C" fn free_stream(stream: *mut raw::git_smart_subtransport_stream) {
    unsafe { drop(Box::from_raw(stream.cast::<Rpc>())); }
}

extern "C" fn close(transport: *mut raw::git_smart_subtransport) -> c_int {
    let transport = unsafe { &mut *transport.cast::<Http>() };
    transport.auth = None;
    transport.redirected_base = None;
    0
}

extern "C" fn free(transport: *mut raw::git_smart_subtransport) {
    unsafe { drop(Box::from_raw(transport.cast::<Http>())); }
}
