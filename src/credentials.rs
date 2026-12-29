use crate::types::domain_ui_resources;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use git2::{Cred, CredentialType};
use serde::{Deserialize, Serialize};

use crate::storage::AppStorage;
use crate::types::{GitError, Result};

const KEYRING_SERVICE_PREFIX: &str = "klado.git.credential";
const PREVIOUS_KEYRING_SERVICE_PREFIX: &str = "khaslana.git.credential";
const OLD_KEYRING_SERVICE_PREFIX: &str = "khaslana";

#[path = "credentials/device.rs"]
mod device;
pub use device::{delete_device_secret, load_device_secret, save_device_secret};
#[cfg(test)]
pub(crate) use device::{DEVICE_MESSAGES, device_service};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CredentialRequest {
    pub url: String,
    pub username_from_url: Option<String>,
    pub allowed_types: CredentialType,
    pub repo_path: Option<PathBuf>,
    pub remote_name: Option<String>,
    pub operation_id: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CredentialScope {
    #[default]
    RemoteUrl,
    Host,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StoredCredentialKind {
    HttpsUserPass,
    SshKey,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteCredentialPolicy {
    AutoMatch,
    NoCredential,
    Record(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRecord {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub scope: CredentialScope,
    pub kind: StoredCredentialKind,
    pub host: String,
    pub remote_url: String,
    pub username: String,
    pub key_path: Option<String>,
    /// 托管密钥使用稳定身份；旧凭据仍保留外部路径语义。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_key_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_used: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCredential {
    pub record: CredentialRecord,
    pub credential: GitCredential,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitCredential {
    UserPass {
        username: String,
        secret: String,
        display_name: Option<String>,
        save_to_keyring: bool,
        scope: CredentialScope,
    },
    SshPassphrase {
        username: String,
        private_key_path: Option<String>,
        passphrase: Option<String>,
        display_name: Option<String>,
        save_to_keyring: bool,
        scope: CredentialScope,
    },
}

impl GitCredential {
    pub fn username(&self) -> &str {
        match self {
            GitCredential::UserPass { username, .. }
            | GitCredential::SshPassphrase { username, .. } => username,
        }
    }

    pub fn should_save(&self) -> bool {
        match self {
            GitCredential::UserPass {
                save_to_keyring, ..
            }
            | GitCredential::SshPassphrase {
                save_to_keyring, ..
            } => *save_to_keyring,
        }
    }

    pub fn scope(&self) -> CredentialScope {
        match self {
            GitCredential::UserPass { scope, .. } | GitCredential::SshPassphrase { scope, .. } => {
                *scope
            }
        }
    }

    pub fn kind(&self) -> StoredCredentialKind {
        match self {
            GitCredential::UserPass { .. } => StoredCredentialKind::HttpsUserPass,
            GitCredential::SshPassphrase { .. } => StoredCredentialKind::SshKey,
        }
    }

    pub fn key_path(&self) -> Option<&str> {
        match self {
            GitCredential::UserPass { .. } => None,
            GitCredential::SshPassphrase {
                private_key_path, ..
            } => private_key_path.as_deref(),
        }
    }

    pub fn display_name(&self) -> Option<&str> {
        match self {
            GitCredential::UserPass { display_name, .. }
            | GitCredential::SshPassphrase { display_name, .. } => display_name.as_deref(),
        }
    }

    fn secret_for_keyring(&self) -> String {
        match self {
            GitCredential::UserPass { secret, .. } => secret.clone(),
            GitCredential::SshPassphrase { passphrase, .. } => {
                passphrase.clone().unwrap_or_default()
            }
        }
    }

    fn from_record(record: &CredentialRecord, secret: String) -> Option<Self> {
        match record.kind {
            StoredCredentialKind::HttpsUserPass => Some(Self::UserPass {
                username: record.username.clone(),
                secret,
                display_name: record.display_name.clone(),
                save_to_keyring: true,
                scope: record.scope,
            }),
            StoredCredentialKind::SshKey => Some(Self::SshPassphrase {
                username: record.username.clone(),
                private_key_path: record.key_path.clone(),
                passphrase: (!secret.is_empty()).then_some(secret),
                display_name: record.display_name.clone(),
                save_to_keyring: true,
                scope: record.scope,
            }),
        }
    }

    fn from_old_storage(
        username: String,
        secret: String,
        allowed: CredentialType,
        scope: CredentialScope,
    ) -> Option<Self> {
        if let Some(secret) = secret.strip_prefix("https:") {
            return Some(Self::UserPass {
                username,
                secret: secret.to_string(),
                display_name: None,
                save_to_keyring: true,
                scope,
            });
        }

        if let Some(rest) = secret.strip_prefix("ssh:") {
            if !allowed.contains(CredentialType::SSH_KEY) {
                return None;
            }
            let (key_path, passphrase) = rest
                .rsplit_once(':')
                .map(|(path, passphrase)| (path, passphrase))
                .unwrap_or((rest, ""));
            let key_path = (!key_path.is_empty()).then(|| key_path.to_string());
            let passphrase = (!passphrase.is_empty()).then(|| passphrase.to_string());
            return Some(Self::SshPassphrase {
                username,
                private_key_path: key_path,
                passphrase,
                display_name: None,
                save_to_keyring: true,
                scope,
            });
        }

        None
    }
}

pub trait CredentialStore: Send + Sync {
    fn get(&self, request: &CredentialRequest) -> Result<Option<GitCredential>>;
    fn get_stored(
        &self,
        request: &CredentialRequest,
        rejected_record_ids: &[String],
    ) -> Result<Option<StoredCredential>>;
    fn save(&self, request: &CredentialRequest, credential: &GitCredential) -> Result<()>;
    fn save_record(
        &self,
        request: &CredentialRequest,
        credential: &GitCredential,
    ) -> Result<CredentialRecord>;
    fn delete(&self, request: &CredentialRequest, username: &str) -> Result<()>;
    fn delete_record(&self, record_id: &str) -> Result<()>;
    fn list_records(&self) -> Result<Vec<CredentialRecord>>;
    fn credential_for_record(&self, record_id: &str) -> Result<Option<GitCredential>>;
    fn touch_record(&self, record_id: &str) -> Result<Option<CredentialRecord>>;
    /// 原位更新某记录的 secret（Gitee OAuth 令牌自动续期后写回新令牌）。
    fn update_secret(&self, record_id: &str, secret: &str) -> Result<()>;
    fn update_record_remote_url(
        &self,
        record_id: &str,
        remote_url: &str,
    ) -> Result<CredentialRecord>;
}

#[derive(Default)]
pub struct MemoryCredentialStore {
    index: Mutex<Vec<CredentialRecord>>,
    secrets: Mutex<HashMap<String, String>>,
}

impl MemoryCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn insert_secret(&self, record: &CredentialRecord, credential: &GitCredential) -> Result<()> {
        self.secrets
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?
            .insert(record.id.clone(), credential.secret_for_keyring());
        Ok(())
    }
}

impl CredentialStore for MemoryCredentialStore {
    fn get(&self, request: &CredentialRequest) -> Result<Option<GitCredential>> {
        self.get_stored(request, &[])
            .map(|stored| stored.map(|stored| stored.credential))
    }

    fn get_stored(
        &self,
        request: &CredentialRequest,
        rejected_record_ids: &[String],
    ) -> Result<Option<StoredCredential>> {
        let records = self
            .index
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?
            .clone();
        let rejected = rejected_record_ids.iter().cloned().collect::<BTreeSet<_>>();
        let Some(record) = select_matching_record(&records, request, &rejected) else {
            return Ok(None);
        };
        let secret = self
            .secrets
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?
            .get(&record.id)
            .cloned();
        let Some(secret) = secret else {
            return Ok(None);
        };
        let Some(credential) = GitCredential::from_record(&record, secret) else {
            return Ok(None);
        };
        let mut updated = record.clone();
        updated.last_used = Some(now_seconds());
        // updated_at 保持创建/修改语义（与 Keyring 版一致），避免每次读取都
        // 覆写导致列表排序漂移。
        let mut index = self
            .index
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?;
        if let Some(existing) = index.iter_mut().find(|candidate| candidate.id == record.id) {
            *existing = updated.clone();
        }
        Ok(Some(StoredCredential {
            record: updated,
            credential,
        }))
    }

    fn save(&self, request: &CredentialRequest, credential: &GitCredential) -> Result<()> {
        self.save_record(request, credential).map(|_| ())
    }

    fn save_record(
        &self,
        request: &CredentialRequest,
        credential: &GitCredential,
    ) -> Result<CredentialRecord> {
        let mut index = self
            .index
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?;
        let metadata = remote_metadata(&request.url)
            .ok_or_else(|| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_PARSE_THE_REMOTE_URL_CREDENTIALS_CANNOT_BE_SAVED, &[])))?;
        let now = next_record_timestamp(&index);
        let display_name = credential.display_name().and_then(normalize_display_name);
        let record = if let Some(existing) = index.iter_mut().find(|record| {
            record.scope == credential.scope()
                && record.kind == credential.kind()
                && normalize_remote_url(&record.remote_url) == normalize_remote_url(&request.url)
                && metadata.matches_record_host(record)
                && record.username == credential.username()
                && record.key_path.as_deref() == credential.key_path()
        }) {
            existing.host = metadata.host_key;
            existing.updated_at = now;
            existing.last_used = Some(now);
            if display_name.is_some() {
                existing.display_name = display_name.clone();
            }
            existing.clone()
        } else {
            let record = CredentialRecord {
                id: new_record_id(),
                display_name: display_name.clone(),
                scope: credential.scope(),
                kind: credential.kind(),
                host: metadata.host_key,
                remote_url: request.url.clone(),
                username: credential.username().to_string(),
                key_path: credential.key_path().map(str::to_string),
                managed_key_id: None,
                created_at: now,
                updated_at: now,
                last_used: Some(now),
            };
            index.push(record.clone());
            record
        };
        drop(index);
        self.insert_secret(&record, credential)?;
        Ok(record)
    }

    fn delete(&self, request: &CredentialRequest, username: &str) -> Result<()> {
        let ids = self
            .index
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?
            .iter()
            .filter(|record| {
                normalize_remote_url(&record.remote_url) == normalize_remote_url(&request.url)
                    && record.username == username
            })
            .map(|record| record.id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            self.delete_record(&id)?;
        }
        Ok(())
    }

    fn delete_record(&self, record_id: &str) -> Result<()> {
        self.index
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?
            .retain(|record| record.id != record_id);
        self.secrets
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?
            .remove(record_id);
        Ok(())
    }

    fn list_records(&self) -> Result<Vec<CredentialRecord>> {
        let mut records = self
            .index
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?
            .clone();
        sort_records(&mut records);
        Ok(records)
    }

    fn credential_for_record(&self, record_id: &str) -> Result<Option<GitCredential>> {
        let record = self
            .index
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?
            .iter()
            .find(|record| record.id == record_id)
            .cloned();
        let Some(record) = record else {
            return Ok(None);
        };
        let secret = self
            .secrets
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?
            .get(record_id)
            .cloned();
        Ok(secret.and_then(|secret| GitCredential::from_record(&record, secret)))
    }

    fn update_secret(&self, record_id: &str, secret: &str) -> Result<()> {
        let exists = self
            .index
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?
            .iter()
            .any(|record| record.id == record_id);
        if !exists {
            return Err(GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_RECORD_DOES_NOT_EXIST, &[])));
        }
        self.secrets
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?
            .insert(record_id.to_string(), secret.to_string());
        Ok(())
    }

    fn touch_record(&self, record_id: &str) -> Result<Option<CredentialRecord>> {
        let mut index = self
            .index
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?;
        let now = next_record_timestamp(&index);
        let Some(record) = index.iter_mut().find(|record| record.id == record_id) else {
            return Ok(None);
        };
        record.last_used = Some(now);
        record.updated_at = now;
        Ok(Some(record.clone()))
    }

    fn update_record_remote_url(
        &self,
        record_id: &str,
        remote_url: &str,
    ) -> Result<CredentialRecord> {
        let metadata = remote_metadata(remote_url)
            .ok_or_else(|| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_PARSE_THE_REMOTE_URL_CREDENTIALS_CANNOT_BE_BOUND, &[])))?;
        let mut index = self
            .index
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_CACHE_IS_IN_AN_INVALID_STATE, &[])))?;
        let now = next_record_timestamp(&index);
        let Some(record) = index.iter_mut().find(|record| record.id == record_id) else {
            return Err(GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_RECORD_DOES_NOT_EXIST, &[])));
        };
        record.remote_url = remote_url.to_string();
        record.host = metadata.host_key;
        record.last_used = Some(now);
        record.updated_at = now;
        Ok(record.clone())
    }
}

pub struct KeyringCredentialStore {
    initialized: Mutex<bool>,
    /// 索引互斥锁：store 实例被多标签页的凭据回调（long 线程池）共享，
    /// 所有 load→mutate→save_index 序列必须持锁执行——save_credential_records
    /// 是全表 DELETE+重插，两个交错的读改写会静默丢失对方的记录（丢掉的
    /// 记录其 Keyring 密文成为 UI 不可见、无法删除的孤儿）。只读路径
    /// （load_index/list_records）不持锁。
    index_lock: Mutex<()>,
    storage: Arc<AppStorage>,
}

// keyring 4.1 在首次查询时将平台原生凭据库注册为 keyring-core 默认库。
// 设备凭据可先于 Git 凭据使用，两个入口都必须完成初始化，不可回退到明文。
fn ensure_system_keyring() -> Result<()> {
    if let Err(err) = keyring::Entry::store_status() {
        return Err(GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(
            domain_ui_resources::THE_SYSTEM_CREDENTIAL_MANAGER_IS_UNAVAILABLE,
            &[("err", &format!("{err:?}"))],
        )));
    }
    Ok(())
}

impl KeyringCredentialStore {
    pub fn new() -> Result<Self> {
        Ok(Self {
            initialized: Mutex::new(false),
            index_lock: Mutex::new(()),
            storage: Arc::new(AppStorage::open_default()?),
        })
    }

    pub fn new_with_recreated_database() -> Result<Self> {
        Ok(Self {
            initialized: Mutex::new(false),
            index_lock: Mutex::new(()),
            storage: Arc::new(AppStorage::recreate_default_after_failure()?),
        })
    }

    pub fn with_storage_path(path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self {
            initialized: Mutex::new(false),
            index_lock: Mutex::new(()),
            storage: Arc::new(AppStorage::open(path)?),
        })
    }

    pub fn with_storage(storage: Arc<AppStorage>) -> Self {
        Self {
            initialized: Mutex::new(false),
            index_lock: Mutex::new(()),
            storage,
        }
    }

    fn ensure_store(&self) -> Result<()> {
        let mut initialized = self
            .initialized
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_SYSTEM_CREDENTIAL_MANAGER_INITIALIZATION_STATE_IS_INVALID, &[])))?;
        if !*initialized {
            ensure_system_keyring()?;
            *initialized = true;
        }
        Ok(())
    }

    fn load_index(&self) -> Result<CredentialIndex> {
        Ok(CredentialIndex {
            records: self.storage.load_credential_records()?,
        })
    }

    fn save_index(&self, index: &CredentialIndex) -> Result<()> {
        self.storage.save_credential_records(&index.records)
    }

    fn entry_for_record(record_id: &str, username: &str) -> Result<keyring_core::Entry> {
        Self::entry_for_service(&new_keyring_service(record_id), username)
    }

    fn previous_entry_for_record(record_id: &str, username: &str) -> Result<keyring_core::Entry> {
        Self::entry_for_service(&format!("{PREVIOUS_KEYRING_SERVICE_PREFIX}:{record_id}"), username)
    }

    fn entry_for_service(service: &str, username: &str) -> Result<keyring_core::Entry> {
        keyring_core::Entry::new(service, username)
            .map_err(|err| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_CREATE_A_SYSTEM_CREDENTIAL_ENTRY, &[("err", &format!("{:?}", err))])))
    }

    fn read_record_secret(record: &CredentialRecord) -> Result<Option<String>> {
        let entry = Self::entry_for_record(&record.id, &record.username)?;
        let previous = Self::previous_entry_for_record(&record.id, &record.username)?;
        read_migrated_password(&entry, &previous)
            .map_err(|err| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_READ_SYSTEM_CREDENTIALS, &[("err", &format!("{:?}", err))])))
    }

    fn old_user(request: &CredentialRequest) -> String {
        request
            .username_from_url
            .clone()
            .unwrap_or_else(|| "git".into())
    }

    fn old_service(request: &CredentialRequest) -> String {
        format!("{OLD_KEYRING_SERVICE_PREFIX}:{}", request.url)
    }

    fn get_old_and_migrate(&self, request: &CredentialRequest) -> Result<Option<StoredCredential>> {
        self.ensure_store()?;
        let user = Self::old_user(request);
        let entry = keyring_core::Entry::new(&Self::old_service(request), &user)
            .map_err(|err| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_CREATE_A_SYSTEM_CREDENTIAL_ENTRY, &[("err", &format!("{:?}", err))])))?;
        let secret = match entry.get_password() {
            Ok(secret) => secret,
            Err(keyring_core::Error::NoEntry) => return Ok(None),
            Err(err) => return Err(GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_READ_SYSTEM_CREDENTIALS, &[("err", &format!("{:?}", err))]))),
        };

        let Some(mut credential) = GitCredential::from_old_storage(
            user.clone(),
            secret,
            request.allowed_types,
            CredentialScope::RemoteUrl,
        ) else {
            return Ok(None);
        };
        set_credential_save_scope(&mut credential, true, CredentialScope::RemoteUrl);
        let record = self.save_record(request, &credential)?;
        let _ = entry.delete_credential();
        Ok(Some(StoredCredential { record, credential }))
    }

    fn touch_record(&self, record_id: &str) -> Result<Option<CredentialRecord>> {
        let _index_guard = self
            .index_lock
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_INDEX_LOCK_IS_IN_AN_INVALID_STATE, &[])))?;
        let mut index = self.load_index()?;
        let now = next_record_timestamp(&index.records);
        let touched = index
            .records
            .iter_mut()
            .find(|record| record.id == record_id);
        let Some(touched) = touched else {
            return Ok(None);
        };
        // 只更新 last_used：updated_at 保持创建/修改语义（与 Memory store
        // 的注释约定一致），避免每次凭据命中都覆写导致列表排序漂移。
        touched.last_used = Some(now);
        let record = touched.clone();
        self.save_index(&index)?;
        Ok(Some(record))
    }
}

impl CredentialStore for KeyringCredentialStore {
    fn get(&self, request: &CredentialRequest) -> Result<Option<GitCredential>> {
        self.get_stored(request, &[])
            .map(|stored| stored.map(|stored| stored.credential))
    }

    fn get_stored(
        &self,
        request: &CredentialRequest,
        rejected_record_ids: &[String],
    ) -> Result<Option<StoredCredential>> {
        self.ensure_store()?;
        let index = self.load_index()?;
        let rejected = rejected_record_ids.iter().cloned().collect::<BTreeSet<_>>();
        let Some(record) = select_matching_record(&index.records, request, &rejected) else {
            return self.get_old_and_migrate(request);
        };

        let Some(secret) = Self::read_record_secret(&record)? else {
            self.delete_record(&record.id)?;
            return Ok(None);
        };
        let Some(credential) = GitCredential::from_record(&record, secret) else {
            return Ok(None);
        };
        if let Some(id) = record.managed_key_id.as_deref() {
            crate::ssh_keys::SshKeyManager::new(self.storage.clone()).private_key_path(id)?;
        }
        let record = self.touch_record(&record.id)?.unwrap_or(record);
        Ok(Some(StoredCredential { record, credential }))
    }

    fn save(&self, request: &CredentialRequest, credential: &GitCredential) -> Result<()> {
        self.save_record(request, credential).map(|_| ())
    }

    fn save_record(
        &self,
        request: &CredentialRequest,
        credential: &GitCredential,
    ) -> Result<CredentialRecord> {
        self.ensure_store()?;
        let _index_guard = self
            .index_lock
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_INDEX_LOCK_IS_IN_AN_INVALID_STATE, &[])))?;
        let metadata = remote_metadata(&request.url)
            .ok_or_else(|| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_PARSE_THE_REMOTE_URL_CREDENTIALS_CANNOT_BE_SAVED, &[])))?;
        let mut index = self.load_index()?;
        let now = now_seconds();
        let display_name = credential.display_name().and_then(normalize_display_name);
        let record = if let Some(existing) = index.records.iter_mut().find(|record| {
            record.scope == credential.scope()
                && record.kind == credential.kind()
                && normalize_remote_url(&record.remote_url) == normalize_remote_url(&request.url)
                && metadata.matches_record_host(record)
                && record.username == credential.username()
                && record.key_path.as_deref() == credential.key_path()
        }) {
            existing.host = metadata.host_key;
            existing.updated_at = now;
            existing.last_used = Some(now);
            if display_name.is_some() {
                existing.display_name = display_name.clone();
            }
            existing.clone()
        } else {
            let record = CredentialRecord {
                id: new_record_id(),
                display_name: display_name.clone(),
                scope: credential.scope(),
                kind: credential.kind(),
                host: metadata.host_key,
                remote_url: request.url.clone(),
                username: credential.username().to_string(),
                key_path: credential.key_path().map(str::to_string),
                managed_key_id: None,
                created_at: now,
                updated_at: now,
                last_used: Some(now),
            };
            index.records.push(record.clone());
            record
        };

        // 保存时从本存储的托管路径取得稳定 id，迁移后不依赖旧绝对路径。
        let mut record = record;
        record.managed_key_id = self.storage.managed_id_for_credential_path(credential.key_path());
        if let Some(index_record) = index.records.iter_mut().find(|item| item.id == record.id) {
            index_record.managed_key_id = record.managed_key_id.clone();
        }
        let entry = Self::entry_for_record(&record.id, credential.username())?;
        entry
            .set_password(&credential.secret_for_keyring())
            .map_err(|err| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_WRITE_SYSTEM_CREDENTIALS, &[("err", &format!("{:?}", err))])))?;
        if let Err(err) = self.save_index(&index) {
            // 索引写失败时回滚刚写入的 keyring 条目，避免产生 UI 不可见、
            // 也无法删除的孤儿 secret。
            let _ = entry.delete_credential();
            return Err(err);
        }
        Ok(record)
    }

    fn delete(&self, request: &CredentialRequest, username: &str) -> Result<()> {
        let index = self.load_index()?;
        let ids = index
            .records
            .iter()
            .filter(|record| {
                normalize_remote_url(&record.remote_url) == normalize_remote_url(&request.url)
                    && record.username == username
            })
            .map(|record| record.id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            self.delete_record(&id)?;
        }

        self.ensure_store()?;
        let entry = keyring_core::Entry::new(&Self::old_service(request), username)
            .map_err(|err| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_CREATE_A_SYSTEM_CREDENTIAL_ENTRY, &[("err", &format!("{:?}", err))])))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
            Err(err) => Err(GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_DELETE_SYSTEM_CREDENTIALS, &[("err", &format!("{:?}", err))]))),
        }
    }

    fn delete_record(&self, record_id: &str) -> Result<()> {
        self.ensure_store()?;
        let _index_guard = self
            .index_lock
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_INDEX_LOCK_IS_IN_AN_INVALID_STATE, &[])))?;
        let mut index = self.load_index()?;
        let removed = index
            .records
            .iter()
            .find(|record| record.id == record_id)
            .cloned();
        let Some(record) = removed else {
            return Ok(());
        };
        // 先删系统凭据库中的 secret，成功后再提交索引变更。
        // 若顺序相反，Keyring 删除失败时索引已更新，secret 会变成 UI 不可见、
        // 也无法重试删除的永久孤儿条目。
        let entry = Self::entry_for_record(record_id, &record.username)?;
        let previous = Self::previous_entry_for_record(record_id, &record.username)?;
        delete_password_if_present(&previous)
            .map_err(|err| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_DELETE_SYSTEM_CREDENTIALS, &[("err", &format!("{:?}", err))])))?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring_core::Error::NoEntry) => {}
            Err(err) => {
                return Err(GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_DELETE_SYSTEM_CREDENTIALS, &[("err", &format!("{:?}", err))])));
            }
        }
        // Gitee 自动续期材料随记录一并清理（best-effort，失败不阻断删除）。
        delete_gitee_refresh_payload(record_id);
        index.records.retain(|record| record.id != record_id);
        self.save_index(&index)?;
        Ok(())
    }

    fn list_records(&self) -> Result<Vec<CredentialRecord>> {
        let mut records = self.load_index()?.records;
        sort_records(&mut records);
        Ok(records)
    }

    fn credential_for_record(&self, record_id: &str) -> Result<Option<GitCredential>> {
        self.ensure_store()?;
        let index = self.load_index()?;
        let Some(record) = index
            .records
            .into_iter()
            .find(|record| record.id == record_id)
        else {
            return Ok(None);
        };
        let Some(secret) = Self::read_record_secret(&record)? else { return Ok(None) };
        if let Some(id) = record.managed_key_id.as_deref() {
            crate::ssh_keys::SshKeyManager::new(self.storage.clone()).private_key_path(id)?;
        }
        Ok(GitCredential::from_record(&record, secret))
    }

    fn update_secret(&self, record_id: &str, secret: &str) -> Result<()> {
        self.ensure_store()?;
        let _index_guard = self
            .index_lock
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_INDEX_LOCK_IS_IN_AN_INVALID_STATE, &[])))?;
        let index = self.load_index()?;
        let Some(record) = index
            .records
            .into_iter()
            .find(|record| record.id == record_id)
        else {
            return Err(GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_RECORD_DOES_NOT_EXIST, &[])));
        };
        let entry = Self::entry_for_record(record_id, &record.username)?;
        entry
            .set_password(secret)
            .map_err(|err| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_UPDATE_SYSTEM_CREDENTIALS, &[("err", &format!("{:?}", err))])))
    }

    fn touch_record(&self, record_id: &str) -> Result<Option<CredentialRecord>> {
        KeyringCredentialStore::touch_record(self, record_id)
    }

    fn update_record_remote_url(
        &self,
        record_id: &str,
        remote_url: &str,
    ) -> Result<CredentialRecord> {
        self.ensure_store()?;
        let _index_guard = self
            .index_lock
            .lock()
            .map_err(|_| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_INDEX_LOCK_IS_IN_AN_INVALID_STATE, &[])))?;
        let metadata = remote_metadata(remote_url)
            .ok_or_else(|| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_PARSE_THE_REMOTE_URL_CREDENTIALS_CANNOT_BE_BOUND, &[])))?;
        let mut index = self.load_index()?;
        let now = next_record_timestamp(&index.records);
        let Some(record) = index
            .records
            .iter_mut()
            .find(|record| record.id == record_id)
        else {
            return Err(GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_CREDENTIAL_RECORD_DOES_NOT_EXIST, &[])));
        };
        record.remote_url = remote_url.to_string();
        record.host = metadata.host_key;
        record.last_used = Some(now);
        record.updated_at = now;
        let updated = record.clone();
        self.save_index(&index)?;
        Ok(updated)
    }
}

pub trait CredentialProvider: Send + Sync {
    fn credential_for(&self, request: CredentialRequest) -> Result<Option<GitCredential>>;
}

#[derive(Clone)]
pub struct PromptCredentialProvider {
    store: Arc<dyn CredentialStore>,
    prompt: Arc<dyn Fn(CredentialRequest) -> Result<Option<GitCredential>> + Send + Sync>,
}

impl PromptCredentialProvider {
    pub fn new(
        store: Arc<dyn CredentialStore>,
        prompt: impl Fn(CredentialRequest) -> Result<Option<GitCredential>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            store,
            prompt: Arc::new(prompt),
        }
    }

    pub fn memory_only(
        prompt: impl Fn(CredentialRequest) -> Result<Option<GitCredential>> + Send + Sync + 'static,
    ) -> Self {
        Self::new(Arc::new(MemoryCredentialStore::new()), prompt)
    }
}

impl CredentialProvider for PromptCredentialProvider {
    fn credential_for(&self, request: CredentialRequest) -> Result<Option<GitCredential>> {
        if let Some(credential) = self.store.get(&request)? {
            return Ok(Some(credential));
        }

        let credential = (self.prompt)(request.clone())?;
        if let Some(credential) = credential.as_ref()
            && credential.should_save()
        {
            self.store.save(&request, credential)?;
        }
        Ok(credential)
    }
}

pub fn test_credential_connection(
    store: &dyn CredentialStore,
    record: &CredentialRecord,
) -> Result<()> {
    test_credential_connection_with_policy(store, record, &crate::proxy::NetworkProxySettings::default(), Arc::new(crate::ssh_host_trust::RejectHostTrust))
}

const CREDENTIAL_TARGET_CHANGED: crate::ui_i18n::UiMessage = crate::ui_i18n::UiMessage::new(
    "credentials.test_target_changed",
    "凭据测试的实际主机、端口或协议与确认的地址不符，已阻止发送凭据。请检查 Git 地址重写和重定向。",
    "The host, port, or protocol differs from the confirmed test address. Credentials were withheld. Check Git URL rewrites and redirects.",
);

fn same_credential_target(kind: StoredCredentialKind, expected: &str, actual: &str) -> bool {
    match kind {
        StoredCredentialKind::HttpsUserPass => {
            let origin = |url: &str| {
                let parsed = url::Url::parse(url).ok()?;
                matches!(parsed.scheme(), "https" | "http").then(|| parsed.origin())
            };
            origin(expected).is_some_and(|expected| Some(expected) == origin(actual))
        }
        StoredCredentialKind::SshKey => {
            let endpoint = |url: &str| crate::ssh_host_trust::SshEndpoint::from_url(url).ok().flatten();
            endpoint(expected).is_some_and(|expected| Some(expected) == endpoint(actual))
        }
    }
}

pub fn test_credential_connection_with_policy(
    store: &dyn CredentialStore,
    record: &CredentialRecord,
    proxy: &crate::proxy::NetworkProxySettings,
    trust: Arc<dyn crate::ssh_host_trust::HostTrustProvider>,
) -> Result<()> {
    // 独立测试没有所属仓库。让 libgit2 展开全局 insteadOf，使用同一句柄连接，
    // 避免把已经展开的地址再次交给 remote_anonymous 造成二次改写。
    let remote = git2::Remote::create_detached(record.remote_url.as_str())?;
    let actual = remote.url()?.to_owned();
    let target_error = || GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(
        CREDENTIAL_TARGET_CHANGED, &[],
    ));
    // SSH 测试允许用户明确指定另一台主机，但改写和回调不能替换用户确认的目标。
    if !same_credential_target(record.kind, &record.remote_url, &actual)
        || (record.kind == StoredCredentialKind::HttpsUserPass
            && remote_host_key(&record.remote_url).as_deref() != Some(record.host.as_str()))
    {
        return Err(target_error());
    }
    let route = crate::git::transport::GitRoute::check(proxy, &remote, &actual)?.for_credential_test(&actual);
    let credential = store
        .credential_for_record(&record.id)?
        .ok_or_else(|| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_ENCRYPTED_CREDENTIAL_WAS_NOT_FOUND_IN_THE_SYSTEM_CREDENTIAL_MANAGER, &[])))?;
    let mut credential_attempted = false;
    let mut target_changed = false;
    let mut callbacks = git2::RemoteCallbacks::new();
    crate::ssh_host_trust::install_certificate_check(&mut callbacks, Some(&actual), trust);
    callbacks.credentials(|url, username_from_url, allowed_types| {
        if !same_credential_target(record.kind, &actual, url) {
            target_changed = true;
            return Err(git2::Error::from_str(&target_error().to_string()));
        }
        let request = CredentialRequest {
            url: url.to_owned(),
            username_from_url: username_from_url.map(str::to_owned)
                .or_else(|| ssh_username_from_remote_url(&actual)),
            allowed_types,
            repo_path: None,
            remote_name: None,
            operation_id: None,
        };
        credential_for_connection_test(&request, credential.clone(), &mut credential_attempted)
    });
    // 固定凭据必须在传输层校验实际来源。仅收到匿名引用公告无法证明所选凭据有效。
    let result = route.probe_same_host(remote, callbacks, None, |_| Ok(()));
    if target_changed { return Err(target_error()); }
    result?;
    if !credential_attempted {
        return Err(GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(
            domain_ui_resources::CREDENTIAL_NOT_CHALLENGED, &[],
        )));
    }
    Ok(())
}

fn ssh_username_from_remote_url(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        if !crate::ssh_host_trust::is_ssh_scheme(scheme) {
            return None;
        }
        return rest
            .split(['/', '?', '#'])
            .next()
            .and_then(|authority| authority.rsplit_once('@').map(|(username, _)| username))
            .filter(|username| !username.is_empty())
            .map(str::to_string);
    }
    let (username, host_and_path) = trimmed.split_once('@')?;
    (host_and_path.contains(':') && !username.is_empty()).then(|| username.to_string())
}

fn credential_for_connection_test(
    request: &CredentialRequest,
    credential: GitCredential,
    credential_attempted: &mut bool,
) -> std::result::Result<Cred, git2::Error> {
    // 用户名协商不消耗认证尝试；密钥/密码拒绝后仍只允许一次实际尝试。
    if request.allowed_types != CredentialType::USERNAME {
        if *credential_attempted {
            return Err(git2::Error::from_str(crate::ui_i18n::text(domain_ui_resources::SSH_HTTPS_CREDENTIALS_WERE_ALREADY_TRIED_THE_REMOTE_REJECTED_AUTHENTICATION)));
        }
        *credential_attempted = true;
    }
    to_git_credential(request, credential)
}

#[cfg(test)]
fn ssh_credential_test_result(libgit2_error: GitError, system_result: Result<()>) -> Result<()> {
    // 实际推拉仍走 libgit2；系统 Git 的成功只能用于诊断，不能掩盖内置后端失败。
    Err(GitError::LocalizedCredential(match system_result {
        Ok(()) => crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::BUILT_IN_GIT_TEST_FAILED_THE_SYSTEM_GIT_OPENSSH_CHECK_SUCCEEDED_BUT_IN_APP_PUSH_AND_P, &[("libgit2_error", &format!("{}", libgit2_error))]),
        Err(system_error) => crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::LIBGIT2_TEST_FAILED_SYSTEM_GIT_OPENSSH_CHECK_FAILED, &[("libgit2_error", &format!("{}", libgit2_error)), ("system_error", &format!("{}", system_error))]),
    }))
}

#[cfg(test)]
fn git_ssh_command_for_credential(credential: &GitCredential) -> Option<String> {
    let GitCredential::SshPassphrase {
        private_key_path, ..
    } = credential
    else {
        return None;
    };
    let options = "-o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=15";
    Some(match private_key_path.as_deref() {
        Some(path) => {
            // GIT_SSH_COMMAND 经 shell 执行：路径用单引号包裹，' 本身以 '\'' 转义。
            // 双引号方案无法阻止 $()、反引号等展开。
            let escaped_path = format!("'{}'", path.replace('\'', "'\\''"));
            format!("ssh -i {escaped_path} -o IdentitiesOnly=yes {options}")
        }
        None => format!("ssh {options}"),
    })
}

pub(crate) fn to_git_credential(
    request: &CredentialRequest,
    credential: GitCredential,
) -> std::result::Result<Cred, git2::Error> {
    // SSH URL 未指定用户名时，libgit2 先单独索要用户名，下一轮才索要私钥。
    // 此时返回 SSH_KEY 会被判为不允许的凭据类型，即使保存的私钥完全有效。
    if request.allowed_types == CredentialType::USERNAME {
        let username = request
            .username_from_url
            .as_deref()
            .filter(|username| !username.is_empty())
            .unwrap_or_else(|| credential.username());
        return Cred::username(username);
    }
    match credential {
        GitCredential::UserPass {
            username, secret, ..
        } => Cred::userpass_plaintext(&username, &secret),
        GitCredential::SshPassphrase {
            username,
            private_key_path,
            passphrase,
            ..
        } => {
            let username = request
                .username_from_url
                .as_deref()
                .filter(|username| !username.is_empty())
                .unwrap_or(&username);
            if let Some(private_key_path) = private_key_path {
                Cred::ssh_key(
                    &username,
                    None,
                    std::path::Path::new(&private_key_path),
                    passphrase.as_deref(),
                )
            } else if request.allowed_types.contains(CredentialType::SSH_KEY) {
                Cred::ssh_key_from_agent(&username)
            } else {
                Err(git2::Error::from_str(crate::ui_i18n::text(domain_ui_resources::THE_REMOTE_DOES_NOT_ACCEPT_SSH_KEY_CREDENTIALS)))
            }
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct CredentialIndex {
    #[serde(default)]
    records: Vec<CredentialRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RemoteMetadata {
    host_key: String,
    protocol_family: ProtocolFamily,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProtocolFamily {
    Https,
    Ssh,
}

impl RemoteMetadata {
    fn matches_record_host(&self, record: &CredentialRecord) -> bool {
        match self.protocol_family {
            ProtocolFamily::Https => record.host == self.host_key,
            // 旧 SSH 键可能只存了协议别名或 IPv6 的首段，甚至与真实主机名重合。
            // 必须从原始远端还原身份，解析失败时不能回退到旧键。
            ProtocolFamily::Ssh => {
                ssh_host_key(&record.remote_url).is_some_and(|key| key == self.host_key)
            }
        }
    }
}

fn select_matching_record(
    records: &[CredentialRecord],
    request: &CredentialRequest,
    rejected_record_ids: &BTreeSet<String>,
) -> Option<CredentialRecord> {
    let metadata = remote_metadata(&request.url)?;
    let kind = requested_kind(request, metadata.protocol_family)?;
    let mut candidates = records
        .iter()
        .filter(|record| !rejected_record_ids.contains(&record.id))
        .filter(|record| record.kind == kind)
        .filter(|record| metadata.matches_record_host(record))
        .filter(|record| match record.scope {
            CredentialScope::RemoteUrl => {
                normalize_remote_url(&record.remote_url) == normalize_remote_url(&request.url)
            }
            CredentialScope::Host => true,
        })
        .cloned()
        .collect::<Vec<_>>();
    candidates.sort_by(|a, b| {
        scope_rank(a.scope)
            .cmp(&scope_rank(b.scope))
            .then_with(|| b.last_used.unwrap_or(0).cmp(&a.last_used.unwrap_or(0)))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    candidates.into_iter().next()
}

fn requested_kind(
    request: &CredentialRequest,
    protocol_family: ProtocolFamily,
) -> Option<StoredCredentialKind> {
    if protocol_family == ProtocolFamily::Ssh
        && request
            .allowed_types
            .intersects(CredentialType::SSH_KEY | CredentialType::USERNAME)
    {
        return Some(StoredCredentialKind::SshKey);
    }
    if request
        .allowed_types
        .contains(CredentialType::USER_PASS_PLAINTEXT)
        || protocol_family == ProtocolFamily::Https
    {
        return Some(StoredCredentialKind::HttpsUserPass);
    }
    None
}

fn scope_rank(scope: CredentialScope) -> u8 {
    match scope {
        CredentialScope::RemoteUrl => 0,
        CredentialScope::Host => 1,
    }
}

fn sort_records(records: &mut [CredentialRecord]) {
    records.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.host.cmp(&b.host))
            .then_with(|| a.remote_url.cmp(&b.remote_url))
            .then_with(|| a.username.cmp(&b.username))
    });
}

pub fn credential_record_label(record: &CredentialRecord) -> String {
    if let Some(name) = record
        .display_name
        .as_deref()
        .and_then(normalize_display_name)
    {
        return name;
    }
    let scope = match record.scope {
        CredentialScope::RemoteUrl => crate::ui_i18n::text(domain_ui_resources::THIS_REMOTE_ONLY),
        CredentialScope::Host => crate::ui_i18n::text(domain_ui_resources::SAME_HOST),
    };
    let kind = match record.kind {
        StoredCredentialKind::HttpsUserPass => "HTTPS",
        StoredCredentialKind::SshKey => "SSH",
    };
    format!("{kind} {scope} {}", record.username)
}

pub fn credential_scope_label(scope: CredentialScope) -> &'static str {
    match scope {
        CredentialScope::RemoteUrl => crate::ui_i18n::text(domain_ui_resources::THIS_REMOTE_ONLY),
        CredentialScope::Host => crate::ui_i18n::text(domain_ui_resources::SAME_HOST),
    }
}

pub fn credential_kind_label(kind: StoredCredentialKind) -> &'static str {
    match kind {
        StoredCredentialKind::HttpsUserPass => crate::ui_i18n::text(domain_ui_resources::HTTPS_USERNAME_PAT),
        StoredCredentialKind::SshKey => crate::ui_i18n::text(domain_ui_resources::SSH_PRIVATE_KEY),
    }
}

pub fn credential_display_target(record: &CredentialRecord) -> String {
    match record.scope {
        CredentialScope::RemoteUrl => record.remote_url.clone(),
        CredentialScope::Host => record.host.clone(),
    }
}

pub fn credential_key_filename(record: &CredentialRecord) -> String {
    record
        .key_path
        .as_deref()
        .and_then(|path| Path::new(path).file_name())
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "-".to_string())
}

pub fn credential_record_is_compatible_with_url(record: &CredentialRecord, url: &str) -> bool {
    let Some(metadata) = remote_metadata(url) else {
        return false;
    };
    matches!(
        (metadata.protocol_family, record.kind),
        (ProtocolFamily::Https, StoredCredentialKind::HttpsUserPass)
            | (ProtocolFamily::Ssh, StoredCredentialKind::SshKey)
    )
}

pub fn credential_record_matches_remote_url(record: &CredentialRecord, url: &str) -> bool {
    if !credential_record_is_compatible_with_url(record, url) {
        return false;
    }
    let Some(metadata) = remote_metadata(url) else {
        return false;
    };
    if !metadata.matches_record_host(record) {
        return false;
    }
    match record.scope {
        CredentialScope::RemoteUrl => {
            normalize_remote_url(&record.remote_url) == normalize_remote_url(url)
        }
        CredentialScope::Host => true,
    }
}

/// 取远端 URL 的 host_key（协议 + 小写主机，如 `https://gitee.com`）。
/// 凭据测试用它与记录的 host 比对做同站点校验——HTTPS 令牌不通用，
/// 跨站点测试只会得到误导性的认证失败。无法解析返回 None。
pub fn remote_host_key(url: &str) -> Option<String> {
    remote_metadata(url).map(|metadata| metadata.host_key)
}

fn remote_metadata(url: &str) -> Option<RemoteMetadata> {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();

    if lower.starts_with("http://") || lower.starts_with("https://") {
        let scheme_end = trimmed.find("://")?;
        let scheme = &lower[..scheme_end];
        let rest = &trimmed[scheme_end + 3..];
        let authority = rest.split(['/', '?', '#']).next()?.trim();
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        let host_port = authority.trim_matches(['[', ']']);
        if host_port.is_empty() {
            return None;
        }
        return Some(RemoteMetadata {
            // host_key 携带协议：https 保存的凭据不能明文重放给同域 http
            // （反之亦然）。旧记录统一为 "https://host"，仍匹配 https 远端；
            // http 远端需重存一次（一次性成本，无数据丢失）。
            host_key: format!("{scheme}://{}", host_port.to_ascii_lowercase()),
            protocol_family: if scheme == "https" || scheme == "http" {
                ProtocolFamily::Https
            } else {
                ProtocolFamily::Ssh
            },
        });
    }

    Some(RemoteMetadata {
        host_key: ssh_host_key(trimmed)?,
        protocol_family: ProtocolFamily::Ssh,
    })
}

fn ssh_host_key(url: &str) -> Option<String> {
    let endpoint = crate::ssh_host_trust::SshEndpoint::from_url(url).ok().flatten()?;
    let host = if endpoint.host.contains(':') {
        format!("[{}]", endpoint.host)
    } else {
        endpoint.host
    };
    // 默认端口沿用普通 SSH 和 SCP 记录的键，IPv6 的括号区分地址与端口。
    Some(if endpoint.port == 22 {
        format!("ssh://{host}")
    } else {
        format!("ssh://{host}:{}", endpoint.port)
    })
}

// 只用于显示。查询参数可能包含令牌，也可能区分不同仓库，不能用显示地址匹配凭据。
pub(crate) fn display_remote_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let host = authority.rsplit('@').next().unwrap_or_default();
    format!("{scheme}://{host}{path}")
}

// 回调 URL 还会进入凭据记录和远端绑定。保留原路径、端口和查询范围，内嵌密码只供传输层使用。
pub(crate) fn credential_request_url(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_owned() };
    let (authority, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let Some((user_info, host)) = authority.rsplit_once('@') else { return url.to_owned() };
    if crate::ssh_host_trust::is_ssh_scheme(scheme) {
        let user = user_info.split(':').next().unwrap_or_default();
        return format!("{scheme}://{user}@{host}{path}");
    }
    format!("{scheme}://{host}{path}")
}

pub fn normalize_remote_url(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        if let Some(scheme_end) = trimmed.find("://") {
            let scheme = &lower[..scheme_end];
            let rest = &trimmed[scheme_end + 3..];
            let (authority, path) = rest
                .find(['/', '?', '#'])
                .map(|index| (&rest[..index], &rest[index..]))
                .unwrap_or((rest, ""));
            let authority = authority.rsplit('@').next().unwrap_or(authority);
            return format!(
                "{scheme}://{}{}",
                authority.to_ascii_lowercase(),
                path.to_ascii_lowercase()
            );
        }
    }
    lower
}

fn new_keyring_service(record_id: &str) -> String {
    format!("{KEYRING_SERVICE_PREFIX}:{record_id}")
}

fn read_migrated_password(
    entry: &keyring_core::Entry,
    previous: &keyring_core::Entry,
) -> keyring_core::Result<Option<String>> {
    match entry.get_password() {
        Ok(secret) => return Ok(Some(secret)),
        Err(keyring_core::Error::NoEntry) => {}
        Err(err) => return Err(err),
    }
    let secret = match previous.get_password() {
        Ok(secret) => secret,
        Err(keyring_core::Error::NoEntry) => return Ok(None),
        Err(err) => return Err(err),
    };
    // 验证新系统凭据可读后才清理旧条目。暂时写入失败时依旧使用旧密文记录。
    if entry.set_password(&secret).is_ok()
        && entry.get_password().map(zeroize::Zeroizing::new).is_ok_and(|saved| *saved == secret)
    {
        let _ = delete_password_if_present(previous);
    }
    Ok(Some(secret))
}

fn delete_password_if_present(entry: &keyring_core::Entry) -> keyring_core::Result<()> {
    match entry.delete_credential() {
        Ok(()) | Err(keyring_core::Error::NoEntry) => Ok(()),
        Err(err) => Err(err),
    }
}

pub fn migrate_klado_credentials(database: &Path) -> Result<()> {
    let store = KeyringCredentialStore::with_storage_path(database)?;
    let index = store.load_index()?;
    if index.records.is_empty() {
        return Ok(());
    }
    store.ensure_store()?;
    let mut result = Ok(());
    for record in index.records {
        if let Err(err) = KeyringCredentialStore::read_record_secret(&record)
            .map(|secret| secret.map(zeroize::Zeroizing::new))
        {
            result = Err(err);
        }
        if let (Ok(entry), Ok(previous)) = (gitee_refresh_entry(&record.id), previous_gitee_refresh_entry(&record.id)) {
            let _ = read_migrated_password(&entry, &previous).map(|secret| secret.map(zeroize::Zeroizing::new));
        }
    }
    result
}

// ── Gitee OAuth 自动续期材料（refresh_token + 过期时间，按记录 id 独立存 Keyring）──

/// Gitee OAuth 自动续期材料。secret 类信息按项目约定不进 SQLite，与凭据本体
/// 分条目存放（载荷以 JSON 序列化）；按 `record_id` 索引，随记录删除一并清理。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GiteeRefreshPayload {
    pub refresh_token: String,
    /// access_token 过期时间（Unix 秒）。
    pub expires_at: i64,
}

/// Gitee 续期材料在系统凭据库中的服务名（与凭据本体条目同前缀，便于辨识归属）。
fn gitee_refresh_keyring_service(record_id: &str) -> String {
    format!("{KEYRING_SERVICE_PREFIX}:gitee-refresh:{record_id}")
}

fn gitee_refresh_entry(record_id: &str) -> Result<keyring_core::Entry> {
    keyring_core::Entry::new(&gitee_refresh_keyring_service(record_id), "refresh")
        .map_err(|err| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_CREATE_A_GITEE_REFRESH_ENTRY, &[("err", &format!("{:?}", err))])))
}

fn previous_gitee_refresh_entry(record_id: &str) -> Result<keyring_core::Entry> {
    KeyringCredentialStore::entry_for_service(
        &format!("{PREVIOUS_KEYRING_SERVICE_PREFIX}:gitee-refresh:{record_id}"),
        "refresh",
    )
}

/// 保存/覆盖某凭据记录的 Gitee 续期材料。
pub fn save_gitee_refresh_payload(
    record_id: &str,
    refresh_token: &str,
    expires_at: i64,
) -> Result<()> {
    let payload = GiteeRefreshPayload {
        refresh_token: refresh_token.to_string(),
        expires_at,
    };
    let json = serde_json::to_string(&payload)
        .map_err(|err| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_SERIALIZE_GITEE_REFRESH_DATA, &[("err", &format!("{}", err))])))?;
    gitee_refresh_entry(record_id)?
        .set_password(&json)
        .map_err(|err| GitError::LocalizedCredential(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_SAVE_GITEE_REFRESH_DATA, &[("err", &format!("{:?}", err))])))
}

/// 读取某凭据记录的 Gitee 续期材料；无条目或载荷损坏返回 None（损坏时顺带清理）。
pub fn load_gitee_refresh_payload(record_id: &str) -> Option<GiteeRefreshPayload> {
    let entry = gitee_refresh_entry(record_id).ok()?;
    let previous = previous_gitee_refresh_entry(record_id).ok()?;
    match read_migrated_password(&entry, &previous) {
        Ok(Some(json)) => match serde_json::from_str::<GiteeRefreshPayload>(&json) {
            Ok(payload) => Some(payload),
            Err(_) => {
                // 载荷损坏（旧版本格式或手改）：清理后按无续期能力处理。
                delete_gitee_refresh_payload(record_id);
                None
            }
        },
        Ok(None) | Err(_) => None,
    }
}

/// 删除某凭据记录的 Gitee 续期材料（best-effort：失败只记 warn 不阻断调用方）。
pub fn delete_gitee_refresh_payload(record_id: &str) {
    if let Ok(previous) = previous_gitee_refresh_entry(record_id) {
        let _ = delete_password_if_present(&previous);
    }
    if let Ok(entry) = gitee_refresh_entry(record_id)
        && let Err(err) = entry.delete_credential()
        && !matches!(err, keyring_core::Error::NoEntry)
    {
        tracing::warn!("Gitee 续期材料删除失败：{err:?}");
    }
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

fn next_record_timestamp(records: &[CredentialRecord]) -> i64 {
    let now = now_seconds();
    records
        .iter()
        .map(|record| record.updated_at.max(record.last_used.unwrap_or(0)))
        .max()
        .map(|latest| now.max(latest + 1))
        .unwrap_or(now)
}

fn new_record_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("{nanos:x}")
}

fn normalize_display_name(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

fn set_credential_save_scope(
    credential: &mut GitCredential,
    save_to_keyring: bool,
    scope: CredentialScope,
) {
    match credential {
        GitCredential::UserPass {
            save_to_keyring: save,
            scope: existing_scope,
            ..
        }
        | GitCredential::SshPassphrase {
            save_to_keyring: save,
            scope: existing_scope,
            ..
        } => {
            *save = save_to_keyring;
            *existing_scope = scope;
        }
    }
}

#[cfg(test)]
#[path = "tests/credentials.rs"]
mod tests;
