//! 正式目录只替换节点。已有文档的正文、基准和依赖只能由成功的生成事务推进。

use super::*;
use crate::wiki::catalog::{
    CatalogNode, PageSpec, WikiCatalog, configured_roots, covers, includes, invalid_catalog,
    invalid_scope, safe_path,
};
use crate::wiki::planning::{PlanConfig, SplitProposal};
use crate::wiki::workspace::{WikiHead, workspace_changed};
use rusqlite::Transaction;
use std::collections::BTreeSet;

pub(super) fn json(value: &impl serde::Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|_| invalid_catalog())
}

pub(super) fn decode<T: serde::de::DeserializeOwned>(value: &str) -> Result<T> {
    serde_json::from_str(value).map_err(|_| invalid_catalog())
}

impl WikiStore {
    pub fn load_plan_config(&self) -> Result<Option<String>> {
        self.conn.query_row("SELECT plan_config FROM wiki_catalog WHERE id = 1", [], |r| r.get(0))
            .map_err(map_db_err)
    }

    /// 偏好与正式目录分开。只推进数据版本使旧预览失效，不重写节点或生成要求。
    pub fn save_plan_config(&mut self, config_json: &str) -> Result<()> {
        if config_json.trim().is_empty() {
            return Err(invalid_catalog());
        }
        configured_roots(config_json)?;
        decode::<PlanConfig>(config_json)?.validate()?;
        let tx = self.begin_write()?;
        if self.observed_version.get() != self.data_version()? {
            return Err(workspace_changed());
        }
        tx.execute("UPDATE wiki_catalog SET plan_config = ?1 WHERE id = 1 AND plan_config IS NOT ?1",
            [config_json]).map_err(map_db_err)?;
        self.commit_write(tx)
    }

    pub fn load_catalog(&self) -> Result<WikiCatalog> {
        let tx = self.conn.unchecked_transaction().map_err(map_db_err)?;
        let catalog = self.read_catalog()?;
        tx.commit().map_err(map_db_err)?;
        Ok(catalog)
    }

    pub(super) fn read_catalog(&self) -> Result<WikiCatalog> {
        let mut catalog = self.conn.query_row(
            "SELECT revision, strategy, config_json, planned_commit_oid FROM wiki_catalog WHERE id = 1",
            [], |r| Ok(WikiCatalog {
                revision: r.get::<_, i64>(0)? as u64, strategy: r.get(1)?, config_json: r.get(2)?, planned_commit_oid: r.get(3)?,
                ..Default::default()
            }),
        ).map_err(map_db_err)?;
        catalog.data_version = self.data_version()?;
        catalog.repaired_nodes = decode(&self.conn.query_row(
            "SELECT repaired_nodes FROM wiki_catalog WHERE id = 1", [], |r| r.get::<_, String>(0),
        ).map_err(map_db_err)?)?;
        let mut nodes = self.conn.prepare(
            "SELECT n.node_id, n.parent_id, n.title, a.slug FROM wiki_nodes n
             LEFT JOIN wiki_aliases a USING(page_id) ORDER BY n.position",
        ).map_err(map_db_err)?;
        catalog.nodes = nodes.query_map([], |r| Ok(CatalogNode {
            id: r.get(0)?, parent: r.get(1)?, title: r.get(2)?, slug: r.get(3)?,
        })).map_err(map_db_err)?.collect::<rusqlite::Result<Vec<_>>>().map_err(map_db_err)?;
        let mut stmt = self.conn.prepare(
            "SELECT a.slug, d.page_id, d.spec_json, d.spec_revision, d.generated_spec_revision,
                    d.content_version, d.generated_roots, d.base_commit_oid, d.index_generation,
                    EXISTS (SELECT 1 FROM wiki_dependencies e WHERE e.page_id = d.page_id)
             FROM wiki_documents d JOIN wiki_aliases a USING(page_id)",
        ).map_err(map_db_err)?;
        let mut rows = stmt.query([]).map_err(map_db_err)?;
        let roots = configured_roots(&catalog.config_json)?;
        let mut versions = HashMap::new();
        while let Some(row) = rows.next().map_err(map_db_err)? {
            let slug: String = row.get(0).map_err(map_db_err)?;
            let spec: PageSpec = decode(&row.get::<_, String>(2).map_err(map_db_err)?)?;
            let revision: u64 = row.get::<_, i64>(3).map_err(map_db_err)? as u64;
            let generated: u64 = row.get::<_, i64>(4).map_err(map_db_err)? as u64;
            let content: u64 = row.get::<_, i64>(5).map_err(map_db_err)? as u64;
            if content != 0 {
                let generated_roots: Vec<String> = decode(&row.get::<_, String>(6).map_err(map_db_err)?)?;
                let commit: String = row.get(7).map_err(map_db_err)?;
                let generation: String = row.get(8).map_err(map_db_err)?;
                let has_evidence: bool = row.get(9).map_err(map_db_err)?;
                if revision != generated {
                    catalog.changed_specs.insert(slug.clone());
                }
                if !has_evidence || commit.is_empty() || !covers(&roots, &generated_roots)
                    || !covers(&spec.roots, &generated_roots)
                    || (!generation.is_empty() && !self.generation_matches(&mut versions, &commit, &generation))
                {
                    catalog.review_required.insert(slug.clone());
                }
                catalog.generated_roots.insert(slug.clone(), generated_roots);
            }
            catalog.page_ids.insert(slug.clone(), row.get(1).map_err(map_db_err)?);
            catalog.spec_revisions.insert(slug.clone(), revision);
            catalog.generated_spec_revisions.insert(slug.clone(), generated);
            catalog.content_versions.insert(slug.clone(), content);
            catalog.specs.insert(slug, spec);
        }
        Ok(catalog)
    }

    pub(super) fn write_catalog(tx: &Transaction<'_>, catalog: &WikiCatalog) -> Result<()> {
        Self::write_catalog_tree(tx, catalog, true)
    }

    fn write_catalog_tree(tx: &Transaction<'_>, catalog: &WikiCatalog, save_config: bool) -> Result<()> {
        tx.execute("DELETE FROM wiki_nodes", []).map_err(map_db_err)?;
        let mut insert = tx.prepare(
            "INSERT INTO wiki_nodes(node_id, parent_id, position, title, page_id)
             VALUES (?1, ?2, ?3, ?4, (SELECT page_id FROM wiki_aliases WHERE slug = ?5))",
        ).map_err(map_db_err)?;
        for (position, node) in catalog.nodes.iter().enumerate() {
            insert.execute(params![node.id, node.parent, position as i64, node.title, node.slug]).map_err(map_db_err)?;
        }
        let missing: i64 = tx.query_row("SELECT count(page_id) FROM wiki_nodes", [], |r| r.get(0))
            .map_err(map_db_err)?;
        if missing != catalog.nodes.iter().filter(|n| n.slug.is_some()).count() as i64 {
            return Err(invalid_catalog());
        }
        tx.execute(
            "UPDATE wiki_catalog SET revision = ?1, strategy = ?2, config_json = ?3,
                 planned_commit_oid = ?4, repaired_nodes = ?5, plan_config = CASE WHEN ?6 THEN ?3 ELSE plan_config END WHERE id = 1",
            params![i64::try_from(catalog.revision).map_err(|_| invalid_catalog())?, catalog.strategy, catalog.config_json, catalog.planned_commit_oid,
                    json(&catalog.repaired_nodes)?, save_config],
        ).map_err(map_db_err)?;
        Ok(())
    }

    /// 文件解读是独立文档。保留正式目录、规划提交和未收录页面，重试时沿用原身份。
    pub fn prepare_file_page(&mut self, path: &str, language: &str) -> Result<String> {
        if !safe_path(path) { return Err(invalid_scope()); }
        let tx = self.begin_write()?;
        let catalog = self.read_catalog()?;
        if self.observed_version.get() != catalog.data_version
            || !includes(&configured_roots(&catalog.config_json)?, path) {
            return Err(invalid_scope());
        }
        let one_file = vec![path.to_owned()];
        if let Some((slug, _)) = catalog.specs.iter().find(|(_, s)| {
            s.template == "file" && s.roots == one_file && s.evidence == one_file
        }) {
            let slug = slug.clone();
            self.commit_write(tx)?;
            return Ok(slug);
        }
        let slug: String = tx.query_row("SELECT 'file-' || lower(hex(randomblob(16)))", [], |row| row.get(0)).map_err(map_db_err)?;
        let page = WikiPageRecord {
            slug: slug.clone(), title: path.to_owned(), kind: WikiPageKind::Module,
            parent_slug: None, order_index: catalog.page_ids.len(), summary: String::new(),
            cluster_ids: Vec::new(), owned_files: one_file.clone(), focus_symbols: Vec::new(),
            status: WikiPageStatus::Pending, base_commit_oid: String::new(), language: language.into(),
            model: String::new(), prompt_version: crate::wiki::WIKI_PROMPT_VERSION, markdown: String::new(),
            verified_citations: Vec::new(), invalid_citations: Vec::new(), error_message: String::new(),
            generated_at_millis: 0, updated_at_millis: crate::wiki::now_unix_millis(),
        };
        let spec = PageSpec { template: "file".into(), roots: one_file.clone(), evidence: one_file,
            title: path.to_owned(), ..Default::default() };
        insert_document(&tx, &page, &spec)?;
        self.check_generation()?;
        self.commit_write(tx)?;
        Ok(slug)
    }

    pub fn apply_catalog(
        &mut self, state: &WikiStateRecord, catalog: &WikiCatalog,
        new_pages: &[WikiPageRecord], initial_deps: &[WikiPageDep],
    ) -> Result<()> {
        let tx = self.begin_write()?;
        let current = self.read_catalog()?;
        self.publish_catalog(&tx, &current, state, catalog, new_pages, initial_deps, None)?;
        self.commit_write(tx)
    }

    /// 仅在原章节下追加文档。旧页面、用户另存的规划偏好和全站规划基线全部保留。
    pub fn apply_chapter_split(&mut self, preview: &crate::wiki::planning::PlanPreview) -> Result<()> {
        let slug = preview.verify_split()?;
        let tx = self.begin_write()?;
        let current = self.read_catalog()?;
        let mut state = self.load_state()?.ok_or_else(workspace_changed)?;
        state.outline_json = json(&preview.catalog.nodes)?;
        state.updated_at_millis = crate::wiki::now_unix_millis();
        self.publish_catalog(&tx, &current, &state, &preview.catalog, &preview.new_pages, &[], Some(&[slug]))?;
        self.commit_write(tx)
    }

    /// 所有建议都针对同一个读版本。一次分配身份、写入全部新文档并只推进一次目录修订。
    pub fn apply_split_proposals(
        &mut self, path: &Path, head: &WikiHead, config: &PlanConfig, proposals: &[SplitProposal],
    ) -> Result<Vec<String>> {
        if proposals.is_empty() { return Ok(Vec::new()); }
        if normalize_repo_path_key(path) != self.expected_repo_key_path { return Err(workspace_changed()); }
        let tx = self.begin_write()?;
        let current = self.read_catalog()?;
        let mut state = self.load_state()?.ok_or_else(workspace_changed)?;
        if !state.branch_name.is_empty() && state.branch_name != head.branch { return Err(workspace_changed()); }
        let mut catalog = current.clone();
        let pages = SplitProposal::merge(path, head, &mut catalog, config, proposals, &state.language)?;
        state.outline_json = json(&catalog.nodes)?;
        state.updated_at_millis = crate::wiki::now_unix_millis();
        let parents: Vec<_> = proposals.iter().map(SplitProposal::slug).collect();
        self.publish_catalog(&tx, &current, &state, &catalog, &pages, &[], Some(&parents))?;
        head.verify(path)?;
        self.commit_write(tx)?;
        Ok(pages.into_iter().map(|page| page.slug).collect())
    }

    #[allow(clippy::too_many_arguments)]
    fn publish_catalog(
        &self, tx: &Transaction<'_>, current: &WikiCatalog, state: &WikiStateRecord, catalog: &WikiCatalog,
        new_pages: &[WikiPageRecord], initial_deps: &[WikiPageDep], split: Option<&[&str]>,
    ) -> Result<()> {
        let roots = configured_roots(&catalog.config_json)?;
        let config: serde_json::Value = if catalog.config_json.is_empty() {
            serde_json::json!({})
        } else {
            decode(&catalog.config_json)?
        };
        let depth = config.get("depth").map(|v| v.as_u64().unwrap_or(0)).unwrap_or(4);
        if !(1..=8).contains(&depth) || catalog.depth_first()?.iter().any(|(d, _)| *d >= depth as usize)
            || !matches!(catalog.strategy.as_str(), "" | "menu" | "domain" | "architecture" | "api" | "workflow" | "custom")
            || (!catalog.planned_commit_oid.is_empty() && !state.outline_commit_oid.is_empty()
                && catalog.planned_commit_oid != state.outline_commit_oid)
        {
            return Err(invalid_catalog());
        }
        let expected = if catalog.data_version == 0 { self.observed_version.get() } else { catalog.data_version };
        if current.revision != catalog.revision || expected != current.data_version
            || catalog.page_ids.iter().any(|(s, id)| current.page_ids.get(s) != Some(id))
        {
            return Err(workspace_changed());
        }
        if let Some(slugs) = split {
            let mut parents = HashMap::new();
            for &slug in slugs {
                let parent = current.nodes.iter().find(|n| n.slug.as_deref() == Some(slug)).ok_or_else(invalid_catalog)?;
                let spec = current.specs.get(slug).ok_or_else(invalid_catalog)?;
                if slug == "overview" || matches!(spec.template.as_str(), "overview" | "file" | "symbol")
                    || parents.insert(&parent.id, (spec, 0usize)).is_some()
                { return Err(invalid_catalog()); }
            }
            let child_slugs: HashSet<_> = new_pages.iter().map(|p| &p.slug).collect();
            if parents.is_empty() || !catalog.nodes.starts_with(&current.nodes)
                || current.nodes.iter().any(|n| n.parent.as_ref().is_some_and(|id| parents.contains_key(id)))
                || catalog.nodes.len() != current.nodes.len() + child_slugs.len()
                || catalog.strategy != current.strategy || catalog.planned_commit_oid != current.planned_commit_oid
                || configured_roots(&current.config_json)? != roots
                || current.specs.iter().any(|(key, spec)| catalog.specs.get(key) != Some(spec))
            { return Err(invalid_catalog()); }
            for node in &catalog.nodes[current.nodes.len()..] {
                let (parent, count) = node.parent.as_ref().and_then(|id| parents.get_mut(id)).ok_or_else(invalid_catalog)?;
                let slug = node.slug.as_ref().filter(|slug| child_slugs.contains(*slug)).ok_or_else(invalid_catalog)?;
                let child = catalog.specs.get(slug).ok_or_else(invalid_catalog)?;
                if !covers(&parent.roots, &child.roots) { return Err(invalid_scope()); }
                *count += 1;
            }
            if parents.values().any(|(_, count)| *count < 2) { return Err(invalid_catalog()); }
        }
        let old_nodes: HashMap<_, _> = current.nodes.iter().map(|n| (&n.id, &n.slug)).collect();
        for node in &catalog.nodes {
            if old_nodes.get(&node.id).is_some_and(|previous| **previous != node.slug)
                || node.slug.as_ref().is_some_and(|slug| current.page_ids.contains_key(slug)
                    && catalog.page_ids.get(slug) != current.page_ids.get(slug))
            {
                return Err(invalid_catalog());
            }
        }
        let mounted: BTreeSet<_> = catalog.nodes.iter().filter_map(|n| n.slug.as_deref()).collect();
        let mut added = HashSet::new();
        for page in new_pages {
            if !added.insert(page.slug.as_str()) || current.page_ids.contains_key(&page.slug)
                || (page.slug == "overview") != (page.kind == WikiPageKind::Overview)
                || (!mounted.contains(page.slug.as_str()) && page.kind != WikiPageKind::Overview)
                || page.slug.is_empty() || !page.slug.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                || page.status != WikiPageStatus::Pending || !page.markdown.is_empty()
                || !page.verified_citations.is_empty() || !page.invalid_citations.is_empty()
            {
                return Err(invalid_catalog());
            }
            let mut spec = catalog.specs.get(&page.slug).cloned().unwrap_or_else(|| PageSpec::legacy(page));
            spec.normalize(&roots)?;
            if (spec.template == "overview") != (page.kind == WikiPageKind::Overview)
                || page.owned_files.iter().any(|p| !safe_path(p) || !includes(&spec.roots, p))
            {
                return Err(invalid_scope());
            }
            insert_document(tx, page, &spec)?;
        }
        for (slug, spec) in &catalog.specs {
            if !added.contains(slug.as_str()) && !mounted.contains(slug.as_str())
                && current.specs.get(slug) != Some(spec)
            {
                return Err(invalid_catalog());
            }
        }
        // 局部拆分不重新规范化旧规格，避免误改旧文档的生成范围和版本。
        for slug in mounted.into_iter().filter(|s| split.is_none() && !added.contains(*s)) {
            let old = current.specs.get(slug).ok_or_else(invalid_catalog)?;
            let mut spec = catalog.specs.get(slug).unwrap_or(old).clone();
            spec.normalize(&roots)?;
            if current.generated_roots.get(slug).is_some_and(|previous| !covers(&spec.roots, previous)) {
                return Err(invalid_scope());
            }
            if &spec != old {
                if (spec.template == "overview") != (old.template == "overview") {
                    return Err(invalid_catalog());
                }
                tx.execute(
                    "UPDATE wiki_documents SET spec_revision = spec_revision + 1, spec_json = ?1,
                     title = ?2, summary = ?3 WHERE page_id = ?4",
                    params![json(&spec)?, spec.title, spec.summary, current.page_ids[slug]],
                ).map_err(map_db_err)?;
            }
        }
        for dep in initial_deps {
            let scope = catalog.specs.get(&dep.page_slug).map(|s| &s.roots).filter(|r| !r.is_empty()).unwrap_or(&roots);
            if !added.contains(dep.page_slug.as_str()) || dep.dep_kind != WikiDepKind::OwnedFile
                || !safe_path(&dep.file_path) || !includes(scope, &dep.file_path) || dep.dep_key != dep.file_path
            {
                return Err(invalid_catalog());
            }
            insert_dep_row(tx, dep, false)?;
        }
        let mut next = catalog.clone();
        next.revision = catalog.revision.checked_add(1).ok_or_else(invalid_catalog)?;
        if split.is_none() { next.repaired_nodes.clear(); }
        if split.is_none() && next.planned_commit_oid.is_empty() {
            next.planned_commit_oid = state.outline_commit_oid.clone();
        }
        if next.config_json.is_empty() {
            next.config_json = "{}".into();
        }
        let mut applied = state.clone();
        if let Some(previous) = self.load_state()? {
            if !previous.language.is_empty() {
                applied.language = previous.language;
            }
            // 全站术语没有细粒度来源，只有同一范围才能继续沿用。
            if applied.glossary_summary.is_empty() && roots == configured_roots(&current.config_json)? {
                applied.glossary_summary = previous.glossary_summary;
            }
        }
        Self::write_state(tx, &self.expected_repo_key_path, &applied)?;
        Self::write_catalog_tree(tx, &next, split.is_none())?;
        self.check_generation()
    }

    /// 兼容旧大纲生成器。导入新文档并切换挂载，绝不删除或覆盖同名的历史正文。
    pub fn replace_outline_pages(
        &mut self, state: &WikiStateRecord, pages: &[WikiPageRecord], initial_deps: &[WikiPageDep],
    ) -> Result<()> {
        let tx = self.begin_write()?;
        let current = self.read_catalog()?;
        let mut catalog = WikiCatalog::from_legacy(pages, &state.outline_commit_oid);
        catalog.depth_first()?;
        catalog.revision = current.revision + 1;
        let mut added = HashSet::new();
        for page in pages {
            if !current.page_ids.contains_key(&page.slug) {
                insert_document(&tx, page, &PageSpec::legacy(page))?;
                added.insert(&page.slug);
            }
        }
        for dep in initial_deps {
            if added.contains(&dep.page_slug) {
                insert_dep_row(&tx, dep, false)?;
            } else if !current.page_ids.contains_key(&dep.page_slug) {
                return Err(invalid_catalog());
            }
        }
        Self::write_state(&tx, &self.expected_repo_key_path, state)?;
        Self::write_catalog(&tx, &catalog)?;
        self.commit_write(tx)
    }
}

pub(super) fn insert_document(tx: &Transaction<'_>, page: &WikiPageRecord, spec: &PageSpec) -> Result<()> {
    insert_page_row(tx, page)?;
    let generated = !page.markdown.trim().is_empty();
    tx.execute(
        "UPDATE wiki_documents SET spec_json = ?1, title = ?2, summary = ?3,
         generated_spec_revision = ?4, content_version = ?4, generated_roots = ?5 WHERE slug = ?6",
        params![json(spec)?, spec.title, spec.summary, generated, json(&spec.roots)?, page.slug],
    ).map_err(map_db_err)?;
    Ok(())
}
