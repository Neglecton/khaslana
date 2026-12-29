//! Code Wiki 离线 Markdown 整站导出模块（纯领域层，无 GPUI 依赖）。
//!
//! 导出结构：
//! - `README.md`：仓库 Wiki 导航总索引 + 基于本地代码图谱生成的标准 Mermaid 模块依赖图；
//! - `pages/<slug>.md`：各总览与模块章节正文（自动重写 `klado-wiki://`、`klado-src://`、`klado-sym://` 为通用 Markdown 链接或源码定位标注）；
//! - `symbols/<file>.md`：已缓存的 `ready` 单符号 AI 深度解读笔记。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::types::{Result, domain_ui_resources};

use super::citations::{parse_source_uri, parse_symbol_uri, parse_wiki_uri, percent_encode_uri};
use super::store::WikiStore;
use super::{
    RepoClusterGraph, WikiPageRecord, WikiPageStatus, WikiStateRecord, WikiSymbolNoteRecord,
    wiki_error,
};

/// 离线导出完成摘要。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WikiExportSummary {
    pub output_dir: PathBuf,
    pub page_count: usize,
    pub symbol_note_count: usize,
}

/// 导出单页时内部协议重写上下文。
#[derive(Clone, Debug)]
pub struct ExportLinkContext {
    /// 页面 slug 到实际文件名的映射，写文件与生成链接共用。
    pub page_files: HashMap<String, String>,
    /// 符号限定名 -> `symbols/<filename>.md` 中的安全文件名（不含目录前缀）。
    pub symbol_files: HashMap<String, String>,
    /// 当前输出文件所在目录，决定相对链接的前缀。
    pub subdir: ExportSubdir,
    /// 若导出目录位于仓库根内部，记录 `output_dir` 相对仓库根的目录深度以生成有效的仓库源码相对链接；
    /// 若导出到仓库外部目录，则为 `None`（将 `klado-src://` 转为带行号定位的可读代码文本避免死链）。
    pub repo_relative_prefix_from_output: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportSubdir {
    Root,
    Pages,
    Symbols,
}

/// 在指定父目录下创建独立的离线站点，实际路径见 `WikiExportSummary::output_dir`。
pub fn export_wiki_markdown_site(
    repo_path: &Path,
    data_dir: &Path,
    output_dir: &Path,
) -> Result<WikiExportSummary> {
    let Some(store) = WikiStore::open_if_exists(data_dir, repo_path)? else {
        return Err(wiki_error(domain_ui_resources::WIKI_EXPORT_EMPTY, &[]));
    };
    let state = store.load_state()?.unwrap_or_default();
    let pages = store.load_pages()?;
    let symbol_notes = store.load_ready_symbol_notes()?;
    let cluster_graph = serde_json::from_str::<RepoClusterGraph>(&state.cluster_json).ok();

    export_wiki_records_to_dir(
        repo_path,
        &state,
        &pages,
        &symbol_notes,
        cluster_graph.as_ref(),
        output_dir,
    )
}

/// 纯数据入口（便于单元测试直接验证导出文件树、链接重写与 Mermaid 依赖图）。
pub fn export_wiki_records_to_dir(
    repo_path: &Path,
    state: &WikiStateRecord,
    pages: &[WikiPageRecord],
    symbol_notes: &[WikiSymbolNoteRecord],
    cluster_graph: Option<&RepoClusterGraph>,
    output_dir: &Path,
) -> Result<WikiExportSummary> {
    let ready_pages: Vec<&WikiPageRecord> = pages
        .iter()
        .filter(|p| p.status == WikiPageStatus::Ready && !p.markdown.trim().is_empty())
        .collect();
    if ready_pages.is_empty() && symbol_notes.is_empty() {
        return Err(wiki_error(domain_ui_resources::WIKI_EXPORT_EMPTY, &[]));
    }

    // 仅在所有文件写完后保留新目录。任何中途失败都由 TempDir 回收本次创建的站点。
    std::fs::create_dir_all(output_dir).map_err(map_io_err)?;
    let site = tempfile::Builder::new()
        .prefix("code-wiki-")
        .tempdir_in(output_dir)
        .map_err(map_io_err)?;
    let pages_dir = site.path().join("pages");
    let symbols_dir = site.path().join("symbols");
    std::fs::create_dir(&pages_dir).map_err(map_io_err)?;
    if !symbol_notes.is_empty() {
        std::fs::create_dir(&symbols_dir).map_err(map_io_err)?;
    }

    let mut ctx = ExportLinkContext {
        page_files: assign_filenames(ready_pages.iter().map(|p| p.slug.as_str())),
        symbol_files: assign_filenames(symbol_notes.iter().map(|n| n.qualified_name.as_str())),
        subdir: ExportSubdir::Pages,
        repo_relative_prefix_from_output: compute_repo_relative_prefix(repo_path, site.path()),
    };

    // 1. 写入全部已就绪章节页到 `pages/<slug>.md`。
    for page in &ready_pages {
        let mut doc = String::new();
        doc.push_str(&format!("# {}\n\n", page.title));
        let short_commit = page
            .base_commit_oid
            .get(..7)
            .unwrap_or(&page.base_commit_oid);
        if !short_commit.is_empty() || !page.model.is_empty() {
            doc.push_str(&format!(
                "> Snapshot: `{}` · Branch: `{}` · Model: `{}`\n\n",
                short_commit, state.branch_name, page.model
            ));
        }
        if !page.summary.trim().is_empty() {
            doc.push_str(&rewrite_markdown_for_export(page.summary.trim(), &ctx));
            doc.push_str("\n\n");
        }
        if let Some(graph) = cluster_graph
            && let Some(mermaid) = build_page_dependency_mermaid(page, pages, graph)
        {
            doc.push_str("## Module Dependencies\n\n```mermaid\n");
            doc.push_str(&mermaid);
            doc.push_str("```\n\n");
        }
        let rewritten = rewrite_markdown_for_export(&page.markdown, &ctx);
        doc.push_str(&rewritten);
        if !doc.ends_with('\n') {
            doc.push('\n');
        }
        write_new_file(&pages_dir.join(&ctx.page_files[&page.slug]), &doc)?;
    }

    // 2. 写入已缓存的单符号 AI 深度解读到 `symbols/<file>.md`。
    ctx.subdir = ExportSubdir::Symbols;
    for note in symbol_notes {
        let file_name = &ctx.symbol_files[&note.qualified_name];
        let mut doc = String::new();
        doc.push_str(&format!("# `{}` ({})\n\n", note.symbol_name, note.symbol_kind));
        doc.push_str(&format!(
            "- Qualified Name: `{}`\n- Location: `{}:L{}-L{}`\n",
            note.qualified_name,
            note.file_path,
            note.start_line,
            note.end_line.max(note.start_line)
        ));
        if !note.module_slug.is_empty() && let Some(file) = ctx.page_files.get(&note.module_slug) {
            doc.push_str(&format!(
                "- Module: [{}](../pages/{file})\n",
                escape_md_label(&note.module_slug)
            ));
        }
        doc.push('\n');
        let rewritten = rewrite_markdown_for_export(&note.markdown, &ctx);
        doc.push_str(&rewritten);
        if !doc.ends_with('\n') {
            doc.push('\n');
        }
        write_new_file(&symbols_dir.join(file_name), &doc)?;
    }

    // 3. 写入顶层导航入口 `README.md`（目录树 + 跨模块 Mermaid 依赖总图 + 符号笔记索引）。
    let repo_name = repo_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("Code Wiki");
    ctx.subdir = ExportSubdir::Root;
    let readme = build_export_readme(
        repo_name,
        state,
        &ready_pages,
        symbol_notes,
        &ctx,
        cluster_graph,
    );
    write_new_file(&site.path().join("README.md"), &readme)?;

    Ok(WikiExportSummary {
        output_dir: site.keep(),
        page_count: ready_pages.len(),
        symbol_note_count: symbol_notes.len(),
    })
}

/// 将单篇 Wiki Markdown 中的 `klado-wiki://`、`klado-src://`、`klado-sym://`
/// 按原文偏移逆序替换为离线通用 Markdown 链接或源码位置标注，不破坏表格与排版。
pub fn rewrite_markdown_for_export(markdown: &str, ctx: &ExportLinkContext) -> String {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);

    let mut stack: Vec<(String, usize, String)> = Vec::new();
    let mut replacements: Vec<(Range<usize>, String)> = Vec::new();

    for (event, range) in Parser::new_ext(markdown, options).into_offset_iter() {
        match event {
            Event::Start(Tag::Link { dest_url, .. }) => {
                stack.push((dest_url.into_string(), range.start, String::new()));
            }
            Event::Text(text) | Event::Code(text) => {
                if let Some((_, _, label)) = stack.last_mut() {
                    label.push_str(&text);
                }
            }
            Event::End(TagEnd::Link) => {
                if let Some((dest_url, start, label)) = stack.pop()
                    && stack.is_empty()
                    && start < range.end
                    && range.end <= markdown.len()
                {
                    let display = if label.trim().is_empty() {
                        dest_url.clone()
                    } else {
                        label
                    };
                    if let Some(replacement) = rewrite_single_export_link(&dest_url, &display, ctx) {
                        replacements.push((start..range.end, replacement));
                    }
                }
            }
            _ => {}
        }
    }

    if replacements.is_empty() {
        return markdown.to_string();
    }
    replacements.sort_by(|a, b| b.0.start.cmp(&a.0.start));
    let mut out = markdown.to_string();
    let mut last_start = usize::MAX;
    for (range, text) in replacements {
        if range.end <= last_start && range.start <= range.end && range.end <= out.len() {
            out.replace_range(range.clone(), &text);
            last_start = range.start;
        }
    }
    out
}

fn rewrite_single_export_link(uri: &str, label: &str, ctx: &ExportLinkContext) -> Option<String> {
    let trimmed = uri.trim();
    if let Some(slug) = parse_wiki_uri(trimmed) {
        if let Some(file) = ctx.page_files.get(&slug) {
            let prefix = match ctx.subdir {
                ExportSubdir::Root => "pages/",
                ExportSubdir::Pages => "./",
                ExportSubdir::Symbols => "../pages/",
            };
            return Some(format!("[{}]({prefix}{file})", escape_md_label(label)));
        }
        return Some(format!("`{}`", label.replace('`', "'")));
    }

    if let Some(qn) = parse_symbol_uri(trimmed) {
        if let Some(file_name) = ctx.symbol_files.get(&qn) {
            let prefix = match ctx.subdir {
                ExportSubdir::Root => "symbols/",
                ExportSubdir::Pages => "../symbols/",
                ExportSubdir::Symbols => "./",
            };
            return Some(format!(
                "[{}]({}{})",
                escape_md_label(label),
                prefix,
                file_name
            ));
        }
        return Some(format!("`{}`", qn.replace('`', "'")));
    }

    if let Some(src) = parse_source_uri(trimmed) {
        let loc_fragment = match (src.start_line, src.end_line) {
            (Some(s), Some(e)) if e > s => format!("#L{s}-L{e}"),
            (Some(s), _) => format!("#L{s}"),
            _ => String::new(),
        };
        if let Some(ref repo_prefix) = ctx.repo_relative_prefix_from_output {
            // `pages/` 和 `symbols/` 均比 `output_dir` 多一层目录，需额外多一级 `../`。
            let up = if ctx.subdir == ExportSubdir::Root { "" } else { "../" };
            return Some(format!(
                "[{}]({up}{repo_prefix}{}{loc_fragment})",
                escape_md_label(label),
                percent_encode_uri(&src.file_path, true)
            ));
        }
        let loc_display = match (src.start_line, src.end_line) {
            (Some(s), Some(e)) if e > s => format!("{}:L{s}-L{e}", src.file_path),
            (Some(s), _) => format!("{}:L{s}", src.file_path),
            _ => src.file_path,
        };
        return Some(format!(
            "`{}` (`{loc_display}`)",
            label.replace('`', "'")
        ));
    }

    None
}

/// 基于 `RepoClusterGraph` 构建标准 Mermaid `graph LR` 全站模块依赖图（供外部阅读器渲染）。
pub fn build_site_dependency_mermaid(
    pages: &[&WikiPageRecord],
    graph: &RepoClusterGraph,
) -> Option<String> {
    let mut cluster_to_page: HashMap<&str, &WikiPageRecord> = HashMap::new();
    for page in pages {
        for cid in &page.cluster_ids {
            cluster_to_page.entry(cid.as_str()).or_insert(*page);
        }
    }

    let mut edges: BTreeSet<(String, String, usize)> = BTreeSet::new();
    let mut node_labels: HashMap<String, String> = HashMap::new();
    for cluster in &graph.clusters {
        let (src_id, src_title) = match cluster_to_page.get(cluster.id.as_str()) {
            Some(p) => (mermaid_node_id(&p.slug), p.title.clone()),
            None => (mermaid_node_id(&cluster.id), cluster.suggested_name.clone()),
        };
        node_labels.entry(src_id.clone()).or_insert(src_title);
        for dep in cluster.outbound_deps.iter().take(4) {
            let (dst_id, dst_title) = match cluster_to_page.get(dep.target_cluster_id.as_str()) {
                Some(p) => (mermaid_node_id(&p.slug), p.title.clone()),
                None => {
                    let name = graph
                        .clusters
                        .iter()
                        .find(|c| c.id == dep.target_cluster_id)
                        .map(|c| c.suggested_name.clone())
                        .unwrap_or_else(|| dep.target_cluster_id.clone());
                    (mermaid_node_id(&dep.target_cluster_id), name)
                }
            };
            if src_id != dst_id {
                node_labels.entry(dst_id.clone()).or_insert(dst_title);
                edges.insert((src_id.clone(), dst_id, dep.edge_count));
            }
        }
    }

    if edges.is_empty() {
        return None;
    }

    let mut out = String::from("graph LR\n");
    let mut sorted_nodes: Vec<(String, String)> = node_labels.into_iter().collect();
    sorted_nodes.sort_by(|a, b| a.0.cmp(&b.0));
    for (id, label) in sorted_nodes {
        out.push_str(&format!("    {id}[\"{}\"]\n", escape_mermaid_label(&label)));
    }
    for (src, dst, count) in edges {
        out.push_str(&format!("    {src} -->|{count}| {dst}\n"));
    }
    Some(out)
}

fn build_page_dependency_mermaid(
    page: &WikiPageRecord,
    all_pages: &[WikiPageRecord],
    graph: &RepoClusterGraph,
) -> Option<String> {
    if page.cluster_ids.is_empty() {
        return None;
    }
    let bound: HashSet<&str> = page.cluster_ids.iter().map(String::as_str).collect();
    let self_id = mermaid_node_id(&page.slug);
    let mut out = String::from("graph LR\n");
    out.push_str(&format!(
        "    {self_id}[\"{}\"]\n",
        escape_mermaid_label(&page.title)
    ));
    let mut edge_count = 0usize;
    let mut declared = HashSet::new();
    declared.insert(self_id.clone());

    for cluster in graph.clusters.iter().filter(|c| bound.contains(c.id.as_str())) {
        for dep in cluster.inbound_deps.iter().take(4) {
            if let Some(target) = all_pages
                .iter()
                .find(|p| p.slug != page.slug && p.cluster_ids.iter().any(|id| id == &dep.target_cluster_id))
            {
                let tid = mermaid_node_id(&target.slug);
                if declared.insert(tid.clone()) {
                    out.push_str(&format!(
                        "    {tid}[\"{}\"]\n",
                        escape_mermaid_label(&target.title)
                    ));
                }
                out.push_str(&format!("    {tid} -->|{}| {self_id}\n", dep.edge_count));
                edge_count += 1;
            }
        }
        for dep in cluster.outbound_deps.iter().take(4) {
            if let Some(target) = all_pages
                .iter()
                .find(|p| p.slug != page.slug && p.cluster_ids.iter().any(|id| id == &dep.target_cluster_id))
            {
                let tid = mermaid_node_id(&target.slug);
                if declared.insert(tid.clone()) {
                    out.push_str(&format!(
                        "    {tid}[\"{}\"]\n",
                        escape_mermaid_label(&target.title)
                    ));
                }
                out.push_str(&format!("    {self_id} -->|{}| {tid}\n", dep.edge_count));
                edge_count += 1;
            }
        }
    }
    (edge_count > 0).then_some(out)
}

fn build_export_readme(
    repo_name: &str,
    state: &WikiStateRecord,
    ready_pages: &[&WikiPageRecord],
    symbol_notes: &[WikiSymbolNoteRecord],
    ctx: &ExportLinkContext,
    cluster_graph: Option<&RepoClusterGraph>,
) -> String {
    let mut out = format!("# {repo_name} — Code Wiki\n\n");
    let short_oid = state
        .outline_commit_oid
        .get(..7)
        .unwrap_or(&state.outline_commit_oid);
    if !state.branch_name.is_empty() || !short_oid.is_empty() {
        out.push_str(&format!(
            "- Branch: `{}`\n- Baseline Commit: `{}`\n- Language: `{}`\n\n",
            state.branch_name, short_oid, state.language
        ));
    }

    if !ready_pages.is_empty() {
        out.push_str("## Pages\n\n");
        for page in ready_pages {
            let indent = if page.parent_slug.is_some() { "  " } else { "" };
            let file = &ctx.page_files[&page.slug];
            let title = escape_md_label(&page.title);
            out.push_str(&format!("{indent}- [{title}](pages/{file})"));
            if !page.summary.trim().is_empty() {
                out.push_str(" — ");
                out.push_str(&rewrite_markdown_for_export(page.summary.trim(), ctx));
            }
            out.push('\n');
        }
        out.push('\n');
    }

    if let Some(graph) = cluster_graph
        && let Some(mermaid) = build_site_dependency_mermaid(ready_pages, graph)
    {
        out.push_str("## Module Dependency Graph\n\n```mermaid\n");
        out.push_str(&mermaid);
        out.push_str("```\n\n");
    }

    if !symbol_notes.is_empty() {
        out.push_str("## Symbol Deep-Dive Notes\n\n");
        for note in symbol_notes {
            if let Some(file_name) = ctx.symbol_files.get(&note.qualified_name) {
                out.push_str(&format!(
                    "- [`{}`](symbols/{file_name}) ({}) — `{}:L{}`\n",
                    note.symbol_name, note.symbol_kind, note.file_path, note.start_line
                ));
            }
        }
        out.push('\n');
    }

    out
}

fn write_new_file(path: &Path, content: &str) -> Result<()> {
    // 即使纯数据入口传入了重复的业务主键，也不能覆盖已经写出的正文。
    std::fs::File::create_new(path)
        .and_then(|mut file| file.write_all(content.as_bytes()))
        .map_err(map_io_err)
}

const MAX_STEM_LEN: usize = 80;

fn assign_filenames<'a>(keys: impl Iterator<Item = &'a str>) -> HashMap<String, String> {
    let mut used = HashSet::new();
    let mut map = HashMap::new();
    for key in keys {
        let base = sanitize_filename(key);
        let mut candidate = format!("{base}.md");
        let mut suffix = 2usize;
        while !used.insert(candidate.clone()) {
            // 清洗后仅有 ASCII。截断时给后缀留位，并与天然带数字的文件名一起查重。
            let tail = format!("-{suffix}");
            let stem = &base[..base.len().min(MAX_STEM_LEN - tail.len())];
            candidate = format!("{}{tail}.md", stem.trim_end_matches('-'));
            suffix += 1;
        }
        map.insert(key.to_owned(), candidate);
    }
    map
}

fn compute_repo_relative_prefix(repo_path: &Path, output_dir: &Path) -> Option<String> {
    let repo_canon = std::fs::canonicalize(repo_path).unwrap_or_else(|_| repo_path.to_path_buf());
    let out_canon = std::fs::canonicalize(output_dir).unwrap_or_else(|_| output_dir.to_path_buf());
    let rel = out_canon.strip_prefix(&repo_canon).ok()?;
    let depth = rel
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    Some("../".repeat(depth))
}

fn sanitize_filename(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.truncate(MAX_STEM_LEN);
    let stem = out.trim_end_matches('-');
    // Windows 设备名即使加了 .md 也不能当作普通文件使用。
    match stem {
        "" => "item".to_string(),
        "con" | "prn" | "aux" | "nul" => format!("_{stem}"),
        _ if stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.as_bytes()[3].is_ascii_digit() => format!("_{stem}"),
        _ => stem.to_string(),
    }
}

fn mermaid_node_id(raw: &str) -> String {
    let mut out = String::from("n_");
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('_');
        }
    }
    out
}

fn escape_mermaid_label(raw: &str) -> String {
    raw.replace('"', "'").replace('\n', " ")
}

fn escape_md_label(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]")
}

fn map_io_err(err: std::io::Error) -> crate::types::GitError {
    wiki_error(
        domain_ui_resources::WIKI_EXPORT_IO_FAILED,
        &[("error", &err.to_string())],
    )
}
