use super::*;
use khaslana::{CustomProxySettings, NetworkProxyMode};

#[test]
fn oauth_uses_the_requested_host_and_preserves_poll_status_and_timeouts() {
    let settings = NetworkProxySettings {
        mode: NetworkProxyMode::Custom,
        custom: CustomProxySettings { https_proxy: "http://proxy.test:8080".into(), ..Default::default() },
        exclusions: "github.com,gitee.com".into(),
    };
    for (endpoint, method, proxied) in [
        (DEVICE_CODE_URL, Method::POST, false),
        (TOKEN_URL, Method::POST, false),
        (USER_URL, Method::GET, true),
        (GITEE_BROKER_URL, Method::POST, true),
        (GITEE_USER_API, Method::GET, false),
    ] {
        oauth_request(&settings, endpoint, method, None, |agent, url| {
            assert_eq!(url, endpoint);
            let config = agent.config();
            assert_eq!(config.max_redirects(), 0);
            assert_eq!(config.proxy().is_some(), proxied);
            assert_eq!(config.http_status_as_error(), endpoint != TOKEN_URL);
            let timeouts = config.timeouts();
            for timeout in [timeouts.connect, timeouts.send_body, timeouts.recv_response, timeouts.recv_body] {
                assert_eq!(timeout, Some(Duration::from_secs(20)));
            }
            Ok(ureq::http::Response::new(ureq::Body::builder().data(Vec::new())))
        }).unwrap();
    }
}

#[test]
fn oauth_cancellation_also_stops_an_allowed_same_origin_redirect() {
    let cancel = AtomicBool::new(false);
    let result = oauth_request(&NetworkProxySettings::default(), USER_URL, Method::GET, Some(&cancel), |_, _| {
        assert!(!cancel.swap(true, Ordering::Relaxed));
        Ok(ureq::http::Response::builder().status(302).header("Location", "/new-user")
            .body(ureq::Body::builder().data(Vec::new())).unwrap())
    });
    assert!(matches!(result, Err(RequestError::Policy(error)) if error.is_message(domain_ui_resources::CANCELLED.key)));
}

#[test]
fn unavailable_routes_stop_all_oauth_endpoints_and_do_not_expose_tokens() {
    let settings = NetworkProxySettings { mode: NetworkProxyMode::Unavailable, ..Default::default() };
    let cancel = AtomicBool::new(false);
    let expected = khaslana::ui_i18n::text(domain_ui_resources::PROXY_UNAVAILABLE);
    let secret = "fixture-only";
    for error in [
        request_device_code(&settings, &cancel).unwrap_err(),
        poll_for_token(&settings, secret.into(), 0, 60, &cancel).unwrap_err(),
        fetch_login(&settings, secret, &cancel).unwrap_err(),
        exchange_via_broker(&settings, secret, &cancel).unwrap_err(),
        gitee_refresh_via_broker(&settings, secret).unwrap_err(),
        fetch_gitee_login(&settings, secret, &cancel).unwrap_err(),
    ] {
        assert_eq!(error, expected);
        assert!(!error.contains(secret));
    }
    let response: BrokerTokenResponse = serde_json::from_str(r#"{"error_description":"echo: fixture-only"}"#).unwrap();
    assert!(!response.grant_or_error(secret, domain_ui_resources::THE_BROKER_DID_NOT_RETURN_A_TOKEN)
        .unwrap_err().contains(secret));
}
