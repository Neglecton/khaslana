//! 0 Token 类/方法聚焦视图（Symbol Wiki Lens）、文件符号树与全维本地分组搜索。
//!
//! 解决“目录大纲未单独立页时，如何直接查看任意类或方法的文档与调用链”的核心体验问题：
//! - 无需调用外部 AI、无需 `ai_authorized = 1`，直接读取提交快照 `index.db` 与 Git Tree，
//!   毫秒级组装签名、docstring、源码片段、成员方法表、1 跳调用链泳道与所属模块文档摘录；
//! - 同时提供全维本地分组搜索（类与方法符号 / Wiki 章节 / 源码文件）与按文件分组的符号树，
//!   支撑左栏「架构目录 ↔ 类与方法」双视角切换以及分支浏览「代码 → Wiki」反查。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use crate::code_index::{
    DetailOutcome, SearchHit, SearchOptions, TraceDirection, TraceOutcome,
    open_read_only_if_exists, search_symbols_with_options, symbol_detail, trace_calls_page,
};
use crate::git::GitService;
use crate::types::domain_ui_resources;
use crate::types::{DiffEncodingChoice, Result};

use super::store::{WikiPageSearchHit, WikiStore, escape_sql_like};
use super::{
    PageStaleness, WikiSymbolNoteRecord,
    is_test_path, is_vendor_or_generated_path, staleness, wiki_error,
};

const SYMBOL_SOURCE_MAX_LINES: usize = 400;
const SYMBOL_SOURCE_MAX_BYTES: u64 = 1024 * 1024;

/// 类/结构体下的成员方法项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolMemberItem {
    pub qualified_name: String,
    pub name: String,
    pub label: String,
    pub signature: String,
    pub start_line: u32,
    pub end_line: u32,
}

/// 调用链泳道节点（上游调用方或下游被调方）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolCallItem {
    pub qualified_name: String,
    pub name: String,
    pub file_path: String,
    pub call_line: Option<u32>,
    pub call_count: usize,
}

/// 0 Token 符号聚焦视图完整数据载体（Symbol Wiki Lens）。
#[derive(Clone, Debug)]
pub struct SymbolLensModel {
    pub qualified_name: String,
    pub name: String,
    pub label: String,
    pub file_path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub commit_oid: String,
    pub signature: String,
    pub docstring: String,
    pub source_lines: Vec<String>,
    pub source_truncated: bool,
    pub members: Vec<SymbolMemberItem>,
    pub callers: Vec<SymbolCallItem>,
    pub callees: Vec<SymbolCallItem>,
    pub module_slug: Option<String>,
    pub module_title: Option<String>,
    pub module_excerpt: Option<String>,
    pub ai_note: Option<WikiSymbolNoteRecord>,
    pub ai_note_staleness: PageStaleness,
}

/// 左侧「类与方法」树中的单个符号叶子节点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSymbolLeaf {
    /// 仅在当前提交的这一份索引内有效，不跨快照持久化。
    pub definition_id: i64,
    pub owner_id: Option<i64>,
    pub qualified_name: String,
    pub name: String,
    pub label: String,
    pub start_line: u32,
    pub end_line: u32,
    pub has_ai_note: bool,
}

/// 左侧「类与方法」树中的文件分组。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSymbolGroup {
    pub file_path: String,
    pub module_slug: Option<String>,
    pub symbols: Vec<FileSymbolLeaf>,
}

/// 全维本地搜索中的符号命中项（附带归属模块标题）。
#[derive(Clone, Debug)]
pub struct OmniSymbolHit {
    pub hit: SearchHit,
    pub module_slug: Option<String>,
    pub module_title: Option<String>,
    pub has_ai_note: bool,
}

/// 全维本地搜索中的源码文件命中项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OmniFileHit {
    pub file_path: String,
    pub symbol_count: usize,
    pub first_symbol_qn: Option<String>,
    pub module_slug: Option<String>,
    pub module_title: Option<String>,
}

/// 顶栏 / `Ctrl+P` 全维本地分组检索结果。
#[derive(Clone, Debug, Default)]
pub struct OmniSearchResults {
    pub symbols: Vec<OmniSymbolHit>,
    pub pages: Vec<WikiPageSearchHit>,
    pub files: Vec<OmniFileHit>,
}

/// 0 Token 组装任意类或方法的 `SymbolLensModel`。
pub fn build_symbol_lens(
    repo_path: &Path,
    commit_oid: &str,
    snapshot_db: &Path,
    wiki_store: Option<&WikiStore>,
    qualified_name: &str,
) -> Result<SymbolLensModel> {
    build_symbol_lens_checked(repo_path, commit_oid, snapshot_db, wiki_store, qualified_name, None)
}

/// 限定名精确命中优先。短名须在所有可导航类型中唯一，不能靠标签优先级消解歧义。
pub(super) fn unique_definition(conn: &rusqlite::Connection, name: &str) -> Option<(i64, String, String)> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, qualified_name, file_path FROM nodes
         WHERE (qualified_name = ?1 OR name = ?1)
           AND label IN ('Struct','Class','Interface','Trait','Enum','Function','Method','Type')
         ORDER BY (qualified_name = ?1) DESC, id LIMIT 2",
    ).ok()?;
    let mut rows = stmt.query([name]).ok()?;
    let first = rows.next().ok()??;
    let id = first.get(0).ok()?;
    let qn: String = first.get(1).ok()?;
    let path = first.get::<_, String>(2).ok()?.replace('\\', "/");
    if let Some(other) = rows.next().ok()?
        && (qn != name || other.get::<_, String>(1).ok()? == name)
    {
        return None;
    }
    super::project_tree::allowed_path(&path).then_some((id, qn, path))
}

/// 由工程目录打开时再核对快照内的定义 ID 和路径，拒绝重建后被复用的行号。
pub fn build_symbol_lens_checked(
    repo_path: &Path,
    commit_oid: &str,
    snapshot_db: &Path,
    wiki_store: Option<&WikiStore>,
    qualified_name: &str,
    expected: Option<(&str, i64)>,
) -> Result<SymbolLensModel> {
    let missing = || wiki_error(domain_ui_resources::WIKI_SYMBOL_NOT_FOUND, &[("name", qualified_name)]);
    let index = open_read_only_if_exists(snapshot_db)?.ok_or_else(missing)?;
    let (id, qn, rel_path) = unique_definition(index.connection(), qualified_name).ok_or_else(missing)?;
    if expected.is_some_and(|(path, definition)| path != rel_path || definition != id || qn != qualified_name) {
        return Err(missing());
    }
    let detail = match symbol_detail(snapshot_db, None, &qn)? {
        DetailOutcome::Found(detail) if detail.qualified_name == qn
            && detail.file_path.replace('\\', "/") == rel_path => *detail,
        _ => return Err(missing()),
    };

    // 1. 从目标 Commit Tree 读取定义处源码片段（不触碰工作区）。
    let (source_lines, source_truncated) =
        read_commit_source_snippet(repo_path, commit_oid, &rel_path, detail.start_line, detail.end_line);

    // 2. 查询类/结构体/Trait 的成员方法清单。
    let members = query_container_members(
        snapshot_db,
        &detail.qualified_name,
        &rel_path,
        &detail.label,
    )?;

    // 3. 查询 1 跳调用拓扑（可调用符号直接查自身；容器类型聚合其前 8 个成员方法的外部上下游）。
    let (callers, callees) = query_symbol_calls(snapshot_db, &detail.qualified_name, &detail.label, &members)?;

    // 4. 反查所属模块文档页并抽取相关正文摘录，同时加载缓存的 AI 深度解读及懒标脏。
    let mut module_slug = None;
    let mut module_title = None;
    let mut module_excerpt = None;
    let mut ai_note = None;
    let mut ai_note_staleness = PageStaleness::Fresh;

    if let Some(store) = wiki_store {
        let catalog = store.load_catalog()?;
        let mut pages = store.load_pages()?;
        pages.retain(|p| !catalog.review_required.contains(&p.slug));
        // 多值关联由工程目录列出。旧聚焦页单值摘录只用于唯一来源，聚类不是引用证据。
        let mut related = store.find_page_slugs_for_symbol_or_file(&detail.qualified_name, &rel_path)?;
        related.retain(|slug| !catalog.review_required.contains(slug));
        if related.is_empty() {
            related.extend(pages.iter().filter(|p| p.owned_files.contains(&rel_path)).map(|p| p.slug.clone()));
        }
        let slug = if related.len() == 1 { related.pop() } else { None };
        if let Some(ref s) = slug
            && let Some(page) = pages.iter().find(|p| &p.slug == s)
        {
            module_title = Some(page.title.clone());
            module_excerpt = extract_relevant_excerpt(&page.markdown, &detail.name, &rel_path);
        }
        module_slug = slug;

        if let Some(note) = store.load_symbol_note_for_definition(
            &detail.qualified_name, &rel_path, &detail.label, detail.start_line, detail.end_line, commit_oid,
        )? {
            ai_note_staleness = staleness::compute_symbol_note_staleness(repo_path, &note)
                .unwrap_or(PageStaleness::Fresh);
            ai_note = Some(note);
        }
    }

    Ok(SymbolLensModel {
        qualified_name: detail.qualified_name,
        name: detail.name,
        label: detail.label,
        file_path: rel_path,
        start_line: detail.start_line,
        end_line: detail.end_line,
        commit_oid: commit_oid.to_string(),
        signature: detail.signature,
        docstring: detail.docstring,
        source_lines,
        source_truncated,
        members,
        callers,
        callees,
        module_slug,
        module_title,
        module_excerpt,
        ai_note,
        ai_note_staleness,
    })
}

/// 列出指定单个源码文件内的全部符号（支撑分支浏览「代码 → Wiki」反查面板）。
pub fn list_symbols_in_file(
    snapshot_db: &Path,
    file_path: &str,
    ready_notes: &HashSet<String>,
) -> Result<Vec<FileSymbolLeaf>> {
    let rel = file_path.replace('\\', "/");
    if !super::project_tree::allowed_path(&rel) { return Ok(Vec::new()); }
    Ok(query_file_symbols(snapshot_db, Some(&rel), ready_notes)?.remove(&rel).unwrap_or_default())
}

fn query_file_symbols(
    snapshot_db: &Path,
    file_path: Option<&str>,
    ready_notes: &HashSet<String>,
) -> Result<BTreeMap<String, Vec<FileSymbolLeaf>>> {
    let Some(index) = open_read_only_if_exists(snapshot_db)? else { return Ok(BTreeMap::new()); };
    let db_error = |err: rusqlite::Error| wiki_error(domain_ui_resources::WIKI_DB_QUERY_FAILED, &[("error", &err.to_string())]);
    // 只认唯一的同文件容器。跨文件实现留在实际定义处，仍可由容器聚焦页访问。
    let mut stmt = index.connection().prepare(
        "SELECT n.file_path, n.id, n.qualified_name, n.name, n.label, n.start_line, n.end_line,
                CASE WHEN COUNT(e.source_id) = 1 AND owner.file_path = n.file_path
                       AND owner.label IN ('Struct','Class','Interface','Trait','Enum','Type')
                       AND n.label IN ('Method','Function') THEN owner.id END
         FROM nodes n LEFT JOIN edges e ON e.target_id = n.id AND e.type = 'DEFINES_METHOD'
         LEFT JOIN nodes owner ON owner.id = e.source_id
         WHERE n.file_path != '' AND (?1 IS NULL OR n.file_path = ?1)
           AND n.label IN ('Struct','Class','Interface','Trait','Enum','Function','Method','Type')
         GROUP BY n.id ORDER BY n.file_path, n.start_line, n.id"
    ).map_err(db_error)?;
    let mut rows = stmt.query([file_path]).map_err(db_error)?;
    let mut grouped = BTreeMap::<String, Vec<FileSymbolLeaf>>::new();
    while let Some(row) = rows.next().map_err(db_error)? {
        let rel = row.get::<_, String>(0).map_err(db_error)?.replace('\\', "/");
        if !grouped.contains_key(&rel) && !super::project_tree::allowed_path(&rel) { continue; }
        let qn = row.get::<_, String>(2).map_err(db_error)?;
        grouped.entry(rel).or_default().push(FileSymbolLeaf {
            definition_id: row.get(1).map_err(db_error)?,
            has_ai_note: ready_notes.contains(&qn),
            qualified_name: qn,
            name: row.get(3).map_err(db_error)?,
            label: row.get(4).map_err(db_error)?,
            start_line: row.get::<_, i64>(5).map_err(db_error)?.max(0) as u32,
            end_line: row.get::<_, i64>(6).map_err(db_error)?.max(0) as u32,
            owner_id: row.get(7).map_err(db_error)?,
        });
    }
    Ok(grouped)
}

pub fn list_file_symbols_tree(
    snapshot_db: &Path,
    wiki_store: Option<&WikiStore>,
    include_tests: bool,
    limit_files: usize,
) -> Result<Vec<FileSymbolGroup>> {
    let mut groups = list_project_symbols(snapshot_db, wiki_store)?;
    groups.retain(|g| !is_vendor_or_generated_path(&g.file_path) && (include_tests || !is_test_path(&g.file_path)));
    groups.truncate(limit_files);
    Ok(groups)
}

pub(super) fn list_project_symbols(snapshot_db: &Path, wiki_store: Option<&WikiStore>) -> Result<Vec<FileSymbolGroup>> {
    let notes = wiki_store.map(WikiStore::list_ready_symbol_note_names).transpose()?.unwrap_or_default();
    let file_to_module = build_file_module_map(wiki_store);
    Ok(query_file_symbols(snapshot_db, None, &notes)?.into_iter().map(|(file_path, symbols)| {
        let module_slug = file_to_module.get(&file_path).map(|(slug, _)| slug.clone());
        FileSymbolGroup { file_path, module_slug, symbols }
    }).collect())
}

/// 工作台检索以已验证的 Git 清单为准，无符号文件、配置和 README 同样可命中。
pub fn search_project_omni(
    snapshot_db: Option<&Path>,
    wiki_store: Option<&WikiStore>,
    project: &super::project_tree::ProjectTree,
    show_extra: bool,
    query: &str,
    limit: usize,
) -> Result<OmniSearchResults> {
    let limit = limit.clamp(1, 30);
    let needle = query.trim().to_lowercase();
    if needle.is_empty() { return Ok(OmniSearchResults::default()); }
    let mut results = OmniSearchResults::default();
    if let Some(store) = wiki_store {
        results.pages = store.search_pages(query, limit)?;
        let catalog = store.load_catalog()?;
        let mut aliases = HashMap::new();
        let mut chain = Vec::new();
        for (depth, node) in catalog.depth_first()? {
            chain.truncate(depth);
            chain.push(node.title.as_str());
            if let Some(slug) = &node.slug { aliases.insert(slug.as_str(), chain.join(" / ")); }
        }
        let mut additional = Vec::new();
        for mut page in store.load_page_catalog()? {
            if let Some(alias) = aliases.get(page.slug.as_str())
                && alias.to_lowercase().contains(&needle) { page.title = alias.to_string(); }
            else if !page.slug.to_lowercase().contains(&needle) { continue; }
            additional.push(page);
        }
        let mut seen = HashSet::new();
        results.pages = additional.into_iter().chain(results.pages)
            .filter(|p| seen.insert(p.slug.clone())).take(limit).collect();
    }
    results.files = project.matching_files(&needle, show_extra, limit).into_iter().map(|path| OmniFileHit {
        file_path: path.into(), symbol_count: project.files[path].symbol_count,
        first_symbol_qn: None, module_slug: None, module_title: None,
    }).collect();
    if let Some(path) = snapshot_db && let Some(index) = open_read_only_if_exists(path)? {
        let error = |err: rusqlite::Error| wiki_error(domain_ui_resources::WIKI_DB_QUERY_FAILED, &[("error", &err.to_string())]);
        let mut stmt = index.connection().prepare(
            "SELECT id, file_path, qualified_name, name, label, start_line, end_line FROM nodes
             WHERE (lower(name) LIKE ?1 ESCAPE '!' OR lower(qualified_name) LIKE ?1 ESCAPE '!')
               AND label IN ('Struct','Class','Interface','Trait','Enum','Function','Method','Type')
             ORDER BY (lower(qualified_name) = ?2 OR lower(name) = ?2) DESC, file_path, start_line, id"
        ).map_err(error)?;
        let pattern = format!("%{}%", needle.replace('!', "!!").replace('%', "!%").replace('_', "!_"));
        let mut rows = stmt.query([&pattern, &needle]).map_err(error)?;
        while let Some(row) = rows.next().map_err(error)? {
            let path = row.get::<_, String>(1).map_err(error)?.replace('\\', "/");
            let id = row.get::<_, i64>(0).map_err(error)?;
            let qn = row.get::<_, String>(2).map_err(error)?;
            if !project.visible(&path, show_extra) || project.candidates(&qn) != [id] { continue; }
            results.symbols.push(OmniSymbolHit {
                hit: SearchHit { file_path: path, qualified_name: qn, name: row.get(3).map_err(error)?,
                    label: row.get(4).map_err(error)?, start_line: row.get(5).map_err(error)?,
                    end_line: row.get(6).map_err(error)?, signature: String::new(), docstring: String::new() },
                module_slug: None, module_title: None, has_ai_note: false,
            });
            if results.symbols.len() >= limit { break; }
        }
    }
    Ok(results)
}

/// 全维本地分组检索（0 Token）：同时返回「类与方法符号」「Wiki 章节」「源码文件」三组结果。
pub fn search_wiki_omni(
    snapshot_db: Option<&Path>,
    wiki_store: Option<&WikiStore>,
    query: &str,
    limit_per_group: usize,
) -> Result<OmniSearchResults> {
    let limit = limit_per_group.clamp(1, 30);
    let trimmed = query.trim();
    let ready_notes = wiki_store
        .and_then(|s| s.list_ready_symbol_note_names().ok())
        .unwrap_or_default();
    let file_to_module = build_file_module_map(wiki_store);

    // 1. Wiki 章节检索。
    let pages = wiki_store
        .map(|store| store.search_pages(trimmed, limit))
        .transpose()?
        .unwrap_or_default();

    // 2. 代码类与方法符号检索（依赖快照 FTS5；适当放大预取窗口防止敏感路径过滤后结果不足）。
    let mut symbols = Vec::new();
    if let Some(db_path) = snapshot_db
        && !trimmed.is_empty()
        && let Ok((hits, _)) = search_symbols_with_options(
            db_path,
            &SearchOptions {
                query: Some(trimmed),
                label: None,
                file_pattern: None,
                name_pattern: None,
                qn_pattern: None,
                offset: 0,
                limit: limit.saturating_mul(2).min(50),
            },
        )
    {
        for hit in hits {
            let rel = hit.file_path.replace('\\', "/");
            if !super::project_tree::visible_path(&rel, false) {
                continue;
            }
            let (module_slug, module_title) = file_to_module
                .get(&rel)
                .map(|(s, t)| (Some(s.clone()), Some(t.clone())))
                .unwrap_or((None, None));
            let has_ai_note = ready_notes.contains(&hit.qualified_name);
            symbols.push(OmniSymbolHit {
                hit,
                module_slug,
                module_title,
                has_ai_note,
            });
            if symbols.len() >= limit {
                break;
            }
        }
    }

    // 3. 源码文件路径匹配（流式过滤 vendor / 生成代码 / 敏感文件后再取前 limit 条，防止大生成文件挤空结果）。
    let mut files = Vec::new();
    if let Some(db_path) = snapshot_db
        && let Ok(Some(index_store)) = open_read_only_if_exists(db_path)
    {
        let needle = trimmed.to_lowercase();
        let sql = if needle.is_empty() {
            "SELECT file_path, COUNT(*) AS cnt, MIN(qualified_name)
             FROM nodes
             WHERE file_path != ''
               AND label IN ('Struct','Class','Interface','Trait','Enum','Function','Method','Type')
             GROUP BY file_path
             ORDER BY cnt DESC, file_path ASC"
        } else {
            "SELECT file_path, COUNT(*) AS cnt, MIN(qualified_name)
             FROM nodes
             WHERE file_path != ''
               AND lower(file_path) LIKE ?1 ESCAPE '\\'
               AND label IN ('Struct','Class','Interface','Trait','Enum','Function','Method','Type')
             GROUP BY file_path
             ORDER BY cnt DESC, file_path ASC"
        };
        if let Ok(mut stmt) = index_store.connection().prepare(sql) {
            let pattern = format!("%{}%", escape_sql_like(&needle));
            let parse_row = |row: &rusqlite::Row<'_>| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?.max(0) as usize,
                    row.get::<_, Option<String>>(2)?,
                ))
            };
            let mut push_filtered =
                |raw_path: String, symbol_count: usize, first_symbol_qn: Option<String>| -> bool {
                    let rel = raw_path.replace('\\', "/");
                    if !super::project_tree::visible_path(&rel, false) {
                        return false;
                    }
                    let (module_slug, module_title) = file_to_module
                        .get(&rel)
                        .map(|(s, t)| (Some(s.clone()), Some(t.clone())))
                        .unwrap_or((None, None));
                    files.push(OmniFileHit {
                        file_path: rel,
                        symbol_count,
                        first_symbol_qn,
                        module_slug,
                        module_title,
                    });
                    files.len() >= limit
                };
            if needle.is_empty() {
                if let Ok(rows) = stmt.query_map([], parse_row) {
                    for (raw_path, cnt, first_qn) in rows.flatten() {
                        if push_filtered(raw_path, cnt, first_qn) {
                            break;
                        }
                    }
                }
            } else if let Ok(rows) = stmt.query_map(rusqlite::params![pattern], parse_row) {
                for (raw_path, cnt, first_qn) in rows.flatten() {
                    if push_filtered(raw_path, cnt, first_qn) {
                        break;
                    }
                }
            }
        }
    }

    Ok(OmniSearchResults {
        symbols,
        pages,
        files,
    })
}

/// 查询类 / Struct / Trait / Interface 的成员方法清单。
fn query_container_members(
    snapshot_db: &Path,
    qualified_name: &str,
    file_path: &str,
    label: &str,
) -> Result<Vec<SymbolMemberItem>> {
    if !matches!(label, "Struct" | "Class" | "Interface" | "Trait" | "Enum" | "Type") {
        return Ok(Vec::new());
    }
    let Some(store) = open_read_only_if_exists(snapshot_db)? else {
        return Ok(Vec::new());
    };
    let conn = store.connection();

    // 1. 优先沿 DEFINES_METHOD 边读取显式关联方法。
    let mut members = Vec::new();
    let mut seen = HashSet::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT m.qualified_name, m.name, m.label, m.start_line, m.end_line, m.properties, m.file_path
         FROM nodes owner
         JOIN edges e ON e.source_id = owner.id AND e.type = 'DEFINES_METHOD'
         JOIN nodes m ON m.id = e.target_id
         WHERE owner.qualified_name = ?1 AND owner.file_path = ?2
         ORDER BY m.start_line ASC, m.id ASC",
    ) && let Ok(rows) = stmt.query_map(rusqlite::params![qualified_name, file_path], |row| {
        Ok((row.get::<_, String>(6)?, parse_member_row(row)?))
    }) {
        for (path, item) in rows.flatten() {
            if super::project_tree::allowed_path(&path) && seen.insert(item.qualified_name.clone()) {
                members.push(item);
            }
        }
    }

    Ok(members)
}

fn parse_member_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SymbolMemberItem> {
    let props: String = row.get(5)?;
    let signature = serde_json::from_str::<serde_json::Value>(&props)
        .ok()
        .and_then(|v| v["signature"].as_str().map(str::to_string))
        .unwrap_or_default();
    Ok(SymbolMemberItem {
        qualified_name: row.get(0)?,
        name: row.get(1)?,
        label: row.get(2)?,
        signature,
        start_line: row.get::<_, i64>(3)?.max(0) as u32,
        end_line: row.get::<_, i64>(4)?.max(0) as u32,
    })
}

/// 查询 1 跳调用拓扑：可调用符号直接查 `trace_calls_page`；容器类型聚合其成员方法的上下游调用。
fn query_symbol_calls(
    snapshot_db: &Path,
    qualified_name: &str,
    label: &str,
    members: &[SymbolMemberItem],
) -> Result<(Vec<SymbolCallItem>, Vec<SymbolCallItem>)> {
    let mut callers_map: BTreeMap<String, SymbolCallItem> = BTreeMap::new();
    let mut callees_map: BTreeMap<String, SymbolCallItem> = BTreeMap::new();
    let member_qns: HashSet<&str> = members.iter().map(|m| m.qualified_name.as_str()).collect();

    let targets: Vec<&str> = if matches!(label, "Function" | "Method") {
        vec![qualified_name]
    } else {
        members
            .iter()
            .take(8)
            .map(|m| m.qualified_name.as_str())
            .collect()
    };

    for target in targets {
        if let Ok(TraceOutcome::Found(trace)) =
            trace_calls_page(snapshot_db, target, TraceDirection::Both, 1, 12, 0)
        {
            for hop in trace.callers {
                if !crate::ai::commit_tools::visible_trace_hop(&hop)
                    || hop.qualified_name == qualified_name
                    || member_qns.contains(hop.qualified_name.as_str())
                {
                    continue;
                }
                let call_line = hop
                    .call_sites
                    .as_ref()
                    .and_then(|s| s.lines.first().copied());
                let call_count = hop.call_sites.as_ref().map_or(1, |s| s.count.max(1));
                callers_map
                    .entry(hop.qualified_name.clone())
                    .and_modify(|item| item.call_count += call_count)
                    .or_insert(SymbolCallItem {
                        qualified_name: hop.qualified_name,
                        name: hop.name,
                        file_path: hop.file_path.replace('\\', "/"),
                        call_line,
                        call_count,
                    });
            }
            for hop in trace.callees {
                if !crate::ai::commit_tools::visible_trace_hop(&hop)
                    || hop.qualified_name == qualified_name
                    || member_qns.contains(hop.qualified_name.as_str())
                {
                    continue;
                }
                let call_line = hop
                    .call_sites
                    .as_ref()
                    .and_then(|s| s.lines.first().copied());
                let call_count = hop.call_sites.as_ref().map_or(1, |s| s.count.max(1));
                callees_map
                    .entry(hop.qualified_name.clone())
                    .and_modify(|item| item.call_count += call_count)
                    .or_insert(SymbolCallItem {
                        qualified_name: hop.qualified_name,
                        name: hop.name,
                        file_path: hop.file_path.replace('\\', "/"),
                        call_line,
                        call_count,
                    });
            }
        }
    }

    let mut callers: Vec<_> = callers_map.into_values().collect();
    let mut callees: Vec<_> = callees_map.into_values().collect();
    callers.sort_by(|a, b| {
        b.call_count
            .cmp(&a.call_count)
            .then_with(|| a.qualified_name.cmp(&b.qualified_name))
    });
    callees.sort_by(|a, b| {
        b.call_count
            .cmp(&a.call_count)
            .then_with(|| a.qualified_name.cmp(&b.qualified_name))
    });
    callers.truncate(12);
    callees.truncate(12);
    Ok((callers, callees))
}

fn read_commit_source_snippet(
    repo_path: &Path,
    commit_oid: &str,
    rel_path: &str,
    start_line: u32,
    end_line: u32,
) -> (Vec<String>, bool) {
    if start_line == 0 {
        return (Vec::new(), false);
    }
    let Ok(repo) = GitService::open_repository(repo_path) else {
        return (Vec::new(), false);
    };
    let Ok(oid) = crate::git::object_id::full_oid(repo.object_format(), commit_oid) else {
        return (Vec::new(), false);
    };
    let Ok(tree) = repo.find_commit(oid).and_then(|c| c.tree()) else {
        return (Vec::new(), false);
    };
    let Ok(entry) = tree.get_path(Path::new(rel_path)) else {
        return (Vec::new(), false);
    };
    if let Ok(odb) = repo.odb()
        && let Ok((size, _)) = odb.read_header(entry.id())
        && size as u64 > SYMBOL_SOURCE_MAX_BYTES
    {
        return (Vec::new(), true);
    }
    // 复用 `browse_file_content` 统一 GBK/Big5/CRLF 解码分行口径并跳过二进制文件（只读本地对象无需网络凭据）。
    let service = GitService::new(
        std::sync::Arc::new(crate::credentials::PromptCredentialProvider::memory_only(
            |_| Ok(None),
        )),
        std::sync::Arc::new(crate::git::NoopProgress),
    );
    let Ok(content) =
        service.browse_file_content(&repo, commit_oid, Path::new(rel_path), DiffEncodingChoice::Auto)
    else {
        return (Vec::new(), false);
    };
    if content.is_binary || content.lines.is_empty() {
        return (Vec::new(), false);
    }
    let start = (start_line as usize).clamp(1, content.lines.len());
    let end = (end_line as usize).max(start).min(content.lines.len());
    let span = end - start + 1;
    let take = span.min(SYMBOL_SOURCE_MAX_LINES);
    let lines = content.lines[start - 1..start - 1 + take].to_vec();
    (lines, span > SYMBOL_SOURCE_MAX_LINES)
}

/// 从已生成模块 Markdown 正文中抽取提及目标符号名或文件名的相关段落摘录。
fn extract_relevant_excerpt(markdown: &str, symbol_name: &str, file_path: &str) -> Option<String> {
    if markdown.trim().is_empty() {
        return None;
    }
    let file_name = file_path.rsplit('/').next().unwrap_or(file_path);
    let paragraphs: Vec<&str> = markdown
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty() && !p.starts_with('#') && !p.starts_with("```"))
        .collect();

    paragraphs
        .iter()
        .find(|p| p.contains(symbol_name))
        .or_else(|| paragraphs.iter().find(|p| p.contains(file_path) || p.contains(file_name)))
        .or_else(|| paragraphs.first())
        .map(|p| p.chars().take(360).collect())
}

fn build_file_module_map(wiki_store: Option<&WikiStore>) -> HashMap<String, (String, String)> {
    let mut map = HashMap::new();
    let Some(store) = wiki_store else {
        return map;
    };
    let Ok(pages) = store.load_pages() else {
        return map;
    };
    for page in pages {
        for f in page.owned_files {
            map.entry(f)
                .or_insert_with(|| (page.slug.clone(), page.title.clone()));
        }
    }
    map
}
