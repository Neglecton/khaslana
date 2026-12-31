//! 按正式目录选择导出范围。源文件链接只使用原提交和工作区逐字节一致的普通文件。

use super::*;
use crate::language::Language;
use crate::ui_i18n::{UiMessage, text_in};
use crate::wiki::access::WikiAccessPolicy;
use crate::wiki::catalog::{WikiCatalog, configured_roots, covers, includes, invalid_catalog};
use crate::wiki::citations::ParsedSourceUri;

const PLAN: UiMessage = UiMessage::new("domain.wiki.export.plan", "目录规划提交", "Planned commit");
const BASE: UiMessage = UiMessage::new("domain.wiki.export.base", "正文基准提交", "Baseline commit");
const PAGES: UiMessage = UiMessage::new("domain.wiki.export.pages", "知识目录", "Pages");
const PENDING: UiMessage = UiMessage::new("domain.wiki.export.pending", "待生成", "Pending");
const GENERATING: UiMessage = UiMessage::new("domain.wiki.export.generating", "生成中", "Generating");
const FAILED: UiMessage = UiMessage::new("domain.wiki.export.failed", "生成失败", "Generation failed");
const OMITTED: UiMessage = UiMessage::new("domain.wiki.export.omitted", "未导出", "Not exported");
const EXTRA: UiMessage = UiMessage::new("domain.wiki.export.extra", "附加文档", "Additional documents");
const NOTES: UiMessage = UiMessage::new("domain.wiki.export.notes", "符号笔记", "Symbol notes");
const GRAPH: UiMessage = UiMessage::new("domain.wiki.export.graph", "模块依赖图", "Module Dependency Graph");
pub(super) const MODULE: UiMessage = UiMessage::new("domain.wiki.export.module", "所属模块", "Module");
pub(super) const QUALIFIED: UiMessage = UiMessage::new("domain.wiki.export.qualified", "限定名", "Qualified Name");
pub(super) const LOCATION: UiMessage = UiMessage::new("domain.wiki.export.location", "定义位置", "Location");
pub(super) const DEPENDENCIES: UiMessage = UiMessage::new("domain.wiki.export.dependencies", "模块依赖", "Module Dependencies");
const LOCAL: UiMessage = UiMessage::new(
    "domain.wiki.export.local", "源码链接指向导出时与基准相同的本地文件，内容可能变化。",
    "Source links point to local files that matched the baseline at export time. Their contents may change.",
);

#[cfg(test)]
pub(in crate::wiki) const EXPORT_MESSAGES: &[UiMessage] = &[
    PLAN, BASE, PAGES, PENDING, OMITTED, EXTRA, NOTES, GRAPH, LOCAL, MODULE, QUALIFIED, LOCATION,
    DEPENDENCIES, GENERATING, FAILED,
];

pub(super) fn export_catalog(
    repo_path: &Path, state: &WikiStateRecord, catalog: &WikiCatalog, pages: &[WikiPageRecord],
    notes: &[WikiSymbolNoteRecord], output_dir: &Path,
) -> Result<WikiExportSummary> {
    let selection = Selection::new(catalog, pages, notes, true)?;
    // 全库聚类包含未选中的模块、路径及推断名称。只保留已导出文档之间的边。
    let bound: HashSet<_> = selection.pages.iter().flat_map(|p| &p.cluster_ids).collect();
    let graph = serde_json::from_str::<RepoClusterGraph>(&state.cluster_json).ok()
        .filter(|g| selection.roots.is_empty() && g.commit_oid == catalog.planned_commit_oid)
        .map(|mut g| {
            g.clusters.retain(|c| bound.contains(&c.id));
            for cluster in &mut g.clusters {
                cluster.outbound_deps.retain(|d| bound.contains(&d.target_cluster_id));
            }
            g
        });
    write_site(repo_path, state, &selection, graph.as_ref(), output_dir)
}

pub(super) struct Selection<'a> {
    pub pages: Vec<&'a WikiPageRecord>,
    pub notes: Vec<&'a WikiSymbolNoteRecord>,
    pub note_keys: Vec<String>,
    unavailable: HashMap<&'a str, UiMessage>,
    pub(super) catalog: &'a WikiCatalog,
    mounted_count: usize,
    strict: bool,
    roots: Vec<String>,
}

impl<'a> Selection<'a> {
    pub fn new(
        catalog: &'a WikiCatalog, pages: &'a [WikiPageRecord], notes: &'a [WikiSymbolNoteRecord], strict: bool,
    ) -> Result<Self> {
        let roots = configured_roots(&catalog.config_json)?;
        let mut by_slug = HashMap::new();
        for page in pages {
            if by_slug.insert(page.slug.as_str(), page).is_some() {
                return Err(map_io_err(std::io::ErrorKind::AlreadyExists.into()));
            }
        }
        let mut note_counts = HashMap::new();
        for note in notes {
            *note_counts.entry(&note.qualified_name).or_insert(0usize) += 1;
        }
        // 笔记没有成功时的完整范围，不能按定义文件猜测其正文在新许可范围内。
        let notes: Vec<_> = notes.iter().filter(|n| roots.is_empty()
            && n.status == WikiPageStatus::Ready && !n.markdown.trim().is_empty()
            && !n.qualified_name.contains('\0') && safe_path(&n.file_path)
            && n.verified_citations.iter().all(|c| safe_path(&c.file_path))
            && [n.symbol_name.as_str(), n.symbol_kind.as_str(), n.qualified_name.as_str(), n.file_path.as_str()]
                .into_iter().all(|s| !s.contains(['\n', '\r', '`', '[', ']', '<', '>'])))
            .collect();
        let mut linked = BTreeSet::new();
        for note in &notes {
            linked.insert(note.module_slug.clone());
            collect_references(&note.markdown, &mut linked);
        }
        let allowed = |page: &WikiPageRecord| {
            !page.markdown.trim().is_empty() && (strict || page.status == WikiPageStatus::Ready)
                && (!strict || catalog.generated_roots.get(&page.slug).is_some_and(|generated| {
                    covers(&roots, generated) && catalog.specs.get(&page.slug).is_some_and(|s| covers(&s.roots, generated))
                        && page.verified_citations.iter().all(|c| safe_path(&c.file_path) && includes(generated, &c.file_path))
                        && !page.title.contains(['\r', '\n', '<', '>'])
                }))
        };
        let ordered = catalog.depth_first()?;
        let mut selected = Vec::new();
        let mut seen = HashSet::new();
        let mut mounted = HashSet::new();
        for (_, node) in &ordered {
            let Some(slug) = node.slug.as_deref() else { continue };
            mounted.insert(slug);
            let Some(&page) = by_slug.get(slug) else { return Err(invalid_catalog()) };
            if allowed(page) && seen.insert(catalog.page_ids.get(slug).unwrap_or(&page.slug)) {
                let page_roots = catalog.generated_roots.get(slug).map(Vec::as_slice).unwrap_or_default();
                let mut references = BTreeSet::new();
                collect_references(&page.markdown, &mut references);
                collect_references(&page.summary, &mut references);
                linked.extend(references.into_iter().filter(|target| !strict
                    || catalog.generated_roots.get(target).is_some_and(|r| covers(page_roots, r))));
                selected.push(page);
            }
        }
        let mounted_count = selected.len();
        // 仅追加直接关联的文档，不沿附加页继续扩大导出集合。
        for slug in linked {
            if !mounted.contains(slug.as_str()) && let Some(&page) = by_slug.get(slug.as_str())
                && allowed(page) && seen.insert(catalog.page_ids.get(&slug).unwrap_or(&page.slug))
            {
                selected.push(page);
            }
        }
        if selected.is_empty() && notes.is_empty() && (!strict || ordered.is_empty()) {
            return Err(wiki_error(domain_ui_resources::WIKI_EXPORT_EMPTY, &[]));
        }
        // 同名定义的笔记都可导出，但旧符号 URI 无法消歧，不能误指向任一候选。
        let note_keys = notes.iter().enumerate().map(|(index, note)| {
            if note_counts[&note.qualified_name] == 1 { note.qualified_name.clone() }
            else { format!("{}\0{index}", note.qualified_name) }
        }).collect();
        let unavailable = pages.iter().filter(|page| page.markdown.trim().is_empty()).map(|page| {
            let message = match page.status {
                WikiPageStatus::Pending => PENDING,
                WikiPageStatus::Generating => GENERATING,
                WikiPageStatus::Failed => FAILED,
                WikiPageStatus::Ready => OMITTED,
            };
            (page.slug.as_str(), message)
        }).collect();
        Ok(Self { pages: selected, notes, note_keys, unavailable, catalog, mounted_count, strict, roots })
    }

    pub fn page_sources(&self, sources: &Sources, slug: &str) -> Sources {
        let roots = self.catalog.generated_roots.get(slug).map(Vec::as_slice).unwrap_or_default();
        Sources { policy: sources.policy.narrowed(roots), ..sources.clone() }
    }

    pub fn readme(
        &self, repo_name: &str, sources: &Sources, ctx: &ExportLinkContext, graph: Option<&RepoClusterGraph>,
    ) -> Result<String> {
        let lang = sources.lang;
        let mut out = format!("# {} — Code Wiki\n\n", sources.label(repo_name));
        if !self.catalog.planned_commit_oid.is_empty() {
            out.push_str(&format!("- {} `{}`\n\n", text_in(lang, PLAN), oid(&self.catalog.planned_commit_oid)));
        }
        if ctx.repo_relative_prefix_from_output.is_some() {
            out.push_str(&format!("> {}\n\n", text_in(lang, LOCAL)));
        }
        let by_slug: HashMap<_, _> = self.pages.iter().map(|p| (p.slug.as_str(), *p)).collect();
        if !self.catalog.nodes.is_empty() {
            out.push_str(&format!("## {}\n\n", text_in(lang, PAGES)));
            for (depth, node) in self.catalog.depth_first()? {
                let title = sources.label(&node.title);
                out.push_str(&format!("{}- ", "  ".repeat(depth)));
                match node.slug.as_deref() {
                    None => out.push_str(&title),
                    Some(slug) => match by_slug.get(slug) {
                        Some(page) => {
                            out.push_str(&format!("[{title}](pages/{})", ctx.page_files[slug]));
                            if !page.summary.trim().is_empty() {
                                out.push_str(" — ");
                                out.push_str(&self.page_sources(sources, slug).rewrite(page.summary.trim(), ctx, &page.base_commit_oid));
                            }
                        }
                        None => {
                            let message = self.unavailable.get(slug).copied().unwrap_or(OMITTED);
                            out.push_str(&format!("{title} ({})", text_in(lang, message)));
                        }
                    },
                }
                out.push('\n');
            }
            out.push('\n');
        }
        if self.mounted_count < self.pages.len() {
            out.push_str(&format!("## {}\n\n", text_in(lang, EXTRA)));
            for page in &self.pages[self.mounted_count..] {
                out.push_str(&format!("- [{}](pages/{})\n", sources.label(&page.title), ctx.page_files[&page.slug]));
            }
            out.push('\n');
        }
        if let Some(graph) = graph && let Some(mermaid) = build_site_dependency_mermaid(&self.pages, graph) {
            out.push_str(&format!("## {}\n\n```mermaid\n{mermaid}```\n\n", text_in(lang, GRAPH)));
        }
        if !self.notes.is_empty() {
            out.push_str(&format!("## {}\n\n", text_in(lang, NOTES)));
            for (note, key) in self.notes.iter().zip(&self.note_keys) {
                out.push_str(&format!("- [`{}`](symbols/{}) ({}) — `{}:L{}`\n", note.symbol_name,
                    ctx.symbol_files[key], note.symbol_kind, note.file_path, note.start_line));
            }
        }
        Ok(out)
    }
}

fn collect_references(markdown: &str, links: &mut BTreeSet<String>) {
    for event in Parser::new_ext(markdown, Options::ENABLE_TABLES) {
        if let Event::Start(Tag::Link { dest_url, .. }) = event && let Some(slug) = parse_wiki_uri(&dest_url) {
            links.insert(slug);
        }
    }
}

fn oid(value: &str) -> &str {
    if value.len() <= 64 && value.bytes().all(|b| b.is_ascii_hexdigit()) { value } else { "?" }
}

#[derive(Clone)]
pub(super) struct Sources {
    repo: Option<std::rc::Rc<git2::Repository>>,
    strict: bool,
    pub policy: WikiAccessPolicy,
    lang: Language,
}

impl Sources {
    pub fn new(repo: &Path, state: &WikiStateRecord, selection: &Selection<'_>) -> Self {
        Self {
            repo: crate::GitService::open_repository(repo).ok().map(std::rc::Rc::new),
            strict: selection.strict,
            policy: WikiAccessPolicy::new(selection.roots.clone(), Default::default()),
            lang: if state.language.starts_with("zh") { Language::ZhCn } else { Language::En },
        }
    }

    pub fn text(&self, message: UiMessage) -> &'static str { text_in(self.lang, message) }

    pub fn baseline(&self, commit: &str) -> String {
        if commit.is_empty() { return String::new(); }
        format!("> {} `{}`\n\n", text_in(self.lang, BASE), oid(commit))
    }

    pub fn label(&self, text: &str) -> String {
        escape_md_label(&text.replace(['\n', '\r', '<', '>', '`'], " "))
    }

    pub fn rewrite(&self, text: &str, ctx: &ExportLinkContext, commit: &str) -> String {
        let result = rewrite_links(text, ctx, Some((self, commit)));
        // 引用式定义、裸协议、行内 HTML 和无效 Markdown 不能以原文绕过目标检查。
        result.split('\n').map(|line| {
            let lower = line.to_ascii_lowercase();
            if ["klado-src:", "klado-wiki:", "klado-sym:"].iter().any(|scheme| lower.contains(scheme)) {
                "[redacted]"
            } else { line }
        }).collect::<Vec<_>>().join("\n")
    }

    pub fn can_link(&self, commit: &str, src: &ParsedSourceUri) -> bool {
        // 旧纯数据格式化接口允许无仓库的示例片段。真实站点和完整提交一律核对 Blob。
        if !self.strict && !matches!(commit.len(), 40 | 64) {
            return self.repo.as_ref().and_then(|repo| repo.workdir())
                .is_none_or(|root| matches!(root.join(&src.file_path).try_exists(), Ok(false)));
        }
        let Some(repo) = self.repo.as_ref() else { return false };
        let Ok(id) = crate::git::object_id::full_oid(repo.object_format(), commit) else { return false };
        let Ok(tree) = repo.find_commit(id).and_then(|commit| commit.tree()) else { return false };
        let Ok(entry) = tree.get_path(Path::new(&src.file_path)) else { return false };
        let Some(root) = repo.workdir() else { return false };
        let Ok((size, _)) = repo.odb().and_then(|odb| odb.read_header(entry.id())) else { return false };
        if !matches!(entry.filemode(), 0o100644 | 0o100755) || size as u64 > crate::git::FULL_FILE_MAX_BYTES {
            return false;
        }
        let mut path = root.to_path_buf();
        for part in src.file_path.split('/') {
            path.push(part);
            let Ok(meta) = path.symlink_metadata() else { return false };
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return false;
                }
            }
            if meta.is_symlink() { return false; }
        }
        let Ok(meta) = path.metadata() else { return false };
        if !meta.is_file() || meta.len() != size as u64 { return false; }
        let Ok(blob) = repo.find_blob(entry.id()) else { return false };
        if blob.is_binary() || src.end_line.or(src.start_line).is_some_and(|line| {
            let bytes = blob.content();
            let total = bytes.iter().filter(|&&b| b == b'\n').count() + usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n"));
            line == 0 || line as usize > total
        }) { return false; }
        use std::io::Read;
        let Ok(file) = std::fs::File::open(path) else { return false };
        let mut bytes = Vec::with_capacity(size);
        file.take(size as u64 + 1).read_to_end(&mut bytes).is_ok() && bytes == blob.content()
    }
}
