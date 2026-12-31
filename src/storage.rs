use crate::types::domain_ui_resources;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use directories::{BaseDirs, ProjectDirs};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::ai::AiProviderSettings;
use crate::credentials::{
    CredentialRecord, CredentialScope, RemoteCredentialPolicy, StoredCredentialKind,
};
use crate::external_merge::ExternalMergeSettings;
use crate::proxy::{CustomProxySettings, NetworkProxyMode, NetworkProxySettings};
use crate::types::{DiffEncodingChoice, GitError, Result};
use crate::wiki::preferences::{WikiAiPreferences, WikiBudgetGroup, WikiLimit, WikiPrompt, WikiToolLimit};

const DB_FILE_NAME: &str = "klado.sqlite3";
const SCHEMA_VERSION: i64 = 12;

#[path = "storage/remote.rs"]
mod remote;

#[path = "storage/brand_migration.rs"]
mod brand_migration;
pub use brand_migration::{PreparedKladoData, migrate_klado_data_at_startup, prepare_klado_data};

/// 旧数据目录（`%APPDATA%\Klado`）下出现该标记文件，表示数据已迁移到便携目录；
/// 启动解析路径时强制走便携路径，即使旧库文件仍在。
const PORTABLE_MIGRATED_MARKER: &str = ".migrated_to_portable";
/// 旧数据目录下出现该标记文件，表示用户已同意迁移，下次启动时在打开数据库前完成搬运。
const PORTABLE_PENDING_MARKER: &str = ".pending_portable_migration";
/// schema_meta 中记录「用户已忽略便携迁移提示」的键。
const PORTABLE_MIGRATION_DISMISSED_KEY: &str = "portable_migration_dismissed";
/// schema_meta 中记录「用户已忽略程序位置风险提示」的键。
const EXE_RELOCATION_DISMISSED_KEY: &str = "exe_relocation_dismissed";
/// 固定数据目录下的待搬迁标记文件名：内容为目标目录路径。标记必须放在
/// 固定目录（安全位置）而非 exe 旁——危险目录随时可能被清理。
const EXE_RELOCATION_PENDING_MARKER: &str = "pending-relocation";
/// 固定数据目录下的「上次数据目录」指针文件名，内容为上次实际使用的数据目录。
const LAST_DATA_HOME_POINTER_FILE: &str = "last-data-home.txt";

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct RemoteCredentialBindings {
    #[serde(default)]
    pub remotes: Vec<RemoteCredentialBinding>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct RemoteCredentialBinding {
    pub repo_path: String,
    pub remote_name: String,
    pub remote_url: String,
    pub policy: RemoteCredentialPolicy,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct DiffEncodingPreferences {
    pub repositories: BTreeMap<String, DiffEncodingChoice>,
}

/// 代码索引偏好：仓库路径 → 是否启用索引（per-repo 开关，设置中心「代码索引」页）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeIndexPreferences {
    pub repositories: BTreeMap<String, bool>,
}

/// 快捷键绑定：action_id → keystroke 字符串（如 "refresh" → "f5"）。
/// 空 map 表示使用内置默认值（由 UI 层填充），持久化时只存用户自定义的完整映射。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutBindings {
    #[serde(default)]
    pub bindings: BTreeMap<String, String>,
}

/// 单条工作流快捷键绑定：键位 + 是否后台执行（触发时不切换到工作流页）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowShortcutBinding {
    pub keystroke: String,
    /// 默认 false = 跳转到工作流页并运行。
    #[serde(default)]
    pub background: bool,
}

/// 工作流模板快捷键绑定：模板文件名（如 "sync.json5"）→ 绑定。
/// 机器本地偏好（不写入可分享的模板 JSON5），空 map 即无绑定。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowShortcutBindings {
    #[serde(default)]
    pub bindings: BTreeMap<String, WorkflowShortcutBinding>,
}

/// 布局偏好：Context Navigator 展开状态与全部分割线位置（全局单份，
/// 跨仓库共享）。所有字段 `#[serde(default)]`——旧 payload / 空库自动回
/// 默认（None = 使用 UI 层内置默认常量），后续增删字段不需要迁移。
/// 数值入库前不做钳制，UI 层加载时按 MIN/MAX 常量 clamp（防手改 DB 越界）。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LayoutPreferences {
    /// None = 默认展开。
    #[serde(default)]
    pub navigator_visible: Option<bool>,
    #[serde(default)]
    pub sidebar_width: Option<f32>,
    #[serde(default)]
    pub changes_width: Option<f32>,
    #[serde(default)]
    pub workflow_templates_width: Option<f32>,
    #[serde(default)]
    pub history_files_width: Option<f32>,
    #[serde(default)]
    pub history_inspector_files_width: Option<f32>,
    #[serde(default)]
    pub history_graph_width: Option<f32>,
    #[serde(default)]
    pub browse_tree_width: Option<f32>,
    #[serde(default)]
    pub wiki_left_width: Option<f32>,
    #[serde(default)]
    pub wiki_right_width: Option<f32>,
    /// None = 从未手动拖拽（详情区按对半分推导）。
    #[serde(default)]
    pub history_details_height: Option<f32>,
    #[serde(default)]
    pub history_inspector_height: Option<f32>,
    #[serde(default)]
    pub history_details_collapsed: bool,
    /// 工作区变更列表是否以树形目录展示（默认 false = 平铺路径）。
    #[serde(default)]
    pub worktree_tree_view: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct SessionState {
    pub repo_paths: Vec<PathBuf>,
    pub active_repo_path: Option<PathBuf>,
}

/// 更新偏好：自动检查开关和已跳过版本。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdatePreferences {
    /// 是否自动检查更新（默认 true）。
    pub auto_check: bool,
    /// 已跳过的版本号；新版本高于此值时重新提示。
    pub skipped_version: Option<String>,
    /// 是否接收测试版（Beta）更新：勾选后检测/安装所有版本（含预发布），
    /// 未勾选只走正式版渠道（默认 false，与旧版本行为一致）。
    pub include_beta: bool,
}

impl Default for UpdatePreferences {
    fn default() -> Self {
        Self {
            auto_check: true,
            skipped_version: None,
            include_beta: false,
        }
    }
}

/// 应用主题偏好。System 会跟随操作系统窗口外观变化。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

pub struct AppStorage {
    conn: Mutex<Connection>,
    data_dir: Option<PathBuf>,
}

impl AppStorage {
    pub fn open_default() -> Result<Self> {
        let path = default_database_path()
            .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_LOCATE_THE_LOCAL_SETTINGS_DATABASE_DIRECTORY, &[])))?;
        Self::open(path)
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(storage_error)?;
        initialize_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            data_dir: Some(std::path::absolute(path)?.parent().ok_or_else(|| crate::ssh_keys::error(crate::ssh_keys::UNSAFE))?.into()),
        })
    }

    /// 使用当前已打开的主库所在目录，避免一次任务中重新选取不同的便携库。
    pub fn data_dir(&self) -> Option<PathBuf> {
        self.data_dir.clone().or_else(active_data_dir)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(storage_error)?;
        initialize_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            data_dir: None,
        })
    }

    pub fn recreate_default_after_failure() -> Result<Self> {
        let path = default_database_path()
            .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_LOCATE_THE_LOCAL_SETTINGS_DATABASE_DIRECTORY, &[])))?;
        recreate_database_file(&path)?;
        Self::open(path)
    }

    /// 读取 schema_meta 中的任意键值。
    pub fn get_meta_value(&self, key: &str) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        get_meta_value_from_conn(&conn, key)
    }

    /// 写入 schema_meta 中的任意键值（INSERT OR REPLACE）。
    pub fn set_meta_value(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        set_meta_value_on_conn(&conn, key, value)
    }

    pub fn load_wiki_ai_preferences(&self) -> Result<WikiAiPreferences> {
        self.get_meta_value(WIKI_AI_KEY)?.as_deref().map(decode_wiki_ai_preferences)
            .transpose().map(Option::unwrap_or_default)
    }

    pub fn save_wiki_ai_preferences(&self, prefs: &WikiAiPreferences) -> Result<()> {
        if !prefs.is_valid() { return Err(invalid_wiki_preferences()); }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        // 保存和恢复都先检查旧记录，禁止旧客户端无意间覆盖未来版本或损坏的配置。
        if let Some(raw) = get_meta_value_from_conn(&tx, WIKI_AI_KEY)? {
            decode_wiki_ai_preferences(&raw)?;
        }
        if prefs == &WikiAiPreferences::default() {
            tx.execute("DELETE FROM schema_meta WHERE key = ?1", [WIKI_AI_KEY]).map_err(storage_error)?;
        } else {
            let value = serde_json::to_string(&WikiAiOverrides::from(prefs))
                .map_err(|_| invalid_wiki_preferences())?;
            set_meta_value_on_conn(&tx, WIKI_AI_KEY, &value)?;
        }
        tx.commit().map_err(storage_error)
    }

    /// 是否已永久忽略「迁移到便携目录」提示。
    pub fn portable_migration_dismissed(&self) -> bool {
        self.get_meta_value(PORTABLE_MIGRATION_DISMISSED_KEY)
            .unwrap_or(None)
            .as_deref()
            .map(|v| v == "1")
            .unwrap_or(false)
    }

    /// 标记永久忽略「迁移到便携目录」提示。
    pub fn mark_portable_migration_dismissed(&self) -> Result<()> {
        self.set_meta_value(PORTABLE_MIGRATION_DISMISSED_KEY, "1")
    }

    /// 是否已永久忽略「程序位置风险」提示。
    pub fn exe_relocation_dismissed(&self) -> bool {
        self.get_meta_value(EXE_RELOCATION_DISMISSED_KEY)
            .unwrap_or(None)
            .as_deref()
            .map(|v| v == "1")
            .unwrap_or(false)
    }

    /// 标记永久忽略「程序位置风险」提示。
    pub fn mark_exe_relocation_dismissed(&self) -> Result<()> {
        self.set_meta_value(EXE_RELOCATION_DISMISSED_KEY, "1")
    }

    pub fn load_session_state(&self) -> Result<Option<SessionState>> {
        let conn = self.lock_conn()?;
        load_session_state_from_conn(&conn)
    }

    pub fn save_session_state(&self, state: &SessionState) -> Result<()> {
        use crate::remote_workspace::{WorkspaceLocation, WorkspaceSession};

        // 旧接口提交的仍是完整会话，不能让上一次的远程标签在重启后重新出现。
        self.save_workspace_session(&WorkspaceSession {
            tabs: state.repo_paths.iter().cloned().map(WorkspaceLocation::Local).collect(),
            active: state.active_repo_path.clone().map(WorkspaceLocation::Local),
        })
    }

    /// 记录一个最近打开/激活的仓库，更新其最后打开时间（用于仓库切换下拉的“最近的项目”区）。
    pub fn upsert_recent_repo(&self, path: &Path) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        upsert_recent_repo_tx(&tx, path)?;
        tx.commit().map_err(storage_error)
    }

    /// 读取最近打开过的仓库，按最后打开时间倒序，供仓库切换下拉排序。
    pub fn load_recent_repos(&self) -> Result<Vec<(PathBuf, i64)>> {
        let conn = self.lock_conn()?;
        load_recent_repos_from_conn(&conn)
    }

    pub fn load_diff_encoding_preferences(&self) -> Result<DiffEncodingPreferences> {
        let conn = self.lock_conn()?;
        load_diff_encoding_preferences_from_conn(&conn)
    }

    /// 读取全部仓库的代码索引开关。
    pub fn load_code_index_preferences(&self) -> Result<CodeIndexPreferences> {
        let conn = self.lock_conn()?;
        let mut stmt = conn
            .prepare("SELECT repo_path, enabled FROM code_index_preferences ORDER BY repo_path")
            .map_err(storage_error)?;
        let mut preferences = CodeIndexPreferences::default();
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0))
            })
            .map_err(storage_error)?;
        for row in rows {
            let (repo_path, enabled) = row.map_err(storage_error)?;
            preferences.repositories.insert(repo_path, enabled);
        }
        Ok(preferences)
    }

    /// 设置单个仓库的代码索引开关（upsert，设置页开关即时生效）。
    pub fn set_code_index_enabled(&self, repo_path: &str, enabled: bool) -> Result<()> {
        self.set_code_index_enabled_batch(&[repo_path.to_string()], enabled)
    }

    /// 批量开关必须原子提交，调用方仅在成功后更新缓存和调度状态。
    pub fn set_code_index_enabled_batch(&self, repo_paths: &[String], enabled: bool) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        for repo_path in repo_paths {
            tx.execute(
                "INSERT INTO code_index_preferences (repo_path, enabled, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(repo_path) DO UPDATE SET enabled = excluded.enabled, updated_at = excluded.updated_at",
                params![repo_path, i64::from(enabled), now_seconds()],
            ).map_err(storage_error)?;
        }
        tx.commit().map_err(storage_error)
    }

    pub fn save_diff_encoding_preferences(
        &self,
        preferences: &DiffEncodingPreferences,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        save_diff_encoding_preferences_tx(&tx, preferences)?;
        tx.commit().map_err(storage_error)
    }

    pub fn load_remote_credential_bindings(&self) -> Result<RemoteCredentialBindings> {
        let conn = self.lock_conn()?;
        load_remote_credential_bindings_from_conn(&conn)
    }

    pub fn save_remote_credential_bindings(
        &self,
        bindings: &RemoteCredentialBindings,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        save_remote_credential_bindings_tx(&tx, bindings)?;
        tx.commit().map_err(storage_error)
    }

    pub fn load_proxy_settings(&self) -> Result<NetworkProxySettings> {
        let conn = self.lock_conn()?;
        load_proxy_settings_from_conn(&conn)
    }

    pub fn save_proxy_settings(&self, settings: &NetworkProxySettings) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        save_proxy_settings_tx(&tx, settings)?;
        tx.commit().map_err(storage_error)
    }

    pub fn load_ai_provider_settings(&self) -> Result<AiProviderSettings> {
        let conn = self.lock_conn()?;
        load_ai_provider_settings_from_conn(&conn)
    }

    pub fn save_ai_provider_settings(&self, settings: &AiProviderSettings) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        save_ai_provider_settings_tx(&tx, settings)?;
        tx.commit().map_err(storage_error)
    }

    pub fn load_external_merge_settings(&self) -> Result<ExternalMergeSettings> {
        let conn = self.lock_conn()?;
        load_external_merge_settings_from_conn(&conn)
    }

    pub fn save_external_merge_settings(&self, settings: &ExternalMergeSettings) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        save_external_merge_settings_tx(&tx, settings)?;
        tx.commit().map_err(storage_error)
    }

    /// 读取快捷键绑定；表为空时返回默认（空 map，由 UI 层填充内置默认值）。
    pub fn load_shortcut_bindings(&self) -> Result<ShortcutBindings> {
        let conn = self.lock_conn()?;
        load_shortcut_bindings_from_conn(&conn)
    }

    /// 保存快捷键绑定（整体覆盖）。
    pub fn save_shortcut_bindings(&self, bindings: &ShortcutBindings) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        save_shortcut_bindings_tx(&tx, bindings)?;
        tx.commit().map_err(storage_error)
    }

    /// 读取工作流快捷键绑定；表为空时返回默认（空 map）。
    pub fn load_workflow_shortcut_bindings(&self) -> Result<WorkflowShortcutBindings> {
        let conn = self.lock_conn()?;
        load_workflow_shortcut_bindings_from_conn(&conn)
    }

    /// 保存工作流快捷键绑定（整体覆盖）。
    pub fn save_workflow_shortcut_bindings(
        &self,
        bindings: &WorkflowShortcutBindings,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        save_workflow_shortcut_bindings_tx(&tx, bindings)?;
        tx.commit().map_err(storage_error)
    }

    /// 读取布局偏好（导航器展开 + 分割线位置）；表为空时返回默认（全 None，
    /// 由 UI 层使用内置默认常量）。
    pub fn load_layout_preferences(&self) -> Result<LayoutPreferences> {
        let conn = self.lock_conn()?;
        load_layout_preferences_from_conn(&conn)
    }

    /// 保存布局偏好（整体覆盖）。
    pub fn save_layout_preferences(&self, preferences: &LayoutPreferences) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        save_layout_preferences_tx(&tx, preferences)?;
        tx.commit().map_err(storage_error)
    }

    pub fn load_ssh_host_pin(&self, host: &str, port: u16) -> Result<Option<(String, Vec<u8>)>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT algorithm, public_key FROM ssh_host_pins WHERE host=?1 AND port=?2",
            params![host, port], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(storage_error)
    }

    /// 单条 INSERT 原子竞争；已存在的主机身份绝不覆盖，即使调用者已检查过空记录。
    pub fn insert_ssh_host_pin(&self, host: &str, port: u16, algorithm: &str, key: &[u8]) -> Result<bool> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO ssh_host_pins(host, port, algorithm, public_key) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(host, port) DO NOTHING",
            params![host, port, algorithm, key],
        ).map(|changed| changed == 1).map_err(storage_error)
    }

    pub fn list_ssh_host_pins(&self) -> Result<Vec<(String, u16, String, Vec<u8>)>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare("SELECT host, port, algorithm, public_key FROM ssh_host_pins ORDER BY host, port").map_err(storage_error)?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).map_err(storage_error)?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(storage_error)
    }

    pub fn delete_ssh_host_pin(&self, host: &str, port: u16) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute("DELETE FROM ssh_host_pins WHERE host=?1 AND port=?2", params![host, port]).map_err(storage_error)?;
        Ok(())
    }

    pub fn managed_ssh_root(&self) -> Result<PathBuf> {
        self.data_dir.as_ref().map(|dir| dir.join("ssh").join("keys"))
            .ok_or_else(|| crate::ssh_keys::error(crate::ssh_keys::UNSAFE))
    }

    pub fn load_managed_ssh_keys(&self) -> Result<Vec<crate::ssh_keys::ManagedSshKey>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare("SELECT payload FROM managed_ssh_keys ORDER BY created_at DESC, id").map_err(storage_error)?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0)).map_err(storage_error)?;
        rows.map(|row| {
            let payload = row.map_err(storage_error)?;
            serde_json::from_str(&payload).map_err(|_| crate::ssh_keys::error(crate::ssh_keys::MISSING))
        }).collect()
    }

    pub(crate) fn insert_managed_ssh_key(&self, key: &crate::ssh_keys::ManagedSshKey) -> Result<()> {
        crate::ssh_keys::validate_id(&key.id)?;
        let conn = self.lock_conn()?;
        let payload = serde_json::to_string(key).map_err(|_| crate::ssh_keys::error(crate::ssh_keys::INVALID))?;
        conn.execute("INSERT INTO managed_ssh_keys(id, payload, created_at) VALUES (?1, ?2, ?3)", params![key.id, payload, key.created_at]).map_err(storage_error)?;
        Ok(())
    }

    pub(crate) fn delete_managed_ssh_key(&self, id: &str, remove_files: impl FnOnce() -> Result<()>) -> Result<()> {
        let mut conn = self.lock_conn()?;
        // 在检查引用和删除文件之前取得写锁，防止其他连接在两者之间保存设备。
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).map_err(storage_error)?;
        let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM managed_ssh_keys WHERE id=?1)", [id], |row| row.get(0)).map_err(storage_error)?;
        if !exists { return Err(crate::ssh_keys::error(crate::ssh_keys::MISSING)); }
        // 旧路径引用也守卫，防止旧版记录或未保存的迁移快照绕过 id 守卫。
        let records = load_credential_records_from_conn(&tx)?;
        if records.iter().any(|record| record.managed_key_id.as_deref() == Some(id)
            || record.key_path.as_deref().is_some_and(|path| legacy_managed_id(path).as_deref() == Some(id))) {
            return Err(crate::ssh_keys::error(crate::ssh_keys::REFERENCED));
        }
        remote::ensure_key_not_in_use(&tx, id)?;
        remove_files()?;
        tx.execute("DELETE FROM managed_ssh_keys WHERE id=?1", [id]).map_err(storage_error)?;
        tx.commit().map_err(storage_error)?;
        Ok(())
    }

    pub fn load_credential_records(&self) -> Result<Vec<CredentialRecord>> {
        let conn = self.lock_conn()?;
        let mut records = load_credential_records_from_conn(&conn)?;
        if let Ok(root) = self.managed_ssh_root() {
            for record in &mut records {
                // 兼容只有旧绝对路径的托管记录；仅关联已存在的元数据，外部密钥不导入。
                if record.managed_key_id.is_none() && record.kind == StoredCredentialKind::SshKey {
                    if let Some(id) = record.key_path.as_deref().and_then(legacy_managed_id) {
                        let exists: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM managed_ssh_keys WHERE id=?1)", [&id], |row| row.get(0)).map_err(storage_error)?;
                        if exists { record.managed_key_id = Some(id); }
                    }
                }
                if let Some(id) = record.managed_key_id.as_deref() {
                    crate::ssh_keys::validate_id(id)?;
                    record.key_path = Some(root.join(id).join("id_ed25519").to_string_lossy().into_owned());
                }
            }
        }
        Ok(records)
    }

    pub(crate) fn managed_id_for_credential_path(&self, path: Option<&str>) -> Option<String> {
        crate::ssh_keys::managed_id_for_path(&self.managed_ssh_root().ok()?, path?)
    }

    pub fn save_credential_records(&self, records: &[CredentialRecord]) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        save_credential_records_tx(&tx, records)?;
        tx.commit().map_err(storage_error)
    }

    pub fn load_update_preferences(&self) -> Result<UpdatePreferences> {
        let conn = self.lock_conn()?;
        load_update_preferences_from_conn(&conn)
    }

    pub fn save_update_preferences(&self, preferences: &UpdatePreferences) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        save_update_preferences_tx(&tx, preferences)?;
        tx.commit().map_err(storage_error)
    }

    pub fn load_language_preferences(&self) -> Result<crate::language::LanguagePreferences> {
        use crate::language::{LanguagePreferences, PromptLanguagePreference, UiLanguagePreference};
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT ui_language, prompt_language FROM language_preferences WHERE id = 1",
            [],
            |row| Ok(LanguagePreferences {
                ui: UiLanguagePreference::from_id(&row.get::<_, String>(0)?),
                prompt: PromptLanguagePreference::from_id(&row.get::<_, String>(1)?),
            }),
        ).optional().map(|value| value.unwrap_or_default()).map_err(storage_error)
    }

    /// 单字段更新避免 UI 与提示词偏好互相覆盖；成功后调用方才能更新内存。
    pub fn save_ui_language(&self, value: crate::language::UiLanguagePreference) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO language_preferences (id, ui_language) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET ui_language = excluded.ui_language",
            params![value.id()],
        ).map_err(storage_error)?;
        Ok(())
    }

    pub fn save_prompt_language(&self, value: crate::language::PromptLanguagePreference) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO language_preferences (id, prompt_language) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET prompt_language = excluded.prompt_language",
            params![value.id()],
        ).map_err(storage_error)?;
        Ok(())
    }

    pub fn load_theme_mode(&self) -> Result<ThemeMode> {
        let conn = self.lock_conn()?;
        load_theme_mode_from_conn(&conn)
    }

    pub fn save_theme_mode(&self, mode: ThemeMode) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        save_theme_mode_tx(&tx, mode)?;
        tx.commit().map_err(storage_error)
    }

    pub fn load_theme_accent(&self) -> Result<usize> {
        let conn = self.lock_conn()?;
        load_theme_accent_from_conn(&conn)
    }

    pub fn save_theme_accent(&self, accent: usize) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction().map_err(storage_error)?;
        save_theme_accent_tx(&tx, accent)?;
        tx.commit().map_err(storage_error)
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_LOCAL_SETTINGS_DATABASE_IS_IN_AN_INVALID_STATE, &[])))
    }
}

/// 漫游数据目录（Windows 下为 `%APPDATA%\Klado\config`）。
pub fn legacy_database_dir() -> Option<PathBuf> {
    ProjectDirs::from("", "", "Klado").map(|dirs| dirs.config_dir().to_path_buf())
}

/// 旧版默认数据库文件路径（`<漫游目录>/klado.sqlite3`）。
pub fn legacy_database_path() -> Option<PathBuf> {
    legacy_database_dir().map(|dir| dir.join(DB_FILE_NAME))
}

/// 便携数据目录，位于可执行文件同级的 `data/` 子目录。
pub fn portable_database_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|p| p.join("data")))
}

/// 便携数据库文件路径（`<可执行文件目录>/data/klado.sqlite3`）。
pub fn portable_database_path() -> Option<PathBuf> {
    portable_database_dir().map(|dir| dir.join(DB_FILE_NAME))
}

/// 迁移完成标记文件路径（写入旧目录）。存在则表示数据已迁移到便携目录。
pub fn portable_migrated_marker() -> Option<PathBuf> {
    legacy_database_dir().map(|dir| dir.join(PORTABLE_MIGRATED_MARKER))
}

/// 待迁移标记文件路径（写入旧目录）。存在则表示用户已同意迁移，下次启动时执行搬运。
pub fn portable_pending_marker() -> Option<PathBuf> {
    legacy_database_dir().map(|dir| dir.join(PORTABLE_PENDING_MARKER))
}

// ── exe 位置风险与数据目录解析 ────────────────────────────────────────────

/// exe 所在位置的风险分级，决定新用户数据目录的落点与是否弹搬迁提示。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExeLocationRisk {
    /// 普通目录：维持便携模式（数据放 exe 旁 `data/`）。
    Safe,
    /// 常见下载目录：用户可能长期存放，但存储感知等清理机制可能删除。
    Downloads,
    /// 临时目录 / 聊天软件接收目录 / 回收站：随时可能被自动清理，
    /// 数据绝不能落在这里（微信 `WeChat Files`、QQ `Tencent Files`、
    /// Telegram Desktop、浏览器「直接打开」落到的 `%TEMP%` 等）。
    Volatile,
}

/// 临时/系统清理类目录组件（按完整组件小写匹配，避免误伤 `Templates` 等）。
const VOLATILE_COMPONENTS: &[&str] = &["temp", "tmp", "$recycle.bin", "inetcache"];
/// 聊天软件文件接收目录的特征组件。
const VOLATILE_APP_COMPONENTS: &[&str] = &["wechat files", "tencent files", "telegram desktop"];

/// 对 exe 路径做风险分级（纯函数，可单测）。Volatile 优先于 Downloads：
/// 同时命中（如 Telegram Desktop 在 Downloads 下）按更危险的算。
pub fn classify_exe_location(exe_path: &Path) -> ExeLocationRisk {
    let mut risk = ExeLocationRisk::Safe;
    for component in exe_path.components() {
        let Some(name) = component.as_os_str().to_str() else {
            continue;
        };
        let name = name.to_lowercase();
        if VOLATILE_COMPONENTS.contains(&name.as_str())
            || VOLATILE_APP_COMPONENTS.contains(&name.as_str())
        {
            return ExeLocationRisk::Volatile;
        }
        if name == "downloads" {
            risk = ExeLocationRisk::Downloads;
        }
    }
    risk
}

/// 当前进程 exe 位置的风险分级；取不到 exe 路径时按 Safe 处理（不阻断启动）。
pub fn current_exe_location_risk() -> ExeLocationRisk {
    std::env::current_exe()
        .map(|exe| classify_exe_location(&exe))
        .unwrap_or(ExeLocationRisk::Safe)
}

/// 固定数据目录（不随 exe 位置漂移；Windows 下 `%LOCALAPPDATA%\Klado\data`）。
/// exe 位于危险/下载目录时，新用户的数据落在这里。
pub fn fixed_database_dir() -> Option<PathBuf> {
    ProjectDirs::from("", "", "Klado").map(|dirs| dirs.data_local_dir().to_path_buf())
}

/// 固定数据库文件路径。
pub fn fixed_database_path() -> Option<PathBuf> {
    fixed_database_dir().map(|dir| dir.join(DB_FILE_NAME))
}

/// 「上次数据目录」指针文件路径（固定目录下）。exe 被手动挪走或旧位置
/// 副本再次运行时，若 exe 旁已无数据，则按指针延续旧数据，避免「挪一下
/// exe 就丢全部设置」；指针指向的库失效时忽略。
pub fn last_data_home_pointer() -> Option<PathBuf> {
    fixed_database_dir().map(|dir| dir.join(LAST_DATA_HOME_POINTER_FILE))
}

/// 读取指针指向的数据目录（无指针/内容空白返回 None）。
fn read_last_data_home() -> Option<PathBuf> {
    let pointer = last_data_home_pointer()?;
    let text = fs::read_to_string(pointer).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(PathBuf::from(trimmed))
}

/// 记录本次实际使用的数据目录到指针（best-effort，失败仅记日志）。
/// 数据目录就是固定目录时不写（自指无意义）。
pub fn record_last_data_home(data_dir: &Path) {
    if fixed_database_dir().as_deref() == Some(data_dir) {
        return;
    }
    let Some(pointer) = last_data_home_pointer() else {
        return;
    };
    let write = || -> std::io::Result<()> {
        if let Some(parent) = pointer.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&pointer, data_dir.to_string_lossy().as_bytes())
    };
    if let Err(err) = write() {
        tracing::warn!("写入数据目录指针失败：{err}");
    }
}

/// 程序搬迁的目标目录（程序与数据一起搬到这里；Windows 下
/// `%LOCALAPPDATA%\Programs\Klado`，用户级安装的常见约定位置）。
pub fn exe_relocation_target_dir() -> Option<PathBuf> {
    BaseDirs::new().map(|dirs| dirs.data_local_dir().join("Programs").join("Klado"))
}

/// 根据可执行文件位置、旧目录状态与 exe 风险分级，决定本次启动应使用的
/// 数据库文件路径。
///
/// 解析顺序：
/// 1. exe 旁便携库已存在 → 便携（真正在用的便携安装，含 U 盘场景，零打扰）；
/// 2. 指针指向的库仍存在 → 指针目录（exe 被挪走/旧位置副本运行时延续数据）；
/// 3. 旧库存在且未迁移过 → 旧路径（老用户兼容，不被动迁移）；
/// 4. 已迁移标记（旧库已弃用）→ 按新装流程（不回读旧库）；
/// 5. 全部无既有数据时：exe 位置安全 → 便携（维持便携哲学）；
///    exe 位于下载/危险目录 → 固定目录（数据永不落在可能被清理的位置）。
fn pick_active_path(
    legacy: Option<PathBuf>,
    portable: Option<PathBuf>,
    legacy_dir: Option<PathBuf>,
    fixed: Option<PathBuf>,
    pointer_db: Option<PathBuf>,
    risk: ExeLocationRisk,
) -> Option<PathBuf> {
    if portable.as_ref().is_some_and(|p| p.exists()) {
        return portable;
    }
    if pointer_db.as_ref().is_some_and(|p| p.exists()) {
        return pointer_db;
    }
    let migrated = legacy_dir
        .as_ref()
        .map(|dir| dir.join(PORTABLE_MIGRATED_MARKER).exists())
        .unwrap_or(false);
    if !migrated && legacy.as_ref().is_some_and(|p| p.exists()) {
        return legacy;
    }
    fresh_data_home(portable, fixed, risk).or(legacy)
}

/// 没有任何既有数据时的新家选择：安全位置维持便携，危险/下载目录落固定目录。
fn fresh_data_home(
    portable: Option<PathBuf>,
    fixed: Option<PathBuf>,
    risk: ExeLocationRisk,
) -> Option<PathBuf> {
    match risk {
        ExeLocationRisk::Safe => portable.or(fixed),
        _ => fixed.or(portable),
    }
}

/// 应用当前应使用的数据库文件路径（默认便携，兼容回退到旧路径；
/// exe 位于危险/下载目录且无既有数据时落固定目录）。
pub fn default_database_path() -> Option<PathBuf> {
    let legacy = legacy_database_path();
    let portable = portable_database_path();
    let legacy_dir = legacy_database_dir();
    let fixed = fixed_database_path();
    let pointer_db = read_last_data_home().map(|dir| dir.join(DB_FILE_NAME));
    let risk = current_exe_location_risk();
    let selected = pick_active_path(legacy, portable, legacy_dir, fixed.clone(), pointer_db, risk);
    selected.as_ref().filter(|path| path.is_file()).cloned()
        .or_else(|| fixed.filter(|path| path.is_file()))
        .or_else(|| brand_migration::previous_database_path(&std::env::current_exe().ok()?))
        .or(selected)
}

/// 应用当前应使用的数据目录（数据库所在目录），与 DB 同一套便携/旧目录
/// 激活规则；AI 评审记录等非 DB 数据落在这里（`ai-reviews/` 子目录）。
pub fn active_data_dir() -> Option<PathBuf> {
    default_database_path().and_then(|path| path.parent().map(Path::to_path_buf))
}

/// 待执行便携迁移的启动期结果，用于决定是否向用户反馈。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationOutcome {
    /// 没有待迁移标记，本次启动无需搬运。
    Noop,
    /// 迁移成功完成。
    Migrated,
    /// 迁移失败（旧库未动），记录原因供 UI 反馈。
    Failed(String),
}

/// 应用启动最早期（打开任何数据库连接之前）调用。
///
/// 检测旧目录下的待迁移标记文件，若存在则把旧库与 updates 目录搬运到便携目录，
/// 验证便携库可读后删除旧数据并写入已迁移标记。整个过程不 panic，失败仅记录日志，
/// 并清除待迁移标记以避免启动循环；旧库保持原样，下次启动仍会提示用户。
pub fn apply_pending_portable_migration() -> MigrationOutcome {
    let Some(pending) = portable_pending_marker() else {
        return MigrationOutcome::Noop;
    };
    if !pending.exists() {
        return MigrationOutcome::Noop;
    }
    let outcome = match run_pending_portable_migration() {
        Ok(()) => MigrationOutcome::Migrated,
        Err(message) => {
            tracing::warn!("portable storage migration failed: {message}");
            MigrationOutcome::Failed(message)
        }
    };
    // 无论成功失败都清除 pending 标记：成功时迁移已完成，失败时避免下次启动循环重试。
    let _ = fs::remove_file(&pending);
    outcome
}

fn run_pending_portable_migration() -> std::result::Result<(), String> {
    let legacy_dir = legacy_database_dir().ok_or_else(|| crate::ui_i18n::text(domain_ui_resources::CANNOT_LOCATE_THE_LEGACY_DATA_DIRECTORY).to_string())?;
    let portable_dir = portable_database_dir().ok_or_else(|| crate::ui_i18n::text(domain_ui_resources::CANNOT_LOCATE_THE_PORTABLE_DATA_DIRECTORY).to_string())?;
    let legacy_db = legacy_dir.join(DB_FILE_NAME);
    let portable_db = portable_dir.join(DB_FILE_NAME);
    let migrated_marker = legacy_dir.join(PORTABLE_MIGRATED_MARKER);

    perform_portable_migration_files(
        &legacy_db,
        &portable_db,
        &legacy_dir.join("updates"),
        &portable_dir.join("updates"),
        &migrated_marker,
    )
    .map_err(|err| err.to_string())
}

/// 执行便携迁移的纯文件操作：拷贝旧库与 updates 目录到便携目录，验证新库可读后，
/// 写入迁移标记并删除旧数据。失败时不会写标记、不会删旧库，保证旧数据可继续使用。
fn perform_portable_migration_files(
    src_db: &Path,
    dst_db: &Path,
    src_updates: &Path,
    dst_updates: &Path,
    migrated_marker: &Path,
) -> std::io::Result<()> {
    if !src_db.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            crate::ui_i18n::text(domain_ui_resources::THE_LEGACY_DATABASE_FILE_DOES_NOT_EXIST),
        ));
    }
    if let Some(parent) = dst_db.parent() {
        fs::create_dir_all(parent)?;
    }
    // 先拷贝到临时文件再重命名，避免中途失败留下半成品便携库。
    let staging_db = dst_db.with_extension("sqlite3.migrating");
    fs::copy(src_db, &staging_db)?;
    copy_dir_recursive(src_updates, dst_updates)?;
    // 保留回滚守卫直到数据库发布和标记写入完成；后续任一步失败都不会留下
    // 本次复制的密钥目录，否则重试会被独占创建保护拒绝。
    let pending_keys = if let (Some(source), Some(target)) = (src_db.parent(), dst_db.parent()) {
        Some(crate::ssh_keys::prepare_managed_tree_copy(&source.join("ssh/keys"), &target.join("ssh/keys"))?)
    } else {
        None
    };
    // 验证新库可打开且核心表存在，确保拷贝结果可用。
    {
        let conn = Connection::open(&staging_db)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        conn.query_row("SELECT count(*) FROM schema_meta", [], |row| {
            row.get::<_, i64>(0)
        })
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    }
    // create_new 原子占名且绝不覆盖已有目标；不用硬链接，保留 FAT/exFAT 便携迁移能力。
    // 源库已验证；复制、落盘或标记写入失败均撤回本次创建的最终文件。
    let mut published = fs::OpenOptions::new().write(true).create_new(true).open(dst_db)?;
    let publish_result = (|| -> std::io::Result<()> {
        let mut staged = fs::File::open(&staging_db)?;
        std::io::copy(&mut staged, &mut published)?;
        published.sync_all()
    })();
    // Windows 不允许删除仍被本进程打开的文件，必须先释放最终文件句柄。
    drop(published);
    let publish_result = publish_result.and_then(|()| {
        if let Some(parent) = migrated_marker.parent() { fs::create_dir_all(parent)?; }
        fs::write(migrated_marker, [])
    });
    if let Err(marker_error) = publish_result {
        // 先撤回本次发布的数据库，再让密钥守卫回滚，不能留下优先被启动选中的残库。
        if let Err(rollback_error) = fs::remove_file(dst_db) {
            // 撤回失败时必须保留配套密钥，避免活动数据库引用缺失的私钥。
            if let Some(pending_keys) = pending_keys { pending_keys.commit(); }
            return Err(rollback_error);
        }
        return Err(marker_error);
    }
    if let Some(pending_keys) = pending_keys { pending_keys.commit(); }
    let _ = fs::remove_file(&staging_db);
    let _ = fs::remove_file(src_db);
    if src_updates.exists() {
        let _ = fs::remove_dir_all(src_updates);
    }
    Ok(())
}

/// 递归拷贝目录；源目录不存在时视为空操作。
fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    if !src.exists() {
        return Ok(());
    }
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        let dest = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&path, &dest)?;
        } else {
            fs::copy(&path, &dest)?;
        }
    }
    Ok(())
}

// ── 程序搬迁（exe 位于危险目录时移动程序与数据到安全目录） ────────────────

/// 待搬迁标记文件路径（固定目录下）；内容为目标目录路径。
pub fn exe_relocation_pending_marker() -> Option<PathBuf> {
    fixed_database_dir().map(|dir| dir.join(EXE_RELOCATION_PENDING_MARKER))
}

/// 用户确认搬迁：写入待搬迁标记（目标为 [`exe_relocation_target_dir`]），
/// 随后由调用方重启应用，下次启动最早期执行搬运。
pub fn request_exe_relocation(target_dir: &Path) -> Result<()> {
    let marker = exe_relocation_pending_marker()
        .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::CANNOT_LOCATE_THE_FIXED_DATA_DIRECTORY, &[])))?;
    if let Some(parent) = marker.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_CREATE_THE_FIXED_DATA_DIRECTORY, &[("err", &format!("{}", err))])))?;
    }
    fs::write(&marker, target_dir.to_string_lossy().as_bytes())
        .map_err(|err| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_WRITE_THE_RELOCATION_MARKER, &[("err", &format!("{}", err))])))
}

/// 待执行搬迁的启动期结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExeRelocationOutcome {
    /// 没有待搬迁标记，本次启动无需搬运。
    Noop,
    /// 搬迁失败（数据未动），记录原因供日志。
    Failed(String),
}

/// 应用启动最早期（打开任何数据库连接之前、便携迁移之后）调用。
///
/// 读取固定目录下的待搬迁标记，把 exe 与 exe 旁 `data/` 搬到目标目录，
/// 验证目标库可读后删除标记、启动目标目录的新实例并退出当前进程。
/// 任一步失败不 panic：记录日志、删除标记（避免启动循环）、照常启动。
/// 成功路径直接 `exit(0)`，不返回。
pub fn apply_pending_exe_relocation() -> ExeRelocationOutcome {
    apply_pending_exe_relocation_with(|exe| std::process::Command::new(exe).spawn().map(|_| ()))
}

/// 启动方负责转交尚未处理的打开请求，文件搬迁和标记清理仍由存储层负责。
pub fn apply_pending_exe_relocation_with(
    launch: impl FnOnce(&Path) -> std::io::Result<()>,
) -> ExeRelocationOutcome {
    let Some(marker) = exe_relocation_pending_marker() else {
        return ExeRelocationOutcome::Noop;
    };
    if !marker.exists() {
        return ExeRelocationOutcome::Noop;
    }
    let outcome = run_pending_exe_relocation(&marker);
    // 无论成败都清除标记：成功时搬迁已完成；失败时避免下次启动循环重试。
    let _ = fs::remove_file(&marker);
    match outcome {
        Ok(target_exe) => {
            if let Err(err) = launch(&target_exe) {
                tracing::error!("启动搬迁后的新实例失败：{err}");
                return ExeRelocationOutcome::Failed(crate::ui_i18n::format(domain_ui_resources::FAILED_TO_START_THE_NEW_INSTANCE, &[("err", &format!("{}", err))]));
            }
            std::process::exit(0);
        }
        Err(message) => {
            tracing::warn!("exe relocation failed: {message}");
            ExeRelocationOutcome::Failed(message)
        }
    }
}

fn run_pending_exe_relocation(marker: &Path) -> std::result::Result<PathBuf, String> {
    let target_text = fs::read_to_string(marker).map_err(|err| err.to_string())?;
    let target = PathBuf::from(target_text.trim());
    if target.as_os_str().is_empty() {
        return Err(crate::ui_i18n::text(domain_ui_resources::THE_RELOCATION_MARKER_IS_EMPTY).to_string());
    }
    let exe = std::env::current_exe().map_err(|err| err.to_string())?;
    perform_exe_relocation_files(&exe, portable_database_dir().as_deref(), &target)
        .map_err(|err| err.to_string())
}

/// 执行搬迁的纯文件操作（可单测）：复制 exe 到目标目录、搬运 exe 旁
/// `data/`（staging 拷贝 + 验证库可读 + rename，与便携迁移同一套路），
/// 返回目标 exe 路径。失败时目标目录可能残留 staging，但不影响旧数据。
fn perform_exe_relocation_files(
    exe: &Path,
    src_data_dir: Option<&Path>,
    target_dir: &Path,
) -> std::io::Result<PathBuf> {
    fs::create_dir_all(target_dir)?;
    let target_exe = target_dir.join(
        exe.file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new("klado.exe")),
    );
    // 运行中的 exe 文件可以复制、不能删除；目标副本未运行，覆盖安全。
    fs::copy(exe, &target_exe)?;
    if let Some(src_dir) = src_data_dir
        && src_dir.exists()
    {
        let dst_dir = target_dir.join("data");
        let staging = target_dir.join("data.relocating");
        let _ = fs::remove_dir_all(&staging);
        // 托管密钥不得经普通 fs::copy 继承宽松目标 ACL。
        fs::create_dir_all(&staging)?;
        // 先由安全入口建立 ssh/keys 及其父目录权限，再复制非托管 SSH 内容。
        crate::ssh_keys::copy_managed_tree(&src_dir.join("ssh/keys"), &staging.join("ssh/keys"))?;
        for entry in fs::read_dir(src_dir)? {
            let entry = entry?;
            if entry.file_name() == "ssh" {
                // 仅托管 keys 走安全复制；其它既有 SSH 文件仍完整搬运，不能随旧目录清理丢失。
                let source_ssh = entry.path();
                let target_ssh = staging.join("ssh");
                fs::create_dir_all(&target_ssh)?;
                for ssh_entry in fs::read_dir(&source_ssh)? {
                    let ssh_entry = ssh_entry?;
                    if ssh_entry.file_name() == "keys" { continue; }
                    let destination = target_ssh.join(ssh_entry.file_name());
                    if ssh_entry.file_type()?.is_dir() { copy_dir_recursive(&ssh_entry.path(), &destination)?; }
                    else { fs::copy(ssh_entry.path(), destination)?; }
                }
                continue;
            }
            let destination = staging.join(entry.file_name());
            if entry.file_type()?.is_dir() { copy_dir_recursive(&entry.path(), &destination)?; }
            else { fs::copy(entry.path(), destination)?; }
        }
        // 验证 staging 里的库可打开且核心表存在，确保拷贝结果可用。
        let staged_db = staging.join(DB_FILE_NAME);
        if staged_db.exists() {
            let conn = Connection::open(&staged_db)
                .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
            conn.query_row("SELECT count(*) FROM schema_meta", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        }
        let _ = fs::remove_dir_all(&dst_dir);
        fs::rename(&staging, &dst_dir)?;
        // 旧数据在验证通过后尽力清理；失败不影响搬迁结果。
        let _ = fs::remove_dir_all(src_dir);
    }
    Ok(target_exe)
}

fn initialize_schema(conn: &Connection) -> Result<()> {
    conn.pragma_update(None, "foreign_keys", true).map_err(storage_error)?;
    let tx = Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    // 旧库也可能从未保存过代理，必须在建表之前区分它和空库。
    let fresh: bool = tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%')",
        [], |row| row.get(0),
    ).map_err(storage_error)?;
    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS schema_meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS session_state (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            active_repo_path TEXT,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS session_repositories (
            position INTEGER NOT NULL,
            path TEXT NOT NULL UNIQUE
        );

        CREATE TABLE IF NOT EXISTS diff_encoding_preferences (
            repo_path TEXT PRIMARY KEY,
            choice TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS code_index_preferences (
            repo_path TEXT PRIMARY KEY,
            enabled INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS network_proxy_settings (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            mode TEXT NOT NULL,
            http_proxy TEXT NOT NULL,
            https_proxy TEXT NOT NULL,
            socks5_proxy TEXT NOT NULL,
            exclusions TEXT NOT NULL DEFAULT '',
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS remote_credential_bindings (
            repo_path TEXT NOT NULL,
            remote_name TEXT NOT NULL,
            remote_url TEXT NOT NULL,
            policy_kind TEXT NOT NULL,
            credential_record_id TEXT,
            updated_at INTEGER NOT NULL,
            PRIMARY KEY (repo_path, remote_name)
        );

        CREATE TABLE IF NOT EXISTS credential_records (
            id TEXT PRIMARY KEY,
            display_name TEXT,
            scope TEXT NOT NULL,
            kind TEXT NOT NULL,
            host TEXT NOT NULL,
            remote_url TEXT NOT NULL,
            username TEXT NOT NULL,
            key_path TEXT,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            last_used INTEGER
        );

        CREATE TABLE IF NOT EXISTS ssh_host_pins (
            host TEXT NOT NULL,
            port INTEGER NOT NULL CHECK (port BETWEEN 0 AND 65535),
            algorithm TEXT NOT NULL,
            public_key BLOB NOT NULL,
            PRIMARY KEY (host, port)
        );

        CREATE TABLE IF NOT EXISTS managed_ssh_keys (
            id TEXT PRIMARY KEY,
            payload TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS remote_devices (
            id TEXT PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            host TEXT NOT NULL,
            port INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
            username TEXT NOT NULL,
            key_path TEXT,
            managed_key_id TEXT REFERENCES managed_ssh_keys(id) ON DELETE RESTRICT,
            remember INTEGER NOT NULL CHECK (remember IN (0, 1)),
            use_proxy INTEGER NOT NULL DEFAULT 1 CHECK (use_proxy IN (0, 1)),
            CHECK (managed_key_id IS NULL OR key_path IS NOT NULL)
        );

        CREATE TABLE IF NOT EXISTS remote_diff_encoding_preferences (
            device_id TEXT NOT NULL REFERENCES remote_devices(id) ON DELETE CASCADE,
            root TEXT NOT NULL,
            choice TEXT NOT NULL,
            PRIMARY KEY (device_id, root)
        );

        CREATE TABLE IF NOT EXISTS remote_recent_repositories (
            device_id TEXT NOT NULL REFERENCES remote_devices(id) ON DELETE CASCADE,
            root TEXT NOT NULL,
            last_opened_at INTEGER NOT NULL,
            PRIMARY KEY (device_id, root)
        );

        CREATE TABLE IF NOT EXISTS remote_session_repositories (
            position INTEGER PRIMARY KEY,
            device_id TEXT NOT NULL REFERENCES remote_devices(id) ON DELETE CASCADE,
            root TEXT NOT NULL,
            is_active INTEGER NOT NULL CHECK (is_active IN (0, 1)),
            UNIQUE (device_id, root)
        );

        CREATE TABLE IF NOT EXISTS ai_provider_settings (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            enabled INTEGER NOT NULL,
            payload TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS update_preferences (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            auto_check INTEGER NOT NULL,
            skipped_version TEXT,
            include_beta INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS external_merge_settings (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            enabled INTEGER NOT NULL,
            payload TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS language_preferences (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            ui_language TEXT NOT NULL DEFAULT 'system',
            prompt_language TEXT NOT NULL DEFAULT 'follow-ui'
        );

        CREATE TABLE IF NOT EXISTS theme_preferences (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            mode TEXT NOT NULL,
            accent INTEGER NOT NULL DEFAULT 0,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS shortcut_bindings (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            payload TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS layout_preferences (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            payload TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS workflow_shortcut_bindings (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            payload TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS recent_repositories (
            path TEXT PRIMARY KEY,
            last_opened_at INTEGER NOT NULL
        );
        "#,
    )
    .map_err(storage_error)?;
    // 幂等迁移：旧版数据库的 theme_preferences 没有 accent 列，补上。
    // CREATE TABLE IF NOT EXISTS 对已存在的表不会加列，需显式 ALTER。
    ensure_theme_accent_column(&tx)?;
    ensure_update_include_beta_column(&tx)?;
    let has_managed_id = tx.prepare("PRAGMA table_info(credential_records)").map_err(storage_error)?
        .query_map([], |row| row.get::<_, String>(1)).map_err(storage_error)?
        .collect::<std::result::Result<Vec<_>, _>>().map_err(storage_error)?.iter().any(|name| name == "managed_key_id");
    if !has_managed_id {
        tx.execute("ALTER TABLE credential_records ADD COLUMN managed_key_id TEXT", []).map_err(storage_error)?;
    }
    for (table, column, alter) in [
        ("network_proxy_settings", "exclusions",
         "ALTER TABLE network_proxy_settings ADD COLUMN exclusions TEXT NOT NULL DEFAULT ''"),
        ("remote_devices", "use_proxy",
         "ALTER TABLE remote_devices ADD COLUMN use_proxy INTEGER NOT NULL DEFAULT 1 CHECK (use_proxy IN (0, 1))"),
    ] {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
            params![table, column], |row| row.get(0),
        ).map_err(storage_error)?;
        if !exists { tx.execute(alter, []).map_err(storage_error)?; }
    }
    if fresh {
        save_proxy_settings_tx(&tx, &NetworkProxySettings {
            exclusions: crate::proxy::RECOMMENDED_EXCLUSIONS.into(),
            ..Default::default()
        })?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('schema_version', ?1)",
        params![SCHEMA_VERSION.to_string()],
    )
    .map_err(storage_error)?;
    tx.commit().map_err(storage_error)
}

/// 检查 theme_preferences 是否有 accent 列，没有则补加（幂等）。
fn ensure_theme_accent_column(conn: &Connection) -> Result<()> {
    let has_accent = conn
        .prepare("PRAGMA table_info(theme_preferences)")
        .map_err(storage_error)?
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(storage_error)?
        .filter_map(|col| col.ok())
        .any(|col| col == "accent");
    if !has_accent {
        conn.execute(
            "ALTER TABLE theme_preferences ADD COLUMN accent INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(storage_error)?;
    }
    Ok(())
}

/// 检查 update_preferences 是否有 include_beta 列（测试版更新渠道开关），
/// 旧库没有则补加（幂等，默认 0 = 只走正式版渠道）。
fn ensure_update_include_beta_column(conn: &Connection) -> Result<()> {
    let has_column = conn
        .prepare("PRAGMA table_info(update_preferences)")
        .map_err(storage_error)?
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(storage_error)?
        .filter_map(|col| col.ok())
        .any(|col| col == "include_beta");
    if !has_column {
        conn.execute(
            "ALTER TABLE update_preferences ADD COLUMN include_beta INTEGER NOT NULL DEFAULT 0",
            [],
        )
        .map_err(storage_error)?;
    }
    Ok(())
}

fn load_active_repo_path(conn: &Connection) -> Result<Option<PathBuf>> {
    Ok(conn
        .query_row(
            "SELECT active_repo_path FROM session_state WHERE id = 1",
            [],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(storage_error)?
        .flatten()
        .map(PathBuf::from))
}

fn load_session_state_from_conn(conn: &Connection) -> Result<Option<SessionState>> {
    let active_repo_path = load_active_repo_path(conn)?;
    let mut stmt = conn
        .prepare("SELECT path FROM session_repositories ORDER BY position ASC")
        .map_err(storage_error)?;
    let repo_paths = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(storage_error)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(storage_error)?
        .into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    if active_repo_path.is_none() && repo_paths.is_empty() {
        return Ok(None);
    }
    Ok(Some(SessionState {
        repo_paths,
        active_repo_path,
    }))
}

fn upsert_recent_repo_tx(tx: &Transaction<'_>, path: &Path) -> Result<()> {
    // 资源管理器使用反斜杠，切回标签时 Git 快照使用带末尾正斜杠的工作区路径。
    // 在写主键前统一两种表示，无需访问磁盘或改变数据库选址。
    #[cfg(windows)]
    let path = path.components().collect::<PathBuf>();
    tx.execute(
        "INSERT INTO recent_repositories (path, last_opened_at) VALUES (?1, ?2)
         ON CONFLICT(path) DO UPDATE SET last_opened_at = excluded.last_opened_at",
        params![remote::local_path_text(path.as_ref())?, now_seconds()],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn load_recent_repos_from_conn(conn: &Connection) -> Result<Vec<(PathBuf, i64)>> {
    let mut stmt = conn
        .prepare("SELECT path, last_opened_at FROM recent_repositories ORDER BY last_opened_at DESC LIMIT 20")
        .map_err(storage_error)?;
    stmt.query_map([], |row| {
        Ok((
            PathBuf::from(row.get::<_, String>(0)?),
            row.get::<_, i64>(1)?,
        ))
    })
    .map_err(storage_error)?
    .collect::<std::result::Result<Vec<_>, _>>()
    .map_err(storage_error)
}

fn load_diff_encoding_preferences_from_conn(conn: &Connection) -> Result<DiffEncodingPreferences> {
    let mut stmt = conn
        .prepare("SELECT repo_path, choice FROM diff_encoding_preferences ORDER BY repo_path")
        .map_err(storage_error)?;
    let mut preferences = DiffEncodingPreferences::default();
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(storage_error)?;
    for row in rows {
        let (repo_path, choice) = row.map_err(storage_error)?;
        preferences
            .repositories
            .insert(repo_path, diff_encoding_choice_from_db(&choice)?);
    }
    Ok(preferences)
}

fn save_diff_encoding_preferences_tx(
    tx: &Transaction<'_>,
    preferences: &DiffEncodingPreferences,
) -> Result<()> {
    tx.execute("DELETE FROM diff_encoding_preferences", [])
        .map_err(storage_error)?;
    for (repo_path, choice) in &preferences.repositories {
        tx.execute(
            "INSERT INTO diff_encoding_preferences (repo_path, choice, updated_at) VALUES (?1, ?2, ?3)",
            params![repo_path, diff_encoding_choice_to_db(*choice), now_seconds()],
        )
        .map_err(storage_error)?;
    }
    Ok(())
}

fn load_remote_credential_bindings_from_conn(
    conn: &Connection,
) -> Result<RemoteCredentialBindings> {
    let mut stmt = conn
        .prepare(
            "SELECT repo_path, remote_name, remote_url, policy_kind, credential_record_id
             FROM remote_credential_bindings
             ORDER BY repo_path, remote_name",
        )
        .map_err(storage_error)?;
    let rows = stmt
        .query_map([], |row| {
            Ok(RemoteCredentialBinding {
                repo_path: row.get(0)?,
                remote_name: row.get(1)?,
                remote_url: row.get(2)?,
                policy: remote_credential_policy_from_db(row.get::<_, String>(3)?, row.get(4)?)
                    .map_err(|err| {
                        rusqlite::Error::FromSqlConversionFailure(
                            3,
                            rusqlite::types::Type::Text,
                            Box::new(StorageConversionError(err.to_string())),
                        )
                    })?,
            })
        })
        .map_err(storage_error)?;
    let mut bindings = RemoteCredentialBindings::default();
    for row in rows {
        bindings.remotes.push(row.map_err(storage_error)?);
    }
    Ok(bindings)
}

fn save_remote_credential_bindings_tx(
    tx: &Transaction<'_>,
    bindings: &RemoteCredentialBindings,
) -> Result<()> {
    tx.execute("DELETE FROM remote_credential_bindings", [])
        .map_err(storage_error)?;
    for binding in &bindings.remotes {
        let (policy_kind, credential_record_id) = remote_credential_policy_to_db(&binding.policy);
        tx.execute(
            "INSERT OR REPLACE INTO remote_credential_bindings
             (repo_path, remote_name, remote_url, policy_kind, credential_record_id, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                binding.repo_path,
                binding.remote_name,
                binding.remote_url,
                policy_kind,
                credential_record_id,
                now_seconds()
            ],
        )
        .map_err(storage_error)?;
    }
    Ok(())
}

fn load_proxy_settings_from_conn(conn: &Connection) -> Result<NetworkProxySettings> {
    conn.query_row(
        "SELECT mode, http_proxy, https_proxy, socks5_proxy, exclusions FROM network_proxy_settings WHERE id = 1",
        [],
        |row| {
            Ok(NetworkProxySettings {
                mode: network_proxy_mode_from_db(row.get::<_, String>(0)?).map_err(|err| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(StorageConversionError(err.to_string())),
                    )
                })?,
                custom: CustomProxySettings {
                    http_proxy: row.get(1)?,
                    https_proxy: row.get(2)?,
                    socks5_proxy: row.get(3)?,
                },
                exclusions: row.get(4)?,
            })
        },
    )
    .optional()
    .map_err(storage_error)
    .map(|settings| settings.unwrap_or_default())
}

fn save_proxy_settings_tx(tx: &Transaction<'_>, settings: &NetworkProxySettings) -> Result<()> {
    settings.validate()?;
    tx.execute(
        "INSERT OR REPLACE INTO network_proxy_settings
         (id, mode, http_proxy, https_proxy, socks5_proxy, exclusions, updated_at)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            network_proxy_mode_to_db(settings.mode),
            settings.custom.http_proxy,
            settings.custom.https_proxy,
            settings.custom.socks5_proxy,
            settings.exclusions,
            now_seconds()
        ],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn load_update_preferences_from_conn(conn: &Connection) -> Result<UpdatePreferences> {
    conn.query_row(
        "SELECT auto_check, skipped_version, include_beta FROM update_preferences WHERE id = 1",
        [],
        |row| {
            Ok(UpdatePreferences {
                auto_check: row.get::<_, bool>(0)?,
                skipped_version: row.get::<_, Option<String>>(1)?,
                include_beta: row.get::<_, bool>(2)?,
            })
        },
    )
    .optional()
    .map_err(storage_error)
    .map(|prefs| prefs.unwrap_or_default())
}

fn save_update_preferences_tx(tx: &Transaction<'_>, preferences: &UpdatePreferences) -> Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO update_preferences
         (id, auto_check, skipped_version, include_beta, updated_at)
         VALUES (1, ?1, ?2, ?3, ?4)",
        params![
            if preferences.auto_check { 1 } else { 0 },
            preferences.skipped_version,
            if preferences.include_beta { 1 } else { 0 },
            now_seconds()
        ],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn load_theme_mode_from_conn(conn: &Connection) -> Result<ThemeMode> {
    conn.query_row(
        "SELECT mode FROM theme_preferences WHERE id = 1",
        [],
        |row| {
            theme_mode_from_db(row.get::<_, String>(0)?).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(StorageConversionError(err.to_string())),
                )
            })
        },
    )
    .optional()
    .map_err(storage_error)
    .map(|mode| mode.unwrap_or_default())
}

fn save_theme_mode_tx(tx: &Transaction<'_>, mode: ThemeMode) -> Result<()> {
    // 只更新 mode 列，保留 accent（用 UPSERT 的 UPDATE 语义，行不存在时先插入）。
    tx.execute(
        "INSERT INTO theme_preferences (id, mode, accent, updated_at) VALUES (1, ?1, 0, ?2)
         ON CONFLICT(id) DO UPDATE SET mode = excluded.mode, updated_at = excluded.updated_at",
        params![theme_mode_to_db(mode), now_seconds()],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn load_theme_accent_from_conn(conn: &Connection) -> Result<usize> {
    // accent 列可能因旧库未迁移而缺失，但 ensure_theme_accent_column 已保证它存在。
    conn.query_row(
        "SELECT accent FROM theme_preferences WHERE id = 1",
        [],
        |row| row.get::<_, i64>(0),
    )
    .optional()
    .map_err(storage_error)
    // 行不存在或读取失败时回退默认 0
    .map(|value| value.unwrap_or(0).max(0) as usize)
}

fn save_theme_accent_tx(tx: &Transaction<'_>, accent: usize) -> Result<()> {
    let accent = accent as i64;
    tx.execute(
        "INSERT INTO theme_preferences (id, mode, accent, updated_at)
         VALUES (1, 'system', ?1, ?2)
         ON CONFLICT(id) DO UPDATE SET accent = excluded.accent, updated_at = excluded.updated_at",
        params![accent, now_seconds()],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn load_ai_provider_settings_from_conn(conn: &Connection) -> Result<AiProviderSettings> {
    // AI 配置整体存为 JSON payload，便于后续增字段而不改表结构。
    conn.query_row(
        "SELECT payload FROM ai_provider_settings WHERE id = 1",
        [],
        |row| {
            let payload: String = row.get(0)?;
            let settings: AiProviderSettings =
                serde_json::from_str(&payload).map_err(|err| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(StorageConversionError(crate::ui_i18n::format(domain_ui_resources::FAILED_TO_PARSE_AI_SETTINGS, &[("err", &format!("{}", err))]))),
                    )
                })?;
            Ok(settings)
        },
    )
    .optional()
    .map_err(storage_error)
    .map(|settings| settings.unwrap_or_default())
}

fn save_ai_provider_settings_tx(tx: &Transaction<'_>, settings: &AiProviderSettings) -> Result<()> {
    let payload = serde_json::to_string(settings)
        .map_err(|err| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_SERIALIZE_AI_SETTINGS, &[("err", &format!("{}", err))])))?;
    tx.execute(
        "INSERT OR REPLACE INTO ai_provider_settings (id, enabled, payload, updated_at)
         VALUES (1, ?1, ?2, ?3)",
        params![if settings.enabled { 1 } else { 0 }, payload, now_seconds()],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn load_external_merge_settings_from_conn(conn: &Connection) -> Result<ExternalMergeSettings> {
    // 外部合并配置整体存为 JSON payload，便于后续支持更多工具类型。
    conn.query_row(
        "SELECT payload FROM external_merge_settings WHERE id = 1",
        [],
        |row| {
            let payload: String = row.get(0)?;
            serde_json::from_str::<ExternalMergeSettings>(&payload).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(StorageConversionError(crate::ui_i18n::format(domain_ui_resources::FAILED_TO_PARSE_EXTERNAL_MERGE_TOOL_SETTINGS, &[("err", &format!("{}", err))]))),
                )
            })
        },
    )
    .optional()
    .map_err(storage_error)
    .map(|settings| settings.unwrap_or_default())
}

fn save_external_merge_settings_tx(
    tx: &Transaction<'_>,
    settings: &ExternalMergeSettings,
) -> Result<()> {
    let payload = serde_json::to_string(settings)
        .map_err(|err| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_SERIALIZE_EXTERNAL_MERGE_TOOL_SETTINGS, &[("err", &format!("{}", err))])))?;
    tx.execute(
        "INSERT OR REPLACE INTO external_merge_settings (id, enabled, payload, updated_at)
         VALUES (1, ?1, ?2, ?3)",
        params![if settings.enabled { 1 } else { 0 }, payload, now_seconds()],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn load_shortcut_bindings_from_conn(conn: &Connection) -> Result<ShortcutBindings> {
    // 快捷键映射整体存为 JSON payload，便于后续增删动作而不改表结构。
    conn.query_row(
        "SELECT payload FROM shortcut_bindings WHERE id = 1",
        [],
        |row| {
            let payload: String = row.get(0)?;
            serde_json::from_str::<ShortcutBindings>(&payload).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(StorageConversionError(crate::ui_i18n::format(domain_ui_resources::FAILED_TO_PARSE_SHORTCUT_SETTINGS, &[("err", &format!("{}", err))]))),
                )
            })
        },
    )
    .optional()
    .map_err(storage_error)
    .map(|bindings| bindings.unwrap_or_default())
}

fn save_shortcut_bindings_tx(tx: &Transaction<'_>, bindings: &ShortcutBindings) -> Result<()> {
    let payload = serde_json::to_string(bindings)
        .map_err(|err| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_SERIALIZE_SHORTCUT_SETTINGS, &[("err", &format!("{}", err))])))?;
    tx.execute(
        "INSERT OR REPLACE INTO shortcut_bindings (id, payload, updated_at) VALUES (1, ?1, ?2)",
        params![payload, now_seconds()],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn load_workflow_shortcut_bindings_from_conn(
    conn: &Connection,
) -> Result<WorkflowShortcutBindings> {
    // 工作流快捷键映射整体存为 JSON payload（单行单份），与 shortcut_bindings 同构。
    conn.query_row(
        "SELECT payload FROM workflow_shortcut_bindings WHERE id = 1",
        [],
        |row| {
            let payload: String = row.get(0)?;
            serde_json::from_str::<WorkflowShortcutBindings>(&payload).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(StorageConversionError(crate::ui_i18n::format(domain_ui_resources::FAILED_TO_PARSE_WORKFLOW_SHORTCUT_SETTINGS, &[("err", &format!("{}", err))]))),
                )
            })
        },
    )
    .optional()
    .map_err(storage_error)
    .map(|bindings| bindings.unwrap_or_default())
}

fn save_workflow_shortcut_bindings_tx(
    tx: &Transaction<'_>,
    bindings: &WorkflowShortcutBindings,
) -> Result<()> {
    let payload = serde_json::to_string(bindings)
        .map_err(|err| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_SERIALIZE_WORKFLOW_SHORTCUT_SETTINGS, &[("err", &format!("{}", err))])))?;
    tx.execute(
        "INSERT OR REPLACE INTO workflow_shortcut_bindings (id, payload, updated_at) VALUES (1, ?1, ?2)",
        params![payload, now_seconds()],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn load_layout_preferences_from_conn(conn: &Connection) -> Result<LayoutPreferences> {
    // 布局偏好整体存为 JSON payload（单行单份），后续增删字段不需要迁移。
    conn.query_row(
        "SELECT payload FROM layout_preferences WHERE id = 1",
        [],
        |row| {
            let payload: String = row.get(0)?;
            serde_json::from_str::<LayoutPreferences>(&payload).map_err(|err| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(StorageConversionError(crate::ui_i18n::format(domain_ui_resources::FAILED_TO_PARSE_LAYOUT_PREFERENCES, &[("err", &format!("{}", err))]))),
                )
            })
        },
    )
    .optional()
    .map_err(storage_error)
    .map(|preferences| preferences.unwrap_or_default())
}

fn save_layout_preferences_tx(tx: &Transaction<'_>, preferences: &LayoutPreferences) -> Result<()> {
    let payload = serde_json::to_string(preferences)
        .map_err(|err| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::FAILED_TO_SERIALIZE_LAYOUT_PREFERENCES, &[("err", &format!("{}", err))])))?;
    tx.execute(
        "INSERT OR REPLACE INTO layout_preferences (id, payload, updated_at) VALUES (1, ?1, ?2)",
        params![payload, now_seconds()],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn legacy_managed_id(path: &str) -> Option<String> {
    let path = Path::new(path);
    if path.file_name()? != "id_ed25519" || path.parent()?.parent()?.file_name()? != "keys"
        || path.parent()?.parent()?.parent()?.file_name()? != "ssh" { return None; }
    let id = path.parent()?.file_name()?.to_str()?;
    crate::ssh_keys::validate_id(id).ok()?;
    Some(id.into())
}

fn load_credential_records_from_conn(conn: &Connection) -> Result<Vec<CredentialRecord>> {
    let mut stmt = conn
        .prepare(
            "SELECT id, display_name, scope, kind, host, remote_url, username, key_path,
                    created_at, updated_at, last_used, managed_key_id
             FROM credential_records
             ORDER BY updated_at DESC, host ASC, remote_url ASC, username ASC",
        )
        .map_err(storage_error)?;
    let rows = stmt
        .query_map([], |row| {
            Ok(CredentialRecord {
                id: row.get(0)?,
                display_name: row.get(1)?,
                scope: credential_scope_from_db(row.get::<_, String>(2)?).map_err(|err| {
                    rusqlite::Error::FromSqlConversionFailure(
                        2,
                        rusqlite::types::Type::Text,
                        Box::new(StorageConversionError(err.to_string())),
                    )
                })?,
                kind: stored_credential_kind_from_db(row.get::<_, String>(3)?).map_err(|err| {
                    rusqlite::Error::FromSqlConversionFailure(
                        3,
                        rusqlite::types::Type::Text,
                        Box::new(StorageConversionError(err.to_string())),
                    )
                })?,
                host: row.get(4)?,
                remote_url: row.get(5)?,
                username: row.get(6)?,
                key_path: row.get(7)?,
                created_at: row.get(8)?,
                updated_at: row.get(9)?,
                last_used: row.get(10)?,
                managed_key_id: row.get(11)?,
            })
        })
        .map_err(storage_error)?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .map_err(storage_error)
}

fn save_credential_records_tx(tx: &Transaction<'_>, records: &[CredentialRecord]) -> Result<()> {
    // 这里仅保存凭据索引元数据，密码、PAT 和 SSH passphrase 仍由系统 Keyring 托管。
    tx.execute("DELETE FROM credential_records", [])
        .map_err(storage_error)?;
    for record in records {
        if let Some(id) = record.managed_key_id.as_deref() {
            crate::ssh_keys::validate_id(id)?;
            let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM managed_ssh_keys WHERE id=?1)", [id], |row| row.get(0)).map_err(storage_error)?;
            if !exists || record.kind != StoredCredentialKind::SshKey {
                return Err(crate::ssh_keys::error(crate::ssh_keys::MISSING));
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO credential_records
             (id, display_name, scope, kind, host, remote_url, username, key_path,
              created_at, updated_at, last_used, managed_key_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                record.id,
                record.display_name,
                credential_scope_to_db(record.scope),
                stored_credential_kind_to_db(record.kind),
                record.host,
                record.remote_url,
                record.username,
                record.key_path,
                record.created_at,
                record.updated_at,
                record.last_used,
                record.managed_key_id,
            ],
        )
        .map_err(storage_error)?;
    }
    Ok(())
}

fn recreate_database_file(path: &Path) -> Result<()> {
    if path.exists() {
        let backup = path.with_extension(format!("sqlite3.broken.{}", now_seconds()));
        fs::rename(path, backup)?;
    }
    Ok(())
}

fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

const WIKI_AI_KEY: &str = "wiki_ai_preferences_v1";
const WIKI_AI_VERSION: u32 = 1;
const WIKI_AI_INVALID: crate::ui_i18n::UiMessage = crate::ui_i18n::UiMessage::new(
    "storage.wiki_ai.invalid", "Wiki 生成设置格式或内容无效。", "The Wiki generation settings are invalid.",
);
const WIKI_AI_UNSUPPORTED: crate::ui_i18n::UiMessage = crate::ui_i18n::UiMessage::new(
    "storage.wiki_ai.unsupported", "当前应用不支持此版本的 Wiki 生成设置。", "This version of the Wiki generation settings is unsupported.",
);

// 只持久化差异。文档和符号分别从各自的内置值补齐，避免以后两组默认值分化时串用。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WikiAiOverrides {
    version: u32,
    #[serde(default, skip_serializing_if = "default_split_settings")]
    split: crate::wiki::preferences::WikiSplitPreferences,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    prompts: BTreeMap<String, WikiPrompt>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    page: BTreeMap<WikiToolLimit, usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    symbol: BTreeMap<WikiToolLimit, usize>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "wiki_integer")]
    outline_retries: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "wiki_integer")]
    consecutive_failures: Option<usize>,
}

fn default_split_settings(split: &crate::wiki::preferences::WikiSplitPreferences) -> bool {
    *split == Default::default()
}

// 仅缺失字段可继承默认值，显式 null 不能作为合法整数静默丢弃。
fn wiki_integer<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<usize>, D::Error> {
    usize::deserialize(d).map(Some)
}

impl From<&WikiAiPreferences> for WikiAiOverrides {
    fn from(prefs: &WikiAiPreferences) -> Self {
        let defaults = WikiAiPreferences::default();
        let changed = |limit: WikiLimit| {
            let value = limit.value(prefs);
            (value != limit.value(&defaults)).then_some(value)
        };
        let budget = |group| WikiLimit::for_group(group).into_iter().filter_map(|limit| {
            let WikiLimit::Tool(_, kind) = limit else { return None };
            changed(limit).map(|value| (kind, value))
        }).collect();
        Self {
            version: WIKI_AI_VERSION,
            split: prefs.split,
            prompts: prefs.prompts.clone(),
            page: budget(WikiBudgetGroup::Page),
            symbol: budget(WikiBudgetGroup::Symbol),
            outline_retries: changed(WikiLimit::OutlineRetries),
            consecutive_failures: changed(WikiLimit::ConsecutiveFailures),
        }
    }
}

fn invalid_wiki_preferences() -> GitError {
    GitError::Localized(crate::ui_i18n::LocalizedMessage::new(WIKI_AI_INVALID, &[]))
}

fn decode_wiki_ai_preferences(raw: &str) -> Result<WikiAiPreferences> {
    // serde 的解析诊断可能包含用户文本，不写入日志或回显到通知。
    #[derive(Deserialize)]
    struct Header { version: u32 }
    let header: Header = serde_json::from_str(raw).map_err(|_| invalid_wiki_preferences())?;
    if header.version != WIKI_AI_VERSION {
        return Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(WIKI_AI_UNSUPPORTED, &[])));
    }
    let overrides: WikiAiOverrides = serde_json::from_str(raw).map_err(|_| invalid_wiki_preferences())?;
    let mut prefs = WikiAiPreferences { split: overrides.split, prompts: overrides.prompts, ..Default::default() };
    for (group, values) in [(WikiBudgetGroup::Page, overrides.page), (WikiBudgetGroup::Symbol, overrides.symbol)] {
        for (kind, value) in values { WikiLimit::Tool(group, kind).set(&mut prefs, value); }
    }
    if let Some(value) = overrides.outline_retries { prefs.outline_retries = value; }
    if let Some(value) = overrides.consecutive_failures { prefs.consecutive_failures = value; }
    if !prefs.is_valid() { return Err(invalid_wiki_preferences()); }
    Ok(prefs)
}

fn storage_error(err: rusqlite::Error) -> GitError {
    GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::LOCAL_SETTINGS_DATABASE_ERROR, &[("err", &format!("{}", err))]))
}

fn get_meta_value_from_conn(conn: &Connection, key: &str) -> Result<Option<String>> {
    conn.query_row(
        "SELECT value FROM schema_meta WHERE key = ?1",
        params![key],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(storage_error)
}

fn set_meta_value_on_conn(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO schema_meta (key, value) VALUES (?1, ?2)",
        params![key, value],
    )
    .map_err(storage_error)?;
    Ok(())
}

fn network_proxy_mode_to_db(mode: NetworkProxyMode) -> &'static str {
    match mode {
        NetworkProxyMode::Disabled => "disabled",
        NetworkProxyMode::System => "system",
        NetworkProxyMode::Custom => "custom",
        NetworkProxyMode::Unavailable => unreachable!("未加载的代理配置不能通过校验"),
    }
}

fn network_proxy_mode_from_db(value: String) -> Result<NetworkProxyMode> {
    match value.as_str() {
        "disabled" => Ok(NetworkProxyMode::Disabled),
        "system" => Ok(NetworkProxyMode::System),
        "custom" => Ok(NetworkProxyMode::Custom),
        _ => Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::UNKNOWN_PROXY_MODE, &[("value", &format!("{}", value))]))),
    }
}

fn theme_mode_to_db(mode: ThemeMode) -> &'static str {
    match mode {
        ThemeMode::System => "system",
        ThemeMode::Light => "light",
        ThemeMode::Dark => "dark",
    }
}

fn theme_mode_from_db(value: String) -> Result<ThemeMode> {
    match value.as_str() {
        "system" => Ok(ThemeMode::System),
        "light" => Ok(ThemeMode::Light),
        "dark" => Ok(ThemeMode::Dark),
        _ => Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::UNKNOWN_THEME_MODE, &[("value", &format!("{}", value))]))),
    }
}

fn diff_encoding_choice_to_db(choice: DiffEncodingChoice) -> &'static str {
    match choice {
        DiffEncodingChoice::Auto => "auto",
        DiffEncodingChoice::Utf8 => "utf8",
        DiffEncodingChoice::Gb18030 => "gb18030",
        DiffEncodingChoice::Big5 => "big5",
    }
}

fn diff_encoding_choice_from_db(value: &str) -> Result<DiffEncodingChoice> {
    match value {
        "auto" => Ok(DiffEncodingChoice::Auto),
        "utf8" => Ok(DiffEncodingChoice::Utf8),
        "gb18030" => Ok(DiffEncodingChoice::Gb18030),
        "big5" => Ok(DiffEncodingChoice::Big5),
        _ => Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::UNKNOWN_DIFF_ENCODING_PREFERENCE, &[("value", &format!("{}", value))]))),
    }
}

fn remote_credential_policy_to_db(policy: &RemoteCredentialPolicy) -> (&'static str, Option<&str>) {
    match policy {
        RemoteCredentialPolicy::AutoMatch => ("auto", None),
        RemoteCredentialPolicy::NoCredential => ("none", None),
        RemoteCredentialPolicy::Record(id) => ("record", Some(id.as_str())),
    }
}

fn remote_credential_policy_from_db(
    kind: String,
    credential_record_id: Option<String>,
) -> Result<RemoteCredentialPolicy> {
    match kind.as_str() {
        "auto" => Ok(RemoteCredentialPolicy::AutoMatch),
        "none" => Ok(RemoteCredentialPolicy::NoCredential),
        "record" => credential_record_id
            .map(RemoteCredentialPolicy::Record)
            .ok_or_else(|| GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::THE_REMOTE_CREDENTIAL_BINDING_IS_MISSING_A_RECORD_ID, &[]))),
        _ => Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::UNKNOWN_REMOTE_CREDENTIAL_POLICY, &[("kind", &format!("{}", kind))]))),
    }
}

fn credential_scope_to_db(scope: CredentialScope) -> &'static str {
    match scope {
        CredentialScope::RemoteUrl => "remote_url",
        CredentialScope::Host => "host",
    }
}

fn credential_scope_from_db(value: String) -> Result<CredentialScope> {
    match value.as_str() {
        "remote_url" => Ok(CredentialScope::RemoteUrl),
        "host" => Ok(CredentialScope::Host),
        _ => Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::UNKNOWN_CREDENTIAL_SCOPE, &[("value", &format!("{}", value))]))),
    }
}

fn stored_credential_kind_to_db(kind: StoredCredentialKind) -> &'static str {
    match kind {
        StoredCredentialKind::HttpsUserPass => "https_user_pass",
        StoredCredentialKind::SshKey => "ssh_key",
    }
}

fn stored_credential_kind_from_db(value: String) -> Result<StoredCredentialKind> {
    match value.as_str() {
        "https_user_pass" => Ok(StoredCredentialKind::HttpsUserPass),
        "ssh_key" => Ok(StoredCredentialKind::SshKey),
        _ => Err(GitError::Localized(crate::ui_i18n::LocalizedMessage::new(domain_ui_resources::UNKNOWN_CREDENTIAL_TYPE, &[("value", &format!("{}", value))]))),
    }
}

#[derive(Debug)]
struct StorageConversionError(String);

impl std::fmt::Display for StorageConversionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for StorageConversionError {}

#[cfg(test)]
#[path = "tests/storage.rs"]
mod tests;
