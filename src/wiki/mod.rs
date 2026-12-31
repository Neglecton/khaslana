//! Code Wiki 领域层（不含 GPUI 依赖）。
//!
//! 职责边界：
//! - `store`：独立 SQLite（`<数据目录>/code-wiki/<repo_key>/wiki.db`）、防哈希碰撞校验、进程锁与崩溃自愈；
//! - `cluster`：基于提交快照索引的 0 Token 确定性图谱聚类与纯目录降级；
//! - `symbol_lens`：0 Token 类/方法聚焦视图（Symbol Wiki Lens）、文件符号树与全维本地分组搜索；
//! - `citations`：内部 URI 百分号编解码、敏感文件拒读、`browse_file_content` 同口径行号校验与原文区间降级；
//! - `staleness`：基于 `base_commit_oid..HEAD` Diff Hunk 重叠与 base 快照 1 跳调用的精准标脏。

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::types::GitError;
use crate::ui_i18n::{LocalizedMessage, UiMessage};

pub mod access;
pub mod agent;
pub mod catalog;
pub mod planning;
pub mod preferences;
pub mod project_tree;
pub mod citations;
pub mod cluster;
pub mod downstream;
pub mod diagnostics;
pub mod export;
pub mod prompt;
pub mod staleness;
pub mod store;
pub mod symbol_lens;
pub mod workspace;

/// Wiki 页面提示词契约版本号；后续提示词结构调整时递增。
pub const WIKI_PROMPT_VERSION: u32 = 6;
/// 从此版本起，总览的独立源码链接已经在生成时还原。章节提示词升级不改变旧总览的兼容边界。
pub const WIKI_OVERVIEW_SOURCE_LINKS_VERSION: u32 = 5;

/// 页面种类（MVP 仅保留总览与模块两类）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiPageKind {
    Overview,
    Module,
}

impl WikiPageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Module => "module",
        }
    }

    pub fn from_str_lossy(value: &str) -> Self {
        match value {
            "overview" => Self::Overview,
            _ => Self::Module,
        }
    }
}

/// 页面生成状态（仅表达生成生命周期，不混入相对 HEAD 的过期派生状态）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiPageStatus {
    Pending,
    Generating,
    Ready,
    Failed,
}

impl WikiPageStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Generating => "generating",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }

    pub fn from_str_lossy(value: &str) -> Self {
        match value {
            "generating" => Self::Generating,
            "ready" => Self::Ready,
            "failed" => Self::Failed,
            _ => Self::Pending,
        }
    }
}

/// 页面依赖倒排表的依赖种类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiDepKind {
    OwnedFile,
    CitedFile,
    CitedSymbol,
}

impl WikiDepKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OwnedFile => "owned_file",
            Self::CitedFile => "cited_file",
            Self::CitedSymbol => "cited_symbol",
        }
    }

    pub fn from_str_lossy(value: &str) -> Self {
        match value {
            "cited_file" => Self::CitedFile,
            "cited_symbol" => Self::CitedSymbol,
            _ => Self::OwnedFile,
        }
    }
}

/// 仓库级活跃 Wiki 状态记录（单行表 `wiki_state`）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiStateRecord {
    pub repo_path: String,
    pub branch_name: String,
    pub outline_commit_oid: String,
    /// 全站锁定输出语言（如 `zh-CN` / `en`），后续单页与符号解读均沿用此语言。
    pub language: String,
    /// 是否已完成首次外发源码轻确认。
    /// 仅兼容旧版数据库，当前任务不以此字段决定是否执行。
    pub ai_authorized: bool,
    pub model: String,
    pub glossary_summary: String,
    pub cluster_json: String,
    pub outline_json: String,
    pub updated_at_millis: u64,
}

/// 单个 Wiki 模块/总览页面记录（`wiki_pages`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiPageRecord {
    pub slug: String,
    pub parent_slug: Option<String>,
    pub order_index: usize,
    pub title: String,
    pub kind: WikiPageKind,
    pub summary: String,
    pub cluster_ids: Vec<String>,
    pub owned_files: Vec<String>,
    pub focus_symbols: Vec<String>,
    pub status: WikiPageStatus,
    pub base_commit_oid: String,
    pub language: String,
    pub model: String,
    pub prompt_version: u32,
    pub markdown: String,
    pub verified_citations: Vec<VerifiedCitation>,
    pub invalid_citations: Vec<InvalidCitation>,
    pub error_message: String,
    pub generated_at_millis: u64,
    pub updated_at_millis: u64,
}

/// 页面与源码/符号的依赖项（`wiki_page_deps`）。
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WikiPageDep {
    pub page_slug: String,
    pub dep_kind: WikiDepKind,
    /// `OwnedFile` / `CitedFile` 存相对路径；`CitedSymbol` 存 `qualified_name`。
    pub dep_key: String,
    /// 定义所在相对路径（`CitedSymbol` 填定义文件，文件类与 `dep_key` 一致）。
    pub file_path: String,
    /// 1-based 起始行，0 表示整文件级依赖。
    pub start_line: u32,
    /// 1-based 结束行，0 表示整文件级依赖。
    pub end_line: u32,
    pub blob_oid: String,
}

/// 单符号 AI 深度解读缓存记录（`wiki_symbol_notes`）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WikiSymbolNoteRecord {
    pub qualified_name: String,
    pub symbol_name: String,
    pub symbol_kind: String,
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub blob_oid: String,
    pub module_slug: String,
    pub base_commit_oid: String,
    pub language: String,
    pub model: String,
    pub prompt_version: u32,
    pub status: WikiPageStatus,
    pub markdown: String,
    pub verified_citations: Vec<VerifiedCitation>,
    pub invalid_citations: Vec<InvalidCitation>,
    pub error_message: String,
    pub generated_at_millis: u64,
    pub updated_at_millis: u64,
}

/// 通过机器校验的源码或符号引文，用于渲染页尾源码证据与一键跳转。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedCitation {
    pub kind: CitationKind,
    /// 展示文本（如链接文字或符号短名）。
    pub label: String,
    /// 规范化后的内部 URI（`klado-src://...` 或 `klado-sym://...`）。
    pub uri: String,
    /// 目标源码相对路径。
    pub file_path: String,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    /// 仅 `CitationKind::Symbol` 填充规范化限定名。
    pub qualified_name: Option<String>,
}

/// 校验失败并已在正文中降级为纯文本的无效引文记录（便于诊断排查）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvalidCitation {
    pub raw_uri: String,
    pub label: String,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CitationKind {
    Source,
    Symbol,
    WikiPage,
}

/// 单个页面相对当前 HEAD 的精准过期派生状态。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "level", rename_all = "snake_case")]
pub enum PageStaleness {
    #[default]
    Fresh,
    /// 仅 `owned_file` 发生小幅改动且未命中正文引文行区间（默认不进「仅看过期」筛选）。
    Touched { files: Vec<String> },
    /// 引文行区间/符号定义命中 diff hunk，或 `owned_file` 增删/重命名/大幅改动。
    Direct { files: Vec<String> },
    /// 未直接命中，但经页面自身 base 快照的 1 跳调用影响命中正文引用符号。
    Indirect { symbols: Vec<String> },
    /// 页面基准提交已因 rebase / gc / 浅克隆不可达，需完全重写。
    BaseUnavailable { commit_oid: String },
}

impl PageStaleness {
    /// 是否属于「仅看过期」默认筛选范围（排除 `Fresh` 与弱波及 `Touched`）。
    pub fn is_actionable_stale(&self) -> bool {
        matches!(
            self,
            Self::Direct { .. } | Self::Indirect { .. } | Self::BaseUnavailable { .. }
        )
    }
}

/// 切分支保护信息：当前分支与 Wiki 记录分支不一致时用于顶栏提示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchMismatchInfo {
    pub wiki_branch: String,
    pub wiki_commit_oid: String,
    pub current_branch: String,
    pub current_commit_oid: String,
    pub changed_files: usize,
}

/// 仓库级目录结构漂移提示。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineDriftInfo {
    pub added_code_files: usize,
    pub removed_code_files: usize,
    pub new_top_dirs: Vec<String>,
}

/// 仓库完整过期检测报告。
#[derive(Clone, Debug, Default)]
pub struct RepoStalenessReport {
    pub head_commit_oid: String,
    pub current_branch: String,
    pub paused_for_git_op: bool,
    pub branch_mismatch: Option<BranchMismatchInfo>,
    pub outline_drift: Option<OutlineDriftInfo>,
    pub pages: std::collections::HashMap<String, PageStaleness>,
}

/// 阶段 1 聚类模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClusterMode {
    #[default]
    CodeGraph,
    DirectoryFallback,
}

/// 跨模块依赖边汇总（源自真实 `IMPORTS` / `CALLS` 边）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleDepEdge {
    pub target_cluster_id: String,
    pub edge_count: usize,
    pub sample_symbols: Vec<String>,
}

/// 单个候选模块画像。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleCluster {
    pub id: String,
    pub suggested_name: String,
    pub root_prefixes: Vec<String>,
    pub file_count: usize,
    pub test_file_count: usize,
    pub symbol_count: usize,
    pub top_files: Vec<String>,
    pub all_files: Vec<String>,
    pub entry_symbols: Vec<String>,
    pub hub_symbols: Vec<String>,
    pub key_types: Vec<String>,
    /// 核心符号（入口/枢纽/关键类型）的精确定义位置映射：`qualified_name -> "path:Lstart-Lend"`。
    /// 使用 `#[serde(default)]` 保证兼容旧版持久化的 `cluster_json`。
    #[serde(default)]
    pub symbol_locations: BTreeMap<String, String>,
    pub outbound_deps: Vec<ModuleDepEdge>,
    pub inbound_deps: Vec<ModuleDepEdge>,
    pub coverage_note: String,
}

/// 整个仓库的阶段 1 聚类骨架图谱（0 Token 产出）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoClusterGraph {
    pub commit_oid: String,
    pub mode: ClusterMode,
    pub total_files: usize,
    pub total_symbols: usize,
    pub indexed_languages: Vec<(String, usize)>,
    pub coverage_summary: String,
    pub clusters: Vec<ModuleCluster>,
}

/// 规范化仓库路径文本：统一使用正斜杠、去除末尾斜杠，Windows 下小写折叠，
/// 用于打开 `wiki.db` 时防 32 位 `repo_key` 哈希碰撞校验。
pub fn normalize_repo_path_key(path: &Path) -> String {
    let text = path
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    #[cfg(windows)]
    {
        text.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        text
    }
}

/// 敏感文件拒读硬守卫（不依赖 `.gitignore`）。
///
/// 在工具读取、顶层元信息收集与引文校验三处统一复用，阻止密钥、环境变量和凭据文件
/// 被发送给外部大模型或变成可点击引文。
pub fn is_sensitive_path(rel_path: &str) -> bool {
    let normalized = rel_path.replace('\\', "/").to_lowercase();
    let file_name = normalized.rsplit('/').next().unwrap_or(normalized.as_str());

    // 显式放行示例模板文件，其余 `.env` 与 `.env.*` 一律拒读。
    if file_name == ".env" || file_name.starts_with(".env.") {
        return !matches!(
            file_name,
            ".env.example" | ".env.sample" | ".env.template" | ".env.dist"
        );
    }

    // 常见私钥、证书与密码库后缀。
    if [
        ".pem",
        ".key",
        ".p12",
        ".pfx",
        ".jks",
        ".keystore",
        ".kdbx",
        ".ppk",
    ]
    .iter()
    .any(|ext| file_name.ends_with(ext))
    {
        return true;
    }

    // OpenSSH 私钥文件名（放行 `.pub` 公钥）。
    if !file_name.ends_with(".pub")
        && (file_name == "id_rsa"
            || file_name.starts_with("id_rsa.")
            || file_name == "id_ed25519"
            || file_name.starts_with("id_ed25519.")
            || file_name == "id_ecdsa"
            || file_name.starts_with("id_ecdsa.")
            || file_name == "id_dsa")
    {
        return true;
    }

    // 常见工具凭据配置文件。
    if matches!(
        file_name,
        ".npmrc" | ".pypirc" | ".netrc" | "_netrc" | ".git-credentials" | ".htpasswd"
    ) {
        return true;
    }

    // 含 credentials / secret / service-account 特征的敏感文件名（排除源码文件如 credentials.rs）。
    let is_code_source = [
        ".rs", ".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".java", ".kt", ".cs", ".c", ".cpp",
        ".h", ".hpp", ".php", ".md",
    ]
    .iter()
    .any(|ext| file_name.ends_with(ext));
    if !is_code_source
        && (file_name.contains("credentials")
            || file_name.contains("secret")
            || (file_name.contains("service-account") && file_name.ends_with(".json"))
            || (file_name.contains("service_account") && file_name.ends_with(".json")))
    {
        return true;
    }

    false
}

/// 判断路径是否属于测试文件（聚类时排除对生产代码入口/枢纽权重的干扰）。
pub fn is_test_path(rel_path: &str) -> bool {
    let normalized = rel_path.replace('\\', "/").to_lowercase();
    let segments: Vec<&str> = normalized.split('/').collect();
    if segments.iter().any(|seg| {
        matches!(
            *seg,
            "tests" | "test" | "__tests__" | "spec" | "specs" | "fixtures" | "testdata"
        )
    }) {
        return true;
    }
    let file_name = segments.last().copied().unwrap_or("");
    file_name.starts_with("test_")
        || file_name.contains("_test.")
        || file_name.contains(".test.")
        || file_name.contains(".spec.")
        || file_name.ends_with("tests.cs")
        || file_name.ends_with("test.java")
        || file_name.ends_with("test.kt")
}

/// 判断路径是否属于第三方依赖或自动生成代码（聚类时降权或跳过）。
///
/// 区分绝对第三方/生成目录（如 `vendor/`、`node_modules/`）与易和业务模块重名的构建目录
/// （如 `target/`、`build/`、`dist/`、`gen/`）：位于 `src/`、`lib/`、`pkg/`、`internal/`
/// 等源码根之后的重名业务子目录（如 `src/target/`、`crates/foo/src/build/`）不被误杀。
pub fn is_vendor_or_generated_path(rel_path: &str) -> bool {
    let normalized = rel_path.replace('\\', "/").to_lowercase();
    let segments: Vec<&str> = normalized
        .split('/')
        .filter(|seg| !seg.is_empty())
        .collect();
    let mut inside_source_root = false;
    for seg in &segments {
        if matches!(
            *seg,
            "vendor"
                | "third_party"
                | "3rdparty"
                | "generated"
                | "node_modules"
                | "migrations"
                | "__pycache__"
        ) {
            return true;
        }
        if !inside_source_root && matches!(*seg, "dist" | "build" | "target" | "gen") {
            return true;
        }
        if matches!(
            *seg,
            "src" | "lib" | "app" | "pkg" | "internal" | "cmd" | "core"
        ) {
            inside_source_root = true;
        }
    }
    let file_name = segments.last().copied().unwrap_or("");
    file_name.contains(".pb.")
        || file_name.contains(".generated.")
        || file_name.contains(".gen.")
        || file_name.ends_with(".min.js")
        || file_name.ends_with(".min.css")
}

/// 构造本地化领域错误辅助函数。
pub(crate) fn wiki_error(message: UiMessage, args: &[(&str, &str)]) -> GitError {
    GitError::Localized(LocalizedMessage::new(message, args))
}

/// 当前 Unix 毫秒时间戳。
pub fn now_unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
#[path = "../tests/wiki/mod.rs"]
mod tests;
