//! 草案只追加全新的 Pending 页面。旧页改名或移动只改变目录节点。
use super::*;
use crate::wiki::{normalize_repo_path_key, now_unix_millis};

pub(super) fn digest(value: &impl Serialize) -> Result<[u8; 32]> {
    let data = serde_json::to_vec(value).map_err(|_| error(msg::VERSION))?;
    Ok(Sha256::digest(data).into())
}

pub(super) fn new_plan_id() -> Result<String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| error(msg::SOURCE))?;
    Ok(format!("{:032x}", u128::from_be_bytes(random)))
}

/// 规划候选只进规格。正式依赖、正文、引文和基准由生成成功的事务一起发布。
pub(super) fn pending_page(slug: &str, spec: &PageSpec, order_index: usize, language: &str) -> WikiPageRecord {
    WikiPageRecord {
        slug: slug.into(), title: spec.title.clone(), summary: spec.summary.clone(),
        kind: if slug == "overview" { WikiPageKind::Overview } else { WikiPageKind::Module },
        parent_slug: None, order_index, status: WikiPageStatus::Pending, language: language.into(),
        cluster_ids: Vec::new(), owned_files: Vec::new(), focus_symbols: Vec::new(),
        base_commit_oid: String::new(), model: String::new(), prompt_version: super::super::WIKI_PROMPT_VERSION,
        markdown: String::new(), verified_citations: Vec::new(), invalid_citations: Vec::new(),
        error_message: String::new(), generated_at_millis: 0, updated_at_millis: now_unix_millis(),
    }
}

/// 只在用户已提高深度且当前拆分确实用到时同步这个字段，其余已应用的策略不变。
pub(super) fn raise_split_depth(catalog: &mut WikiCatalog, depth: usize, limit: usize) -> Result<()> {
    let mut config: serde_json::Value = if catalog.config_json.is_empty() { json!({}) }
        else { serde_json::from_str(&catalog.config_json).map_err(|_| error(msg::CONFIG))? };
    if !config.is_object() { return Err(error(msg::CONFIG)); }
    if depth > config["depth"].as_u64().unwrap_or(4) as usize {
        if depth > limit { return Err(error(msg::SPLIT_DEPTH)); }
        config["depth"] = json!(depth);
        catalog.config_json = config.to_string();
    }
    Ok(())
}

fn page_versions(pages: &[WikiPageRecord]) -> Result<BTreeMap<String, [u8; 32]>> {
    let mut versions = BTreeMap::new();
    for page in pages {
        if page.slug.is_empty() || (page.kind == WikiPageKind::Overview) != (page.slug == "overview")
            || versions.insert(page.slug.clone(), digest(page)?).is_some()
        { return Err(error(msg::VERSION)); }
    }
    Ok(versions)
}

fn identity(repo_path: &Path) -> Result<String> {
    Ok(normalize_repo_path_key(&repo_path.canonicalize().map_err(|_| error(msg::SOURCE))?))
}

fn locations(catalog: &WikiCatalog) -> Result<BTreeMap<String, (Vec<String>, String)>> {
    let mut names = Vec::new();
    let mut result = BTreeMap::new();
    for (depth, node) in catalog.depth_first()? {
        names.truncate(depth);
        if let Some(slug) = &node.slug {
            result.insert(slug.clone(), (names.clone(), node.title.clone()));
        }
        names.push(node.title.clone());
    }
    Ok(result)
}

fn changes(old: &WikiCatalog, new: &WikiCatalog, added: &[WikiPageRecord]) -> Result<PlanDiff> {
    let before = locations(old)?;
    let after = locations(new)?;
    let mut diff = PlanDiff {
        added: added.iter().map(|page| page.slug.clone()).collect(),
        removed: before.keys().filter(|slug| !after.contains_key(*slug)).cloned().collect(),
        ..Default::default()
    };
    for (slug, (path, title)) in after {
        if !old.page_ids.contains_key(&slug) { continue; }
        diff.retained.push(slug.clone());
        if let Some((previous_path, previous_title)) = before.get(&slug) {
            if previous_path != &path { diff.moved.push(slug.clone()); }
            if previous_title != &title { diff.renamed.push(slug); }
        } else {
            diff.moved.push(slug);
        }
    }
    Ok(diff)
}

impl PlanPreview {
    pub(super) fn begin(
        repo_path: &Path, head: WikiHead, previous: &WikiCatalog, pages: &[WikiPageRecord],
        config: &PlanConfig, language: Language, policy: &WikiAccessPolicy, split_slug: Option<&str>,
    ) -> Result<Self> {
        let versions = page_versions(pages)?;
        let ids: BTreeSet<_> = previous.page_ids.values().collect();
        if !previous.page_ids.keys().eq(versions.keys()) || ids.len() != versions.len()
            || ids.iter().any(|id| id.trim().is_empty())
            || previous.nodes.iter().filter_map(|node| node.slug.as_ref()).any(|s| !versions.contains_key(s))
        { return Err(error(msg::VERSION)); }
        let mut draft = Self {
            plan_id: new_plan_id()?,
            catalog: WikiCatalog {
                planned_commit_oid: head.oid.clone(), nodes: Vec::new(),
                config_json: serde_json::to_string(config).map_err(|_| error(msg::CONFIG))?,
                ..previous.clone()
            },
            source: PlanSource {
                repo: identity(repo_path)?, head, previous: previous.clone(), pages: versions,
                config: config.clone(), ..Default::default()
            },
            ..Default::default()
        };
        if let Some(slug) = split_slug {
            // 只追加子页，保留原有节点顺序、总览可见性、全站策略和规划基线。
            draft.split_slug = Some(slug.to_owned());
            draft.catalog = previous.clone();
            return Ok(draft);
        }
        let title = text_in(language, msg::OVERVIEW).to_owned();
        let old = pages.iter().find(|page| page.kind == WikiPageKind::Overview);
        if old.is_none() {
            let spec = PageSpec {
                template: "overview".into(), title: title.clone(),
                summary: text_in(language, msg::OVERVIEW_FOCUS).into(),
                roots: policy.roots().unwrap_or_default().to_vec(),
                ..Default::default()
            };
            draft.add_page("overview".into(), spec, language)?;
        }
        // 旧总览不在新许可范围内时保留永久链接，不能将旧正文伪装成缩小范围后的总览。
        let compatible = !policy.is_restricted() || old.is_none() || previous.specs.get("overview").is_some_and(|spec| {
            !spec.roots.is_empty() && spec.roots.iter().all(|path| policy.allows(path))
                && spec.evidence.iter().all(|path| policy.allows(path))
                && (old.is_some_and(|page| page.markdown.is_empty()) || previous.generated_roots.get("overview").is_some_and(|roots| {
                    !roots.is_empty() && roots.iter().all(|path| policy.allows(path))
                }))
        });
        if config.show_overview && compatible {
            let existing = previous.nodes.iter().find(|node| node.slug.as_deref() == Some("overview"));
            draft.catalog.nodes.push(CatalogNode {
                id: existing.map(|node| node.id.clone()).unwrap_or_else(|| format!("overview-{}", draft.plan_id)),
                title: existing.map(|node| node.title.clone()).unwrap_or(title), slug: Some("overview".into()),
                ..Default::default()
            });
        }
        Ok(draft)
    }

    fn add_page(&mut self, slug: String, spec: PageSpec, language: Language) -> Result<()> {
        if self.source.pages.contains_key(&slug) || self.catalog.specs.contains_key(&slug) {
            return Err(error(msg::VERSION));
        }
        if matches!(spec.template.as_str(), "screen" | "feature" | "workflow" | "api" | "domain") {
            self.unconfirmed.push(slug.clone());
        }
        let order = self.source.pages.len() + self.new_pages.len();
        self.new_pages.push(pending_page(&slug, &spec, order, language.kit_locale()));
        self.catalog.specs.insert(slug, spec);
        Ok(())
    }

    fn fingerprint(&self) -> Result<[u8; 32]> {
        digest(&(&self.plan_id, &self.split_slug, &self.catalog, &self.evidence_count, &self.reason, &self.new_pages,
            &self.initial_deps, &self.spec_changes, &self.unconfirmed))
    }

    pub(super) fn finish(&mut self, plan: contract::Plan, evidence: Evidence, language: Language) -> Result<()> {
        let parent = if let Some(slug) = &self.split_slug {
            let node = self.catalog.nodes.iter().find(|n| n.slug.as_ref() == Some(slug)).ok_or_else(|| error(msg::VERSION))?;
            Some(node.id.clone())
        } else {
            self.catalog.strategy = plan.strategy;
            None
        };
        self.reason = plan.reason;
        self.spec_changes = plan.changes;
        self.evidence_count = evidence.files.len();
        self.source.evidence = evidence.files;
        for (count, message) in [(plan.skipped, msg::SKIPPED), (plan.lifted, msg::LIFTED)] {
            if count != 0 { self.warnings.push(encode(message, &[("count", &count.to_string())])); }
        }
        let existing: BTreeMap<_, _> = self.source.previous.nodes.iter()
            .filter_map(|node| Some((node.slug.clone()?, node.id.clone()))).collect();
        let mut stack: Vec<_> = plan.nodes.into_iter().rev().map(|node| (node, parent.clone())).collect();
        while let Some((node, parent)) = stack.pop() {
            if !node.expand.is_empty() { return Err(error(msg::INCOMPLETE)); }
            let slug = match node.page {
                Some(contract::Page::New(spec)) => {
                    let slug = format!("page-{}-{}", self.plan_id, self.new_pages.len());
                    self.add_page(slug.clone(), spec, language)?;
                    Some(slug)
                }
                Some(contract::Page::Reuse(slug)) => Some(slug),
                None => None,
            };
            let id = slug.as_ref().and_then(|slug| existing.get(slug)).cloned()
                .unwrap_or_else(|| format!("node-{}-{}", self.plan_id, self.catalog.nodes.len()));
            stack.extend(node.children.into_iter().rev().map(|child| (child, Some(id.clone()))));
            self.catalog.nodes.push(CatalogNode { id, title: node.title, slug, parent });
        }
        let depth = self.catalog.depth_first()?.into_iter().map(|(depth, _)| depth + 1).max().unwrap_or(0);
        if self.source.evidence.is_empty() { return Err(error(msg::INCOMPLETE)); }
        if self.split_slug.is_some() {
            raise_split_depth(&mut self.catalog, depth, self.source.config.depth)?;
        } else if depth > self.source.config.depth { return Err(error(msg::INCOMPLETE)); }
        self.diff = changes(&self.source.previous, &self.catalog, &self.new_pages)?;
        self.summary = encode(msg::SUMMARY, &[
            ("added", &self.diff.added.len().to_string()),
            ("retained", &self.diff.retained.len().to_string()), ("moved", &self.diff.moved.len().to_string()),
            ("renamed", &self.diff.renamed.len().to_string()), ("removed", &self.diff.removed.len().to_string()),
            ("specs", &self.spec_changes.len().to_string()),
        ]);
        for (count, message) in [(self.unconfirmed.len(), msg::PENDING), (self.spec_changes.len(), msg::SPEC_NOTICE)] {
            if count != 0 { self.warnings.push(encode(message, &[("count", &count.to_string())])); }
        }
        self.source.seal = self.fingerprint()?;
        Ok(())
    }

    pub(crate) fn verify_split(&self) -> Result<&str> {
        if self.source.seal != self.fingerprint()? { return Err(error(msg::INCOMPLETE)); }
        self.split_slug.as_deref().ok_or_else(|| error(msg::SPLIT_TARGET))
    }

    /// 可反复勾选和取消。取消时还原原有 changed_specs，不能清除更早的待重写状态。
    pub fn select_spec_changes(&mut self, selected: &BTreeSet<String>) -> Result<()> {
        if self.source.seal != self.fingerprint()? { return Err(error(msg::INCOMPLETE)); }
        if selected.iter().any(|slug| !self.spec_changes.contains_key(slug)) { return Err(error(msg::SPEC)); }
        for (slug, spec) in &self.spec_changes {
            let original = self.source.previous.specs.get(slug).ok_or_else(|| error(msg::VERSION))?;
            let apply = selected.contains(slug);
            self.catalog.specs.insert(slug.clone(), if apply { spec } else { original }.clone());
            if apply || self.source.previous.changed_specs.contains(slug) {
                self.catalog.changed_specs.insert(slug.clone());
            } else {
                self.catalog.changed_specs.remove(slug);
            }
        }
        self.source.seal = self.fingerprint()?;
        Ok(())
    }

    /// 应用前在写锁内调用。目标模型和索引代际由调用方另行核对。
    pub fn validate_source(
        &self, repo_path: &Path, commit: &str, previous: &WikiCatalog, pages: &[WikiPageRecord], config: &PlanConfig,
    ) -> Result<()> {
        let source = &self.source;
        if source.seal != self.fingerprint()? { return Err(error(msg::INCOMPLETE)); }
        if source.repo != identity(repo_path)? || source.head.oid != commit || previous.revision != source.previous.revision {
            return Err(error(msg::SOURCE));
        }
        source.head.verify(repo_path)?;
        if &source.config != config { return Err(error(msg::CONFIG)); }
        if &source.previous != previous || source.pages != page_versions(pages)? { return Err(error(msg::VERSION)); }
        let repo = GitService::open_repository(repo_path)?;
        let oid = crate::git::object_id::full_oid(repo.object_format(), commit)?;
        let tree = repo.find_commit(oid)?.tree()?;
        evidence::verify_blobs(&tree, config, &source.evidence)
    }
}
