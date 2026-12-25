use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use windows::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{CommitTransaction, CreateTransaction};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey,
    RegCreateKeyTransactedW, RegDeleteKeyTransactedW, RegGetValueW, RegOpenKeyTransactedW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

pub(crate) fn enabled() -> io::Result<bool> {
    run(&std::env::current_exe()?, Action::Check)
}

pub(crate) fn set_enabled(value: bool, label: &str) -> io::Result<bool> {
    let action = if value {
        Action::Enable(label)
    } else {
        Action::Disable
    };
    run(&std::env::current_exe()?, action)
}

pub(crate) fn refresh_label(label: &str) -> io::Result<bool> {
    run(&std::env::current_exe()?, Action::Refresh(label))
}

pub(crate) fn relocate(previous: &Path, target: &Path) -> io::Result<()> {
    run(previous, Action::Relocate(target)).map(|_| ())
}

enum Action<'a> {
    Check,
    Enable(&'a str),
    Disable,
    Refresh(&'a str),
    Relocate(&'a Path),
}

fn run(exe: &Path, action: Action<'_>) -> io::Result<bool> {
    let guard = MenuLock::acquire()?;
    let (enabled, changed) = update(r"Software\Classes", exe, action)?;
    drop(guard);
    if changed {
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }
    Ok(enabled)
}

fn exe_path(path: &Path) -> io::Result<String> {
    // 不把非法 UTF-16 替换成另一个有效路径。搬迁时旧文件可能已经不存在。
    if path.to_str().is_none() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let exe = super::windows_native_path(path);
    if !Path::new(&exe).is_absolute() || exe.contains(['"', '\0']) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(exe)
}

fn command(exe: &str, arg: &str) -> String {
    // 根目录结尾的反斜杠会转义结束引号。命令格式与卸载脚本的归属检查保持一致。
    format!(r#""{exe}" --open-directory "{arg}\.""#)
}

/// 返回本副本的启用状态和是否实际提交了改动。测试传入隔离根键，不通知桌面。
fn update(root: &str, exe: &Path, action: Action<'_>) -> io::Result<(bool, bool)> {
    let exe = exe_path(exe)?;
    let keys = [
        (format!(r"{root}\Directory\shell\Klado"), "%1"),
        (format!(r"{root}\Directory\Background\shell\Klado"), "%V"),
    ];
    let tx = Transaction::new()?;
    let mut changed = false;

    // 只有手动开启允许接管。关闭时逐项清理，残缺或混合归属不能触发刷新和迁移。
    if !matches!(action, Action::Enable(_)) {
        for (key, arg) in &keys {
            let subkey = format!(r"{key}\command");
            let expected = command(&exe, arg);
            let owned = tx
                .read(&subkey, "")?
                .is_some_and(|value| value.eq_ignore_ascii_case(&expected));
            if matches!(action, Action::Disable) {
                if owned {
                    tx.delete(&subkey)?;
                    tx.delete(key)?;
                    changed = true;
                }
            } else if !owned {
                return Ok((false, false));
            }
        }
    }

    let target = match action {
        Action::Enable(_) => Some(exe),
        Action::Relocate(path) => Some(exe_path(path)?),
        _ => None,
    };
    for (key, arg) in keys {
        if let Action::Enable(label) | Action::Refresh(label) = action {
            if matches!(action, Action::Enable(_)) || tx.read(&key, "")?.as_deref() != Some(label) {
                tx.write(&key, "", label)?;
                changed = true;
            }
        }
        if let Some(target) = &target {
            tx.write(&key, "Icon", &format!(r#""{target}",0"#))?;
            tx.write(&format!(r"{key}\command"), "", &command(target, arg))?;
            changed = true;
        }
    }
    if changed {
        tx.commit()?;
    }
    Ok((!matches!(action, Action::Disable), changed))
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain([0]).collect()
}

// 多个 EXE 和卸载器共享同一把锁，覆盖读取归属、写入、回读和提交。
struct MenuLock(OwnedHandle);

impl MenuLock {
    fn acquire() -> io::Result<Self> {
        let raw = unsafe { CreateMutexW(null(), 0, wide(r"Local\Klado.ExplorerMenu").as_ptr()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        match unsafe { WaitForSingleObject(raw, 5000) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Self(handle)),
            WAIT_TIMEOUT => Err(io::ErrorKind::TimedOut.into()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Drop for MenuLock {
    fn drop(&mut self) {
        unsafe { ReleaseMutex(self.0.as_raw_handle()) };
    }
}

fn check(status: u32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status as i32))
    }
}

// 注册表事务未提交就关闭最后一个句柄时，Windows 自动回滚两处键及其原值。
struct Transaction(OwnedHandle);

impl Transaction {
    fn new() -> io::Result<Self> {
        let raw = unsafe { CreateTransaction(null_mut(), null_mut(), 0, 0, 0, 0, null()) };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(raw) }))
    }

    fn commit(self) -> io::Result<()> {
        if unsafe { CommitTransaction(self.0.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn read(&self, path: &str, name: &str) -> io::Result<Option<String>> {
        let mut key = null_mut();
        let status = unsafe {
            RegOpenKeyTransactedW(
                HKEY_CURRENT_USER,
                wide(path).as_ptr(),
                0,
                KEY_QUERY_VALUE,
                &mut key,
                self.0.as_raw_handle(),
                null(),
            )
        };
        if matches!(status, ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) {
            return Ok(None);
        }
        check(status)?;
        Key(key).read(name)
    }

    fn write(&self, path: &str, name: &str, value: &str) -> io::Result<()> {
        if value.contains('\0') {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut key = null_mut();
        check(unsafe {
            RegCreateKeyTransactedW(
                HKEY_CURRENT_USER,
                wide(path).as_ptr(),
                0,
                null(),
                0,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                null(),
                &mut key,
                null_mut(),
                self.0.as_raw_handle(),
                null(),
            )
        })?;
        let key = Key(key);
        let data = wide(value);
        let bytes = u32::try_from(data.len() * 2).map_err(|_| io::ErrorKind::InvalidInput)?;
        check(unsafe { RegSetValueExW(key.0, wide(name).as_ptr(), 0, REG_SZ, data.as_ptr().cast(), bytes) })?;
        if key.read(name)?.as_deref() != Some(value) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    fn delete(&self, path: &str) -> io::Result<()> {
        let tx = self.0.as_raw_handle();
        check(unsafe { RegDeleteKeyTransactedW(HKEY_CURRENT_USER, wide(path).as_ptr(), 0, 0, tx, null()) })
    }
}

struct Key(HKEY);

impl Key {
    fn read(&self, name: &str) -> io::Result<Option<String>> {
        let mut data = vec![0u16; 32768];
        let mut bytes = (data.len() * 2) as u32;
        let status = unsafe {
            RegGetValueW(
                self.0,
                null(),
                wide(name).as_ptr(),
                RRF_RT_REG_SZ,
                null_mut(),
                data.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        check(status)?;
        let len = (bytes as usize / 2).saturating_sub(1);
        let value = String::from_utf16(&data[..len]).map_err(|_| io::ErrorKind::InvalidData)?;
        Ok(Some(value))
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe { RegCloseKey(self.0) };
    }
}

#[cfg(test)]
#[path = "../tests/explorer.rs"]
mod tests;
