//! 阶段 4：引文 URI 编解码、敏感路径拒读、`browse_file_content` 同口径行号校验与原文区间降级。
//!
//! 关键约束：
//! 1. 行号上限校验必须复用 `GitService::browse_file_content(..., DiffEncodingChoice::Auto)`，
//!    确保 GBK / Big5 / CRLF 文件的校验行数与分支浏览实际展示行号完全一致；
//! 2. 校验失败的引文与非白名单外链通过 `pulldown_cmark::Parser::into_offset_iter`
//!    按字节区间逆序替换原文，绝不重新序列化整篇 Markdown；
//! 3. `klado-wiki://` 仅校验合法 slug 格式，页面存在性留待渲染时对照当前大纲动态检查。

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

use git2::Repository;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::code_index::open_read_only_if_exists;
use crate::git::GitService;
use crate::types::{DiffEncodingChoice, Result};

use super::{
    CitationKind, InvalidCitation, VerifiedCitation, WikiDepKind, WikiPageDep, is_sensitive_path,
};

/// 单页引文验证与清洗结果。
#[derive(Clone, Debug, Default)]
pub struct CitationVerifyOutcome {
    /// 已将非法引文与禁用协议按原文区间降级后的最终 Markdown。
    pub sanitized_markdown: String,
    /// 通过校验的源码与符号引文列表（去重，用于页尾源码证据区）。
    pub verified: Vec<VerifiedCitation>,
    /// 未通过校验并已降级的引文明细。
    pub invalid: Vec<InvalidCitation>,
    /// 待写入 `wiki_page_deps` 的完整依赖集合（含 `owned_file`、`cited_file`、`cited_symbol`）。
    pub deps: Vec<WikiPageDep>,
}

/// 解析后的源码引文结构。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedSourceUri {
    pub file_path: String,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
}

/// 对 URI 路径段或符号限定名执行 RFC 3986 风格百分号编码（保留 `:`、`/` 与常见安全符号，避免 CommonMark 截断）。
pub fn percent_encode_uri(input: &str, preserve_slash: bool) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        // 放行 `:` 以兼容 `khaslana::tasks::TaskExecutor` 等限定名，避免无谓触发全文链接改写。
        let safe = byte.is_ascii_alphanumeric()
            || matches!(*byte, b'-' | b'_' | b'.' | b'~' | b':')
            || (preserve_slash && *byte == b'/');
        if safe {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// 百分号解码（无效转义序列保留原字节，返回 UTF-8 文本）。
pub fn percent_decode_uri(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 构造规范化的 `klado-src://` 内部 URI。
pub fn format_source_uri(file_path: &str, start_line: Option<u32>, end_line: Option<u32>) -> String {
    let encoded = percent_encode_uri(&file_path.replace('\\', "/"), true);
    match (start_line, end_line) {
        (Some(s), Some(e)) if e > s => format!("klado-src://{encoded}#L{s}-L{e}"),
        (Some(s), _) => format!("klado-src://{encoded}#L{s}"),
        _ => format!("klado-src://{encoded}"),
    }
}

/// 构造规范化的 `klado-sym://` 内部 URI。
pub fn format_symbol_uri(qualified_name: &str) -> String {
    format!("klado-sym://{}", percent_encode_uri(qualified_name, false))
}

/// 解析 `klado-src://<encoded_path>[#L<start>[-L<end>]]`。
pub fn parse_source_uri(uri: &str) -> Option<ParsedSourceUri> {
    let rest = uri.strip_prefix("klado-src://")?;
    let (raw_path, fragment) = match rest.split_once('#') {
        Some((p, f)) => (p, Some(f)),
        None => (rest, None),
    };
    let decoded_path = percent_decode_uri(raw_path)
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string();
    if !is_safe_relative_path(&decoded_path) {
        return None;
    }
    let (start_line, end_line) = match fragment {
        None | Some("") => (None, None),
        Some(frag) => parse_line_fragment(frag)?,
    };
    Some(ParsedSourceUri {
        file_path: decoded_path,
        start_line,
        end_line,
    })
}

/// 解析 `klado-sym://<encoded_qualified_name>`。
pub fn parse_symbol_uri(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("klado-sym://")?;
    let decoded = percent_decode_uri(rest).trim().to_string();
    (!decoded.is_empty()).then_some(decoded)
}

/// 解析 `klado-wiki://<slug>`。
pub fn parse_wiki_uri(uri: &str) -> Option<String> {
    let slug = uri.strip_prefix("klado-wiki://")?.trim();
    if !slug.is_empty()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        Some(slug.to_string())
    } else {
        None
    }
}

/// 仅还原被反引号完整包住的独立源码链接。代码块、链接标签中的代码和普通示例保持原样。
/// 新生成的正文随后正常核验提交与行号，历史总览只在阅读时按其路径范围处理。
pub(super) fn overview_source_links(markdown: &str, allowed: impl Fn(&str) -> bool) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if !markdown.contains("`[") || !markdown.contains("](klado-src://") { return Cow::Borrowed(markdown); }
    let mut replacements = Vec::new();
    let mut nested = 0usize;
    for (event, range) in Parser::new_ext(markdown, Options::ENABLE_TABLES).into_offset_iter() {
        match event {
            Event::Start(Tag::Link { .. } | Tag::Image { .. }) => nested += 1,
            Event::End(TagEnd::Link | TagEnd::Image) => nested = nested.saturating_sub(1),
            Event::Code(text) if nested == 0 && text.starts_with('[') && text.ends_with(')') => {
                let Some((label, uri)) = text[1..text.len() - 1].split_once("](") else { continue };
                if label.trim().is_empty() || label.contains(['[', ']', '`', '\\', '<', '>', '|'])
                    || uri.contains(['(', ')', '`', '|']) || uri.chars().any(char::is_whitespace) { continue; }
                if let Some(src) = parse_source_uri(uri) && src.start_line.is_some() && allowed(&src.file_path) {
                    replacements.push((range, text.into_string()));
                }
            }
            _ => {}
        }
    }
    if replacements.is_empty() { Cow::Borrowed(markdown) }
    else { Cow::Owned(apply_range_replacements(markdown, replacements)) }
}

/// 对一篇生成出的 Markdown 执行 0 Token 引文核验、非法引文原文区间降级，并汇总依赖项。
pub fn verify_and_sanitize_markdown(
    git_service: &GitService,
    repo: &Repository,
    commit_oid: &str,
    snapshot_db: Option<&Path>,
    page_slug: &str,
    owned_files: &[String],
    markdown: &str,
) -> Result<CitationVerifyOutcome> {
    let oid = crate::git::object_id::full_oid(repo.object_format(), commit_oid)?;
    let tree = repo.find_commit(oid)?.tree()?;

    // 同一文件在同一页多次引用时缓存其行数、二进制标记与 blob OID，避免重复解码。
    let mut file_cache: HashMap<String, Option<CachedFileMeta>> = HashMap::new();
    let mut verified: Vec<VerifiedCitation> = Vec::new();
    let mut verified_keys: HashSet<String> = HashSet::new();
    let mut invalid: Vec<InvalidCitation> = Vec::new();
    let mut deps_set: HashSet<WikiPageDep> = HashSet::new();
    let mut replacements: Vec<(Range<usize>, String)> = Vec::new();

    // 1. 先把 `owned_files` 写入依赖集合（过滤敏感路径与目标树中不存在的路径）。
    for raw_owned in owned_files {
        let rel = raw_owned.replace('\\', "/");
        if !is_safe_relative_path(&rel) || is_sensitive_path(&rel) {
            continue;
        }
        if let Some(blob_oid) = lookup_blob_oid(&tree, &rel) {
            deps_set.insert(WikiPageDep {
                page_slug: page_slug.to_string(),
                dep_kind: WikiDepKind::OwnedFile,
                dep_key: rel.clone(),
                file_path: rel,
                start_line: 0,
                end_line: 0,
                blob_oid,
            });
        }
    }

    // 2. 使用 `into_offset_iter` 收集全部 Markdown 链接的原文范围与展示文字。
    let links = collect_markdown_links(markdown);
    for link in links {
        let uri = link.dest_url.trim();
        let display = if link.label.trim().is_empty() {
            uri.to_string()
        } else {
            link.label.clone()
        };
        let in_table = is_inside_markdown_table_line(markdown, link.range.start);

        if let Some(parsed) = parse_source_uri(uri) {
            if is_sensitive_path(&parsed.file_path) {
                invalid.push(InvalidCitation {
                    raw_uri: uri.to_string(),
                    label: display.clone(),
                    reason: "sensitive_path_blocked".into(),
                });
                replacements.push((link.range, degrade_to_code_text(&display, in_table)));
                continue;
            }
            let meta = load_cached_file_meta(
                &mut file_cache,
                git_service,
                repo,
                &tree,
                commit_oid,
                &parsed.file_path,
            );
            let Some(meta) = meta else {
                invalid.push(InvalidCitation {
                    raw_uri: uri.to_string(),
                    label: display.clone(),
                    reason: "file_not_found_in_commit".into(),
                });
                replacements.push((link.range, degrade_to_code_text(&display, in_table)));
                continue;
            };
            let checked_lines = match (parsed.start_line, parsed.end_line) {
                (None, _) => Some((None, None)),
                (Some(start), opt_end) => {
                    if meta.is_binary || meta.line_count == 0 || start == 0 || start > meta.line_count {
                        None
                    } else {
                        // 起始行合法但结束行略微越界时钳制到文件末行，避免轻微行数估算误差导致整条失效。
                        let end = opt_end
                            .unwrap_or(start)
                            .clamp(start, meta.line_count);
                        Some((Some(start), Some(end)))
                    }
                }
            };
            let Some((start_line, end_line)) = checked_lines else {
                invalid.push(InvalidCitation {
                    raw_uri: uri.to_string(),
                    label: display.clone(),
                    reason: "line_out_of_range".into(),
                });
                replacements.push((link.range, degrade_to_code_text(&display, in_table)));
                continue;
            };

            let canonical_uri = format_source_uri(&parsed.file_path, start_line, end_line);
            if canonical_uri != uri {
                let raw_link = &markdown[link.range.clone()];
                replacements.push((
                    link.range,
                    rewrite_markdown_link_dest(raw_link, &display, &canonical_uri, in_table),
                ));
            }
            if verified_keys.insert(canonical_uri.clone()) {
                verified.push(VerifiedCitation {
                    kind: CitationKind::Source,
                    label: display,
                    uri: canonical_uri,
                    file_path: parsed.file_path.clone(),
                    start_line,
                    end_line,
                    qualified_name: None,
                });
            }
            deps_set.insert(WikiPageDep {
                page_slug: page_slug.to_string(),
                dep_kind: WikiDepKind::CitedFile,
                dep_key: parsed.file_path.clone(),
                file_path: parsed.file_path,
                start_line: start_line.unwrap_or(0),
                end_line: end_line.unwrap_or(0),
                blob_oid: meta.blob_oid,
            });
        } else if let Some(sym_query) = parse_symbol_uri(uri) {
            let resolved = resolve_symbol_in_snapshot(snapshot_db, &sym_query);
            let Some(sym) = resolved else {
                invalid.push(InvalidCitation {
                    raw_uri: uri.to_string(),
                    label: display.clone(),
                    reason: "symbol_not_found_in_snapshot".into(),
                });
                replacements.push((link.range, degrade_to_code_text(&display, in_table)));
                continue;
            };
            if !is_safe_relative_path(&sym.file_path) || is_sensitive_path(&sym.file_path) {
                invalid.push(InvalidCitation {
                    raw_uri: uri.to_string(),
                    label: display.clone(),
                    reason: "sensitive_or_invalid_symbol_file".into(),
                });
                replacements.push((link.range, degrade_to_code_text(&display, in_table)));
                continue;
            }
            let blob_oid = lookup_blob_oid(&tree, &sym.file_path).unwrap_or_default();
            let canonical_uri = format_symbol_uri(&sym.qualified_name);
            if canonical_uri != uri {
                let raw_link = &markdown[link.range.clone()];
                replacements.push((
                    link.range,
                    rewrite_markdown_link_dest(raw_link, &display, &canonical_uri, in_table),
                ));
            }
            if verified_keys.insert(canonical_uri.clone()) {
                verified.push(VerifiedCitation {
                    kind: CitationKind::Symbol,
                    label: display,
                    uri: canonical_uri,
                    file_path: sym.file_path.clone(),
                    start_line: (sym.start_line > 0).then_some(sym.start_line),
                    end_line: (sym.end_line > 0).then_some(sym.end_line),
                    qualified_name: Some(sym.qualified_name.clone()),
                });
            }
            deps_set.insert(WikiPageDep {
                page_slug: page_slug.to_string(),
                dep_kind: WikiDepKind::CitedSymbol,
                dep_key: sym.qualified_name,
                file_path: sym.file_path,
                start_line: sym.start_line,
                end_line: sym.end_line,
                blob_oid,
            });
        } else if parse_wiki_uri(uri).is_some() {
            // 合法站内 `klado-wiki://<slug>` 保留；目标页是否存在由渲染层按当前大纲动态核对。
        } else if uri.starts_with("http://") || uri.starts_with("https://") {
            // MVP 外链不产生无确认点击跳转，降级为带 URL 的可读文本防止提示注入。
            let raw_text = if display == uri {
                display
            } else {
                format!("{display} ({uri})")
            };
            let replacement = if in_table {
                raw_text.replace('|', "\\|")
            } else {
                raw_text
            };
            replacements.push((link.range, replacement));
        } else {
            // 禁止 `file://`、`javascript:`、`data:` 及任意未知协议，直接降级纯文本。
            invalid.push(InvalidCitation {
                raw_uri: uri.to_string(),
                label: display.clone(),
                reason: "disallowed_or_malformed_uri".into(),
            });
            replacements.push((link.range, degrade_to_code_text(&display, in_table)));
        }
    }

    // 3. 按字节偏移逆序替换原文，保留所有未改动部分的原始 Markdown 排版。
    let sanitized_markdown = apply_range_replacements(markdown, replacements);

    let mut deps: Vec<WikiPageDep> = deps_set.into_iter().collect();
    deps.sort_by(|a, b| {
        a.dep_kind
            .as_str()
            .cmp(b.dep_kind.as_str())
            .then_with(|| a.dep_key.cmp(&b.dep_key))
            .then_with(|| a.start_line.cmp(&b.start_line))
    });

    Ok(CitationVerifyOutcome {
        sanitized_markdown,
        verified,
        invalid,
        deps,
    })
}

#[derive(Clone, Debug)]
struct CachedFileMeta {
    line_count: u32,
    is_binary: bool,
    blob_oid: String,
}

#[derive(Debug)]
struct MarkdownLinkSpan {
    dest_url: String,
    label: String,
    range: Range<usize>,
}

struct ResolvedSymbol {
    qualified_name: String,
    file_path: String,
    start_line: u32,
    end_line: u32,
}

fn collect_markdown_links(markdown: &str) -> Vec<MarkdownLinkSpan> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);

    let mut stack: Vec<(String, usize, String)> = Vec::new();
    let mut out = Vec::new();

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
                if let Some((dest_url, start, label)) = stack.pop() {
                    // 仅记录顶层链接，避免嵌套区间冲突。
                    if stack.is_empty() && start < range.end && range.end <= markdown.len() {
                        out.push(MarkdownLinkSpan {
                            dest_url,
                            label,
                            range: start..range.end,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn apply_range_replacements(source: &str, mut replacements: Vec<(Range<usize>, String)>) -> String {
    if replacements.is_empty() {
        return source.to_string();
    }
    // 按起始偏移降序替换，过滤任何重叠区间保证字符串切片绝对安全。
    replacements.sort_by(|a, b| b.0.start.cmp(&a.0.start));
    let mut result = source.to_string();
    let mut last_start = usize::MAX;
    for (range, text) in replacements {
        if range.end <= last_start && range.start <= range.end && range.end <= result.len() {
            result.replace_range(range.clone(), &text);
            last_start = range.start;
        }
    }
    result
}

fn load_cached_file_meta(
    cache: &mut HashMap<String, Option<CachedFileMeta>>,
    git_service: &GitService,
    repo: &Repository,
    tree: &git2::Tree<'_>,
    commit_oid: &str,
    rel_path: &str,
) -> Option<CachedFileMeta> {
    if let Some(existing) = cache.get(rel_path) {
        return existing.clone();
    }
    let meta = lookup_blob_oid(tree, rel_path).and_then(|blob_oid| {
        let content = git_service
            .browse_file_content(
                repo,
                commit_oid,
                Path::new(rel_path),
                DiffEncodingChoice::Auto,
            )
            .ok()?;
        Some(CachedFileMeta {
            line_count: content.lines.len() as u32,
            is_binary: content.is_binary,
            blob_oid,
        })
    });
    cache.insert(rel_path.to_string(), meta.clone());
    meta
}

fn lookup_blob_oid(tree: &git2::Tree<'_>, rel_path: &str) -> Option<String> {
    let entry = tree.get_path(Path::new(rel_path)).ok()?;
    (entry.kind() == Some(git2::ObjectType::Blob)).then(|| entry.id().to_string())
}

fn resolve_symbol_in_snapshot(snapshot_db: Option<&Path>, query: &str) -> Option<ResolvedSymbol> {
    let store = open_read_only_if_exists(snapshot_db?).ok()??;
    // 与工程树共用消歧规则；同一次读事务内取行号，避免切代后节点 ID 被复用。
    let tx = store.connection().unchecked_transaction().ok()?;
    let (id, qualified_name, file_path) = super::symbol_lens::unique_definition(&tx, query)?;
    let (start_line, end_line) = tx.query_row(
        "SELECT start_line, end_line FROM nodes WHERE id=?1", [id], |row| Ok((row.get(0)?, row.get(1)?)),
    ).ok()?;
    Some(ResolvedSymbol { qualified_name, file_path, start_line, end_line })
}

fn parse_line_fragment(fragment: &str) -> Option<(Option<u32>, Option<u32>)> {
    let trimmed = fragment.trim();
    if let Some((left, right)) = trimmed.split_once('-') {
        let start = left.strip_prefix('L').or_else(|| left.strip_prefix('l'))?.parse::<u32>().ok()?;
        let end = right
            .strip_prefix('L')
            .or_else(|| right.strip_prefix('l'))
            .unwrap_or(right)
            .parse::<u32>()
            .ok()?;
        if start == 0 || end < start {
            return None;
        }
        Some((Some(start), Some(end)))
    } else {
        let start = trimmed
            .strip_prefix('L')
            .or_else(|| trimmed.strip_prefix('l'))?
            .parse::<u32>()
            .ok()?;
        if start == 0 {
            return None;
        }
        Some((Some(start), Some(start)))
    }
}

fn is_safe_relative_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') || path.starts_with('\\') || path.contains(':') {
        return false;
    }
    !path.split('/').any(|seg| seg == ".." || seg.is_empty())
}

fn degrade_to_code_text(label: &str, in_table: bool) -> String {
    let mut clean = label.replace('`', "'").trim().to_string();
    if clean.is_empty() {
        return String::new();
    }
    if in_table {
        clean = clean.replace('|', "\\|");
    }
    format!("`{clean}`")
}

/// 改写规范化链接目标时保留原始 `[label]` 切片（维持内联反引号/加粗格式），
/// 并在回退重建时转义方括号防止含数组下标（如 `ops[0]`）破坏 CommonMark 语法。
fn rewrite_markdown_link_dest(
    raw_link: &str,
    fallback_display: &str,
    canonical_uri: &str,
    in_table: bool,
) -> String {
    if let Some(close_bracket) = find_inline_link_label_end(raw_link) {
        return format!("{}({canonical_uri})", &raw_link[..=close_bracket]);
    }
    let mut escaped = String::with_capacity(fallback_display.len() + 4);
    for ch in fallback_display.chars() {
        if matches!(ch, '\\' | '[' | ']') || (in_table && ch == '|') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    format!("[{escaped}]({canonical_uri})")
}

/// 在标准内联链接 `[label](dest)` 中定位与首 `[` 配对的闭合 `]` 字节偏移（跳过转义与行内反引号段）。
fn find_inline_link_label_end(raw_link: &str) -> Option<usize> {
    let bytes = raw_link.as_bytes();
    if bytes.first() != Some(&b'[') || bytes.last() != Some(&b')') {
        return None;
    }
    let mut i = 1usize;
    let mut bracket_depth = 1usize;
    let mut code_ticks = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if code_ticks > 0 {
            if b == b'`' {
                let mut run = 0usize;
                while i + run < bytes.len() && bytes[i + run] == b'`' {
                    run += 1;
                }
                if run == code_ticks {
                    code_ticks = 0;
                }
                i += run;
                continue;
            }
            i += 1;
            continue;
        }
        match b {
            b'\\' => i += 2,
            b'`' => {
                let mut run = 0usize;
                while i + run < bytes.len() && bytes[i + run] == b'`' {
                    run += 1;
                }
                code_ticks = run;
                i += run;
            }
            b'[' => {
                bracket_depth += 1;
                i += 1;
            }
            b']' => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    return (bytes.get(i + 1) == Some(&b'(')).then_some(i);
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

fn is_inside_markdown_table_line(markdown: &str, offset: usize) -> bool {
    let start = markdown[..offset.min(markdown.len())]
        .rfind('\n')
        .map_or(0, |p| p + 1);
    let end = markdown[offset.min(markdown.len())..]
        .find('\n')
        .map_or(markdown.len(), |p| offset + p);
    let trimmed = markdown[start..end].trim();
    trimmed.starts_with('|') || trimmed.ends_with('|')
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
