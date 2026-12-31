//! 只核对本次工具实际返回的文件。路径身份来自固定提交，不从模型笔记或工作区推断。
use git2::{ObjectType, Tree, TreeWalkMode, TreeWalkResult};
use serde_json::Value;

use super::*;
use crate::wiki::{catalog, is_vendor_or_generated_path};

pub(super) fn safe_path(path: &str) -> bool {
    catalog::safe_path(path) && !is_vendor_or_generated_path(path)
}

pub(super) fn under(path: &str, root: &str) -> bool {
    path == root || path.strip_prefix(root).is_some_and(|suffix| suffix.starts_with('/'))
}

fn allowed(path: &str, policy: &WikiAccessPolicy) -> bool {
    safe_path(path) && policy.allows(path)
}

fn blob(tree: &Tree<'_>, path: &str, policy: &WikiAccessPolicy) -> Option<String> {
    if !allowed(path, policy) { return None; }
    let entry = tree.get_path(Path::new(path)).ok()?;
    matches!(entry.filemode(), 0o100644 | 0o100755).then(|| entry.id().to_string())
}

pub(super) fn verify_blobs(tree: &Tree<'_>, config: &PlanConfig, files: &BTreeMap<String, String>) -> Result<()> {
    for (path, blob) in files {
        if !config.contains(path) || !safe_path(path) || !tree.get_path(Path::new(path)).is_ok_and(|entry| {
            matches!(entry.filemode(), 0o100644 | 0o100755) && entry.id().to_string() == *blob
        }) { return Err(error(msg::EVIDENCE)); }
    }
    Ok(())
}

/// 保存配置和开始探索时只需证明范围非空。直接定位每个根，找到第一个可用文件即停。
pub(super) fn validate_scope(
    repo: &git2::Repository, commit: &str, config: &PlanConfig, policy: &WikiAccessPolicy,
    cancelled: &AtomicBool,
) -> Result<()> {
    checkpoint(policy, cancelled)?;
    let oid = crate::git::object_id::full_oid(repo.object_format(), commit)?;
    let tree = repo.find_commit(oid)?.tree()?;
    let check = |root: &str| -> Result<bool> {
        checkpoint(policy, cancelled)?;
        let subtree;
        let (start, base) = if root.is_empty() {
            (&tree, String::new())
        } else {
            if !allowed(root, policy) { return Ok(false); }
            let Ok(entry) = tree.get_path(Path::new(root)) else { return Ok(false) };
            if entry.kind() != Some(ObjectType::Tree) {
                return Ok(matches!(entry.filemode(), 0o100644 | 0o100755));
            }
            subtree = repo.find_tree(entry.id())?;
            (&subtree, format!("{root}/"))
        };
        let mut found = false;
        let mut visited = 0;
        let mut stopped = None;
        let walked = start.walk(TreeWalkMode::PreOrder, |prefix, entry| {
            visited += 1;
            if (visited % 128 == 0 || cancelled.load(Ordering::Acquire))
                && let Err(err) = checkpoint(policy, cancelled)
            {
                stopped = Some(err);
                return TreeWalkResult::Abort;
            }
            let Ok(name) = entry.name() else { return TreeWalkResult::Skip };
            let path = format!("{base}{prefix}{name}");
            if !allowed(&path, policy) { return TreeWalkResult::Skip; }
            if matches!(entry.filemode(), 0o100644 | 0o100755) {
                found = true;
                return TreeWalkResult::Abort;
            }
            TreeWalkResult::Ok
        });
        if let Some(err) = stopped { return Err(err); }
        if !found { walked?; }
        Ok(found)
    };
    if config.roots.is_empty() {
        if let Some(roots) = policy.roots() {
            for root in roots { if check(root)? { return Ok(()); } }
        } else if check("")? { return Ok(()); }
        return Err(error(msg::EMPTY));
    }
    for root in &config.roots {
        if !check(root)? { return Err(error(msg::SCOPE)); }
    }
    Ok(())
}

#[derive(Clone, Serialize)]
pub(super) struct Existing {
    #[serde(skip)]
    pub slug: String,
    #[serde(skip)]
    pub spec: PageSpec,
    pub title: String,
    pub template: String,
    pub files: Vec<String>,
}

#[derive(Default)]
pub(super) struct Evidence {
    pub files: BTreeMap<String, String>,
    pub references: BTreeMap<String, Existing>,
    pub limited: bool,
    // 从源码、符号和引用获取的路径优先于仅在目录中列出的文件。
    inspected: BTreeSet<String>,
}

impl Evidence {
    /// 观察点位于工具回复分页及长度限制之后。只读协议定义的路径列，禁止递归采信正文中的 JSON。
    pub fn observe(&mut self, tree: &Tree<'_>, policy: &WikiAccessPolicy, tool: &str, raw: &str) {
        let Ok(data) = serde_json::from_str::<Value>(raw) else { return };
        self.limited |= data.get("error").is_some() || data["truncated"] == true
            || data["status"] == "partial" || data["has_more"] == true;
        let Some(rows) = data["results"].as_array() else { return };
        for row in rows {
            if row["kind"] == "directory" { continue; }
            let Some(path) = row["path"].as_str().or_else(|| row["file_path"].as_str()) else { continue };
            if !self.files.contains_key(path) {
                let Some(id) = blob(tree, path, policy) else { continue };
                self.files.insert(path.to_owned(), id);
            }
            if !matches!(tool, "get_file_tree" | "search_files") { self.inspected.insert(path.to_owned()); }
        }
    }

    /// 最终请求只补一份有界路径提示。校验仍可使用整个会话实际回填过的文件。
    pub fn hints(&self, max_bytes: usize) -> Vec<&str> {
        let mut remaining = max_bytes;
        let mut paths = Vec::new();
        for path in self.inspected.iter().chain(self.files.keys().filter(|path| !self.inspected.contains(*path))) {
            if remaining < 4 { break; }
            if let Some(left) = remaining.checked_sub(path.len() + 3) {
                remaining = left;
                paths.push(path.as_str());
            }
        }
        paths
    }

    /// 子树只接收父层选出的依据。校验使用同一份子集，已经挂载的旧页也不再提供。
    pub fn for_group(&self, paths: &[String], reused: &BTreeSet<String>) -> Self {
        let files: BTreeMap<_, _> = paths.iter().filter_map(|path| {
            self.files.get(path).map(|oid| (path.clone(), oid.clone()))
        }).collect();
        let references = self.references.iter().filter_map(|(key, old)| {
            if reused.contains(&old.slug) { return None; }
            let mut candidate = old.clone();
            candidate.files.retain(|p| files.contains_key(p));
            (!candidate.files.is_empty()).then(|| (key.clone(), candidate))
        }).collect();
        Self { files, references, ..Default::default() }
    }

    /// 旧页仅提供安全元数据，按实际发现的文件关联候选，不发送旧正文、永久标识或全库清单。
    pub fn offer_pages(
        &mut self, tree: &Tree<'_>, previous: &WikiCatalog, pages: &[WikiPageRecord],
        policy: &WikiAccessPolicy, namespace: &str, cancelled: &AtomicBool,
    ) -> Result<()> {
        let mut remaining = 12_000usize;
        for (index, page) in pages.iter().enumerate() {
            if index % 32 == 0 { checkpoint(policy, cancelled)?; }
            let slug = &page.slug;
            let Some(spec) = previous.specs.get(slug) else { continue };
            if page.kind != WikiPageKind::Module || !previous.page_ids.contains_key(slug)
                || previous.review_required.contains(slug) || spec.template == "overview"
                || template_focus(&spec.template, Language::En).is_none()
                || (policy.is_restricted() && (spec.roots.is_empty() || spec.roots.iter().any(|p| !policy.allows(p))))
            { continue; }
            if policy.is_restricted() && !page.markdown.is_empty() && previous.generated_roots.get(slug)
                .is_none_or(|roots| roots.is_empty() || roots.iter().any(|p| !policy.allows(p)))
            { continue; }
            let paths = if spec.evidence.is_empty() { &page.owned_files } else { &spec.evidence };
            let files: Vec<_> = paths.iter().filter(|p| self.files.contains_key(*p)).take(4).cloned().collect();
            if files.is_empty() || !contract::valid_text(&spec.title, 200)
                || paths.iter().any(|p| !catalog::includes(&spec.roots, p) || blob(tree, p, policy).is_none())
                || page.owned_files.iter().any(|p| !policy.allows(p))
                || page.verified_citations.iter().any(|c| !c.file_path.is_empty() && !policy.allows(&c.file_path))
            { continue; }
            let size = 96 + spec.title.len() + files.iter().map(String::len).sum::<usize>();
            let Some(left) = remaining.checked_sub(size) else { self.limited = true; break };
            remaining = left;
            self.references.insert(format!("p{namespace}-{}", self.references.len() + 1), Existing {
                slug: slug.clone(), spec: spec.clone(), title: spec.title.clone(), template: spec.template.clone(), files,
            });
        }
        Ok(())
    }
}
