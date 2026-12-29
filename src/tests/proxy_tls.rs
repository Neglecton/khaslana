//! 显式离线测试。只在独立测试进程内为代理设置 SSL_CERT_FILE，源站使用另一套根证书。
use std::{
    env, fs,
    io::{Read, Write},
    path::Path,
    process::Command,
    sync::{Arc, mpsc},
    time::Duration,
};

use tokio_rustls::rustls::{self, CertificateError};
use ureq::tls::{Certificate, RootCerts, TlsConfig};

use crate::git::test_support::proxy_tls;
use crate::proxy::{
    http::{HttpResponse, into_tunnel_error, proxied_agent},
    tunnel::{Proxy, open},
};
use crate::types::{GitError, domain_ui_resources as messages};

const LIMIT: Duration = Duration::from_secs(10);
const ORIGIN: &str = "origin.invalid";

#[test]
#[ignore = "离线双层 TLS 回环测试，需要 Python 3 和 cryptography"]
fn https_connect_tls_loopback() {
    // 代理 TLS 配置只初始化一次。不能在并行测试进程里改环境或复用已加载的系统信任。
    const CHILD: &str = "KLADO_PROXY_TLS_TEST_HOME";
    if let Some(home) = env::var_os(CHILD) {
        let home = Path::new(&home);
        assert_eq!(
            env::current_dir().unwrap().canonicalize().unwrap(),
            home.canonicalize().unwrap()
        );
        assert!(home.read_dir().unwrap().next().is_none());
        // 不启用 Git 源站转发，代理只信任自己的根，目标证书在 request 中独立配置。
        proxy_tls::with_https(false, run_cases);
        fs::write("passed", []).unwrap();
        return;
    }

    let home = tempfile::tempdir().unwrap();
    let name = concat!(module_path!(), "::https_connect_tls_loopback");
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .args([
            "--ignored",
            "--exact",
            name.split_once("::").unwrap().1,
            "--nocapture",
        ])
        .env_clear()
        .current_dir(home.path())
        .env(CHILD, home.path());
    proxy_tls::configure(&mut child, home.path());
    for key in ["PATH", "SystemRoot", "WINDIR", "PATHEXT"] {
        if let Some(value) = env::var_os(key) {
            child.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        child.env(key, home.path());
    }
    assert!(child.status().unwrap().success(), "隔离 TLS 测试失败");
    // --exact 过滤掉所有用例也会返回 0。
    assert!(
        home.path().join("passed").is_file(),
        "子进程没有运行 TLS 测试"
    );
}

fn once(mode: &str, test: impl FnOnce(Proxy, &mpsc::Receiver<String>)) {
    proxy_tls::once(mode, |port, events| {
        let url = format!("https://user%40fixture:proxy%2Fonly@127.0.0.1:{port}");
        test(Proxy::parse(&url).unwrap(), events);
    });
}

fn request(proxy: Proxy) -> Result<HttpResponse, ureq::Error> {
    let ca = Certificate::from_pem(&fs::read("tls/origin-ca.pem").unwrap()).unwrap();
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .timeout_global(Some(LIMIT))
        .max_redirects(0)
        .tls_config(
            TlsConfig::builder()
                .root_certs(RootCerts::from([ca]))
                .build(),
        )
        .build();
    proxied_agent(Arc::new(proxy), config)
        .get("https://origin.invalid/probe")
        .header("Authorization", "Bearer local-fixture")
        .call()
}

fn origin_error(proxy: Proxy) -> CertificateError {
    let error = into_tunnel_error(request(proxy).unwrap_err()).expect_err("代理握手应已成功");
    // rustls 的同步读写会把握手错误包装在 io::Error 内。普通断流或超时不算证书拒绝。
    let error = match error {
        ureq::Error::Rustls(error) => error,
        ureq::Error::Io(error) => error.downcast::<rustls::Error>().unwrap(),
        other => panic!("预期源站 TLS 错误，收到 {other:?}"),
    };
    match error {
        rustls::Error::InvalidCertificate(reason) => reason,
        other => panic!("预期源站证书验证失败，收到 {other:?}"),
    }
}

fn run_cases() {
    once("ssh", |proxy, _| {
        let mut stream = open(&proxy, ORIGIN, 443, LIMIT, || Ok(())).unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream.set_write_timeout(Some(LIMIT)).unwrap();
        let mut banner = [0; b"SSH-2.0-loopback\r\n".len()];
        stream.read_exact(&mut banner).unwrap();
        assert_eq!(&banner, b"SSH-2.0-loopback\r\n");
        stream.write_all(b"ping").unwrap();
        let mut reply = [0; 4];
        stream.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"pong");
        // 返回后代理须先观察到 EOF 才会报告完成。
    });
    once("cancel", |proxy, events| {
        // 确认代理已读完 CONNECT 且尚未应答，避免只测到拨号前的取消。
        let error = open(&proxy, ORIGIN, 443, LIMIT, || match events.try_recv() {
            Ok(event) => {
                assert_eq!(event, "waiting");
                Err(GitError::WorkflowCancelled)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(()),
            Err(mpsc::TryRecvError::Disconnected) => panic!("代理提前退出"),
        })
        .unwrap_err();
        assert!(matches!(error, GitError::WorkflowCancelled));
    });
    for (mode, message) in [
        ("proxy-name", messages::PROXY_TLS),
        ("proxy-issuer", messages::PROXY_TLS),
        ("403", messages::PROXY_REJECTED),
        ("407", messages::PROXY_AUTH),
    ] {
        once(mode, |proxy, _| {
            let error = open(&proxy, ORIGIN, 443, LIMIT, || Ok(())).unwrap_err();
            assert!(error.is_message(message.key), "{mode} {error:?}");
        });
        once(mode, |proxy, _| {
            let error = into_tunnel_error(request(proxy).unwrap_err()).unwrap();
            assert!(error.is_message(message.key), "{mode} {error:?}");
        });
    }
    once("origin", |proxy, _| {
        let mut response = request(proxy).unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.body_mut().read_to_string().unwrap(), "secure");
    });
    once("origin-name", |proxy, _| {
        assert!(matches!(
            origin_error(proxy),
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. }
        ));
    });
    once("origin-issuer", |proxy, _| {
        assert_eq!(origin_error(proxy), CertificateError::UnknownIssuer);
    });
}
