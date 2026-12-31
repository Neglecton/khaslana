//! 目录规划只生成内存草案。宿主绑定提交、证据和旧页身份，全部通过后才交给调用方确认。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::GitService;
use crate::ai::agent_loop::WikiLoop;
use crate::ai::client::{AgentChatMessage, ChatClient};
use crate::language::{Language, TaskLanguages};
use crate::types::{GitError, Result, domain_ui_resources};
use crate::ui_i18n::{UiMessage, encode, text_in};

use super::access::WikiAccessPolicy;
use super::agent::{WikiGenerationOptions, WikiPlanActivity};
use super::catalog::{CatalogNode, PageSpec, WikiCatalog};
use super::workspace::WikiHead;
use super::{RepoClusterGraph, WikiPageDep, WikiPageKind, WikiPageRecord, WikiPageStatus, wiki_error};

mod contract;
mod evidence;
mod messages;
mod preview;
mod prompt;
mod session;
mod split;

pub use split::{SplitEvidence, SplitProposal, plan_chapter_split, split_capacity};

pub use prompt::outline_contract;
use evidence::Evidence;
use session::Session;
use messages as msg;

pub const STRATEGIES: [&str; 6] = ["menu", "domain", "architecture", "api", "workflow", "custom"];
pub const MAX_DEPTH: usize = 8;
const MAX_NODES: usize = 512;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct PlanConfig {
    pub strategy: String,
    pub instructions: String,
    pub roots: Vec<String>,
    pub restrict: bool,
    pub depth: usize,
    pub show_overview: bool,
    pub include_common: bool,
    pub include_tests: bool,
    pub include_ops: bool,
}

impl Default for PlanConfig {
    fn default() -> Self {
        Self {
            strategy: "auto".into(), instructions: String::new(), roots: Vec::new(),
            restrict: false, depth: 4, show_overview: true, include_common: true,
            include_tests: false, include_ops: false,
        }
    }
}

impl PlanConfig {
    /// 可在本地保存前调用。路径存在性还需在后台按目标提交检查。
    pub fn validate(&self) -> Result<()> {
        if (self.strategy != "auto" && !STRATEGIES.contains(&self.strategy.as_str()))
            || (self.strategy == "custom" && self.instructions.trim().is_empty())
        {
            return Err(error(msg::STRATEGY));
        }
        if !(1..=MAX_DEPTH).contains(&self.depth) {
            return Err(error(msg::DEPTH));
        }
        if self.restrict && self.roots.is_empty() {
            return Err(error(msg::EMPTY));
        }
        if self.roots.iter().any(|root| !evidence::safe_path(root)) {
            return Err(error(msg::SCOPE));
        }
        Ok(())
    }

    pub fn validate_for_commit(&self, repo_path: &Path, commit: &str, policy: &WikiAccessPolicy) -> Result<()> {
        self.validate()?;
        let repo = GitService::open_repository(repo_path)?;
        evidence::validate_scope(&repo, commit, self, policy, &AtomicBool::new(false))
    }

    fn contains(&self, path: &str) -> bool {
        !self.restrict || self.roots.iter().any(|root| evidence::under(path, root))
    }
}

#[derive(Clone, Debug, Default)]
pub struct PlanDiff {
    /// 以下均为永久别名。移动和改名是保留文档的子集。
    pub added: Vec<String>,
    pub retained: Vec<String>,
    pub moved: Vec<String>,
    pub renamed: Vec<String>,
    pub removed: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct PlanPreview {
    /// 仅局部拆分有值。它与正式目录和新增页面一起绑定到预览指纹。
    pub split_slug: Option<String>,
    pub catalog: WikiCatalog,
    pub new_pages: Vec<WikiPageRecord>,
    pub initial_deps: Vec<WikiPageDep>,
    /// 界面在显示时按当前语言 resolve。
    pub summary: String,
    pub warnings: Vec<String>,
    pub plan_id: String,
    pub evidence_count: usize,
    pub reason: String,
    pub diff: PlanDiff,
    pub unconfirmed: Vec<String>,
    /// 仅保存提议，显式选中前不改 catalog 中的规格。
    pub spec_changes: BTreeMap<String, PageSpec>,
    pub source: PlanSource,
}

#[derive(Clone, Debug, Default)]
pub struct PlanSource {
    repo: String,
    head: WikiHead,
    config: PlanConfig,
    previous: WikiCatalog,
    pages: BTreeMap<String, [u8; 32]>,
    evidence: BTreeMap<String, String>,
    seal: [u8; 32],
}

fn error(message: UiMessage) -> GitError {
    wiki_error(message, &[])
}

fn checkpoint(policy: &WikiAccessPolicy, cancelled: &AtomicBool) -> Result<()> {
    if cancelled.load(Ordering::Acquire) {
        return Err(error(domain_ui_resources::WIKI_CANCELLED));
    }
    policy.check().map_err(|_| error(msg::REVOKED))
}

/// 生成端可复用同一份模板白名单与写作重点。单符号仍走符号聚焦页。
pub fn template_focus(template: &str, language: Language) -> Option<&'static str> {
    let (zh, en) = match template {
        "overview" => return Some(text_in(language, msg::OVERVIEW_FOCUS)),
        "screen" | "feature" => ("核实操作入口、触发条件、权限、界面与服务调用、状态变化和异常。", "Verify entry points, triggers, permissions, UI and service calls, state changes and errors."),
        "api" => ("核实路由、参数、校验、响应、服务调用和持久化。", "Verify routes, parameters, validation, responses, service calls and persistence."),
        "domain" | "workflow" => ("核实业务实体、边界、状态迁移、分支和失败处理。", "Verify entities, boundaries, transitions, branches and failure handling."),
        "architecture" => ("说明模块职责、依赖、公共能力、扩展点和设计约束。", "Cover module responsibilities, dependencies, shared capabilities, extension points and constraints."),
        "file" => ("说明文件职责和核心定义。", "Explain file responsibilities and key definitions."),
        _ => return None,
    };
    Some(match language { Language::ZhCn => zh, Language::En => en })
}

/// 不开启事务，不写仓库。调用方持有本次提交快照守卫，应用时另行复核目标版本和写锁。
#[allow(clippy::too_many_arguments)]
pub fn plan_catalog(
    repo_path: &Path,
    commit: &str,
    snapshot_db: Option<&Path>,
    graph: &RepoClusterGraph,
    previous: &WikiCatalog,
    pages: &[WikiPageRecord],
    config: &PlanConfig,
    client: &ChatClient,
    languages: TaskLanguages,
    options: &WikiGenerationOptions,
    cancelled: &AtomicBool,
) -> Result<Option<PlanPreview>> {
    let mut options = options.clone();
    if config.restrict { options.policy = options.policy.narrowed(&config.roots); }
    let session = Session { repo_path, config, split: None, runtime: WikiLoop { options: &options, client, languages, cancelled } };
    let result = session.run(commit, snapshot_db, graph, previous, pages);
    if cancelled.load(Ordering::Acquire) { Ok(None) } else { result.map(Some) }
}

#[cfg(test)]
#[path = "../tests/wiki/planning.rs"]
mod tests;
