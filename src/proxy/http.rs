//! 应用内 HTTP 请求共用的代理与跳转约束。所有请求显式指定线路，关闭 ureq 自动跳转。
use std::sync::Arc;
use std::time::Duration;

use ureq::http::{Method, Response, header::LOCATION};
use url::Url;

mod connector;
pub(crate) use connector::{git_agent, into_tunnel_error, proxied_agent};

use super::{NetworkProxySettings, error as invalid, tunnel};
use crate::types::{GitError, Result, domain_ui_resources as messages};
use crate::ui_i18n::LocalizedMessage;

// 与 ureq 原先的默认上限一致。相对地址、循环以及跨站跳转共用这一计数。
const MAX_REDIRECTS: usize = 10;

type ConfigBuilder = ureq::config::ConfigBuilder<ureq::typestate::AgentScope>;

/// 调用方只配置请求参数，选路和跳转策略在生成 Agent 前统一落实。
pub struct AgentBuilder {
    route: Option<(Arc<tunnel::Proxy>, ureq::Proxy)>,
}

impl AgentBuilder {
    pub fn build(self, configure: impl FnOnce(ConfigBuilder) -> ConfigBuilder) -> ureq::Agent {
        let config = configure(ureq::Agent::config_builder()).max_redirects(0);
        match self.route {
            Some((proxy, marker)) => proxied_agent(proxy, config.proxy(Some(marker)).build()),
            None => config.proxy(None).build().new_agent(),
        }
    }

    /// 需主动中止阻塞读写的请求在直连时也由隧道连接器接管，沿用已选线路和目标 TLS。
    pub(crate) fn build_watched(
        self, idle: Duration, stopped: impl Fn() -> bool + Send + Sync + 'static,
    ) -> ureq::Agent {
        let (proxy, marker) = self.route.unzip();
        // ureq 3.4 在读响应体时仍检查 recv_response 的截止时间。首包和后续读写统一由
        // 套接字空闲上限兜底，跨多次读写的有效进展由 stopped 检查，避免截断正常长流。
        let config = ureq::Agent::config_builder().max_redirects(0).proxy(marker)
            .timeout_connect(Some(idle.min(Duration::from_secs(30)))).build();
        connector::tunnel_agent(proxy, config, Some(Arc::new(stopped)), Some(idle), true)
    }
}

pub type HttpResponse = Response<ureq::Body>;
pub type HttpResult = std::result::Result<HttpResponse, RequestError>;

/// 选路和安全检查失败必须终止，不能当作瞬时网络错误重试或换源。
#[derive(Debug)]
pub enum RequestError {
    Policy(GitError),
    Transport(ureq::Error),
}

impl From<GitError> for RequestError {
    fn from(error: GitError) -> Self { Self::Policy(error) }
}

impl From<ureq::Error> for RequestError {
    fn from(error: ureq::Error) -> Self { Self::Transport(application_error(error)) }
}

// 仅 Git 调用方需要取回隧道原错。保留应用的超时阶段、网络错误类别和重试语义。
fn application_error(error: ureq::Error) -> ureq::Error {
    if let Some(phase) = connector::tunnel_timeout(&error) {
        return ureq::Error::Timeout(phase);
    }
    match into_tunnel_error(error) {
        Ok(GitError::Io(error)) => ureq::Error::Io(error.kind().into()),
        Ok(error) if error.is_message(messages::PROXY_DNS.key) => ureq::Error::HostNotFound,
        Ok(error) if error.is_message(messages::PROXY_TLS.key) => ureq::Error::Tls("TLS"),
        Ok(error) if error.is_message(messages::PROXY_AUTH.key) => {
            ureq::Error::Io(std::io::ErrorKind::PermissionDenied.into())
        }
        Ok(_) => ureq::Error::ConnectionFailed,
        Err(error) => error,
    }
}

/// 只有选路明确返回 None 才可直连。不能保留 ureq 默认的环境代理或 NO_PROXY。
pub(crate) fn agent_builder(proxy_url: Option<&str>) -> Result<AgentBuilder> {
    let Some(value) = proxy_url else { return Ok(AgentBuilder { route: None }); };
    let invalid_proxy = || invalid(messages::HTTP_INVALID_PROXY);
    let proxy = tunnel::Proxy::parse(value).map_err(|_| invalid_proxy())?;
    // 标记只供 ureq 跳过提前解析、区分连接池和判定下载失败策略。认证与 DNS 均由隧道负责。
    let protocol = match proxy.scheme {
        tunnel::Scheme::Http => ureq::ProxyProtocol::Http,
        tunnel::Scheme::Https => ureq::ProxyProtocol::Https,
        tunnel::Scheme::Socks5 => ureq::ProxyProtocol::Socks5,
        tunnel::Scheme::Socks5h => ureq::ProxyProtocol::Socks5h,
    };
    let host = if proxy.host.contains(':') { format!("[{}]", proxy.host) } else { proxy.host.clone() };
    let marker = ureq::Proxy::builder(protocol).host(&host).port(proxy.port).resolve_target(false)
        .build().map_err(|_| invalid_proxy())?;
    Ok(AgentBuilder { route: Some((Arc::new(proxy), marker)) })
}

pub fn builder_for_target(settings: &NetworkProxySettings, target: &str) -> Result<AgentBuilder> {
    let proxy = settings.proxy_url_for_target(target)?;
    agent_builder(proxy.as_deref())
}

/// URL、代理响应、JSON 原始值都可能包含密钥或签名参数，只保留诊断所需的类别和错误码。
pub fn safe_error(error: &ureq::Error) -> String {
    match error {
        ureq::Error::StatusCode(_) | ureq::Error::Timeout(_) | ureq::Error::HostNotFound
        | ureq::Error::ConnectionFailed | ureq::Error::InvalidProxyUrl | ureq::Error::TlsRequired
        | ureq::Error::BodyExceedsLimit(_) | ureq::Error::LargeResponseHeader(_, _) => error.to_string(),
        ureq::Error::Json(error) => format!("JSON {}:{}", error.line(), error.column()),
        ureq::Error::Io(error) => error.kind().to_string(),
        ureq::Error::ConnectProxyFailed(_) => "HTTP CONNECT".into(),
        ureq::Error::BadUri(_) | ureq::Error::RequireHttpsOnly(_) => "URI".into(),
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => "TLS".into(),
        _ => "HTTP".into(),
    }
}

fn valid_target(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.has_host() && url.port() != Some(0)
        && url.username().is_empty() && url.password().is_none()
}

fn ambiguous(value: &str) -> bool {
    value.is_empty() || value.contains('\\') || value.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// 选路和发送必须使用同一个规范化地址，避免不同 URL 解析器对主机的解释不同。
pub(crate) fn target_url(value: &str) -> Result<Url> {
    let invalid_target = || invalid(messages::HTTP_INVALID_TARGET);
    let (scheme, rest) = value.split_once("://").ok_or_else(invalid_target)?;
    // URL 解析器会自动补齐多余斜杠后的主机，也会丢弃空用户信息和空端口。
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if ambiguous(value) || authority.is_empty() || authority.contains('@') || authority.ends_with(':')
        || !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return Err(invalid_target());
    }
    let mut url = Url::parse(value).map_err(|_| invalid_target())?;
    if !valid_target(&url) { return Err(invalid_target()); }
    url.set_fragment(None);
    Ok(url)
}

/// 只有下载可跨源。令牌请求按协议、主机和有效端口核验同源，POST 只接受保留方法的跳转。
#[derive(Clone, Copy)]
enum RedirectPolicy {
    Download,
    AuthenticatedGet,
    AuthenticatedPost,
}

fn request(target: &str, policy: RedirectPolicy, mut send: impl FnMut(&str) -> HttpResult) -> HttpResult {
    let mut url = target_url(target)?;
    let mut followed = 0;
    loop {
        let response = send(url.as_str())?;
        let status = response.status();
        if !status.is_redirection() { return Ok(response); }
        if followed == MAX_REDIRECTS { return Err(invalid(messages::HTTP_REDIRECT_LIMIT).into()); }
        let invalid_redirect = || invalid(messages::HTTP_INVALID_REDIRECT);
        if !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Err(invalid_redirect().into());
        }
        let mut locations = response.headers().get_all(LOCATION).iter();
        let location = locations.next().and_then(|value| value.to_str().ok()).ok_or_else(invalid_redirect)?;
        if locations.next().is_some() || ambiguous(location) { return Err(invalid_redirect().into()); }
        // 绝对地址与协议相对地址沿用首跳的严格检查。只有相对路径和查询交给 join，
        // 防止它将 https:///host、https:host 等错误写法悄悄修正后再发请求。
        let mut next = if location.starts_with("//") {
            target_url(&format!("{}:{location}", url.scheme())).map_err(|_| invalid_redirect())?
        } else if location.split(['/', '?', '#']).next().is_some_and(|part| part.contains(':')) {
            target_url(location).map_err(|_| invalid_redirect())?
        } else {
            url.join(location).map_err(|_| invalid_redirect())?
        };
        if !valid_target(&next) || (url.scheme() == "https" && next.scheme() != "https") {
            return Err(invalid_redirect().into());
        }
        if !matches!(policy, RedirectPolicy::Download) && (url.origin() != next.origin()
            || (matches!(policy, RedirectPolicy::AuthenticatedPost) && !matches!(status.as_u16(), 307 | 308))) {
            return Err(invalid(messages::HTTP_BLOCKED_REDIRECT).into());
        }
        next.set_fragment(None);
        url = next;
        followed += 1;
    }
}

pub fn authenticated_request(target: &str, method: Method, send: impl FnMut(&str) -> HttpResult) -> HttpResult {
    let policy = if method == Method::GET { RedirectPolicy::AuthenticatedGet } else { RedirectPolicy::AuthenticatedPost };
    request(target, policy, send)
}

/// 每跳只重建无凭据的 GET，不复制上一跳的头、Cookie 或代理认证。大文件按阶段限时。
pub(crate) fn download(settings: &NetworkProxySettings, target: &str, timeout: Duration) -> HttpResult {
    download_with(settings, target, timeout, |agent, url| agent.get(url).call())
}

fn download_with(settings: &NetworkProxySettings, target: &str, timeout: Duration,
    mut send: impl FnMut(&ureq::Agent, &str) -> std::result::Result<HttpResponse, ureq::Error>,
) -> HttpResult {
    request(target, RedirectPolicy::Download, |url| {
        let agent = builder_for_target(settings, url)?.build(|config| {
            config.timeout_connect(Some(Duration::from_secs(30)))
                .timeout_recv_response(Some(timeout))
                .timeout_recv_body(Some(timeout))
                .timeout_send_body(Some(timeout))
        });
        let error = match send(&agent, url) {
            Ok(response) if response.status().is_success() || response.status().is_redirection() => return Ok(response),
            Ok(response) => ureq::Error::StatusCode(response.status().as_u16()),
            Err(error) => application_error(error),
        };
        // 代理连接失败不可触发另一个可能直连的源。源站明确返回 HTTP 错误则保留原换源逻辑。
        if agent.config().proxy().is_some() && !matches!(error, ureq::Error::StatusCode(code) if code != 407) {
            return Err(GitError::Localized(LocalizedMessage::new(messages::HTTP_PROXY_FAILED,
                &[("reason", &safe_error(&error))])).into());
        }
        Err(RequestError::Transport(error))
    })
}

#[cfg(test)]
#[path = "../tests/proxy_http.rs"]
mod tests;
