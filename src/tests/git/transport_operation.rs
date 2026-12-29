use super::*;
use crate::proxy::{NetworkProxyMode, NetworkProxySettings};

fn route(port: u16) -> GitRoute {
    let mut settings = NetworkProxySettings { mode: NetworkProxyMode::Custom, ..Default::default() };
    settings.custom.http_proxy = format!("http://127.0.0.1:{port}");
    let url = "http://127.0.0.1:1/test.git";
    let remote = Remote::create_detached(url).unwrap();
    GitRoute::check(&settings, &remote, url).unwrap()
}

#[test]
fn git_proxy_nested_operations_restore_route_after_error_or_unwind() {
    let outer = route(1080);
    let inner = route(8080);
    let cancelled = Arc::new(AtomicBool::new(false));
    assert!(!ACTIVE.is_set());
    outer.run(None, || {
        let current_port = || http_route().unwrap().proxy.unwrap().port;
        assert_eq!(current_port(), 1080);
        let failure = inner.run(Some(&cancelled), || {
            assert_eq!(current_port(), 8080);
            cancelled.store(true, Ordering::Release);
            check_cancel()
        }).unwrap_err();
        assert!(failure.is_message(messages::CANCELLED.key));
        assert_eq!(current_port(), 1080);
        check_cancel()?;
        let unwind = catch_unwind(AssertUnwindSafe(|| {
            inner.run::<()>(None, || panic!("模拟嵌套 Git 操作异常"))
        }));
        assert!(unwind.is_err());
        assert_eq!(current_port(), 1080);
        // 原生回调的失败只能交给所属操作，不能覆盖外层操作的结果。
        let error = inner.run(None, || {
            assert_ne!(callback(|| Err(invalid())), 0);
            Ok(())
        }).unwrap_err();
        assert!(error.is_message(messages::INVALID_PROXY_TARGET.key));
        assert_eq!(current_port(), 1080);
        Ok(())
    }).unwrap();
    assert!(!ACTIVE.is_set());
    assert!(http_route().is_err());
}
