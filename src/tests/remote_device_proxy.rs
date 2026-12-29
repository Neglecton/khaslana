use super::*;
use crate::language::Language;

fn custom(socks: &str) -> NetworkProxySettings {
    let mut settings = NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        exclusions: String::new(),
        ..Default::default()
    };
    settings.custom.socks5_proxy = socks.to_owned();
    settings
}

#[test]
fn route_precedence_and_partial_hosts_do_not_require_dns() {
    let mut settings = custom("");
    settings.exclusions = "127.0.0.0/8".into();
    let route = |settings: &NetworkProxySettings, host: &str, enabled| {
        DeviceProxy::resolve(settings)
            .unwrap()
            .route(host, enabled)
            .unwrap()
    };
    assert_eq!(
        route(&settings, "127.0.0.1", false).kind(),
        DeviceRouteKind::Disabled
    );
    settings.custom.http_proxy = "http://127.0.0.1:8080".into();
    for enabled in [false, true] {
        let excluded = route(&settings, "127.0.0.1", enabled);
        assert_eq!(excluded.kind(), DeviceRouteKind::Excluded);
        assert_eq!(excluded.exclusion(), Some("127.0.0.0/8"));
        assert!(excluded.proxy().is_none());
        let selected = route(&settings, "localhost", enabled);
        assert_eq!(selected.kind(), if enabled { DeviceRouteKind::Http } else { DeviceRouteKind::Manual });
        assert_eq!(selected.proxy().map(|proxy| proxy.port), enabled.then_some(8080));
    }
    settings.custom.socks5_proxy = "socks5h://[::1]".into();
    let snapshot = DeviceProxy::resolve(&settings).unwrap();
    for host in ["", "  ", "a", "[", "[2001:", "name.", "localhost"] {
        let active = snapshot.route(host, true).unwrap();
        assert_eq!(active.kind(), DeviceRouteKind::Socks5h);
        assert_eq!(active.exclusion(), None);
        assert_eq!(
            snapshot.route(host, false).unwrap().kind(),
            DeviceRouteKind::Manual
        );
    }
    let route = snapshot.route("127.0.0.1", false).unwrap();
    assert_eq!(route.kind(), DeviceRouteKind::Excluded);
    assert!(route.proxy().is_none());
    let route = snapshot.route("localhost", true).unwrap();
    let proxy = route.proxy().unwrap();
    assert_eq!((proxy.host.as_str(), proxy.port), ("::1", 1080));
    assert!(proxy.credentials.is_none());
    settings.mode = NetworkProxyMode::Disabled;
    settings.custom.socks5_proxy = "invalid".into();
    assert_eq!(
        DeviceProxy::resolve(&settings)
            .unwrap()
            .route("127.0.0.1", true)
            .unwrap()
            .kind(),
        DeviceRouteKind::Disabled
    );
    settings.mode = NetworkProxyMode::Unavailable;
    assert!(DeviceProxy::resolve(&settings).is_err());
}

#[test]
fn custom_ssh_selects_the_first_filled_field_and_uses_its_url_scheme() {
    let mut settings = custom("socks5://127.0.0.1:1081");
    settings.custom.http_proxy = " https://127.0.0.1:8443 ".into();
    settings.custom.https_proxy = "http://127.0.0.1:8080".into();
    let route = |settings: &NetworkProxySettings| {
        DeviceProxy::resolve(settings).unwrap().route("device.invalid", true).unwrap()
    };
    let first = route(&settings);
    assert_eq!(first.kind(), DeviceRouteKind::Socks5);
    assert_eq!(first.proxy().unwrap().port, 1081);
    settings.custom.socks5_proxy = "  ".into();
    let second = route(&settings);
    assert_eq!(second.kind(), DeviceRouteKind::Https);
    assert_eq!(second.proxy().unwrap().port, 8443);
    settings.custom.http_proxy.clear();
    let last = route(&settings);
    assert_eq!(last.kind(), DeviceRouteKind::Http);
    assert_eq!(last.proxy().unwrap().port, 8080);
    settings.custom.http_proxy = "http://127.0.0.1:0".into();
    assert!(DeviceProxy::resolve(&settings).is_err());
    settings.custom.socks5_proxy = "socks5://127.0.0.1".into();
    assert!(DeviceProxy::resolve(&settings).is_err());
}

#[test]
fn credentials_are_decoded_once_and_affect_equality_but_never_debug_output() {
    for scheme in ["http", "https", "socks5", "socks5h"] {
        let resolve = |pass: &str| {
            let url = format!("{scheme}://sensitive%40user:{pass}@sensitive-proxy.invalid:1986");
            let mut settings = custom("");
            if scheme.starts_with("socks") {
                settings.custom.socks5_proxy = url;
            } else {
                settings.custom.http_proxy = url;
            }
            DeviceProxy::resolve(&settings).unwrap()
        };
        let snapshot = resolve("sensitive%3A%252F%2B%E5%AF%86");
        let other = resolve("another");
        let route = snapshot.route("sensitive-host.invalid", true).unwrap();
        assert_eq!(snapshot, snapshot.clone());
        assert_ne!(snapshot, other);
        assert_eq!(route, snapshot.route("SENSITIVE-HOST.invalid", true).unwrap());
        assert_ne!(route, other.route("sensitive-host.invalid", true).unwrap());
        let (user, password) = route.proxy().unwrap().credentials.as_ref().unwrap();
        assert!(user.as_str() == "sensitive@user");
        assert!(password.as_str() == "sensitive:%2F+密");
        let output = format!("{snapshot:?} {snapshot:#?} {route:?} {route:#?}");
        for private in ["sensitive", "1986", "://", "密"] {
            assert!(!output.contains(private));
        }
    }
}

#[test]
fn system_sources_prefer_first_socks_and_validate_every_nonempty_value() {
    let http = "http://127.0.0.1:8080";
    let https = "https://127.0.0.1";
    let socks = "socks5://127.0.0.1:1081";
    let remote = "SOCKS5H://127.0.0.1:1082";
    for (values, expected) in [
        (vec!["", " "], DeviceRouteKind::Disabled),
        (vec![https], DeviceRouteKind::Https),
        (vec![https, http], DeviceRouteKind::Http),
        (vec![http, https], DeviceRouteKind::Http),
        (vec![http, https, remote], DeviceRouteKind::Socks5h),
        (vec![socks, remote, https], DeviceRouteKind::Socks5),
        (vec![http, remote, socks], DeviceRouteKind::Socks5h),
    ] {
        assert_eq!(select_system_proxy(values).unwrap().kind(), expected);
    }
    for (first, second) in [
        (http, "http://127.0.0.1:8888"),
        (https, "https://127.0.0.1:8443"),
        (remote, socks),
    ] {
        let Route::Proxy(selected) = select_system_proxy([first, second]).unwrap() else {
            panic!("应选择第一个同优先级代理");
        };
        assert!(*selected == Proxy::parse(first).unwrap());
    }
    for value in [
        "socks5://sensitive@127.0.0.1",
        "socks5h://user:sensitive%FF@127.0.0.1",
        "socks5://user:sensitive@127.0.0.1:0",
        "ftp://user:sensitive@127.0.0.1",
        "http://user:sensitive@127.0.0.1:0",
        "https://user:sensitive@127.0.0.1/path",
    ] {
        for failure in [
            DeviceProxy::resolve(&custom(value)).err().unwrap(),
            select_system_proxy([value, socks]).err().unwrap(),
            select_system_proxy([socks, value]).err().unwrap(),
        ] {
            assert!(failure.message_key().is_some());
            assert!(!format!("{failure:?}").contains("sensitive"));
            for language in [Language::ZhCn, Language::En] {
                assert!(!failure.display_in(language).contains("sensitive"));
            }
        }
    }
    crate::ui_i18n::validate(&[CONFIG]).unwrap();
    assert_eq!(config_error().display_in(Language::ZhCn), CONFIG.zh);
    assert_eq!(config_error().display_in(Language::En), CONFIG.en);
}
