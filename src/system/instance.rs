//! Windows GUI 单实例。互斥量只决定谁能建窗，窗口属性只在接收端就绪后发布。

use std::cell::RefCell;
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use async_channel::Sender;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_INVALID_PARAMETER, ERROR_TIMEOUT, GetLastError, HANDLE, HWND, LPARAM, LRESULT, LUID,
    SetLastError, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_STATISTICS, TOKEN_USER,
    TokenSessionId, TokenStatistics, TokenUser,
};
use windows_sys::Win32::System::DataExchange::COPYDATASTRUCT;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_NAME_NATIVE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, ReleaseMutex,
    WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CharUpperBuffW, CreateWindowExW, DestroyWindow, EnumWindows, GetPropW,
    GetWindowThreadProcessId, HWND_MESSAGE, ISMEX_SEND, InSendMessageEx, RemovePropW, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, SMTO_ERRORONEXIT, SendMessageTimeoutW, SetPropW, WM_COPYDATA,
};

use crate::UiEvent;

const TIMEOUT: Duration = Duration::from_secs(10);
const PROTOCOL: usize = u32::from_le_bytes(*b"KL01") as usize;
const MAX_PATHS: usize = 256;
const MAX_UNITS: usize = 32_767;
const MAX_BYTES: usize = 128 * 1024;

struct Handle(HANDLE);

impl Handle {
    fn checked(raw: HANDLE) -> io::Result<Self> {
        if raw.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

pub(crate) fn wait_for_exit(pid: u32) -> io::Result<()> {
    if pid == 0 || pid == std::process::id() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let process = match Handle::checked(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) }) {
        Err(e) if e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32) => return Ok(()),
        result => result?,
    };
    match unsafe { WaitForSingleObject(process.0, 30_000) } {
        WAIT_OBJECT_0 => Ok(()),
        WAIT_TIMEOUT => Err(ErrorKind::TimedOut.into()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn name(hash: Sha256) -> Vec<u16> {
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("Local\\Klado.{hex}\0").encode_utf16().collect()
}

fn instance_key(sid: &[u8], logon: LUID, session: u32, image: &mut [u16]) -> io::Result<Vec<u16>> {
    if image.is_empty() || unsafe { CharUpperBuffW(image.as_mut_ptr(), image.len() as u32) } == 0 {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut hash = Sha256::new();
    hash.update(sid);
    hash.update(logon.LowPart.to_le_bytes());
    hash.update(logon.HighPart.to_le_bytes());
    hash.update(session.to_le_bytes());
    // u16 切片不含填充，直接按原始宽字符散列，保留无法转换成 UTF-8 的路径。
    hash.update(unsafe { std::slice::from_raw_parts(image.as_ptr().cast::<u8>(), size_of_val(image)) });
    Ok(name(hash))
}

fn identity(process: HANDLE) -> io::Result<Vec<u16>> {
    // 直接查询已装载映像的 NT 设备路径，消除盘符别名和 Win32 扩展前缀，
    // 不在窗口过程中重新打开对端的 EXE（可能在网络盘上）。
    let mut image = vec![0u16; 32_768];
    let mut len = image.len() as u32;
    let mut token = null_mut();
    unsafe {
        if QueryFullProcessImageNameW(process, PROCESS_NAME_NATIVE, image.as_mut_ptr(), &mut len) == 0
            || OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let token = Handle(token);
        // TOKEN_USER 后面紧跟可变长 SID，缓冲区要按指针对齐。
        let mut user =
            [0usize; (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(size_of::<usize>())];
        let mut stats = TOKEN_STATISTICS::default();
        let mut session = 0u32;
        let mut written = 0;
        for (kind, buf, size) in [
            (TokenUser, user.as_mut_ptr().cast(), size_of_val(&user)),
            (TokenStatistics, (&raw mut stats).cast(), size_of_val(&stats)),
            (TokenSessionId, (&raw mut session).cast(), size_of_val(&session)),
        ] {
            if GetTokenInformation(token.0, kind, buf, size as u32, &mut written) == 0 {
                return Err(io::Error::last_os_error());
            }
        }
        let sid = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let sid = std::slice::from_raw_parts(sid.cast::<u8>(), GetLengthSid(sid) as usize);
        instance_key(sid, stats.AuthenticationId, session, &mut image[..len as usize])
    }
}

fn peer(hwnd: HWND, expected: &[u16]) -> io::Result<u32> {
    let mut pid = 0;
    if unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0 || pid == std::process::id() {
        return Err(ErrorKind::PermissionDenied.into());
    }
    let process = Handle::checked(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) })?;
    if identity(process.0)? != expected {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(pid)
}

fn valid_path(path: &Path, units: &[u16]) -> bool {
    if units.len() > MAX_UNITS || units.iter().any(|&u| u < 32) || !path.is_absolute() {
        return false;
    }
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    match prefix.kind() {
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => true,
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            !server.is_empty() && !share.is_empty()
        }
        _ => false,
    }
}

// 线格式仅使用小端 u16：路径数，然后逐项写入长度和原始宽字符。零项表示激活。
// 不传 Rust 结构体、指针或 usize，也不经 UTF-8 有损转换。
fn encode(paths: &[PathBuf]) -> io::Result<Vec<u8>> {
    if paths.len() > MAX_PATHS {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut bytes = (paths.len() as u16).to_le_bytes().to_vec();
    for path in paths {
        let units: Vec<_> = path.as_os_str().encode_wide().take(MAX_UNITS + 1).collect();
        if !valid_path(path, &units) || bytes.len() + 2 + units.len() * 2 > MAX_BYTES {
            return Err(ErrorKind::InvalidInput.into());
        }
        bytes.extend((units.len() as u16).to_le_bytes());
        bytes.extend(units.into_iter().flat_map(u16::to_le_bytes));
    }
    Ok(bytes)
}

fn decode(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    if bytes.len() > MAX_BYTES || bytes.len() % 2 != 0 {
        return None;
    }
    let mut words = bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let count = words.next()? as usize;
    if count > MAX_PATHS {
        return None;
    }
    let mut paths = Vec::with_capacity(count);
    for _ in 0..count {
        let len = words.next()? as usize;
        if len == 0 || len > MAX_UNITS || len > words.len() {
            return None;
        }
        let units: Vec<_> = words.by_ref().take(len).collect();
        let path = PathBuf::from(OsString::from_wide(&units));
        if !valid_path(&path, &units) {
            return None;
        }
        paths.push(path);
    }
    words.next().is_none().then_some(paths)
}

struct Owner {
    key: Vec<u16>,
    window: Option<(HWND, Sender<UiEvent>)>,
}

thread_local! {
    static OWNER: RefCell<Option<Owner>> = const { RefCell::new(None) };
}

// Win32 互斥量由线程持有。原始 HANDLE 使守卫不可跨线程移动。
pub(crate) struct Instance(Handle);

impl Drop for Instance {
    fn drop(&mut self) {
        if let Some(owner) = OWNER.take()
            && let Some((hwnd, _)) = owner.window
        {
            unsafe { RemovePropW(hwnd, owner.key.as_ptr()) };
        }
        unsafe { ReleaseMutex(self.0.0) };
    }
}

fn find_window(key: &[u16]) -> io::Result<HWND> {
    struct Search {
        key: *const u16,
        found: HWND,
    }
    unsafe extern "system" fn visit(hwnd: HWND, param: LPARAM) -> i32 {
        let search = unsafe { &mut *(param as *mut Search) };
        if unsafe { GetPropW(hwnd, search.key) } == hwnd {
            search.found = hwnd;
            return 0;
        }
        1
    }
    let mut search = Search {
        key: key.as_ptr(),
        found: null_mut(),
    };
    if unsafe { EnumWindows(Some(visit), (&raw mut search) as LPARAM) } == 0 && search.found.is_null() {
        return Err(io::Error::last_os_error());
    }
    Ok(search.found)
}

fn remaining(deadline: Instant) -> io::Result<u32> {
    let ms = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
    if ms == 0 {
        Err(ErrorKind::TimedOut.into())
    } else {
        Ok(ms)
    }
}

pub(crate) fn enter(directories: &[PathBuf]) -> io::Result<Option<Instance>> {
    // 同一线程重复等待 Windows 互斥量会递归获得所有权。
    if OWNER.with_borrow(Option::is_some) {
        return Err(ErrorKind::AlreadyExists.into());
    }
    let deadline = Instant::now() + TIMEOUT;
    let bytes = encode(directories)?;
    let key = identity(unsafe { GetCurrentProcess() })?;
    let mutex = Handle::checked(unsafe { CreateMutexW(null(), 0, key.as_ptr()) })?;
    let mut wait = 0;
    loop {
        // 竞争者也持有句柄，不能靠命名对象是否存在判断旧进程是否退出。
        match unsafe { WaitForSingleObject(mutex.0, wait) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => {
                OWNER.set(Some(Owner { key, window: None }));
                return Ok(Some(Instance(mutex)));
            }
            WAIT_TIMEOUT => {}
            _ => return Err(io::Error::last_os_error()),
        }
        wait = remaining(deadline)?.min(40);
        let hwnd = find_window(&key)?;
        if hwnd.is_null() {
            continue;
        }
        let pid = peer(hwnd, &key);
        // 旧窗口可能在枚举后销毁。只有尚未发送时才允许重新选主。
        if unsafe { GetPropW(hwnd, key.as_ptr()) } != hwnd {
            continue;
        }
        unsafe { AllowSetForegroundWindow(pid?) };
        send(hwnd, &bytes, deadline)?;
        return Ok(None);
    }
}

fn send(target: HWND, bytes: &[u8], deadline: Instant) -> io::Result<()> {
    // wParam 本身可由调用者填写。只给这次启动创建消息窗口，属性绑定载荷和目标，
    // 接收方验证窗口所属进程后一次性取走属性，拒绝借用其他窗口或重复投递。
    let tag = name(Sha256::new().chain_update(bytes));
    let data = COPYDATASTRUCT {
        dwData: PROTOCOL,
        cbData: bytes.len() as u32,
        lpData: bytes.as_ptr().cast_mut().cast(),
    };
    unsafe {
        let source = CreateWindowExW(
            0,
            windows_sys::w!("STATIC"),
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            null_mut(),
            null(),
        );
        if source.is_null() {
            return Err(io::Error::last_os_error());
        }
        let result = (|| {
            if SetPropW(source, tag.as_ptr(), target) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut ack = 0;
            let timeout = remaining(deadline)?;
            SetLastError(0);
            let sent = SendMessageTimeoutW(
                target,
                WM_COPYDATA,
                source as WPARAM,
                (&raw const data) as LPARAM,
                SMTO_BLOCK | SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                timeout,
                &mut ack,
            );
            // 超时时对方可能已经入队，绝不重发或另开窗口。
            if sent == 0 {
                match GetLastError() {
                    0 | ERROR_TIMEOUT => Err(ErrorKind::TimedOut.into()),
                    code => Err(io::Error::from_raw_os_error(code as i32)),
                }
            } else if ack != PROTOCOL {
                Err(ErrorKind::ConnectionRefused.into())
            } else {
                Ok(())
            }
        })();
        RemovePropW(source, tag.as_ptr());
        DestroyWindow(source);
        result
    }
}

pub(crate) fn attach(window: &gpui::Window, tx: Sender<UiEvent>) -> io::Result<()> {
    let handle = HasWindowHandle::window_handle(window).map_err(|_| ErrorKind::NotConnected)?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return Err(ErrorKind::Unsupported.into());
    };
    attach_hwnd(handle.hwnd.get() as HWND, tx)
}

fn attach_hwnd(hwnd: HWND, tx: Sender<UiEvent>) -> io::Result<()> {
    OWNER.with_borrow_mut(|slot| {
        let owner = slot.as_mut().ok_or(ErrorKind::NotConnected)?;
        if owner.window.is_some() {
            return Err(ErrorKind::AlreadyExists.into());
        }
        unsafe {
            if GetWindowThreadProcessId(hwnd, null_mut()) != GetCurrentThreadId() {
                return Err(ErrorKind::InvalidInput.into());
            }
            // 未装上消息钩子时不能对其他进程宣告就绪。
            if !crate::chrome_view::shell_frame::install(hwnd)
                || SetPropW(hwnd, owner.key.as_ptr(), hwnd) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        owner.window = Some((hwnd, tx));
        Ok(())
    })
}

pub(crate) fn detach(hwnd: HWND) {
    OWNER.with_borrow_mut(|slot| {
        if let Some(owner) = slot
            && owner.window.as_ref().is_some_and(|(window, _)| *window == hwnd)
        {
            unsafe { RemovePropW(hwnd, owner.key.as_ptr()) };
            owner.window = None;
        }
    });
}

// 仅可读取系统封送的 WM_COPYDATA，借用不能超过窗口过程的本次调用。
unsafe fn payload(data: &COPYDATASTRUCT) -> Option<&[u8]> {
    let size = data.cbData as usize;
    if data.dwData != PROTOCOL || data.lpData.is_null() || !(2..=MAX_BYTES).contains(&size) || size % 2 != 0 {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(data.lpData.cast::<u8>(), size) })
}

pub(crate) unsafe fn receive(hwnd: HWND, source: WPARAM, param: LPARAM) -> LRESULT {
    if source == 0 || param == 0 || unsafe { InSendMessageEx(null()) } & ISMEX_SEND == 0 {
        return 0;
    }
    let data = unsafe { (param as *const COPYDATASTRUCT).read_unaligned() };
    let source = source as HWND;
    OWNER.with_borrow(|slot| {
        let Some(owner) = slot else { return 0 };
        let Some((window, tx)) = &owner.window else {
            return 0;
        };
        if *window != hwnd || peer(source, &owner.key).is_err() {
            return 0;
        }
        let Some(bytes) = (unsafe { payload(&data) }) else {
            return 0;
        };
        let tag = name(Sha256::new().chain_update(bytes));
        if unsafe { RemovePropW(source, tag.as_ptr()) } != hwnd {
            return 0;
        }
        let Some(directories) = decode(bytes) else {
            return 0;
        };
        if tx.try_send(UiEvent::ExternalLaunch { directories }).is_ok() {
            PROTOCOL as LRESULT
        } else {
            0
        }
    })
}

#[cfg(test)]
#[path = "../tests/instance.rs"]
mod tests;
