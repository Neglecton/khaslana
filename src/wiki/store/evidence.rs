//! 仅发布成功内容。实际读取与正文引文共用来源倒排表，保留各自的行区间和 Blob 身份。

use super::*;
use super::publication::{decode, insert_document, json};
use crate::wiki::catalog::{PageSpec, configured_roots, covers, includes, invalid_evidence, invalid_scope, safe_path};
use crate::wiki::workspace::workspace_changed;
use crate::wiki::CitationKind;
use crate::code_index::{existing_commit_snapshot, index_generation};

impl WikiStore {
    /// 调用方在开始查询时捕获代际并持有快照守卫。这里只保留期望值，不持有索引写事务。
    pub fn expect_index_generation(&mut self, db_path: &Path, generation: &str) -> Result<()> {
        self.expected_index = Some((db_path.to_owned(), generation.to_owned()));
        self.check_generation()
    }

    pub(super) fn check_generation(&self) -> Result<()> {
        if let Some((path, generation)) = &self.expected_index
            && (generation.is_empty() || index_generation(path)?.as_ref() != Some(generation))
        {
            return Err(workspace_changed());
        }
        Ok(())
    }

    pub(super) fn generation_matches(
        &self, versions: &mut HashMap<String, Option<String>>, commit: &str, generation: &str,
    ) -> bool {
        let current = versions.entry(commit.into()).or_insert_with(|| {
            let data_dir = self.db_path.ancestors().nth(3)?;
            let (path, _guard) = existing_commit_snapshot(data_dir, &self.repo_path, commit)?;
            index_generation(&path).ok().flatten()
        });
        current.as_deref() == Some(generation)
    }

    /// 旧接口供无取证工具的调用方使用。失败状态只更新进度，不替换最后的成功内容。
    pub fn save_page_result(&mut self, page: &WikiPageRecord, deps: &[WikiPageDep]) -> Result<()> {
        if page.status != WikiPageStatus::Ready {
            return self.update_page_status(&page.slug, page.status, &page.error_message);
        }
        self.publish_page(page, deps, &[], true)
    }

    pub fn save_page_with_evidence(
        &mut self, page: &WikiPageRecord, deps: &[WikiPageDep], evidence: &[(String, u32, u32)],
        commit: &str, repo_path: &Path,
    ) -> Result<()> {
        if normalize_repo_path_key(repo_path) != self.expected_repo_key_path {
            return Err(identity_error());
        }
        if page.status != WikiPageStatus::Ready || page.markdown.trim().is_empty() || page.base_commit_oid != commit {
            return Err(invalid_evidence());
        }
        self.check_generation()?;
        // 在打开 Blob 前先校验页面范围。事务内仍要复核版本，避免取证期间规格被替换。
        let (spec, config): (String, String) = self.conn.query_row(
            "SELECT d.spec_json, c.config_json FROM wiki_documents d CROSS JOIN wiki_catalog c WHERE d.slug = ?1 AND c.id = 1",
            [&page.slug], |r| Ok((r.get(0)?, r.get(1)?)),
        ).optional().map_err(map_db_err)?.ok_or_else(workspace_changed)?;
        let spec: PageSpec = decode(&spec)?;
        if !covers(&configured_roots(&config)?, &spec.roots) {
            return Err(invalid_scope());
        }
        let repo = crate::GitService::open_repository(repo_path)?;
        let oid = crate::git::object_id::full_oid(repo.object_format(), commit)?;
        let tree = repo.find_commit(oid)?.tree()?;
        let mut cited = deps.to_vec();
        // 旧引文校验器会把生成器的候选文件一律当作归属。候选本身不能证明本页实际使用过它。
        cited.retain(|d| d.dep_kind != WikiDepKind::OwnedFile || !spec.evidence.contains(&d.file_path));
        for citation in &page.verified_citations {
            let (dep_kind, dep_key) = match citation.kind {
                CitationKind::Source => (WikiDepKind::CitedFile, citation.file_path.clone()),
                CitationKind::Symbol => (WikiDepKind::CitedSymbol, citation.qualified_name.clone().ok_or_else(invalid_evidence)?),
                CitationKind::WikiPage => continue,
            };
            cited.push(WikiPageDep {
                page_slug: page.slug.clone(), dep_kind, dep_key, file_path: citation.file_path.clone(),
                start_line: citation.start_line.unwrap_or(0), end_line: citation.end_line.or(citation.start_line).unwrap_or(0),
                blob_oid: String::new(),
            });
        }
        let mut observed: Vec<_> = evidence.iter().map(|(path, start, end)| WikiPageDep {
            page_slug: page.slug.clone(), dep_kind: WikiDepKind::CitedFile,
            dep_key: path.clone(), file_path: path.clone(), start_line: *start, end_line: *end,
            blob_oid: String::new(),
        }).collect();
        // 先校验固定提交中的对象与真实行数。超过可读窗口时绝不改读工作区补证据。
        let mut lines = HashMap::new();
        for dep in cited.iter_mut().chain(&mut observed) {
            if !includes(&spec.roots, &dep.file_path) {
                return Err(invalid_scope());
            }
            if dep.page_slug != page.slug || !safe_path(&dep.file_path) || dep.end_line < dep.start_line
                || (dep.start_line == 0 && dep.end_line != 0) || dep.dep_key.is_empty()
                || (dep.dep_kind != WikiDepKind::CitedSymbol && dep.dep_key != dep.file_path)
            {
                return Err(invalid_evidence());
            }
            let entry = tree.get_path(Path::new(&dep.file_path)).map_err(|_| invalid_evidence())?;
            if !matches!(entry.filemode(), 0o100644 | 0o100755)
                || (!dep.blob_oid.is_empty() && dep.blob_oid != entry.id().to_string())
            {
                return Err(invalid_evidence());
            }
            dep.blob_oid = entry.id().to_string();
            if dep.end_line != 0 {
                let count = lines.entry(entry.id()).or_insert_with(|| {
                    crate::GitService::wiki_blob_text(&repo, entry.id(), true).ok().map(|(s, _, _)| s.lines().count())
                });
                if count.is_none_or(|n| n < dep.end_line as usize) {
                    return Err(invalid_evidence());
                }
            }
        }
        self.publish_page(page, &cited, &observed, false)
    }

    fn publish_page(
        &self, page: &WikiPageRecord, deps: &[WikiPageDep], observed: &[WikiPageDep], legacy: bool,
    ) -> Result<()> {
        if page.markdown.trim().is_empty() {
            return Err(invalid_evidence());
        }
        if crate::wiki::agent::guard::provider_stop(&page.markdown) {
            return Err(crate::wiki::wiki_error(crate::wiki::agent::guard::PROVIDER_STOP, &[]));
        }
        let tx = self.begin_write()?;
        if self.observed_version.get() != self.data_version()? {
            return Err(workspace_changed());
        }
        let mut existing = tx.query_row(
            "SELECT d.page_id, d.spec_json FROM wiki_documents d JOIN wiki_aliases a USING(page_id) WHERE a.slug = ?1",
            [&page.slug], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        ).optional().map_err(map_db_err)?;
        if existing.is_none() && legacy {
            let spec = PageSpec::legacy(page);
            insert_document(&tx, page, &spec)?;
            let id = tx.query_row("SELECT page_id FROM wiki_aliases WHERE slug = ?1", [&page.slug], |r| r.get(0))
                .map_err(map_db_err)?;
            existing = Some((id, json(&spec)?));
        }
        let (id, raw_spec) = existing.ok_or_else(workspace_changed)?;
        let spec: PageSpec = decode(&raw_spec)?;
        let config: String = tx.query_row("SELECT config_json FROM wiki_catalog WHERE id = 1", [], |r| r.get(0))
            .map_err(map_db_err)?;
        if !covers(&configured_roots(&config)?, &spec.roots)
            || deps.iter().chain(observed).any(|dep| dep.page_slug != page.slug
                || !safe_path(&dep.file_path) || !includes(&spec.roots, &dep.file_path))
        {
            return Err(invalid_scope());
        }
        let markdown = &page.markdown;
        let generation = self.expected_index.as_ref().map(|(_, v)| v.as_str()).unwrap_or_default();
        tx.execute("DELETE FROM wiki_dependencies WHERE page_id = ?1", [&id]).map_err(map_db_err)?;
        tx.execute(
            "UPDATE wiki_documents SET status = 'ready', base_commit_oid = ?1, language = ?2,
             model = ?3, prompt_version = ?4, markdown = ?5, verified_citations_json = ?6,
             invalid_citations_json = ?7, error_message = '', generated_at_millis = ?8,
             updated_at_millis = ?9, generated_spec_revision = spec_revision, generated_roots = ?10,
             content_version = content_version + 1, index_generation = ?11 WHERE page_id = ?12",
            params![page.base_commit_oid, page.language, page.model, page.prompt_version, markdown,
                json(&page.verified_citations)?, json(&page.invalid_citations)?, page.generated_at_millis as i64,
                page.updated_at_millis as i64, json(&spec.roots)?, generation, id],
        ).map_err(map_db_err)?;
        for dep in deps { insert_dep_row(&tx, dep, false)?; }
        for dep in observed { insert_dep_row(&tx, dep, true)?; }
        self.check_generation()?;
        self.commit_write(tx)
    }
}
