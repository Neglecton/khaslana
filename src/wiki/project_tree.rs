//! 只从固定提交组装工程目录。索引缺项时仍保留 Git 文件，不从工作区补数据。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::code_index::open_read_only_if_exists;
use crate::git::{GitService, NoopProgress};
use crate::types::{BrowseEntry, BrowseEntryKind, Result, domain_ui_resources};
use super::symbol_lens::{FileSymbolGroup, FileSymbolLeaf};
use super::{WikiDepKind, WikiPageDep, WikiPageRecord, is_sensitive_path, is_test_path,
    is_vendor_or_generated_path, normalize_repo_path_key, wiki_error};

pub fn preferences_key(repo: &Path) -> String {
    format!("wiki_project_v1:{}", normalize_repo_path_key(repo))
}

pub fn allowed_path(path: &str) -> bool {
    super::access::safe_path(path) && !is_sensitive_path(path)
}

pub fn visible_path(path: &str, show_extra: bool) -> bool {
    allowed_path(path) && (show_extra || !(is_test_path(path) || is_vendor_or_generated_path(path)))
}

#[derive(Debug, Default)]
pub struct ProjectFile {
    pub submodule: bool,
    pub hidden: bool,
    pub indexed: bool,
    pub group: Option<usize>,
    pub symbol_count: usize,
    pub outgoing: BTreeSet<String>,
    pub incoming: BTreeSet<String>,
    pub pages: Vec<String>,
    cited_symbols: HashMap<String, Vec<String>>,
    cited_pages: Vec<String>,
}

#[derive(Debug, Default)]
pub struct ProjectTree {
    pub commit_oid: String,
    pub entries_by_dir: HashMap<PathBuf, Vec<BrowseEntry>>,
    pub files: BTreeMap<String, ProjectFile>,
    pub default_dirs: BTreeSet<String>,
    pub index_available: bool,
    pub definitions: HashMap<i64, (usize, usize)>,
    pub members: HashMap<i64, Vec<i64>>,
    names: HashMap<String, Vec<i64>>,
    qualified: HashMap<String, Vec<i64>>,
}

impl ProjectTree {
    pub(super) fn load(
        repo_path: &Path,
        commit_oid: &str,
        db: Option<&Path>,
        groups: &mut Vec<FileSymbolGroup>,
        pages: &[WikiPageRecord],
        deps: &HashMap<String, Vec<WikiPageDep>>,
        review_required: &BTreeSet<String>,
    ) -> Result<Self> {
        let repo = GitService::open_repository(repo_path)?;
        let service = GitService::new(
            Arc::new(crate::credentials::PromptCredentialProvider::memory_only(|_| Ok(None))),
            Arc::new(NoopProgress),
        );
        let entries = service.browse_all_files(&repo, commit_oid)?;
        let mut tree = Self::from_entries(commit_oid, entries, groups);
        if let Some(db) = db && let Some(index) = open_read_only_if_exists(db)? {
            tree.read_relations(index.connection()).map_err(|err| {
                wiki_error(domain_ui_resources::WIKI_DB_QUERY_FAILED, &[("error", &err.to_string())])
            })?;
            tree.index_available = true;
        }
        tree.link_pages(pages, deps, review_required);
        Ok(tree)
    }

    pub fn from_entries(commit_oid: &str, entries: Vec<BrowseEntry>, groups: &mut Vec<FileSymbolGroup>) -> Self {
        let mut tree = Self { commit_oid: commit_oid.into(), ..Default::default() };
        for entry in entries {
            if entry.kind == BrowseEntryKind::Directory || !allowed_path(&entry.path) { continue; }
            let path = &entry.path;
            tree.files.insert(path.clone(), ProjectFile {
                submodule: entry.kind == BrowseEntryKind::Submodule,
                hidden: is_test_path(path) || is_vendor_or_generated_path(path),
                ..Default::default()
            });
            let mut parent = "";
            for (pos, _) in path.match_indices('/') {
                let dir = &path[..pos];
                if !tree.files[path].hidden { tree.default_dirs.insert(dir.into()); }
                if !tree.entries_by_dir.contains_key(Path::new(dir)) {
                    tree.entries_by_dir.insert(dir.into(), Vec::new());
                    tree.entries_by_dir.entry(PathBuf::from(parent)).or_default().push(BrowseEntry {
                        path: dir.into(), name: dir.rsplit('/').next().unwrap().into(),
                        kind: BrowseEntryKind::Directory, size: 0,
                    });
                }
                parent = dir;
            }
            tree.entries_by_dir.entry(PathBuf::from(parent)).or_default().push(entry);
        }
        for children in tree.entries_by_dir.values_mut() {
            children.sort_by(|a, b| (a.kind != BrowseEntryKind::Directory, &a.name)
                .cmp(&(b.kind != BrowseEntryKind::Directory, &b.name)));
        }
        groups.retain(|g| tree.files.get(&g.file_path).is_some_and(|f| !f.submodule));
        for (i, group) in groups.iter().enumerate() {
            let file = tree.files.get_mut(&group.file_path).unwrap();
            file.group = Some(i);
            file.indexed = true;
            file.symbol_count = group.symbols.len();
            for (j, sym) in group.symbols.iter().enumerate() {
                let id = sym.definition_id;
                tree.definitions.insert(id, (i, j));
                tree.names.entry(sym.name.clone()).or_default().push(id);
                tree.qualified.entry(sym.qualified_name.clone()).or_default().push(id);
                if let Some(owner) = sym.owner_id {
                    tree.members.entry(owner).or_default().push(id);
                }
            }
        }
        tree
    }

    fn read_relations(&mut self, conn: &rusqlite::Connection) -> rusqlite::Result<()> {
        let mut stmt = conn.prepare("SELECT file_path FROM nodes WHERE label = 'File'")?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let path = row.get::<_, String>(0)?.replace('\\', "/");
            if let Some(file) = self.files.get_mut(&path) { file.indexed = true; }
        }
        // 按文件对去重，忽略未解析模块、敏感目标和文件内部边。
        let mut stmt = conn.prepare(
            "SELECT DISTINCT src.file_path, dst.file_path FROM edges e
             JOIN nodes src ON src.id = e.source_id JOIN nodes dst ON dst.id = e.target_id
             WHERE e.type IN ('CALLS','IMPORTS','INHERITS','IMPLEMENTS')
               AND src.file_path != '' AND dst.file_path != '' AND src.file_path != dst.file_path"
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let src = row.get::<_, String>(0)?.replace('\\', "/");
            let dst = row.get::<_, String>(1)?.replace('\\', "/");
            if self.files.contains_key(&src) && self.files.contains_key(&dst) {
                self.files.get_mut(&src).unwrap().outgoing.insert(dst.clone());
                self.files.get_mut(&dst).unwrap().incoming.insert(src);
            }
        }
        Ok(())
    }

    fn link_pages(&mut self, pages: &[WikiPageRecord], deps: &HashMap<String, Vec<WikiPageDep>>, review_required: &BTreeSet<String>) {
        // 跳过待复核页本身，同时排除它的归属和引文，不改变标脏计算所需的完整依赖。
        for page in pages.iter().filter(|p| !review_required.contains(&p.slug)) {
            let mut paths = BTreeSet::new();
            paths.extend(page.owned_files.iter());
            if let Some(deps) = deps.get(&page.slug) {
                for dep in deps {
                    paths.insert(&dep.file_path);
                    if dep.dep_kind != WikiDepKind::OwnedFile && page.base_commit_oid == self.commit_oid
                        && let Some(file) = self.files.get_mut(&dep.file_path)
                        && file.cited_pages.last() != Some(&page.slug) {
                        file.cited_pages.push(page.slug.clone());
                    }
                    if dep.dep_kind == WikiDepKind::CitedSymbol && page.base_commit_oid == self.commit_oid
                        && let Some(file) = self.files.get_mut(&dep.file_path)
                    {
                        let slugs = file.cited_symbols.entry(dep.dep_key.clone()).or_default();
                        if !slugs.contains(&page.slug) { slugs.push(page.slug.clone()); }
                    }
                }
            }
            for path in paths {
                if let Some(file) = self.files.get_mut(path) { file.pages.push(page.slug.clone()); }
            }
        }
    }

    /// 符号级引文优先，再按目录顺序列出文件级证据。聚类不构成已验证关联。
    pub fn related_pages<'a>(&'a self, path: &str, symbol: Option<&str>) -> Vec<&'a str> {
        let Some(file) = self.files.get(path) else { return Vec::new(); };
        let cited = symbol.and_then(|name| file.cited_symbols.get(name));
        let mut result = Vec::new();
        let mut seen = BTreeSet::new();
        for slug in cited.into_iter().flatten().chain(file.cited_pages.iter()).chain(file.pages.iter()) {
            if seen.insert(slug) { result.push(slug.as_str()); }
        }
        result
    }

    pub fn candidates(&self, name: &str) -> &[i64] {
        self.qualified.get(name).or_else(|| self.names.get(name)).map(Vec::as_slice).unwrap_or_default()
    }

    pub fn definition<'a>(&self, groups: &'a [FileSymbolGroup], id: i64) -> Option<(&'a str, &'a FileSymbolLeaf)> {
        let &(i, j) = self.definitions.get(&id)?;
        let group = groups.get(i)?;
        let sym = group.symbols.get(j)?;
        (sym.definition_id == id).then_some((&group.file_path, sym))
    }

    pub fn visible(&self, path: &str, show_extra: bool) -> bool {
        self.files.get(path).is_some_and(|f| !f.hidden || show_extra)
    }

    pub fn matching_files<'a>(&'a self, query: &str, show_extra: bool, limit: usize) -> Vec<&'a str> {
        let needle = query.trim().to_lowercase();
        let mut hits = Vec::new();
        for (path, file) in &self.files {
            if file.hidden && !show_extra { continue; }
            let lower = path.to_lowercase();
            if lower.contains(&needle) {
                let name = lower.rsplit('/').next().unwrap_or(&lower);
                hits.push(((lower != needle, name != needle, !name.starts_with(&needle)), path.as_str()));
            }
        }
        hits.sort_by_key(|(score, _)| *score);
        hits.into_iter().take(limit).map(|(_, path)| path).collect()
    }
}

/// 仅在调用者验证同一文件内容后使用。交叠且同跨度的定义不能按数据库顺序猜选。
pub fn definition_at_line(symbols: &[FileSymbolLeaf], line: u32) -> Option<&FileSymbolLeaf> {
    let mut best = None;
    let mut span = u32::MAX;
    for sym in symbols {
        if sym.start_line == 0 || sym.start_line > line || line > sym.end_line.max(sym.start_line) { continue; }
        let width = sym.end_line.saturating_sub(sym.start_line);
        if width < span {
            span = width;
            best = Some(sym);
        } else if width == span {
            best = None;
        }
    }
    best
}

#[cfg(test)]
#[path = "../tests/wiki/project_tree.rs"]
mod tests;
