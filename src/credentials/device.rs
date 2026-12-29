//! 设备密码和私钥口令共用该设备的独立条目，不查找 Git 凭据或旧版服务。
use super::{KeyringCredentialStore, delete_password_if_present, ensure_system_keyring};
use crate::types::{GitError, Result};
use crate::ui_i18n::{LocalizedMessage, UiMessage};
use zeroize::Zeroizing;

const INVALID_ID: UiMessage =
    UiMessage::new("device_secret.invalid_id", "远程设备 ID 无效", "The remote device ID is invalid.");
const WRITE_FAILED: UiMessage = UiMessage::new(
    "device_secret.write_failed",
    "无法将设备凭据写入系统凭据管理器",
    "Could not save the device credential to the system credential manager.",
);
const READ_FAILED: UiMessage = UiMessage::new(
    "device_secret.read_failed",
    "无法从系统凭据管理器读取设备凭据",
    "Could not read the device credential from the system credential manager.",
);
const DELETE_FAILED: UiMessage = UiMessage::new(
    "device_secret.delete_failed",
    "无法从系统凭据管理器删除设备凭据",
    "Could not delete the device credential from the system credential manager.",
);

#[cfg(test)]
pub(crate) const DEVICE_MESSAGES: &[UiMessage] = &[INVALID_ID, WRITE_FAILED, READ_FAILED, DELETE_FAILED];

fn error(message: UiMessage) -> GitError {
    GitError::LocalizedCredential(LocalizedMessage::new(message, &[]))
}

pub(crate) fn device_service(id: &str) -> Result<String> {
    if id.trim().is_empty() || id.contains('\0') {
        return Err(error(INVALID_ID));
    }
    // Windows 的凭据目标名忽略大小写，将 ID 按字节编码以保持与 SQLite 主键一致。
    let encoded = id.bytes().map(|byte| format!("{byte:02x}")).collect::<String>();
    Ok(format!("klado.ssh.device:{encoded}"))
}

fn entry(id: &str) -> Result<keyring_core::Entry> {
    let service = device_service(id)?;
    ensure_system_keyring()?;
    KeyringCredentialStore::entry_for_service(&service, "device")
}

pub fn save_device_secret(id: &str, secret: &str) -> Result<()> {
    entry(id)?.set_password(secret).map_err(|_| error(WRITE_FAILED))
}

pub fn load_device_secret(id: &str) -> Result<Option<Zeroizing<String>>> {
    match entry(id)?.get_password() {
        Ok(secret) => Ok(Some(Zeroizing::new(secret))),
        Err(keyring_core::Error::NoEntry) => Ok(None),
        // 编码错误可能携带原始凭据字节，禁止将底层错误格式化到界面或日志。
        Err(_) => Err(error(READ_FAILED)),
    }
}

pub fn delete_device_secret(id: &str) -> Result<()> {
    delete_password_if_present(&entry(id)?).map_err(|_| error(DELETE_FAILED))
}
