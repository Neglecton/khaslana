//! 导航属于当前目录。阅读、复制和导出时再合并，不回写历史正文或发给模型。

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};

use super::{
    CatalogNode, ChapterContext, GUIDE_CHAPTER, GUIDE_CONTENT, MODULE_GUIDE, WikiCatalog,
    WikiPageKind, WikiPageRecord, configured_roots, covers,
};
use crate::language::Language;
use crate::types::Result;
use crate::ui_i18n::text_in;
use crate::wiki::citations::parse_wiki_uri;

const MAX_SIBLINGS: usize = 4;

/// 总览以整棵树为入口，模块只看自身子树。节点数组仅保证同级顺序，不能按相邻下标推断父子。
struct Chapters<'a> {
    catalog: &'a WikiCatalog,
    nodes: Vec<(usize, &'a CatalogNode)>,
    current: Option<usize>,
    roots: Vec<String>,
    scope: &'a [String],
    generated: &'a [String],
}

impl<'a> Chapters<'a> {
    fn new(catalog: &'a WikiCatalog, slug: &str, nodes: Vec<(usize, &'a CatalogNode)>) -> Result<Option<Self>> {
        let roots = configured_roots(&catalog.config_json)?;
        let scope = catalog.specs.get(slug).map(|s| s.roots.as_slice()).unwrap_or_default();
        let generated = catalog.generated_roots.get(slug).map(Vec::as_slice).unwrap_or_default();
        let current = if slug == "overview" {
            None
        } else {
            let Some(index) = nodes.iter().position(|(_, n)| n.slug.as_deref() == Some(slug)) else { return Ok(None) };
            if !covers(&roots, scope) { return Ok(None); }
            Some(index)
        };
        Ok(Some(Self { catalog, nodes, current, roots, scope, generated }))
    }

    /// 导出会逐页调用。叶子只需核对祖先链，避免为每个叶子重建整树的散列表。
    /// 旧库的超深链和损坏的环交给统一的非递归校验，限制反向查找次数。
    fn for_reading(catalog: &'a WikiCatalog, page: &WikiPageRecord) -> Result<Option<Self>> {
        if page.kind == WikiPageKind::Module {
            let Some(mut node) = catalog.nodes.iter().find(|n| n.slug.as_ref() == Some(&page.slug)) else { return Ok(None) };
            if !catalog.nodes.iter().any(|n| n.parent.as_ref() == Some(&node.id)) {
                let mut chain = vec![node];
                while let Some(id) = &node.parent {
                    if chain.len() >= crate::wiki::planning::MAX_DEPTH {
                        return Self::new(catalog, &page.slug, catalog.depth_first()?);
                    }
                    let Some(parent) = catalog.nodes.iter().find(|n| &n.id == id) else { return Ok(None) };
                    chain.push(parent);
                    node = parent;
                }
                if !chain[1..].iter().any(|n| n.slug.is_some()) { return Ok(None); }
                return Self::new(catalog, &page.slug, chain.into_iter().rev().enumerate().collect());
            }
        }
        Self::new(catalog, &page.slug, catalog.depth_first()?)
    }

    fn parent(&self) -> Option<&'a CatalogNode> {
        let index = self.current?;
        let mut depth = self.nodes[index].0;
        for &(level, node) in self.nodes[..index].iter().rev() {
            if level >= depth { continue; }
            depth = level;
            if node.slug.is_some() { return Some(node); }
        }
        None
    }

    /// 只穿透纯分组。遇到文档后整个分支由该页负责，过滤掉的文档也不能冒充纯分组。
    fn visit_children(&self, mut visit: impl FnMut(&'a CatalogNode, &[Option<&'a CatalogNode>])) {
        let (start, base) = self.current.map(|i| (i + 1, self.nodes[i].0 + 1)).unwrap_or_default();
        let mut groups = Vec::new();
        for &(depth, node) in &self.nodes[start..] {
            let Some(level) = depth.checked_sub(base) else { break };
            if level > groups.len() { continue; }
            groups.truncate(level);
            match node.slug.as_deref() {
                None => groups.push(Some(node)),
                // 兼容旧树把一级模块挂在总览节点下的布局，不能让总览遮住自己的入口。
                Some("overview") if self.current.is_none() => groups.push(None),
                Some(_) => visit(node, &groups),
            }
        }
    }

    fn identity(&self, slug: &'a str) -> &'a str {
        self.catalog.page_ids.get(slug).map(String::as_str).unwrap_or(slug)
    }

    fn seen(&self) -> HashSet<&'a str> {
        let mut seen = HashSet::from([self.identity("overview")]);
        if let Some(index) = self.current && let Some(slug) = self.nodes[index].1.slug.as_deref() {
            seen.insert(self.identity(slug));
        }
        seen
    }

    fn link(&self, node: &'a CatalogNode, seen: &mut HashSet<&'a str>) -> Option<&'a str> {
        let slug = node.slug.as_deref()?;
        let target = self.catalog.specs.get(slug).map(|s| s.roots.as_slice()).unwrap_or_default();
        if !covers(&self.roots, target) || !covers(self.scope, target)
            || parse_wiki_uri(&format!("klado-wiki://{slug}")).as_deref() != Some(slug)
            || !seen.insert(self.identity(slug))
        {
            return None;
        }
        Some(slug)
    }

    /// 正文可能来自旧规格。阅读和导出不能借当前规格扩大上次成功生成时的范围。
    fn reading_link(&self, node: &'a CatalogNode, seen: &mut HashSet<&'a str>) -> Option<&'a str> {
        let slug = node.slug.as_deref()?;
        let target = self.catalog.specs.get(slug).map(|s| s.roots.as_slice()).unwrap_or_default();
        if !covers(self.generated, target) || self.catalog.generated_roots.get(slug).is_some_and(|r| !covers(target, r)) {
            return None;
        }
        self.link(node, seen)
    }
}

impl WikiCatalog {
    /// 生成只使用当前规格允许的目录标题。未挂载的文件解读、旧文和总览不获得模块关系。
    pub fn chapter_context(&self, slug: &str) -> Result<ChapterContext> {
        let mut context = ChapterContext::default();
        if slug == "overview" || !self.nodes.iter().any(|node| node.slug.as_deref() == Some(slug)) { return Ok(context); }
        let Some(tree) = Chapters::new(self, slug, self.depth_first()?)? else { return Ok(context) };
        let Some(index) = tree.current else { return Ok(context) };
        let mut seen = tree.seen();
        if let Some(node) = tree.parent() && let Some(slug) = tree.link(node, &mut seen) {
            context.parent = Some((slug.to_owned(), node.title.clone()));
        }
        tree.visit_children(|node, _| {
            if let Some(slug) = tree.link(node, &mut seen) {
                context.children.push((slug.to_owned(), node.title.clone()));
            }
        });
        context.is_parent = !context.children.is_empty();

        // 根级散页没有共同的业务分组。邻页只取同一直接父节点下靠近当前项的少量文档。
        let current = tree.nodes[index].1;
        if current.parent.is_some() {
            let mut nearby = VecDeque::with_capacity(MAX_SIBLINGS);
            let mut following = 0;
            for (i, &(_, node)) in tree.nodes.iter().enumerate() {
                if node.parent != current.parent || i == index { continue; }
                let Some(slug) = tree.link(node, &mut seen) else { continue };
                if nearby.len() == MAX_SIBLINGS { nearby.pop_front(); }
                nearby.push_back((slug, &node.title));
                if i > index {
                    following += 1;
                    if following >= MAX_SIBLINGS / 2 && nearby.len() == MAX_SIBLINGS { break; }
                }
            }
            context.siblings = nearby.into_iter().map(|(slug, title)| (slug.to_owned(), title.clone())).collect();
        }
        Ok(context)
    }

    /// 先给每个一级主题一个查证起点，再轮流补充其余章节，避免大分组挤掉后面的主题。
    /// 只使用当前树和生成规格，不发送旧正文、规划指令或永久 ID。
    pub fn overview_topics(&self) -> crate::types::Result<Vec<(String, String)>> {
        let mut counts = HashMap::new();
        let mut root = "";
        let mut topics = Vec::new();
        for (depth, node) in self.depth_first()? {
            if depth == 0 { root = &node.id; }
            let Some(slug) = node.slug.as_deref().filter(|s| *s != "overview") else { continue };
            let Some(spec) = self.specs.get(slug) else { continue };
            let Some(path) = spec.evidence.iter().find(|p| super::safe_path(p) && super::includes(&spec.roots, p)) else { continue };
            let rank = counts.entry(root).or_insert(0usize);
            topics.push((*rank, &node.title, path));
            *rank += 1;
        }
        topics.sort_by_key(|(rank, ..)| *rank);
        let mut remaining = 6_144usize;
        Ok(topics.into_iter().filter_map(|(_, title, path)| {
            remaining = remaining.checked_sub(title.len() + path.len() + 8)?;
            Some((title.clone(), path.clone()))
        }).collect())
    }

    pub fn reading_markdown<'a, 'p>(
        &self, page: &'a WikiPageRecord, pages: impl IntoIterator<Item = &'p WikiPageRecord>,
    ) -> Cow<'a, str> {
        let mut body = Cow::Borrowed(page.markdown.as_str());
        let has_body = !body.trim().is_empty();
        if !has_body && page.kind == WikiPageKind::Overview { return body; }
        let Ok(Some(tree)) = Chapters::for_reading(self, page) else { return body };
        if page.kind == WikiPageKind::Overview && page.prompt_version < crate::wiki::WIKI_OVERVIEW_SOURCE_LINKS_VERSION {
            body = crate::wiki::citations::overview_source_links(&page.markdown, |path| {
                super::safe_path(path) && [&tree.roots[..], tree.scope, tree.generated].iter().all(|roots| super::includes(roots, path))
            });
        }
        // 阅读可以进入待生成页，导出只允许使用调用方已筛选的页面，不能从规格补回缺席的目标。
        let mut pages = pages.into_iter().filter(|p| p.kind == WikiPageKind::Module);
        let mut seen = tree.seen();
        let has_children = tree.current.is_none_or(|i| tree.nodes.get(i + 1).is_some_and(|(depth, _)| *depth > tree.nodes[i].0));
        if !has_children {
            if has_body && let Some(node) = tree.parent() && let Some(slug) = tree.reading_link(node, &mut seen)
                && pages.any(|p| p.slug == slug)
            {
                append_parent(&mut body, slug, node);
            }
            return body;
        }
        let by_slug: HashMap<_, _> = pages.map(|p| (p.slug.as_str(), p)).collect();
        if has_body && let Some(node) = tree.parent() && node.slug.as_deref().is_some_and(|slug| by_slug.contains_key(slug))
            && let Some(slug) = tree.reading_link(node, &mut seen)
        {
            append_parent(&mut body, slug, node);
        }
        let language = if page.language.starts_with("en") { Language::En } else { Language::ZhCn };
        let mut last_group = None;
        let mut first = true;
        tree.visit_children(|node, groups| {
            let Some(target) = node.slug.as_deref().and_then(|slug| by_slug.get(slug)) else { return };
            let Some(slug) = tree.reading_link(node, &mut seen) else { return };
            if first {
                // 失败或待生成的父页也能进入子页。直到有可用目标才生成导读，保持空叶子及状态不变。
                if has_body { body.to_mut().push_str("\n\n"); } else { body = Cow::Owned(String::new()); }
                body.to_mut().push_str(&format!("## {}\n", text_in(language, MODULE_GUIDE)));
            }
            // 分组只在首个可跳转的子页前出现，深层分组合为一行，避免多级缩进挤占窄窗。
            let group = groups.iter().flatten().next_back().map(|n| n.id.as_str());
            if group != last_group || first {
                if group.is_some() {
                    let label = groups.iter().flatten().map(|n| inline(&n.title, 80)).collect::<Vec<_>>().join(" / ");
                    body.to_mut().push_str(&format!("\n### {label}\n"));
                }
                body.to_mut().push_str(&format!("\n| {} | {} |\n| --- | --- |\n",
                    text_in(language, GUIDE_CHAPTER), text_in(language, GUIDE_CONTENT)));
                last_group = group;
                first = false;
            }
            let title = inline(&node.title, 120);
            let summary = self.specs.get(slug).map(|s| s.summary.trim()).filter(|s| !s.is_empty())
                .unwrap_or_else(|| target.summary.trim());
            let description = if summary.is_empty() || summary == node.title.trim() {
                "—".into()
            } else { inline(chapter_topic(summary), 96) };
            body.to_mut().push_str(&format!("| [{title}](klado-wiki://{slug}) | {description} |\n"));
        });
        body
    }
}

fn append_parent(body: &mut Cow<'_, str>, slug: &str, node: &CatalogNode) {
    let title = inline(&node.title, 120);
    body.to_mut().push_str(&format!("\n\n↑ [{title}](klado-wiki://{slug})\n"));
}

// 早期规划器将查证任务写成摘要。只在导读中去掉这类指令前缀，保留原始生成规格。
fn chapter_topic(summary: &str) -> &str {
    if let Some(topic) = summary.strip_prefix("核实").and_then(|s| s.strip_suffix('。'))
        && !topic.trim().is_empty()
    {
        return topic.trim();
    }
    if let Some(topic) = summary.strip_prefix("Verify ").and_then(|s| s.strip_suffix('.'))
        && !topic.trim().is_empty()
    {
        return topic.trim();
    }
    summary
}

// 标题和摘要是纯文本，不能在导航中额外引入 Markdown 链接或块级结构。
fn inline(text: &str, limit: usize) -> String {
    let mut out = String::new();
    for (i, c) in text.trim().chars().enumerate() {
        if i == limit { out.push('…'); break; }
        if matches!(c, '\\' | '[' | ']' | '`' | '*' | '_' | '<' | '>' | '~' | '&' | '|') { out.push('\\'); }
        out.push(if c.is_whitespace() { ' ' } else { c });
    }
    out
}
