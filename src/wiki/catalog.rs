//! 正式目录与页面生成规格。仅在兼容现有 UI 和生成器的边界上使用 slug。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::{WikiPageKind, WikiPageRecord, wiki_error};
use crate::types::{GitError, Result};
use crate::ui_i18n::UiMessage;

mod navigation;

pub(super) const MODULE_GUIDE: UiMessage = UiMessage::new(
    "domain.wiki.module_guide", "模块导航", "Module guide",
);
pub(super) const GUIDE_CHAPTER: UiMessage = UiMessage::new(
    "domain.wiki.guide_chapter", "章节", "Chapter",
);
pub(super) const GUIDE_CONTENT: UiMessage = UiMessage::new(
    "domain.wiki.guide_content", "主要内容", "What you'll find",
);

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CatalogNode {
    pub id: String,
    pub parent: Option<String>,
    pub title: String,
    pub slug: Option<String>,
}

/// 当前目录中的章节关系。只携带永久 slug 和节点展示名，不携带正文或生成规格。
#[derive(Clone, Debug, Default)]
pub struct ChapterContext {
    pub is_parent: bool,
    pub parent: Option<(String, String)>,
    pub children: Vec<(String, String)>,
    pub siblings: Vec<(String, String)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PageSpec {
    pub template: String,
    pub roots: Vec<String>,
    pub evidence: Vec<String>,
    pub title: String,
    pub summary: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WikiCatalog {
    pub revision: u64,
    pub nodes: Vec<CatalogNode>,
    pub strategy: String,
    pub config_json: String,
    pub planned_commit_oid: String,
    pub specs: BTreeMap<String, PageSpec>,
    pub page_ids: BTreeMap<String, String>,
    pub changed_specs: BTreeSet<String>,
    /// 预览从同一读事务带走版本，防止期间正文被替换或清库后重用目录序号。
    pub data_version: u64,
    pub spec_revisions: BTreeMap<String, u64>,
    pub generated_spec_revisions: BTreeMap<String, u64>,
    pub content_versions: BTreeMap<String, u64>,
    pub generated_roots: BTreeMap<String, Vec<String>>,
    pub review_required: BTreeSet<String>,
    /// 迁移时无法沿用父节点的旧页面。保留到下一次正式应用。
    pub repaired_nodes: BTreeSet<String>,
}

pub(super) const UNKNOWN_VERSION: UiMessage = UiMessage::new(
    "domain.wiki.unsupported_database",
    "此 Wiki 数据库需要更新版本的 Klado。原数据已保留。",
    "This Wiki database requires a newer version of Klado. Its data has been preserved.",
);
pub(super) const INVALID_CATALOG: UiMessage = UiMessage::new(
    "domain.wiki.invalid_catalog",
    "Wiki 目录的层级、页面身份或生成规格无效，请重新预览。",
    "The Wiki hierarchy, page identity, or generation requirements are invalid. Preview again.",
);
pub(super) const INVALID_SCOPE: UiMessage = UiMessage::new(
    "domain.wiki.incompatible_scope",
    "Wiki 页面或证据超出允许范围，请调整范围或新建独立文档。",
    "The Wiki page or evidence falls outside the allowed scope. Adjust the scope or create a separate document.",
);
pub(super) const INVALID_EVIDENCE: UiMessage = UiMessage::new(
    "domain.wiki.invalid_evidence",
    "无法核实 Wiki 正文或来源证据，请重新生成。",
    "The Wiki content or its evidence could not be verified. Generate the page again.",
);

pub(super) fn invalid_catalog() -> GitError {
    wiki_error(INVALID_CATALOG, &[])
}

pub(super) fn invalid_scope() -> GitError {
    wiki_error(INVALID_SCOPE, &[])
}

pub(super) fn invalid_evidence() -> GitError {
    wiki_error(INVALID_EVIDENCE, &[])
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Scope {
    restrict: bool,
    roots: Vec<String>,
}

/// 空列表表示全仓。显式限制却没有合法根时必须报错，不能意外解除限制。
pub(super) fn configured_roots(json: &str) -> Result<Vec<String>> {
    if json.is_empty() {
        return Ok(Vec::new());
    }
    let mut scope: Scope = serde_json::from_str(json).map_err(|_| invalid_scope())?;
    if scope.restrict && scope.roots.is_empty() {
        return Err(invalid_scope());
    }
    normalize_roots(&mut scope.roots)?;
    Ok(if scope.restrict { scope.roots } else { Vec::new() })
}

pub(super) fn safe_path(path: &str) -> bool {
    !path.contains(['`', '<', '>', '"', '?', '*', '|']) && super::access::safe_path(path)
}

pub(super) fn includes(roots: &[String], path: &str) -> bool {
    roots.is_empty() || roots.iter().any(|root| {
        path == root || path.strip_prefix(root).is_some_and(|tail| tail.starts_with('/'))
    })
}

pub(super) fn covers(roots: &[String], other: &[String]) -> bool {
    roots.is_empty() || (!other.is_empty() && other.iter().all(|path| includes(roots, path)))
}

fn normalize_roots(roots: &mut Vec<String>) -> Result<()> {
    for root in roots.iter_mut() {
        root.truncate(root.trim_end_matches('/').len());
        if !safe_path(root) {
            return Err(invalid_scope());
        }
    }
    roots.sort();
    roots.dedup();
    Ok(())
}

impl PageSpec {
    pub(super) fn legacy(page: &WikiPageRecord) -> Self {
        Self {
            template: if page.kind == WikiPageKind::Overview { "overview" } else { "architecture" }.into(),
            title: page.title.clone(),
            summary: page.summary.clone(),
            ..Default::default()
        }
    }

    pub(super) fn normalize(&mut self, roots: &[String]) -> Result<()> {
        if !matches!(self.template.as_str(), "overview" | "screen" | "feature" | "api" | "domain"
            | "workflow" | "architecture" | "file" | "symbol" | "module") || self.title.trim().is_empty()
        {
            return Err(invalid_catalog());
        }
        normalize_roots(&mut self.roots)?;
        if self.roots.is_empty() {
            self.roots = roots.to_vec();
        }
        if !covers(roots, &self.roots) || self.evidence.iter().any(|p| !safe_path(p) || !includes(&self.roots, p)) {
            return Err(invalid_scope());
        }
        self.evidence.sort();
        self.evidence.dedup();
        Ok(())
    }
}

impl WikiCatalog {
    /// 只遍历已应用树；未挂载页仍可通过 page_ids、历史链接和搜索解析。
    pub fn unlisted_slugs(&self) -> BTreeSet<String> {
        let mounted: HashSet<_> = self.nodes.iter().filter_map(|node| node.slug.as_ref()).collect();
        self.page_ids.keys().filter(|s| !mounted.contains(*s)).cloned().collect()
    }

    /// 使用显式栈，旧库中损坏或过深的父链不会递归耗尽栈。同级顺序来自节点数组。
    pub fn depth_first(&self) -> Result<Vec<(usize, &CatalogNode)>> {
        let mut children: HashMap<Option<&str>, Vec<&CatalogNode>> = HashMap::new();
        let mut ids = HashSet::new();
        let mut mounted = HashSet::new();
        for node in &self.nodes {
            if node.id.trim().is_empty() || !ids.insert(&node.id) || node.title.trim().is_empty()
                || node.slug.as_ref().is_some_and(|s| s.is_empty() || !mounted.insert(s))
            {
                return Err(invalid_catalog());
            }
            children.entry(node.parent.as_deref()).or_default().push(node);
        }
        let mut ordered = Vec::with_capacity(self.nodes.len());
        let mut stack: Vec<_> = children.remove(&None).unwrap_or_default().into_iter().rev()
            .map(|node| (0, node)).collect();
        while let Some((depth, node)) = stack.pop() {
            ordered.push((depth, node));
            if let Some(items) = children.remove(&Some(node.id.as_str())) {
                stack.extend(items.into_iter().rev().map(|item| (depth + 1, item)));
            } else if node.slug.is_none() {
                return Err(invalid_catalog());
            }
        }
        if ordered.len() != self.nodes.len() {
            return Err(invalid_catalog());
        }
        Ok(ordered)
    }

    pub(super) fn from_legacy(pages: &[WikiPageRecord], commit: &str) -> Self {
        let mut nodes: Vec<_> = pages.iter().map(|page| CatalogNode {
            id: format!("legacy-{}", page.slug),
            parent: page.parent_slug.as_ref().map(|p| format!("legacy-{p}")),
            title: if page.title.trim().is_empty() { page.slug.clone() } else { page.title.clone() },
            slug: Some(page.slug.clone()),
        }).collect();
        let indices: HashMap<_, _> = nodes.iter().enumerate().map(|(i, n)| (n.id.clone(), i)).collect();
        let mut repaired_nodes = BTreeSet::new();
        let mut done = HashSet::new();
        for index in 0..nodes.len() {
            let mut chain = Vec::new();
            let mut seen = HashMap::new();
            let mut cursor = index;
            while !done.contains(&cursor) {
                if let Some(start) = seen.insert(cursor, chain.len()) {
                    for &item in &chain[start..] {
                        let node: &mut CatalogNode = &mut nodes[item];
                        node.parent = None;
                        repaired_nodes.insert(node.id.clone());
                    }
                    break;
                }
                chain.push(cursor);
                let Some(parent) = &nodes[cursor].parent else { break };
                let Some(&next) = indices.get(parent) else {
                    nodes[cursor].parent = None;
                    repaired_nodes.insert(nodes[cursor].id.clone());
                    break;
                };
                cursor = next;
            }
            done.extend(chain);
        }
        Self {
            nodes,
            planned_commit_oid: commit.into(),
            repaired_nodes,
            strategy: "architecture".into(),
            config_json: "{}".into(),
            ..Default::default()
        }
    }
}
