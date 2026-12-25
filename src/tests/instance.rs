use super::*;
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::WindowsAndMessaging::{MSG, PM_NOREMOVE, PeekMessageW};

#[test]
fn identity_separates_users_logons_sessions_and_installations() {
    let key = |sid: u8, logon, session, path: &str| {
        let luid = LUID {
            LowPart: logon,
            HighPart: 0,
        };
        instance_key(
            &[sid],
            luid,
            session,
            &mut path.encode_utf16().collect::<Vec<_>>(),
        )
        .unwrap()
    };
    let exe = r"\Device\HarddiskVolume3\A\Klado.exe";
    let original = key(1, 2, 3, exe);
    assert_eq!(original, key(1, 2, 3, &exe.to_ascii_uppercase()));
    assert_ne!(original, key(2, 2, 3, exe));
    assert_ne!(original, key(1, 3, 3, exe));
    assert_ne!(original, key(1, 2, 4, exe));
    assert_ne!(original, key(1, 2, 3, r"\Device\HarddiskVolume3\B\Klado.exe"));
}

fn directories() -> Vec<PathBuf> {
    vec![r"C:\项目\with space".into(), r"\\?\UNC\server\share\库".into()]
}

#[test]
fn packet_roundtrips_native_paths_and_rejects_truncation_or_trailing_data() {
    assert_eq!(encode(&[]).unwrap(), [0, 0]);
    assert_eq!(decode(&[0, 0]).unwrap(), Vec::<PathBuf>::new());
    let mut paths = directories();
    paths.push(OsString::from_wide(&[67, 58, 92, 0xd800]).into());
    let mut bytes = encode(&paths).unwrap();
    assert_eq!(decode(&bytes).unwrap(), paths);
    for end in 0..bytes.len() {
        assert!(decode(&bytes[..end]).is_none());
    }
    bytes.extend([0, 0]);
    assert!(decode(&bytes).is_none());
    assert!(decode(&[1, 0, 0, 0]).is_none());
    assert!(decode(&[1, 0, 1, 0, b'.', 0]).is_none());
    assert!(decode(&[1, 0, 4, 0, b'C', 0, b':', 0, b'\\', 0, 0, 0]).is_none());
    assert!(decode(&[1, 0, 255, 255]).is_none());
    assert!(decode(&vec![0; MAX_BYTES + 2]).is_none());
    for invalid in [
        "",
        "relative",
        "C:relative",
        "C:\\a\0b",
        r"\\.\pipe\name",
        r"\\?\GLOBALROOT\Device",
    ] {
        assert!(encode(&[invalid.into()]).is_err());
    }
    assert!(encode(&vec![PathBuf::from(r"C:\"); MAX_PATHS + 1]).is_err());
    let max = PathBuf::from(format!("C:\\{}", "a".repeat(MAX_UNITS - 3)));
    assert!(encode(std::slice::from_ref(&max)).is_ok());
    assert!(encode(&[max.clone(), max.clone()]).is_err());
    assert!(encode(&[max.join("b")]).is_err());
}

#[test]
fn copydata_checks_protocol_size_and_pointer_before_borrowing() {
    let mut bytes = [0u8; 2];
    let packet = COPYDATASTRUCT {
        dwData: PROTOCOL,
        cbData: 2,
        lpData: bytes.as_mut_ptr().cast(),
    };
    unsafe {
        assert_eq!(payload(&packet), Some(bytes.as_slice()));
        assert!(
            payload(&COPYDATASTRUCT {
                dwData: PROTOCOL + 1,
                ..packet
            })
            .is_none()
        );
        assert!(
            payload(&COPYDATASTRUCT {
                lpData: null_mut(),
                ..packet
            })
            .is_none()
        );
        for cb in [0, 1, 3, MAX_BYTES as u32 + 2, u32::MAX] {
            assert!(payload(&COPYDATASTRUCT { cbData: cb, ..packet }).is_none());
        }
    }
    assert_eq!(wait_for_exit(0).unwrap_err().kind(), ErrorKind::InvalidInput);
    assert_eq!(
        wait_for_exit(std::process::id()).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
}

const CHILD: &str = "KLADO_INSTANCE_TEST_CHILD";

#[test]
fn instance_child() {
    let Ok(mode) = std::env::var(CHILD) else { return };
    let key = identity(unsafe { GetCurrentProcess() }).unwrap();
    match mode.as_str() {
        "activate" => assert!(enter(&[]).unwrap().is_none()),
        "open" => assert!(enter(&directories()).unwrap().is_none()),
        "reject" | "timeout" => {
            let hwnd = find_window(&key).unwrap();
            assert!(!hwnd.is_null());
            assert!(peer(hwnd, &[0]).is_err());
            if mode == "timeout" {
                let deadline = Instant::now() + Duration::from_millis(150);
                assert_eq!(
                    send(hwnd, &[0, 0], deadline).unwrap_err().kind(),
                    ErrorKind::TimedOut
                );
            } else {
                let deadline = Instant::now() + Duration::from_secs(2);
                assert_eq!(
                    send(hwnd, &[1, 0], deadline).unwrap_err().kind(),
                    ErrorKind::ConnectionRefused
                );
                assert!(matches!(enter(&[]), Err(e) if e.kind() == ErrorKind::ConnectionRefused));
            }
        }
        "takeover" => {
            // 保留旧对象的引用，确保测试真正走等待所有权的分支。
            let mutex = Handle::checked(unsafe { CreateMutexW(null(), 0, key.as_ptr()) }).unwrap();
            assert_eq!(unsafe { WaitForSingleObject(mutex.0, 0) }, WAIT_TIMEOUT);
            std::fs::write(std::env::var_os("KLADO_INSTANCE_TEST_READY").unwrap(), []).unwrap();
            let _guard = enter(&[]).unwrap().unwrap();
            std::process::exit(0); // 模拟持锁进程异常退出，故意跳过 Drop。
        }
        _ => panic!("未知的子进程用例"),
    }
}

fn child(mode: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "system::instance::tests::instance_child", "--quiet"])
        .env(CHILD, mode)
        .stdout(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    command
}

fn finish(children: &mut [Child], pump: bool) {
    let deadline = Instant::now() + TIMEOUT + Duration::from_secs(5);
    loop {
        if pump {
            // PeekMessage 会派发同步的 WM_COPYDATA，测试不启动 GPUI 或显示窗口。
            unsafe { PeekMessageW(&mut MSG::default(), null_mut(), 0, 0, PM_NOREMOVE) };
        }
        if children
            .iter_mut()
            .all(|child| child.try_wait().unwrap().is_some())
        {
            break;
        }
        if Instant::now() >= deadline {
            for child in children {
                child.kill().ok();
                child.wait().ok();
            }
            panic!("单实例子进程未能限时退出");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    for child in children {
        assert!(child.wait().unwrap().success());
    }
}

#[test]
fn concurrent_processes_forward_once_and_can_take_over_after_exit() {
    let guard = enter(&[]).unwrap().unwrap();
    assert!(matches!(enter(&[]), Err(e) if e.kind() == ErrorKind::AlreadyExists));
    let key = identity(unsafe { GetCurrentProcess() }).unwrap();
    let mut children = [child("open").spawn().unwrap(), child("activate").spawn().unwrap()];
    // 使用不带 WS_VISIBLE 的系统静态窗口，复用正式的子类过程和窗口发现路径。
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            null(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        )
    };
    assert!(!hwnd.is_null());
    let (tx, rx) = async_channel::unbounded();
    attach_hwnd(hwnd, tx).unwrap();
    assert!(peer(hwnd, &key).is_err());
    finish(&mut children, true);
    let mut received = Vec::new();
    while let Ok(UiEvent::ExternalLaunch { directories }) = rx.try_recv() {
        received.push(directories);
    }
    received.sort_by_key(Vec::len);
    assert_eq!(received, [vec![], directories()]);
    finish(&mut [child("timeout").spawn().unwrap()], false);
    rx.close();
    finish(&mut [child("reject").spawn().unwrap()], true);
    assert!(rx.is_empty());
    assert_ne!(unsafe { DestroyWindow(hwnd) }, 0);
    assert!(find_window(&key).unwrap().is_null());

    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let mut next = child("takeover")
        .env("KLADO_INSTANCE_TEST_READY", &ready)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + TIMEOUT;
    while !ready.exists() && next.try_wait().unwrap().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let _keep_alive = Handle::checked(unsafe { CreateMutexW(null(), 0, key.as_ptr()) }).unwrap();
    drop(guard);
    finish(std::slice::from_mut(&mut next), false);
    assert!(ready.exists());
    wait_for_exit(next.id()).unwrap();
    let _recovered = enter(&[]).unwrap().unwrap();
}
