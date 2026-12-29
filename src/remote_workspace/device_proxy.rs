//! 读取系统设置与逐次匹配设备主机分开。输入过程中只使用快照，不能读取 Git 或解析 DNS。
use crate::{
    GitError, Result,
    proxy::{
        NetworkProxyMode, NetworkProxySettings,
        tunnel::{Proxy, Scheme},
    },
    ui_i18n::{LocalizedMessage, UiMessage},
};
use std::{env, fmt, sync::Arc};
use zeroize::Zeroizing;

const CONFIG: UiMessage = UiMessage::new(
    "remote.ssh.proxy_config",
    "无法读取设备代理配置，请检查代理地址、Git 配置和代理环境变量。",
    "Could not read the device proxy settings. Check the proxy URL, Git configuration and proxy environment variables.",
);

fn config_error() -> GitError {
    GitError::Localized(LocalizedMessage::new(CONFIG, &[]))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceRouteKind {
    Disabled,
    Excluded,
    Manual,
    Http,
    Https,
    Socks5,
    Socks5h,
}

#[derive(Clone, PartialEq, Eq)]
enum Route {
    Disabled,
    Excluded(String),
    Manual,
    Proxy(Arc<Proxy>),
}

impl Route {
    fn kind(&self) -> DeviceRouteKind {
        match self {
            Self::Disabled => DeviceRouteKind::Disabled,
            Self::Excluded(_) => DeviceRouteKind::Excluded,
            Self::Manual => DeviceRouteKind::Manual,
            Self::Proxy(proxy) => match proxy.scheme {
                Scheme::Http => DeviceRouteKind::Http,
                Scheme::Https => DeviceRouteKind::Https,
                Scheme::Socks5 => DeviceRouteKind::Socks5,
                Scheme::Socks5h => DeviceRouteKind::Socks5h,
            },
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct DeviceProxy {
    rules: NetworkProxySettings,
    default: Route,
}

#[derive(Clone, PartialEq, Eq)]
pub struct DeviceRoute {
    host: String,
    use_proxy: bool,
    route: Route,
}

// 比较时包括已选代理的端点和认证信息；调试输出不包含 URL、主机、例外规则或凭据。
impl fmt::Debug for DeviceProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceProxy")
            .field("kind", &self.default.kind())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for DeviceRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceRoute")
            .field("kind", &self.kind())
            .finish_non_exhaustive()
    }
}

impl DeviceProxy {
    pub fn resolve(settings: &NetworkProxySettings) -> Result<Self> {
        settings.validate()?;
        let default = match settings.mode {
            NetworkProxyMode::Unavailable => return Err(config_error()),
            NetworkProxyMode::Disabled => Route::Disabled,
            NetworkProxyMode::System => system_proxy()?,
            NetworkProxyMode::Custom => match settings.custom.ssh_proxy() {
                Some(value) => {
                    let url = Zeroizing::new(value);
                    Route::Proxy(Arc::new(Proxy::parse(&url)?))
                }
                None => Route::Disabled,
            },
        };
        // 只保留匹配规则，避免在快照里再存一份含认证信息的原始 URL。
        let rules = NetworkProxySettings {
            mode: settings.mode,
            exclusions: settings.exclusions.clone(),
            ..Default::default()
        };
        Ok(Self { rules, default })
    }

    pub fn route(&self, host: &str, use_proxy: bool) -> Result<DeviceRoute> {
        let host = host.trim();
        let route = if self.default == Route::Disabled {
            Route::Disabled
        } else if let Some(rule) = self.rules.exclusion_for_host(host)? {
            Route::Excluded(rule)
        } else if !use_proxy {
            Route::Manual
        } else {
            self.default.clone()
        };
        Ok(DeviceRoute {
            host: host.to_ascii_lowercase(),
            use_proxy,
            route,
        })
    }
}

impl DeviceRoute {
    pub fn kind(&self) -> DeviceRouteKind {
        self.route.kind()
    }

    pub fn exclusion(&self) -> Option<&str> {
        match &self.route {
            Route::Excluded(rule) => Some(rule),
            _ => None,
        }
    }

    pub(super) fn matches(&self, host: &str, use_proxy: bool) -> bool {
        self.host.eq_ignore_ascii_case(host) && self.use_proxy == use_proxy
    }

    pub(super) fn proxy(&self) -> Option<&Proxy> {
        match &self.route {
            Route::Proxy(proxy) => Some(proxy),
            _ => None,
        }
    }
}

fn system_proxy() -> Result<Route> {
    let config = git2::Config::open_default().map_err(|_| config_error())?;
    let mut values = Vec::new();
    match config.get_string("http.proxy") {
        Ok(value) => values.push(Zeroizing::new(value)),
        Err(e) if e.code() == git2::ErrorCode::NotFound => {}
        Err(_) => return Err(config_error()),
    }
    for key in [
        "http_proxy",
        "HTTP_PROXY",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
    ] {
        match env::var(key) {
            Ok(value) => values.push(Zeroizing::new(value)),
            Err(env::VarError::NotPresent) => {}
            Err(env::VarError::NotUnicode(_)) => return Err(config_error()),
        }
    }
    select_system_proxy(values.iter().map(|value| value.as_str()))
}

fn select_system_proxy<'a>(values: impl IntoIterator<Item = &'a str>) -> Result<Route> {
    fn priority(scheme: Scheme) -> u8 {
        match scheme {
            Scheme::Socks5 | Scheme::Socks5h => 0,
            Scheme::Http => 1,
            Scheme::Https => 2,
        }
    }

    let mut selected: Option<Proxy> = None;
    for value in values.into_iter().map(str::trim).filter(|s| !s.is_empty()) {
        // 同类代理保留来源顺序。即使已选到 SOCKS，也要校验后续每个非空配置。
        let proxy = Proxy::parse(value)?;
        if selected.as_ref().is_none_or(|old| priority(proxy.scheme) < priority(old.scheme)) {
            selected = Some(proxy);
        }
    }
    Ok(selected.map_or(Route::Disabled, |proxy| Route::Proxy(Arc::new(proxy))))
}

#[cfg(test)]
#[path = "../tests/remote_device_proxy.rs"]
mod tests;
