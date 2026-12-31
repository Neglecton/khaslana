//! 0 Token 本地多跳下游调用树构建与格式化。只提供索引线索，具体查证深度由叶子页或单符号任务决定。
//!
//! 基于提交快照索引 `index.db` 中的 `CALLS` / `DEFINES_METHOD` 边做有界多跳 BFS，
//! 产出带精确源码行号定位（`file:Lstart-Lend`）的缩进调用树与涉及文件清单：
//! - 严格复用 `is_sensitive_path` 同时过滤节点定义文件与调用点文件，不泄露敏感信息；
//! - 过滤第三方依赖/自动生成代码，生产符号默认跳过测试文件噪声；
//! - 使用祖先栈破环（`[recursive cycle]`）与共享子树折叠（`[see above]`），防止 DAG 指数膨胀。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use rusqlite::Connection;

use crate::code_index::open_read_only_if_exists;

use super::symbol_lens::SymbolLensModel;
use super::{
    RepoClusterGraph, WikiPageKind, WikiPageRecord, is_sensitive_path, is_test_path,
    is_vendor_or_generated_path,
};

/// 多跳下游追踪最大深度（与 `trace_path` 最大深度对齐）。
pub const MAX_DOWNSTREAM_DEPTH: usize = 8;
/// 单次预喂最多展开的唯一节点数，防止全局顶层入口扇出撑爆初始上下文。
pub const MAX_DOWNSTREAM_NODES: usize = 200;
/// 缩进调用树单节点最多直接展示的子调用数。
const MAX_DOWNSTREAM_CHILDREN_PER_NODE: usize = 24;
/// 预喂给 Prompt 的下游调用树总字符预算。
pub const MAX_DOWNSTREAM_PROMPT_CHARS: usize = 24_000;
/// 模块/总览页最多选取的入口根符号数量。
const MAX_PAGE_ROOT_SYMBOLS: usize = 16;
/// 容器类符号（Struct/Class/Trait 等）解读时最多展开的成员方法根数。
const MAX_CONTAINER_MEMBER_ROOTS: usize = 32;

/// 多跳下游调用树预计算产物。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DownstreamTreeSummary {
    /// 成功解析并作为遍历起点的可调用根节点数。
    pub root_count: usize,
    /// 展开覆盖的唯一节点总数（含根节点）。
    pub total_nodes: usize,
    /// 实际触达的最大调用跳数（0 表示均为叶子或无索引边）。
    pub max_depth_reached: usize,
    /// 是否触及节点、深度或字符上限。截断只说明索引覆盖程度。
    pub truncated: bool,
    /// 下游链路涉及的全部非敏感源码文件（去重排序）。
    pub involved_files: Vec<String>,
    /// 可直接嵌入 Prompt 的多跳下游调用树与涉及文件汇总文本。
    pub formatted_markdown: String,
}

#[derive(Clone, Debug)]
struct GraphNode {
    id: i64,
    qualified_name: String,
    label: String,
    file_path: String,
    start_line: u32,
    end_line: u32,
}

/// 为单符号聚焦视图（Symbol Lens）构建多跳下游调用树。
///
/// 函数/方法直接以自身为根；容器类型（Struct/Class/Trait/Interface/Enum）以全部成员方法为根。
pub fn build_symbol_downstream_summary(
    snapshot_db: &Path,
    lens: &SymbolLensModel,
) -> DownstreamTreeSummary {
    if is_sensitive_path(&lens.file_path) {
        return DownstreamTreeSummary::default();
    }
    let roots: Vec<String> = if matches!(lens.label.as_str(), "Function" | "Method") {
        vec![lens.qualified_name.clone()]
    } else if !lens.members.is_empty() {
        lens.members
            .iter()
            .take(MAX_CONTAINER_MEMBER_ROOTS)
            .map(|m| m.qualified_name.clone())
            .collect()
    } else {
        vec![lens.qualified_name.clone()]
    };
    let allow_test_targets = is_test_path(&lens.file_path);
    build_downstream_tree(
        snapshot_db,
        &roots,
        allow_test_targets,
        MAX_DOWNSTREAM_DEPTH,
        MAX_DOWNSTREAM_NODES,
        MAX_DOWNSTREAM_PROMPT_CHARS,
    )
}

/// 为模块页或总览页构建核心入口的多跳下游调用树。
pub fn build_page_downstream_summary(
    snapshot_db: &Path,
    page: &WikiPageRecord,
    cluster_graph: &RepoClusterGraph,
) -> DownstreamTreeSummary {
    let mut roots: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    fn push_root(roots: &mut Vec<String>, seen: &mut HashSet<String>, qn: &str) {
        let trimmed = qn.trim();
        if !trimmed.is_empty()
            && roots.len() < MAX_PAGE_ROOT_SYMBOLS
            && seen.insert(trimmed.to_string())
        {
            roots.push(trimmed.to_string());
        }
    }

    // 1. 优先纳入大纲指定的焦点符号。
    for sym in &page.focus_symbols {
        push_root(&mut roots, &mut seen, sym);
    }

    if page.kind == WikiPageKind::Overview {
        // 2. 总览页轮询各簇入口与枢纽符号，确保每个核心模块都有端到端主链路代表。
        let max_len = cluster_graph
            .clusters
            .iter()
            .map(|c| c.entry_symbols.len() + c.hub_symbols.len())
            .max()
            .unwrap_or(0);
        for round in 0..max_len {
            if roots.len() >= MAX_PAGE_ROOT_SYMBOLS {
                break;
            }
            for cluster in &cluster_graph.clusters {
                if let Some(sym) = cluster
                    .entry_symbols
                    .iter()
                    .chain(cluster.hub_symbols.iter())
                    .nth(round)
                {
                    push_root(&mut roots, &mut seen, sym);
                }
            }
        }
    } else {
        // 2. 模块页优先取绑定簇的入口与枢纽符号。
        for cluster in cluster_graph
            .clusters
            .iter()
            .filter(|c| page.cluster_ids.iter().any(|id| id == &c.id))
        {
            for sym in cluster
                .entry_symbols
                .iter()
                .chain(cluster.hub_symbols.iter())
            {
                push_root(&mut roots, &mut seen, sym);
            }
        }

        // 3. 若候选根不足，从本模块归属文件中按 CALLS 出度降序补足核心调度函数。
        if roots.len() < MAX_PAGE_ROOT_SYMBOLS && !page.owned_files.is_empty() {
            let need = MAX_PAGE_ROOT_SYMBOLS - roots.len();
            for sym in query_top_outbound_callables_in_files(snapshot_db, &page.owned_files, need) {
                push_root(&mut roots, &mut seen, &sym);
            }
        }
    }

    let allow_test_targets = !page.owned_files.is_empty()
        && page.owned_files.iter().all(|f| is_test_path(f));
    build_downstream_tree(
        snapshot_db,
        &roots,
        allow_test_targets,
        MAX_DOWNSTREAM_DEPTH,
        MAX_DOWNSTREAM_NODES,
        MAX_DOWNSTREAM_PROMPT_CHARS,
    )
}

/// 从给定入口符号集合出发，沿快照索引 `CALLS` 边执行有界多跳 BFS 并渲染缩进调用树。
pub fn build_downstream_tree(
    snapshot_db: &Path,
    root_qns: &[String],
    allow_test_targets: bool,
    max_depth: usize,
    max_nodes: usize,
    max_chars: usize,
) -> DownstreamTreeSummary {
    if root_qns.is_empty() || max_depth == 0 || max_nodes == 0 || max_chars == 0 {
        return DownstreamTreeSummary::default();
    }
    let Ok(Some(store)) = open_read_only_if_exists(snapshot_db) else {
        return DownstreamTreeSummary::default();
    };
    let conn = store.connection();

    // 1. 解析根节点；若某根节点是容器类型（Struct/Class 等），自动展开其主要成员方法作为可调用起点。
    let mut nodes_by_id: HashMap<i64, GraphNode> = HashMap::new();
    let mut root_ids: Vec<i64> = Vec::new();
    let mut root_seen: HashSet<i64> = HashSet::new();
    for qn in root_qns {
        let Some(node) = resolve_visible_node(conn, qn) else {
            continue;
        };
        if matches!(node.label.as_str(), "Function" | "Method") {
            if root_seen.insert(node.id) {
                root_ids.push(node.id);
                nodes_by_id.insert(node.id, node);
            }
        } else {
            for member in query_container_top_methods(conn, node.id, 8) {
                if root_seen.insert(member.id) {
                    root_ids.push(member.id);
                    nodes_by_id.insert(member.id, member);
                }
            }
        }
        if nodes_by_id.len() >= max_nodes {
            break;
        }
    }
    if root_ids.is_empty() {
        return DownstreamTreeSummary::default();
    }

    // 2. 按层多跳 BFS 展开 `CALLS` 出边，保留真实 `caller -> callee` 有向邻接关系。
    let mut adj: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
    let mut unexpanded_counts: HashMap<i64, usize> = HashMap::new();
    let mut frontier: Vec<i64> = root_ids.clone();
    let mut max_depth_reached = 0usize;
    let mut truncated = false;

    for depth in 1..=max_depth {
        if frontier.is_empty() {
            break;
        }
        let mut next_frontier: Vec<i64> = Vec::new();
        let mut next_seen: HashSet<i64> = HashSet::new();

        for batch in frontier.chunks(256) {
            let placeholders = vec!["?"; batch.len()].join(",");
            let sql = format!(
                "SELECT e.source_id, n.id, n.qualified_name, n.label, n.file_path, n.start_line, n.end_line, e.properties
                 FROM edges e
                 JOIN nodes n ON n.id = e.target_id
                 WHERE e.type = 'CALLS' AND e.source_id IN ({placeholders})
                 ORDER BY e.source_id ASC, n.file_path ASC, n.start_line ASC, n.id ASC"
            );
            let Ok(mut stmt) = conn.prepare(&sql) else {
                continue;
            };
            let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(batch.iter().copied()), |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    GraphNode {
                        id: row.get(1)?,
                        qualified_name: row.get(2)?,
                        label: row.get(3)?,
                        file_path: row.get::<_, String>(4)?.replace('\\', "/"),
                        start_line: row.get::<_, i64>(5)?.max(0) as u32,
                        end_line: row.get::<_, i64>(6)?.max(0) as u32,
                    },
                    row.get::<_, String>(7)?,
                ))
            }) else {
                continue;
            };

            for (src_id, dst_node, edge_props) in rows.flatten() {
                if !is_visible_downstream_target(&dst_node.file_path, &edge_props, allow_test_targets)
                {
                    continue;
                }
                let dst_id = dst_node.id;
                let already_known = nodes_by_id.contains_key(&dst_id);
                if !already_known {
                    if nodes_by_id.len() >= max_nodes {
                        truncated = true;
                        *unexpanded_counts.entry(src_id).or_default() += 1;
                        continue;
                    }
                    nodes_by_id.insert(dst_id, dst_node);
                    if next_seen.insert(dst_id) {
                        next_frontier.push(dst_id);
                    }
                }
                let children = adj.entry(src_id).or_default();
                if !children.iter().any(|(id, _)| *id == dst_id) {
                    // 解析器给出的边保留策略和置信度，不能将“仅名称唯一”渲染成直接调用事实。
                    let evidence = static_edge_hint(&edge_props);
                    children.push((dst_id, evidence));
                    max_depth_reached = max_depth_reached.max(depth);
                }
            }
        }

        frontier = next_frontier;
    }

    // 达到最大跳数上限且最外层仍有未探索出边时标注截断，不把剩余分支列为待办。
    if !frontier.is_empty() && has_any_visible_outbound(conn, &frontier, allow_test_targets) {
        truncated = true;
    }

    // 3. 收集全部涉及的非敏感源码文件。
    let involved_files: Vec<String> = nodes_by_id
        .values()
        .map(|n| n.file_path.clone())
        .filter(|p| !p.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    // 4. 渲染带行号定位的缩进调用树（祖先栈破环 + 共享子树 `[see above]` 折叠）。
    let mut tree_text = String::new();
    let tree_char_budget = max_chars.saturating_sub(2_400).max(max_chars / 2);
    let mut tree_truncated_by_chars = false;
    let mut expanded: HashSet<i64> = HashSet::new();

    for &root_id in &root_ids {
        if tree_text.chars().count() >= tree_char_budget {
            tree_truncated_by_chars = true;
            break;
        }
        let mut ancestors = HashSet::new();
        render_subtree(
            root_id,
            "",
            0,
            &nodes_by_id,
            &adj,
            &unexpanded_counts,
            &mut ancestors,
            &mut expanded,
            tree_char_budget,
            &mut tree_text,
            &mut tree_truncated_by_chars,
        );
    }
    if tree_truncated_by_chars {
        truncated = true;
    }

    let mut formatted = format!(
        "Graph coverage: {} entry roots, {} unique symbols across {} files, max depth reached {}/{} hops{}.\n\n### Downstream Call Tree\n{}",
        root_ids.len(),
        nodes_by_id.len(),
        involved_files.len(),
        max_depth_reached,
        max_depth,
        if truncated {
            " (truncated by graph/text budget)"
        } else {
            " (all visible indexed edges within budget)"
        },
        tree_text
    );
    if tree_truncated_by_chars {
        formatted.push_str("... (call tree truncated by prompt budget)\n");
    }

    if !involved_files.is_empty() {
        const MAX_FILES_SHOWN: usize = 60;
        let shown = &involved_files[..involved_files.len().min(MAX_FILES_SHOWN)];
        let extra = involved_files.len() - shown.len();
        formatted.push_str("\n### Files Reached in Downstream Chain\n");
        if extra > 0 {
            formatted.push_str(&format!(
                "{}, ... (+{extra} more)\n",
                shown.join(", ")
            ));
        } else {
            formatted.push_str(&format!("{}\n", shown.join(", ")));
        }
    }

    if formatted.chars().count() > max_chars {
        formatted = formatted.chars().take(max_chars).collect();
        truncated = true;
    }

    DownstreamTreeSummary {
        root_count: root_ids.len(),
        total_nodes: nodes_by_id.len(),
        max_depth_reached,
        truncated,
        involved_files,
        formatted_markdown: formatted,
    }
}

#[allow(clippy::too_many_arguments)]
fn render_subtree(
    node_id: i64,
    evidence: &str,
    depth: usize,
    nodes_by_id: &HashMap<i64, GraphNode>,
    adj: &HashMap<i64, Vec<(i64, String)>>,
    unexpanded_counts: &HashMap<i64, usize>,
    ancestors: &mut HashSet<i64>,
    expanded: &mut HashSet<i64>,
    char_budget: usize,
    out: &mut String,
    truncated_by_chars: &mut bool,
) {
    if out.chars().count() >= char_budget {
        *truncated_by_chars = true;
        return;
    }
    let Some(node) = nodes_by_id.get(&node_id) else {
        return;
    };
    let indent = "  ".repeat(depth);
    let prefix = if depth == 0 { "- " } else { "-> " };
    let loc = format_node_location(node);

    if ancestors.contains(&node_id) {
        out.push_str(&format!(
            "{indent}{prefix}{} ({loc}){evidence} [recursive cycle]\n",
            node.qualified_name
        ));
        return;
    }

    let children = adj.get(&node_id).map(Vec::as_slice).unwrap_or(&[]);
    let extra_unexpanded = unexpanded_counts.get(&node_id).copied().unwrap_or(0);
    let has_subcalls = !children.is_empty() || extra_unexpanded > 0;

    if has_subcalls && !expanded.insert(node_id) {
        out.push_str(&format!(
            "{indent}{prefix}{} ({loc}){evidence} [see above]\n",
            node.qualified_name
        ));
        return;
    }

    out.push_str(&format!("{indent}{prefix}{} ({loc})\n", node.qualified_name));
    if !has_subcalls {
        return;
    }

    ancestors.insert(node_id);
    let shown_children = children.len().min(MAX_DOWNSTREAM_CHILDREN_PER_NODE);
    for (child_id, hint) in &children[..shown_children] {
        render_subtree(
            *child_id,
            hint,
            depth + 1,
            nodes_by_id,
            adj,
            unexpanded_counts,
            ancestors,
            expanded,
            char_budget,
            out,
            truncated_by_chars,
        );
        if *truncated_by_chars {
            break;
        }
    }
    let omitted = (children.len() - shown_children) + extra_unexpanded;
    if omitted > 0 && !*truncated_by_chars {
        let child_indent = "  ".repeat(depth + 1);
        out.push_str(&format!(
            "{child_indent}-> ... (+{omitted} more callees)\n"
        ));
    }
    ancestors.remove(&node_id);
}

fn static_edge_hint(properties: &str) -> String {
    let attrs = serde_json::from_str::<serde_json::Value>(properties).unwrap_or_default();
    let strategy = attrs["strategy"].as_str().filter(|s| s.len() <= 48 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')).unwrap_or("unknown");
    let confidence = attrs["confidence"].as_f64().filter(|n| (0.0..=1.0).contains(n))
        .map(|n| format!(", confidence={n:.2}")).unwrap_or_default();
    format!(" [static inference: {strategy}{confidence}]")
}

fn format_node_location(node: &GraphNode) -> String {
    if node.start_line > 0 {
        let end = node.end_line.max(node.start_line);
        format!("{}:L{}-L{}", node.file_path, node.start_line, end)
    } else {
        node.file_path.clone()
    }
}

/// 检查下游目标文件与调用点文件是否均非敏感路径，且排除 vendor/生成代码与无关测试文件。
fn is_visible_downstream_target(
    file_path: &str,
    edge_props: &str,
    allow_test_targets: bool,
) -> bool {
    if file_path.is_empty()
        || is_sensitive_path(file_path)
        || is_vendor_or_generated_path(file_path)
        || (!allow_test_targets && is_test_path(file_path))
    {
        return false;
    }
    if let Ok(props) = serde_json::from_str::<serde_json::Value>(edge_props)
        && let Some(site_path) = props["call_sites"]["file_path"].as_str()
        && is_sensitive_path(site_path)
    {
        return false;
    }
    true
}

fn resolve_visible_node(conn: &Connection, name: &str) -> Option<GraphNode> {
    let (id, qualified_name, file_path) = super::symbol_lens::unique_definition(conn, name)?;
    conn.query_row(
        "SELECT label, start_line, end_line FROM nodes WHERE id = ?1", [id], |row| {
            Ok(GraphNode {
                id, qualified_name, file_path,
                label: row.get(0)?,
                start_line: row.get::<_, i64>(1)?.max(0) as u32,
                end_line: row.get::<_, i64>(2)?.max(0) as u32,
            })
        },
    ).ok()
}

fn query_container_top_methods(
    conn: &Connection,
    owner_id: i64,
    limit: usize,
) -> Vec<GraphNode> {
    let Ok(mut stmt) = conn.prepare_cached(
        "SELECT m.id, m.qualified_name, m.label, m.file_path, m.start_line, m.end_line
         FROM edges e
         JOIN nodes m ON m.id = e.target_id
         LEFT JOIN edges out_e ON out_e.source_id = m.id AND out_e.type = 'CALLS'
         WHERE e.source_id = ?1 AND e.type = 'DEFINES_METHOD'
         GROUP BY m.id
         ORDER BY COUNT(out_e.target_id) DESC, m.start_line ASC, m.id ASC
         LIMIT ?2",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(rusqlite::params![owner_id, limit as i64], |row| {
        Ok(GraphNode {
            id: row.get(0)?,
            qualified_name: row.get(1)?,
            label: row.get(2)?,
            file_path: row.get::<_, String>(3)?.replace('\\', "/"),
            start_line: row.get::<_, i64>(4)?.max(0) as u32,
            end_line: row.get::<_, i64>(5)?.max(0) as u32,
        })
    }) else {
        return Vec::new();
    };
    rows.flatten()
        .filter(|n| !n.file_path.is_empty() && !is_sensitive_path(&n.file_path))
        .collect()
}

fn query_top_outbound_callables_in_files(
    snapshot_db: &Path,
    files: &[String],
    limit: usize,
) -> Vec<String> {
    if files.is_empty() || limit == 0 {
        return Vec::new();
    }
    let Ok(Some(store)) = open_read_only_if_exists(snapshot_db) else {
        return Vec::new();
    };
    let conn = store.connection();
    let visible_files: Vec<String> = files
        .iter()
        .map(|f| f.replace('\\', "/"))
        .filter(|f| !f.is_empty() && !is_sensitive_path(f) && !is_vendor_or_generated_path(f))
        .take(128)
        .collect();
    if visible_files.is_empty() {
        return Vec::new();
    }
    let placeholders = vec!["?"; visible_files.len()].join(",");
    let sql = format!(
        "SELECT n.qualified_name, COUNT(e.target_id) AS out_deg
         FROM nodes n
         LEFT JOIN edges e ON e.source_id = n.id AND e.type = 'CALLS'
         WHERE n.file_path IN ({placeholders})
           AND n.label IN ('Function', 'Method')
         GROUP BY n.id
         ORDER BY out_deg DESC, n.file_path ASC, n.start_line ASC
         LIMIT {limit}"
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map(
        rusqlite::params_from_iter(visible_files.iter().map(String::as_str)),
        |row| row.get::<_, String>(0),
    ) else {
        return Vec::new();
    };
    rows.flatten().collect()
}

fn has_any_visible_outbound(
    conn: &Connection,
    frontier: &[i64],
    allow_test_targets: bool,
) -> bool {
    for batch in frontier.chunks(256) {
        let placeholders = vec!["?"; batch.len()].join(",");
        let sql = format!(
            "SELECT n.file_path, e.properties
             FROM edges e
             JOIN nodes n ON n.id = e.target_id
             WHERE e.type = 'CALLS' AND e.source_id IN ({placeholders})
             LIMIT 32"
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            continue;
        };
        let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(batch.iter().copied()), |row| {
            Ok((
                row.get::<_, String>(0)?.replace('\\', "/"),
                row.get::<_, String>(1)?,
            ))
        }) else {
            continue;
        };
        if rows
            .flatten()
            .any(|(path, props)| is_visible_downstream_target(&path, &props, allow_test_targets))
        {
            return true;
        }
    }
    false
}
