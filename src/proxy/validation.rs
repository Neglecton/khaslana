use url::Url;

use super::{Result, error, messages};

#[derive(Clone, Copy)]
pub(super) enum ProxyFieldKind {
    Http,
    Socks5,
    Any,
}

pub(crate) fn validate_system_proxy(value: &str) -> Result<()> {
    parse_proxy(value, ProxyFieldKind::Any).map(|_| ())
}

pub(super) fn parse_proxy(value: &str, kind: ProxyFieldKind) -> Result<Url> {
    if value.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err(error(messages::PROXY_URLS_CANNOT_CONTAIN_CONTROL_CHARACTERS_OR_WHITESPACE));
    }
    let unsupported = || error(messages::UNSUPPORTED_PROXY_URL_SCHEME_USE_HTTP_HTTPS_SOCKS5_OR_SOCKS5H);
    let invalid = || error(messages::INVALID_PROXY_ADDRESS);
    let (scheme, rest) = value.split_once("://").ok_or_else(unsupported)?;
    let socks = match scheme.to_ascii_lowercase().as_str() {
        "http" | "https" if !matches!(kind, ProxyFieldKind::Socks5) => false,
        "socks5" | "socks5h" if !matches!(kind, ProxyFieldKind::Http) => true,
        _ => return Err(unsupported()),
    };
    // URL 解析器会折叠空端口、反斜杠和 /.. 等路径。先检查用户实际输入的地址。
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    let address = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    if authority.contains(['/', '\\', '?', '#']) || address.is_empty() || address.ends_with(':')
        || address.contains(['%', ',', ';', '=']) || authority.matches('@').count() > 1
    {
        return Err(invalid());
    }
    let url = Url::parse(value).map_err(|_| invalid())?;
    if !url.has_host() || url.port() == Some(0) || url.host_str() == Some(".") {
        return Err(invalid());
    }
    if authority.contains('@') {
        for (index, part) in [url.username(), url.password().unwrap_or_default()].into_iter().enumerate() {
            let malformed = part.match_indices('%').any(|(index, _)| {
                part.as_bytes().get(index + 1..index + 3).is_none_or(|bytes| !bytes.iter().all(u8::is_ascii_hexdigit))
            });
            let decoded = percent_encoding::percent_decode_str(part).decode_utf8();
            if socks {
                if malformed || decoded.map_or(true, |s| !(1..=255).contains(&s.len())) {
                    return Err(error(messages::INVALID_SOCKS_CREDENTIALS));
                }
            } else if malformed || decoded.map_or(true, |s| {
                (index == 0 && (s.is_empty() || s.contains(':'))) || s.chars().any(char::is_control)
            }) {
                return Err(error(messages::INVALID_HTTP_PROXY_CREDENTIALS));
            }
        }
    }
    Ok(url)
}

pub(crate) fn ensure_git_http_direct() -> Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{Foundation::GlobalFree, Networking::WinHttp::*};
        // libgit2 用 DEFAULT_PROXY 打开 WinHTTP 会话。GIT_PROXY_NONE 仅关掉 Git 的自动选路。
        let mut info = WINHTTP_PROXY_INFO::default();
        // 安全：传入有效的可写结构，WinHTTP 分配的两个字符串须分别用 GlobalFree 释放。
        unsafe {
            if WinHttpGetDefaultProxyConfiguration(&mut info) == 0 {
                return Err(error(messages::GIT_WINHTTP_DIRECT_UNAVAILABLE));
            }
            for ptr in [info.lpszProxy, info.lpszProxyBypass] {
                if !ptr.is_null() { GlobalFree(ptr.cast()); }
            }
        }
        if info.dwAccessType != WINHTTP_ACCESS_TYPE_NO_PROXY {
            return Err(error(messages::GIT_WINHTTP_DIRECT_UNAVAILABLE));
        }
    }
    Ok(())
}
