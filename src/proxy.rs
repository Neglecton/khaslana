mod exclusions;
pub mod http;
pub(crate) mod tunnel;
mod validation;

use serde::{Deserialize, Serialize};
use url::Url;

use crate::ssh_host_trust::SshEndpoint;
use crate::types::{GitError, Result, domain_ui_resources as messages};
use crate::ui_i18n::{LocalizedMessage, UiMessage, encode};
use validation::{ProxyFieldKind, parse_proxy};
pub(crate) use validation::{ensure_git_http_direct, validate_system_proxy};

/// 仅供新库初始化和手动添加。旧配置缺字段时必须保留原有路由。
pub const RECOMMENDED_EXCLUSIONS: &str =
    "localhost\n127.0.0.0/8\n::1\n10.0.0.0/8\n172.16.0.0/12\n192.168.0.0/16\nfc00::/7";

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct NetworkProxySettings {
    pub mode: NetworkProxyMode,
    pub custom: CustomProxySettings,
    pub exclusions: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum NetworkProxyMode {
    #[default]
    Disabled,
    System,
    Custom,
    /// 加载失败时不允许以默认直连配置继续请求。
    #[serde(skip)]
    Unavailable,
}

#[derive(Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct CustomProxySettings {
    pub http_proxy: String,
    pub https_proxy: String,
    pub socks5_proxy: String,
}

impl std::fmt::Debug for CustomProxySettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CustomProxySettings")
            .field("http", &!self.http_proxy.is_empty())
            .field("https", &!self.https_proxy.is_empty())
            .field("socks5", &!self.socks5_proxy.is_empty())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoteProtocol {
    Http,
    Https,
    Ssh,
    Other,
}

fn error(message: UiMessage) -> GitError {
    GitError::Localized(LocalizedMessage::new(message, &[]))
}

impl NetworkProxySettings {
    fn checked_rules(&self) -> Result<Vec<exclusions::Rule>> {
        match self.mode {
            NetworkProxyMode::Unavailable => return Err(error(messages::PROXY_UNAVAILABLE)),
            NetworkProxyMode::Custom => self.custom.validate()?,
            NetworkProxyMode::System | NetworkProxyMode::Disabled => {}
        }
        exclusions::parse(&self.exclusions)
    }

    pub fn validate(&self) -> Result<()> {
        self.checked_rules().map(|_| ())
    }

    pub fn exclusion_for_target(&self, target_url: &str) -> Result<Option<String>> {
        let rules = self.checked_rules()?;
        let (_, host) = target(target_url)?;
        Ok(host.and_then(|h| exclusions::matching_rule(&rules, &h)))
    }

    /// 浏览器有自己的逐请求匹配逻辑，启动时只取协议对应的基础代理。
    pub fn proxy_for_scheme(&self, https: bool) -> Result<Option<String>> {
        self.validate()?;
        self.base_proxy(if https { RemoteProtocol::Https } else { RemoteProtocol::Http })
    }

    fn base_proxy(&self, protocol: RemoteProtocol) -> Result<Option<String>> {
        match self.mode {
            NetworkProxyMode::Disabled => Ok(None),
            NetworkProxyMode::System => system_proxy(protocol),
            NetworkProxyMode::Custom => Ok(self.custom.proxy_for_protocol(protocol)),
            NetworkProxyMode::Unavailable => Err(error(messages::PROXY_UNAVAILABLE)),
        }
    }

    /// 只有显式直连、命中排除或没有对应代理时返回 None。配置错误由调用方终止请求。
    pub fn proxy_url_for_target(&self, target_url: &str) -> Result<Option<String>> {
        let rules = self.checked_rules()?;
        let (protocol, host) = target(target_url)?;
        let proxy = self.base_proxy(protocol)?;
        if host.is_some_and(|host| exclusions::matching_rule(&rules, &host).is_some()) {
            return Ok(None);
        }
        Ok(proxy)
    }

    pub fn describe_for_remote(&self, remote_url: Option<&str>) -> String {
        let Some(url) = remote_url else { return encode(messages::NO_PROXY, &[]) };
        if self.mode != NetworkProxyMode::Disabled {
            match self.exclusion_for_target(url) {
                Ok(Some(rule)) => return encode(messages::PROXY_EXCLUDED, &[("rule", &rule)]),
                Err(_) => return encode(messages::PROXY_UNAVAILABLE, &[]),
                Ok(None) => {}
            }
        }
        match self.mode {
            NetworkProxyMode::Disabled => encode(messages::NO_PROXY, &[]),
            NetworkProxyMode::System => encode(messages::USING_A_PROXY_FROM_GIT_CONFIGURATION_OR_ENVIRONMENT_VARIABLES, &[]),
            NetworkProxyMode::Custom => self.custom.proxy_for_remote(Some(url))
                .map(|url| describe_proxy(messages::USING_CUSTOM_PROXY, &url))
                .unwrap_or_else(|| encode(messages::NO_MATCHING_CUSTOM_PROXY_CONNECTING_DIRECTLY, &[])),
            NetworkProxyMode::Unavailable => encode(messages::PROXY_UNAVAILABLE, &[]),
        }
    }
}

fn describe_proxy(message: UiMessage, value: &str) -> String {
    let Ok(url) = parse_proxy(value, ProxyFieldKind::Any) else {
        return encode(messages::INVALID_PROXY_ADDRESS, &[]);
    };
    // 绝不把 URL 中的账号、密码放进消息参数。
    let address = format!("{}://{}", url.scheme(), &url[url::Position::BeforeHost..url::Position::BeforePath]);
    encode(message, &[("url", &address)])
}

pub(crate) fn describe_system_route(proxy: Option<&str>) -> String {
    match proxy {
        Some(url) => describe_proxy(messages::SYSTEM_PROXY_ROUTE, url),
        None => encode(messages::NO_PROXY, &[]),
    }
}

impl CustomProxySettings {
    pub fn validate(&self) -> Result<()> {
        for (value, kind) in [
            (&self.http_proxy, ProxyFieldKind::Http),
            (&self.https_proxy, ProxyFieldKind::Http),
            (&self.socks5_proxy, ProxyFieldKind::Socks5),
        ] {
            if !value.trim().is_empty() {
                parse_proxy(value.trim(), kind)?;
            }
        }
        Ok(())
    }

    pub fn normalized(&self) -> Self {
        Self {
            http_proxy: self.http_proxy.trim().to_string(),
            https_proxy: self.https_proxy.trim().to_string(),
            socks5_proxy: self.socks5_proxy.trim().to_string(),
        }
    }

    pub fn proxy_for_remote(&self, remote_url: Option<&str>) -> Option<String> {
        self.proxy_for_protocol(target(remote_url?).ok()?.0)
    }

    pub(crate) fn ssh_proxy(&self) -> Option<String> {
        self.proxy_for_protocol(RemoteProtocol::Ssh)
    }

    fn proxy_for_protocol(&self, protocol: RemoteProtocol) -> Option<String> {
        // 顺序只用于选择已填写的字段。选定后连接失败不会尝试其他线路。
        let (http, https, socks) = (&self.http_proxy, &self.https_proxy, &self.socks5_proxy);
        let fields = match protocol {
            RemoteProtocol::Http => [http, socks, https],
            RemoteProtocol::Https => [https, http, socks],
            RemoteProtocol::Ssh => [socks, http, https],
            RemoteProtocol::Other => return None,
        };
        fields.into_iter().map(|s| s.trim()).find(|s| !s.is_empty()).map(str::to_owned)
    }
}

// SSH 在 Git 配置未指定代理时，与设备共用环境变量的协议优先级。
pub(crate) fn ssh_environment_proxy() -> Result<Option<String>> {
    let mut selected = None;
    let mut best = u8::MAX;
    for key in ["http_proxy", "HTTP_PROXY", "https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"] {
        match std::env::var(key) {
            Ok(value) if !value.trim().is_empty() => {
                let value = value.trim();
                let url = parse_proxy(value, ProxyFieldKind::Any)?;
                let rank = match url.scheme() { "http" => 1, "https" => 2, _ => 0 };
                if rank < best {
                    selected = Some(value.to_owned());
                    best = rank;
                }
            }
            Err(std::env::VarError::NotUnicode(_)) => return Err(error(messages::INVALID_PROXY_ADDRESS)),
            _ => {}
        }
    }
    Ok(selected)
}

fn system_proxy(protocol: RemoteProtocol) -> Result<Option<String>> {
    let keys = match protocol {
        RemoteProtocol::Https => ["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"],
        RemoteProtocol::Http => ["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"],
        RemoteProtocol::Ssh => return ssh_environment_proxy(),
        RemoteProtocol::Other => return Ok(None),
    };
    for key in keys {
        match std::env::var(key) {
            Ok(value) if !value.trim().is_empty() => {
                validate_system_proxy(value.trim())?;
                return Ok(Some(value.trim().into()));
            }
            Err(std::env::VarError::NotUnicode(_)) => return Err(error(messages::INVALID_PROXY_ADDRESS)),
            _ => {}
        }
    }
    Ok(None)
}

fn target(value: &str) -> Result<(RemoteProtocol, Option<String>)> {
    let value = value.trim();
    if let Some((scheme, rest)) = value.split_once("://") {
        let protocol = match scheme.to_ascii_lowercase().as_str() {
            "http" => Some(RemoteProtocol::Http),
            "https" => Some(RemoteProtocol::Https),
            _ => None,
        };
        if let Some(protocol) = protocol {
            let invalid = || error(messages::INVALID_PROXY_TARGET);
            let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
            if authority.is_empty() || authority.contains('\\') || authority.chars().any(char::is_control) {
                return Err(invalid());
            }
            let url = Url::parse(value).map_err(|_| invalid())?;
            return Ok((protocol, Some(url.host_str().ok_or_else(invalid)?.into())));
        }
    } else if value.split_once(':').is_some_and(|(prefix, _)| prefix.contains(['/', '\\'])) {
        // 本地文件名可含冒号。只有第一个路径分隔符之前的冒号才可能是 SCP 地址。
        return Ok((RemoteProtocol::Other, None));
    }
    if let Some(endpoint) = SshEndpoint::from_url(value)? {
        return Ok((RemoteProtocol::Ssh, Some(endpoint.host)));
    }
    Ok((RemoteProtocol::Other, None))
}

#[cfg(test)]
#[path = "tests/proxy.rs"]
mod tests;
