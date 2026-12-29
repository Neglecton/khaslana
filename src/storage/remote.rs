//! 远程根目录始终作为设备上的原始字符串存储，不参与本机路径处理。
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};

use super::{AppStorage, load_active_repo_path, now_seconds, storage_error};
use crate::remote_workspace::{
    DeviceAuth, DeviceProfile, RemoteLocation, WorkspaceLocation, WorkspaceSession,
};
use crate::ssh_keys;
use crate::types::{DiffEncodingChoice, GitError, Result};
use crate::ui_i18n::{LocalizedMessage, UiMessage};

const INVALID_DEVICE: UiMessage = UiMessage::new(
    "remote_storage.invalid_device",
    "远程设备的连接参数或密钥路径无效",
    "The remote device connection settings or key path are invalid.",
);
const NEW_DEVICE_REQUIRED: UiMessage = UiMessage::new(
    "remote_storage.new_device_required",
    "更改主机、端口或用户名时，请使用新的设备 ID",
    "Use a new device ID when changing the host, port, or username.",
);
const INVALID_LOCATION: UiMessage = UiMessage::new(
    "remote_storage.invalid_location",
    "工作区位置无效或对应的设备已移除",
    "The workspace location is invalid or its device has been removed.",
);
const DEVICE_KEY_REFERENCED: UiMessage = UiMessage::new(
    "remote_storage.device_key_referenced",
    "密钥仍被远程设备引用，请先修改或移除相关设备",
    "A remote device still uses this key. Edit or remove the device first.",
);

fn error(message: UiMessage) -> GitError {
    GitError::Localized(LocalizedMessage::new(message, &[]))
}

/// 文件删除无法由 SQLite 回滚，必须在删除回调前检查引用。
pub(super) fn ensure_key_not_in_use(conn: &Connection, id: &str) -> Result<()> {
    let mut stmt = conn
        .prepare("SELECT managed_key_id, key_path FROM remote_devices WHERE key_path IS NOT NULL")
        .map_err(storage_error)?;
    let mut rows = stmt.query([]).map_err(storage_error)?;
    while let Some(row) = rows.next().map_err(storage_error)? {
        let managed: Option<String> = row.get(0).map_err(storage_error)?;
        let path: String = row.get(1).map_err(storage_error)?;
        // 仅以路径选择的密钥也要守卫，包括旧数据目录和 Windows 大小写变体。
        #[cfg(windows)]
        let path = path.to_ascii_lowercase();
        if managed.as_deref() == Some(id) || super::legacy_managed_id(&path).as_deref() == Some(id) {
            return Err(ssh_keys::error(DEVICE_KEY_REFERENCED));
        }
    }
    Ok(())
}

/// RemoteLocation::key 含 NUL，只用于内存身份判断，不能作为本机路径保存。
pub(super) fn local_path_text(path: &Path) -> Result<Cow<'_, str>> {
    let text = path.to_string_lossy();
    if text.contains('\0') {
        return Err(error(INVALID_LOCATION));
    }
    Ok(text)
}

fn validate_location(location: &RemoteLocation) -> Result<()> {
    if location.device_id.trim().is_empty()
        || location.device_id.contains('\0')
        || location.root.is_empty()
        || location.root.contains('\0')
    {
        return Err(error(INVALID_LOCATION));
    }
    Ok(())
}

fn missing_reference(err: &rusqlite::Error) -> bool {
    err.sqlite_error().is_some_and(|e| e.extended_code == rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY)
}

fn location_error(err: rusqlite::Error) -> GitError {
    if missing_reference(&err) {
        return error(INVALID_LOCATION);
    }
    storage_error(err)
}

impl AppStorage {
    pub fn list_devices(&self) -> Result<Vec<DeviceProfile>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, host, port, username, key_path, managed_key_id, remember, use_proxy
             FROM remote_devices ORDER BY name COLLATE NOCASE, id",
            )
            .map_err(storage_error)?;
        let rows = stmt
            .query_map([], |row| {
                let auth = match row.get::<_, Option<String>>(5)? {
                    None => DeviceAuth::Password,
                    Some(path) => {
                        DeviceAuth::PrivateKey { path: PathBuf::from(path), managed_key_id: row.get(6)? }
                    }
                };
                Ok(DeviceProfile {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    host: row.get(2)?,
                    port: row.get(3)?,
                    username: row.get(4)?,
                    auth,
                    remember: row.get(7)?,
                    use_proxy: row.get(8)?,
                })
            })
            .map_err(storage_error)?;
        let mut devices = rows.collect::<rusqlite::Result<Vec<_>>>().map_err(storage_error)?;
        // 数据目录迁移后以稳定 ID 重建路径。这里只解析元数据，不访问密钥文件。
        for device in &mut devices {
            if let DeviceAuth::PrivateKey { path, managed_key_id: Some(id) } = &mut device.auth {
                ssh_keys::validate_id(id)?;
                // 只提交 ID 的配置保留空路径，由连接层通过 SshKeyManager 验证并取得路径。
                if !path.as_os_str().is_empty()
                    && let Ok(root) = self.managed_ssh_root()
                {
                    *path = root.join(id).join("id_ed25519");
                }
            }
        }
        Ok(devices)
    }

    pub fn save_device(&self, profile: &DeviceProfile) -> Result<()> {
        if profile.port == 0
            || [&profile.id, &profile.host, &profile.username]
                .iter()
                .any(|s| s.trim().is_empty() || s.contains('\0'))
        {
            return Err(error(INVALID_DEVICE));
        }
        let (key_path, managed_id) = match &profile.auth {
            DeviceAuth::Password => (None, None),
            DeviceAuth::PrivateKey { path, managed_key_id } => {
                let path = path.to_str().ok_or_else(|| error(INVALID_DEVICE))?;
                // 文件选择器也能选中托管目录中的密钥，不能因此绕过删除守卫。
                let inferred = self.managed_id_for_credential_path(Some(path));
                if path.contains('\0')
                    || (path.is_empty() && managed_key_id.is_none())
                    || matches!((managed_key_id, &inferred), (Some(a), Some(b)) if a != b)
                {
                    return Err(error(INVALID_DEVICE));
                }
                (Some(path), managed_key_id.clone().or(inferred))
            }
        };
        if let Some(id) = &managed_id {
            ssh_keys::validate_id(id)?;
        }
        // 与 DeviceProfile::same_endpoint 保持一致。不能用 REPLACE，否则改名也会触发级联删除。
        let conn = self.lock_conn()?;
        let changed = conn.execute(
            "INSERT INTO remote_devices (id, name, host, port, username, key_path, managed_key_id, remember, use_proxy)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, host = excluded.host,
                key_path = excluded.key_path, managed_key_id = excluded.managed_key_id,
                remember = excluded.remember, use_proxy = excluded.use_proxy
             WHERE remote_devices.host = excluded.host COLLATE NOCASE
               AND remote_devices.port = excluded.port AND remote_devices.username = excluded.username",
            params![profile.id, profile.name, profile.host, profile.port, profile.username,
                key_path, managed_id, profile.remember, profile.use_proxy],
        ).map_err(|err| {
            if missing_reference(&err) {
                ssh_keys::error(ssh_keys::MISSING)
            } else {
                storage_error(err)
            }
        })?;
        if changed == 0 {
            return Err(error(NEW_DEVICE_REQUIRED));
        }
        Ok(())
    }

    /// 外键同步移除该设备的最近记录、标签及活动标记。Keyring 由调用方单独协调。
    pub fn delete_device(&self, id: &str) -> Result<()> {
        self.lock_conn()?.execute("DELETE FROM remote_devices WHERE id = ?1", [id]).map_err(storage_error)?;
        Ok(())
    }

    pub fn load_remote_diff_encodings(&self) -> Result<HashMap<RemoteLocation, DiffEncodingChoice>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT device_id, root, choice FROM remote_diff_encoding_preferences")
            .map_err(storage_error)?;
        let rows = stmt.query_map([], |row| {
            let location = RemoteLocation { device_id: row.get(0)?, root: row.get(1)? };
            Ok((location, row.get::<_, String>(2)?))
        }).map_err(storage_error)?;
        rows.map(|row| {
            let (location, value) = row.map_err(storage_error)?;
            Ok((location, super::diff_encoding_choice_from_db(&value)?))
        }).collect()
    }

    pub fn save_remote_diff_encoding(&self, location: &RemoteLocation, choice: DiffEncodingChoice) -> Result<()> {
        validate_location(location)?;
        let conn = self.lock_conn()?;
        if choice == DiffEncodingChoice::Auto {
            conn.execute(
                "DELETE FROM remote_diff_encoding_preferences WHERE device_id = ?1 AND root = ?2",
                params![location.device_id, location.root],
            )
        } else {
            conn.execute(
                "INSERT INTO remote_diff_encoding_preferences (device_id, root, choice) VALUES (?1, ?2, ?3)
                 ON CONFLICT(device_id, root) DO UPDATE SET choice = excluded.choice",
                params![location.device_id, location.root, super::diff_encoding_choice_to_db(choice)],
            )
        }.map_err(location_error)?;
        Ok(())
    }

    pub fn load_remote_recent(&self) -> Result<Vec<(RemoteLocation, i64)>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare(
                "SELECT device_id, root, last_opened_at FROM remote_recent_repositories
             ORDER BY last_opened_at DESC, rowid DESC LIMIT 20",
            )
            .map_err(storage_error)?;
        stmt.query_map([], |row| {
            Ok((RemoteLocation { device_id: row.get(0)?, root: row.get(1)? }, row.get(2)?))
        })
        .map_err(storage_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(storage_error)
    }

    pub fn upsert_remote_recent(&self, location: &RemoteLocation) -> Result<()> {
        validate_location(location)?;
        // 保持与本机最近记录相同的秒级时间戳，同秒内按最后一次访问的 rowid 排序。
        self.lock_conn()?
            .execute(
                "INSERT OR REPLACE INTO remote_recent_repositories (device_id, root, last_opened_at)
             VALUES (?1, ?2, ?3)",
                params![location.device_id, location.root, now_seconds()],
            )
            .map_err(location_error)?;
        Ok(())
    }

    pub fn load_workspace_session(&self) -> Result<Option<WorkspaceSession>> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        let mut active = load_active_repo_path(&tx)?.map(WorkspaceLocation::Local);
        let mut tabs = Vec::new();
        {
            // 两张表共用原始位置序号。移除设备造成的空位不会改变其他标签的相对次序。
            let mut stmt = tx
                .prepare(
                    "SELECT position, path, NULL AS device_id, 0 AS is_active FROM session_repositories
                 UNION ALL SELECT position, root, device_id, is_active FROM remote_session_repositories
                 ORDER BY position",
                )
                .map_err(storage_error)?;
            let rows = stmt
                .query_map([], |row| {
                    let path: String = row.get(1)?;
                    let location = match row.get::<_, Option<String>>(2)? {
                        Some(device_id) => {
                            WorkspaceLocation::Remote(RemoteLocation { device_id, root: path })
                        }
                        None => WorkspaceLocation::Local(PathBuf::from(path)),
                    };
                    Ok((location, row.get::<_, bool>(3)?))
                })
                .map_err(storage_error)?;
            for row in rows {
                let (location, is_active) = row.map_err(storage_error)?;
                if is_active {
                    active = Some(location.clone());
                }
                tabs.push(location);
            }
        }
        tx.commit().map_err(storage_error)?;
        Ok((!tabs.is_empty() || active.is_some()).then_some(WorkspaceSession { tabs, active }))
    }

    pub fn save_workspace_session(&self, state: &WorkspaceSession) -> Result<()> {
        let active_local = match &state.active {
            Some(WorkspaceLocation::Local(path)) => Some(local_path_text(path)?),
            Some(active @ WorkspaceLocation::Remote(_)) if !state.tabs.contains(active) => {
                return Err(error(INVALID_LOCATION));
            }
            _ => None,
        };
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        tx.execute("DELETE FROM session_repositories", []).map_err(storage_error)?;
        tx.execute("DELETE FROM remote_session_repositories", []).map_err(storage_error)?;
        for (position, tab) in state.tabs.iter().enumerate() {
            match tab {
                WorkspaceLocation::Local(path) => {
                    tx.execute(
                        "INSERT INTO session_repositories (position, path) VALUES (?1, ?2)",
                        params![position as i64, local_path_text(path)?],
                    )
                    .map_err(storage_error)?;
                }
                WorkspaceLocation::Remote(location) => {
                    validate_location(location)?;
                    tx.execute(
                        "INSERT INTO remote_session_repositories (position, device_id, root, is_active)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![
                            position as i64,
                            location.device_id,
                            location.root,
                            state.active.as_ref() == Some(tab)
                        ],
                    )
                    .map_err(location_error)?;
                }
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO session_state (id, active_repo_path, updated_at) VALUES (1, ?1, ?2)",
            params![active_local, now_seconds()],
        )
        .map_err(storage_error)?;
        tx.commit().map_err(storage_error)
    }
}

#[cfg(test)]
#[path = "../tests/remote_storage.rs"]
mod tests;
