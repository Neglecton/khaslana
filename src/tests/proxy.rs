use super::*;

fn with_rules(rules: &str) -> NetworkProxySettings {
    NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        exclusions: rules.to_string(),
        custom: CustomProxySettings { socks5_proxy: "socks5h://proxy.example".into(), ..Default::default() },
    }
}

#[test]
fn proxy_exclusions_match_literal_ips_only_and_keep_network_boundaries() {
    let settings = with_rules(RECOMMENDED_EXCLUSIONS);
    for (host, rule) in [
        ("127.255.0.2", "127.0.0.0/8"), ("10.20.30.20", "10.0.0.0/8"),
        ("172.16.0.0", "172.16.0.0/12"), ("172.31.255.255", "172.16.0.0/12"),
        ("192.168.1.1", "192.168.0.0/16"), ("[::1]", "::1"), ("[fdff::1]", "fc00::/7"),
        ("LOCALHOST.", "localhost"),
    ] {
        assert_eq!(settings.exclusion_for_host(host).unwrap().as_deref(), Some(rule));
        assert_eq!(settings.proxy_url_for_target(&format!("https://{host}:443/")).unwrap(), None);
    }
    for host in ["172.15.255.255", "172.32.0.0", "fe80::1", "localhost.invalid", "::2"] {
        assert_eq!(settings.exclusion_for_host(host).unwrap(), None);
    }
    let settings = with_rules("127.0.0.0/8,::1");
    assert!(settings.proxy_url_for_target("http://localhost/").unwrap().is_some());
}

#[test]
fn exclusion_rules_are_host_scoped_for_git_and_http() {
    let mut settings = with_rules(" NAS.local.,*.example.com\r\n[::1]，例子.测试");
    for value in ["https://user@NAS.LOCAL.:443/org", "https://例子.测试/", "ssh://git@[::1]:2222/a",
        "git@NAS.local:repo", "nas.local:path", "ssh+git://a.b.example.com/x",
        "http://a.example.com/"] {
        assert!(settings.exclusion_for_target(value).unwrap().is_some(), "{value}");
        assert_eq!(settings.proxy_url_for_target(value).unwrap(), None);
    }
    for url in ["https://example.com", "https://badexample.com", "git@foo.nas.local:path", "https://nas.local@foo.example.org"] {
        assert!(settings.proxy_url_for_target(url).unwrap().is_some(), "{url}");
    }
    for local in ["file:///nas.local/a", "./a/b:c", "/a/nas.local:b", r"D:\nas.local\git", "C:/a.git"] {
        assert_eq!(settings.exclusion_for_target(local).unwrap(), None);
        assert_eq!(settings.proxy_url_for_target(local).unwrap(), None);
    }
    settings.mode = NetworkProxyMode::System;
    assert_eq!(settings.exclusion_for_target("nas.local:path").unwrap().as_deref(), Some("nas.local"));
}

#[test]
fn merging_recommendations_retains_custom_entries_and_deduplicates() {
    let merge = NetworkProxySettings::with_recommended_exclusions;
    let merged = merge("git.lan, LOCALHOST.\n[::1]\n10.0.0.12/8,git.lan");
    assert_eq!(merge(&merged), merged);
    assert_eq!(merge(""), RECOMMENDED_EXCLUSIONS);
    assert!(merged.contains("git.lan"));
    assert_eq!(with_rules(&merged).exclusion_rules().unwrap().len(), 8);
    assert_eq!(merged.matches("git.lan").count(), 1);
    assert!(merge("bad/rule").contains("bad/rule"));
}

#[test]
fn invalid_exclusions_report_the_original_line_without_echoing_input() {
    for bad in ["*", "*.*.test", "https://host", "192.168.0.0/33", "::1/129", "127.0.0.256", "example.com:123", "*.127.0.0.1", ".", "user@host", "a..b", "bad host", "<local>"] {
        let err = with_rules(&format!("localhost\n\nvalid.example, {bad}")).validate().unwrap_err();
        assert!(err.is_message(messages::INVALID_PROXY_EXCLUSION.key));
        assert!(err.display_in(crate::language::Language::En).contains("line 3"));
    }
}

#[test]
fn active_proxy_errors_block_requests_even_for_excluded_destinations() {
    use crate::git::transport::GitRoute;
    let mut settings = with_rules("localhost");
    let remote = git2::Remote::create_detached("https://localhost/repo").unwrap();
    let actual = remote.url().unwrap();
    for bad in ["socks5://", "socks5h://host:", "socks5://host:0", "socks5://host:65536", "http://host", "socks5://a b", "socks5://h/foo", "socks5://h/#x", "socks5://h?x", "socks5://u@h", "socks5://:p@h", "socks5://u:%FF@h", "socks5://u:%xx@h", &format!("socks5://u:{}@host", "a".repeat(256))] {
        settings.custom.socks5_proxy = bad.into();
        assert!(settings.proxy_url_for_target("https://localhost").is_err(), "{bad}");
        assert!(GitRoute::check(&settings, &remote, actual).is_err(), "{bad}");
    }
    settings.mode = NetworkProxyMode::Unavailable;
    assert!(settings.proxy_for_scheme(true).is_err());
    assert!(settings.proxy_url_for_target("http://localhost").is_err());
    let error = GitRoute::check(&settings, &remote, actual).err().unwrap();
    assert!(error.is_message(messages::PROXY_UNAVAILABLE.key));
}

#[test]
fn proxy_descriptions_keep_messages_and_hide_authentication() {
    let mut settings = with_rules("nas.local");
    settings.custom.https_proxy = "http://secretuser:secretpass@proxy.example:8080".into();
    let description = settings.describe_for_remote(Some("https://example.com"));
    let actual = crate::ui_i18n::resolve(&description);
    assert!(actual.contains("proxy.example:8080"));
    assert!(!format!("{settings:?} {description} {actual}").contains("secret"));
    assert!(crate::ui_i18n::resolve(&settings.describe_for_remote(Some("ssh://nas.local"))).contains("nas.local"));
}

#[test]
fn default_proxy_settings_disable_proxy() {
    let settings: NetworkProxySettings = serde_json::from_str("{}").unwrap();
    assert_eq!(settings.mode, NetworkProxyMode::Disabled);
    assert_eq!(settings.custom, CustomProxySettings::default());
}

#[test]
fn proxy_settings_accept_missing_custom_fields() {
    let settings: NetworkProxySettings = serde_json::from_str(
        r#"{"mode":"Custom","custom":{"https_proxy":"http://127.0.0.1:7890"}}"#,
    )
    .unwrap();
    assert_eq!(settings.mode, NetworkProxyMode::Custom);
    assert_eq!(settings.custom.http_proxy, "");
    assert_eq!(settings.custom.https_proxy, "http://127.0.0.1:7890");
    assert_eq!(settings.custom.socks5_proxy, "");
    assert!(settings.exclusions.is_empty());
    assert_eq!(settings.proxy_url_for_target("https://10.20.30.20/").unwrap().as_deref(), Some("http://127.0.0.1:7890"));
}

#[test]
fn custom_proxy_validates_supported_protocols() {
    let settings = NetworkProxySettings {
        exclusions: String::new(),
        mode: NetworkProxyMode::Custom,
        custom: CustomProxySettings {
            http_proxy: "http://127.0.0.1:7890".into(),
            https_proxy: "https://proxy.example:443".into(),
            socks5_proxy: "socks5h://127.0.0.1:1080".into(),
        },
    };
    assert!(settings.validate().is_ok());
}

#[test]
fn custom_proxy_rejects_wrong_field_protocols() {
    let settings = NetworkProxySettings {
        exclusions: String::new(),
        mode: NetworkProxyMode::Custom,
        custom: CustomProxySettings {
            http_proxy: "socks5://127.0.0.1:1080".into(),
            ..Default::default()
        },
    };
    assert!(settings.validate().is_err());
}

#[test]
fn custom_proxy_rejects_invalid_protocol_only_when_custom_mode() {
    let settings = NetworkProxySettings {
        exclusions: String::new(),
        mode: NetworkProxyMode::Disabled,
        custom: CustomProxySettings {
            http_proxy: "socks5://127.0.0.1:1080".into(),
            ..Default::default()
        },
    };
    assert!(settings.validate().is_ok());

    let settings = NetworkProxySettings {
        exclusions: String::new(),
        mode: NetworkProxyMode::Custom,
        custom: settings.custom,
    };
    assert!(settings.validate().is_err());
}

#[test]
fn custom_proxy_selects_proxy_by_remote_protocol() {
    let custom = CustomProxySettings {
        http_proxy: "http://http-proxy:8080".into(),
        https_proxy: "http://https-proxy:8080".into(),
        socks5_proxy: "socks5://127.0.0.1:1080".into(),
    };
    assert_eq!(
        custom.proxy_for_remote(Some("http://example.com/repo.git")),
        Some("http://http-proxy:8080".into())
    );
    assert_eq!(
        custom.proxy_for_remote(Some("https://example.com/repo.git")),
        Some("http://https-proxy:8080".into())
    );
    assert_eq!(
        custom.proxy_for_remote(Some("git@example.com:team/repo.git")),
        Some("socks5://127.0.0.1:1080".into())
    );
}

#[test]
fn custom_proxy_uses_the_remaining_fields_in_protocol_order() {
    let mut settings = with_rules("");
    let http = "http://127.0.0.1:8080";
    let https = "https://127.0.0.1:8443";
    let socks = "socks5h://127.0.0.1:1080";
    let targets = ["http://host.test/", "https://host.test/", "git@host.test:repo"];
    for ([http_proxy, https_proxy, socks5_proxy], expected) in [
        (["", https, socks], [socks, https, socks]),
        ([http, "", socks], [http, http, socks]),
        ([http, https, ""], [http, https, http]),
        (["", https, ""], [https, https, https]),
    ] {
        settings.custom = CustomProxySettings {
            http_proxy: http_proxy.into(),
            https_proxy: https_proxy.into(),
            socks5_proxy: socks5_proxy.into(),
        };
        for (url, proxy) in targets.into_iter().zip(expected) {
            assert_eq!(settings.proxy_url_for_target(url).unwrap().as_deref(), Some(proxy), "{url}");
        }
    }
}

#[test]
fn custom_proxy_falls_back_to_socks5_for_https_when_specific_missing() {
    let custom = CustomProxySettings {
        socks5_proxy: "socks5://127.0.0.1:1080".into(),
        ..Default::default()
    };
    assert_eq!(
        custom.proxy_for_remote(Some("https://example.com/repo.git")),
        Some("socks5://127.0.0.1:1080".into())
    );
}

#[test]
fn custom_proxy_does_not_apply_socks5_to_file_remote() {
    let custom = CustomProxySettings {
        socks5_proxy: "socks5://127.0.0.1:1080".into(),
        ..Default::default()
    };
    assert_eq!(custom.proxy_for_remote(Some("file:///tmp/repo.git")), None);
}

#[test]
fn proxy_url_for_target_disabled_returns_none() {
    let settings = NetworkProxySettings::default();
    assert_eq!(
        settings.proxy_url_for_target("https://api.openai.com").unwrap(),
        None
    );
}

#[test]
fn proxy_url_for_target_custom_https_picks_https_proxy() {
    let settings = NetworkProxySettings {
        exclusions: String::new(),
        mode: NetworkProxyMode::Custom,
        custom: CustomProxySettings {
            https_proxy: "http://127.0.0.1:7890".into(),
            ..Default::default()
        },
    };
    assert_eq!(
        settings.proxy_url_for_target("https://api.openai.com").unwrap(),
        Some("http://127.0.0.1:7890".into())
    );
}

#[test]
fn proxy_url_for_target_custom_http_picks_http_proxy() {
    let settings = NetworkProxySettings {
        exclusions: String::new(),
        mode: NetworkProxyMode::Custom,
        custom: CustomProxySettings {
            http_proxy: "http://127.0.0.1:7890".into(),
            ..Default::default()
        },
    };
    assert_eq!(
        settings.proxy_url_for_target("http://localhost:1234").unwrap(),
        Some("http://127.0.0.1:7890".into())
    );
}

#[test]
fn proxy_url_for_target_custom_falls_back_to_socks5() {
    let settings = NetworkProxySettings {
        exclusions: String::new(),
        mode: NetworkProxyMode::Custom,
        custom: CustomProxySettings {
            socks5_proxy: "socks5://127.0.0.1:1080".into(),
            ..Default::default()
        },
    };
    assert_eq!(
        settings.proxy_url_for_target("https://api.openai.com").unwrap(),
        Some("socks5://127.0.0.1:1080".into())
    );
}
