//! 阶段 1：基于提交快照索引的 0 Token 确定性图谱聚类与纯目录降级。
//!
//! 算法全部采用字典序稳定排序，保证相同输入永远产出一致的 `RepoClusterGraph`：
//! 1. 识别测试文件与第三方/生成代码，避免干扰生产模块的入口与 fan-in 热点指标；
//! 2. 目录自底向上归约（合并过碎子目录），对超大扁平目录按「首词根 + 耦合边权重」确定性细分；
//! 3. 将候选模块收敛至 4~14 个并提取核心文件、入口符号、枢纽符号、关键类型与跨模块依赖；
//! 4. 当仓库非 12 种 AST 语言符号极少或超 `MAX_INDEX_FILES` 限制时，优雅降级为纯目录骨架。

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use git2::{ObjectType, Repository, TreeWalkMode, TreeWalkResult};

use crate::code_index::{open_read_only_if_exists, read_index_stats};
use crate::types::domain_ui_resources;
use crate::types::Result;

use super::{
    ClusterMode, ModuleCluster, ModuleDepEdge, RepoClusterGraph, is_sensitive_path, is_test_path,
    is_vendor_or_generated_path, wiki_error,
};

const MIN_CLUSTER_FILES: usize = 3;
const MIN_CLUSTER_SYMBOLS: usize = 15;
const MAX_FLAT_DIR_FILES: usize = 25;
const MAX_CLUSTERS: usize = 14;
const FALLBACK_MAX_DEPTH: usize = 3;
const FALLBACK_MAX_FILES: usize = 2_000;
const MIN_AST_SYMBOLS_FOR_GRAPH_MODE: usize = 10;
/// 全局公共底座文件降权阈值：被 >= 8 个不同生产文件依赖时触发 Hub Dampening 对数降权。
const HUB_DAMPENING_MIN_IN_PEERS: usize = 8;
/// 耦合度定点缩放因子（避免浮点累加顺序误差，同时保留对数衰减区分度）。
const COUPLING_WEIGHT_SCALE: f64 = 100.0;

/// 单文件参与聚类计算时的内部结构画像。
#[derive(Clone, Debug)]
struct FileNodeInfo {
    rel_path: String,
    is_test: bool,
    is_vendor: bool,
    symbol_count: usize,
    ext: String,
}

/// 单个符号节点信息（供计算入口/枢纽/类型与跨模块依赖）。
#[derive(Clone, Debug)]
struct SymbolInfo {
    id: i64,
    label: String,
    name: String,
    qualified_name: String,
    file_path: String,
    start_line: u32,
    end_line: u32,
}

/// 从提交快照 `index.db` 构建 0 Token 聚类骨架；若快照不可用或 AST 符号过少则自动降级纯目录骨架。
pub fn build_cluster_graph(
    repo_path: &Path,
    commit_oid: &str,
    snapshot_db: Option<&Path>,
) -> Result<RepoClusterGraph> {
    if let Some(db_path) = snapshot_db
        && let Some(graph) = try_build_from_snapshot(commit_oid, db_path)?
    {
        return Ok(graph);
    }
    let repo = crate::GitService::open_repository(repo_path)?;
    build_directory_fallback_graph(&repo, commit_oid, None)
}

/// 尝试基于提交快照 SQLite 图谱做确定性聚类；当符号过少时返回 `Ok(None)` 交由纯目录降级处理。
fn try_build_from_snapshot(commit_oid: &str, db_path: &Path) -> Result<Option<RepoClusterGraph>> {
    let Some(store) = open_read_only_if_exists(db_path)? else {
        return Ok(None);
    };
    let conn = store.connection();

    // 1. 读取全部 File 节点（排除敏感路径）。
    let mut files: BTreeMap<String, FileNodeInfo> = BTreeMap::new();
    let mut file_id_to_path: HashMap<i64, String> = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT id, file_path FROM nodes WHERE label = 'File' AND file_path != '' ORDER BY file_path ASC")
            .map_err(|err| wiki_error(domain_ui_resources::WIKI_DB_QUERY_FAILED, &[("error", &err.to_string())]))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|err| wiki_error(domain_ui_resources::WIKI_DB_QUERY_FAILED, &[("error", &err.to_string())]))?;
        for row in rows {
            let (id, raw_path) = row.map_err(|err| {
                wiki_error(
                    domain_ui_resources::WIKI_DB_QUERY_FAILED,
                    &[("error", &err.to_string())],
                )
            })?;
            let rel_path = raw_path.replace('\\', "/");
            if is_sensitive_path(&rel_path) {
                continue;
            }
            file_id_to_path.insert(id, rel_path.clone());
            files.insert(
                rel_path.clone(),
                FileNodeInfo {
                    is_test: is_test_path(&rel_path),
                    is_vendor: is_vendor_or_generated_path(&rel_path),
                    symbol_count: 0,
                    ext: file_extension(&rel_path),
                    rel_path,
                },
            );
        }
    }

    // 2. 读取全部定义类符号节点，统计每文件符号数并区分生产符号与测试符号。
    let mut symbols: HashMap<i64, SymbolInfo> = HashMap::new();
    let mut non_test_symbol_count = 0usize;
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, label, name, qualified_name, file_path, start_line, end_line
                 FROM nodes
                 WHERE label IN ('Function','Method','Class','Struct','Interface','Enum','Trait','Type','Field')
                   AND file_path != ''
                 ORDER BY id ASC",
            )
            .map_err(|err| wiki_error(domain_ui_resources::WIKI_DB_QUERY_FAILED, &[("error", &err.to_string())]))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(SymbolInfo {
                    id: row.get(0)?,
                    label: row.get(1)?,
                    name: row.get(2)?,
                    qualified_name: row.get(3)?,
                    file_path: row.get::<_, String>(4)?.replace('\\', "/"),
                    start_line: row.get::<_, i64>(5)?.max(0) as u32,
                    end_line: row.get::<_, i64>(6)?.max(0) as u32,
                })
            })
            .map_err(|err| wiki_error(domain_ui_resources::WIKI_DB_QUERY_FAILED, &[("error", &err.to_string())]))?;
        for row in rows {
            let sym = row.map_err(|err| {
                wiki_error(
                    domain_ui_resources::WIKI_DB_QUERY_FAILED,
                    &[("error", &err.to_string())],
                )
            })?;
            if is_sensitive_path(&sym.file_path) {
                continue;
            }
            let entry = files
                .entry(sym.file_path.clone())
                .or_insert_with(|| FileNodeInfo {
                    is_test: is_test_path(&sym.file_path),
                    is_vendor: is_vendor_or_generated_path(&sym.file_path),
                    symbol_count: 0,
                    ext: file_extension(&sym.file_path),
                    rel_path: sym.file_path.clone(),
                });
            entry.symbol_count += 1;
            if !entry.is_test && !entry.is_vendor {
                non_test_symbol_count += 1;
            }
            symbols.insert(sym.id, sym);
        }
    }

    if files.is_empty() || non_test_symbol_count < MIN_AST_SYMBOLS_FOR_GRAPH_MODE {
        return Ok(None);
    }

    // 3. 读取 IMPORTS 与 CALLS 边，构造文件级无向耦合权重（含 Hub Dampening 降权）和符号级有向调用度。
    let mut file_edge_weight: HashMap<String, usize> = HashMap::new();
    let mut file_in_peers: HashMap<String, HashSet<String>> = HashMap::new();
    let mut sym_in_non_test: HashMap<i64, usize> = HashMap::new();
    let mut sym_out_non_test: HashMap<i64, usize> = HashMap::new();
    let mut directed_edges: Vec<(String, String, Option<String>, usize)> = Vec::new();

    {
        let mut stmt = conn
            .prepare("SELECT source_id, target_id, type FROM edges WHERE type IN ('CALLS', 'IMPORTS')")
            .map_err(|err| wiki_error(domain_ui_resources::WIKI_DB_QUERY_FAILED, &[("error", &err.to_string())]))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|err| wiki_error(domain_ui_resources::WIKI_DB_QUERY_FAILED, &[("error", &err.to_string())]))?;

        for row in rows {
            let (src_id, dst_id, edge_type) = row.map_err(|err| {
                wiki_error(
                    domain_ui_resources::WIKI_DB_QUERY_FAILED,
                    &[("error", &err.to_string())],
                )
            })?;
            let src_file = symbols
                .get(&src_id)
                .map(|s| s.file_path.as_str())
                .or_else(|| file_id_to_path.get(&src_id).map(String::as_str));
            let dst_file = symbols
                .get(&dst_id)
                .map(|s| s.file_path.as_str())
                .or_else(|| file_id_to_path.get(&dst_id).map(String::as_str));
            let (Some(src_file), Some(dst_file)) = (src_file, dst_file) else {
                continue;
            };
            let src_info = files.get(src_file);
            let dst_info = files.get(dst_file);
            let src_is_prod = src_info.is_some_and(|f| !f.is_test && !f.is_vendor);
            let dst_is_prod = dst_info.is_some_and(|f| !f.is_test && !f.is_vendor);

            // 测试代码调用不推高生产代码入口与 fan-in 热点。
            if edge_type == "CALLS" && src_is_prod && dst_is_prod {
                *sym_in_non_test.entry(dst_id).or_default() += 1;
                *sym_out_non_test.entry(src_id).or_default() += 1;
            }

            if src_file == dst_file || !src_is_prod || !dst_is_prod {
                continue;
            }

            let weight = if edge_type == "IMPORTS" { 2 } else { 1 };
            *file_edge_weight.entry(src_file.to_string()).or_default() += weight;
            *file_edge_weight.entry(dst_file.to_string()).or_default() += weight;
            file_in_peers
                .entry(dst_file.to_string())
                .or_default()
                .insert(src_file.to_string());
            let sample = symbols.get(&dst_id).map(|s| s.name.clone());
            directed_edges.push((src_file.to_string(), dst_file.to_string(), sample, weight));
        }
    }

    // Hub Dampening：对全局高入度公共底座文件（如 types.rs / theme.rs / utils.rs）的入边做对数降权，
    // 防止不同业务域的孤立文件或尾簇仅因共享公共工具而被错误吸入同一簇。
    let mut file_coupling = FileCoupling::new();
    for (src_file, dst_file, _, raw_weight) in &directed_edges {
        let dst_in_peers = file_in_peers.get(dst_file).map_or(0, HashSet::len);
        let damped_weight = dampened_coupling_weight(*raw_weight, dst_in_peers);
        // 每条有向边先按原目标降权，再对称记录；平行边在计分时逐条累加。
        file_coupling.entry(src_file).or_default().push((dst_file, damped_weight));
        file_coupling.entry(dst_file).or_default().push((src_file, damped_weight));
    }

    // 4. 两级确定性聚类：目录归约 → 超大扁平目录词根+耦合细分 → 收敛至 MAX_CLUSTERS。
    let prod_files: Vec<&FileNodeInfo> = files
        .values()
        .filter(|f| !f.is_test && !f.is_vendor)
        .collect();
    let mut groups = coalesce_directories(&prod_files);
    groups = split_large_flat_groups(groups, &file_coupling);
    groups = clamp_cluster_count(groups, &file_coupling, MAX_CLUSTERS);

    // 5. 将测试文件并入路径前缀最匹配的模块（仅作测试数统计，不单独立簇）。
    let mut test_counts: HashMap<String, usize> = HashMap::new();
    let group_keys: Vec<String> = groups.keys().cloned().collect();
    for file in files.values().filter(|f| f.is_test) {
        if let Some(owner) = best_group_for_test_file(&file.rel_path, &group_keys) {
            *test_counts.entry(owner).or_default() += 1;
        }
    }

    // 建立 file -> cluster_id 映射以统计跨模块依赖与外部调用。
    let mut file_to_cluster: HashMap<String, String> = HashMap::new();
    let mut ordered_groups: Vec<(String, Vec<String>)> = groups.into_iter().collect();
    ordered_groups.sort_by(|a, b| a.0.cmp(&b.0));

    let mut cluster_ids: Vec<(String, String, Vec<String>)> = Vec::new();
    let mut used_ids = HashSet::new();
    for (label, mut member_files) in ordered_groups {
        member_files.sort();
        let cid = unique_cluster_id(&label, &mut used_ids);
        for f in &member_files {
            file_to_cluster.insert(f.clone(), cid.clone());
        }
        cluster_ids.push((cid, label, member_files));
    }

    // 跨模块依赖聚合：(src_cid, dst_cid) -> (edge_count, sample_symbols)。
    let mut cross_out: HashMap<(String, String), (usize, BTreeSet<String>)> = HashMap::new();
    let mut external_in_by_sym: HashMap<i64, usize> = HashMap::new();
    for (src_file, dst_file, sample, weight) in &directed_edges {
        if let (Some(sc), Some(dc)) = (file_to_cluster.get(src_file), file_to_cluster.get(dst_file))
            && sc != dc
        {
            let entry = cross_out
                .entry((sc.clone(), dc.clone()))
                .or_insert_with(|| (0, BTreeSet::new()));
            entry.0 += *weight;
            if let Some(name) = sample {
                entry.1.insert(name.clone());
            }
        }
    }
    // 统计跨模块 CALLS 外部入边用于识别模块入口函数。
    {
        let mut stmt = conn
            .prepare("SELECT source_id, target_id FROM edges WHERE type = 'CALLS'")
            .map_err(|err| wiki_error(domain_ui_resources::WIKI_DB_QUERY_FAILED, &[("error", &err.to_string())]))?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))
            .map_err(|err| wiki_error(domain_ui_resources::WIKI_DB_QUERY_FAILED, &[("error", &err.to_string())]))?;
        for row in rows.flatten() {
            let (s_id, d_id) = row;
            let (Some(s_sym), Some(d_sym)) = (symbols.get(&s_id), symbols.get(&d_id)) else {
                continue;
            };
            if let (Some(sc), Some(dc)) = (
                file_to_cluster.get(&s_sym.file_path),
                file_to_cluster.get(&d_sym.file_path),
            ) && sc != dc
            {
                *external_in_by_sym.entry(d_id).or_default() += 1;
            }
        }
    }

    // 按 cluster 组装完整 ModuleCluster 画像。
    let mut syms_by_file: HashMap<&str, Vec<&SymbolInfo>> = HashMap::new();
    for sym in symbols.values() {
        syms_by_file
            .entry(sym.file_path.as_str())
            .or_default()
            .push(sym);
    }

    let mut clusters = Vec::with_capacity(cluster_ids.len());
    for (cid, label, member_files) in cluster_ids {
        let mut ranked_files = member_files.clone();
        ranked_files.sort_by(|a, b| {
            let score = |p: &str| {
                files.get(p).map_or(0, |f| f.symbol_count * 2)
                    + file_edge_weight.get(p).copied().unwrap_or(0)
            };
            score(b).cmp(&score(a)).then_with(|| a.cmp(b))
        });

        let mut mod_syms: Vec<&SymbolInfo> = Vec::new();
        let mut total_sym_in_mod = 0usize;
        let mut unparsed_exts: BTreeMap<String, usize> = BTreeMap::new();
        for f in &member_files {
            if let Some(info) = files.get(f) {
                total_sym_in_mod += info.symbol_count;
                if info.symbol_count == 0 {
                    *unparsed_exts.entry(info.ext.clone()).or_default() += 1;
                }
            }
            if let Some(list) = syms_by_file.get(f.as_str()) {
                mod_syms.extend(list.iter().copied());
            }
        }

        // 入口符号：Function/Method，优先有外部模块入边或总入边为 0 且出边高者。
        let mut entry_candidates: Vec<(&SymbolInfo, usize, usize)> = mod_syms
            .iter()
            .filter(|s| matches!(s.label.as_str(), "Function" | "Method"))
            .map(|s| {
                let ext_in = external_in_by_sym.get(&s.id).copied().unwrap_or(0);
                let total_in = sym_in_non_test.get(&s.id).copied().unwrap_or(0);
                let total_out = sym_out_non_test.get(&s.id).copied().unwrap_or(0);
                let priority = if ext_in > 0 {
                    2
                } else if total_in == 0 && total_out > 0 {
                    1
                } else {
                    0
                };
                (*s, priority, ext_in + total_out)
            })
            .filter(|(_, p, score)| *p > 0 || *score > 0)
            .collect();
        entry_candidates.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.2.cmp(&a.2))
                .then_with(|| a.0.qualified_name.cmp(&b.0.qualified_name))
        });
        let entry_symbols = dedup_take(
            entry_candidates
                .into_iter()
                .map(|(s, _, _)| s.qualified_name.clone()),
            8,
        );

        // 枢纽符号：排除测试调用后的 fan-in Top 8。
        let mut hub_candidates: Vec<(&SymbolInfo, usize)> = mod_syms
            .iter()
            .filter_map(|s| {
                let fan_in = sym_in_non_test.get(&s.id).copied().unwrap_or(0);
                (fan_in > 0).then_some((*s, fan_in))
            })
            .collect();
        hub_candidates.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| a.0.qualified_name.cmp(&b.0.qualified_name))
        });
        let hub_symbols = dedup_take(
            hub_candidates
                .into_iter()
                .map(|(s, _)| s.qualified_name.clone()),
            8,
        );

        // 关键类型：Struct/Class/Trait/Interface/Enum。
        let mut type_candidates: Vec<&SymbolInfo> = mod_syms
            .iter()
            .copied()
            .filter(|s| {
                matches!(
                    s.label.as_str(),
                    "Struct" | "Class" | "Trait" | "Interface" | "Enum"
                )
            })
            .collect();
        type_candidates.sort_by(|a, b| a.qualified_name.cmp(&b.qualified_name));
        let key_types = dedup_take(
            type_candidates
                .into_iter()
                .map(|s| s.qualified_name.clone()),
            12,
        );

        let outbound_deps = collect_dep_edges(&cross_out, &cid, true);
        let inbound_deps = collect_dep_edges(&cross_out, &cid, false);
        let root_prefixes = common_prefixes(&member_files);
        let coverage_note = format_unparsed_note(&unparsed_exts);

        // 为入口/枢纽/关键类型补充精确文件行号区间，减少 AI 撰稿时浪费工具轮次查定义位置。
        let sym_by_qn: HashMap<&str, &SymbolInfo> = mod_syms
            .iter()
            .copied()
            .map(|s| (s.qualified_name.as_str(), s))
            .collect();
        let mut symbol_locations: BTreeMap<String, String> = BTreeMap::new();
        for qn in entry_symbols
            .iter()
            .chain(hub_symbols.iter())
            .chain(key_types.iter())
        {
            if let Some(sym) = sym_by_qn.get(qn.as_str())
                && sym.start_line > 0
            {
                let end = sym.end_line.max(sym.start_line);
                let loc = if end > sym.start_line {
                    format!("{}:L{}-L{}", sym.file_path, sym.start_line, end)
                } else {
                    format!("{}:L{}", sym.file_path, sym.start_line)
                };
                symbol_locations.insert(qn.clone(), loc);
            }
        }

        clusters.push(ModuleCluster {
            id: cid,
            suggested_name: label.clone(),
            root_prefixes,
            file_count: member_files.len(),
            test_file_count: test_counts.get(&label).copied().unwrap_or(0),
            symbol_count: total_sym_in_mod,
            top_files: ranked_files.into_iter().take(15).collect(),
            all_files: member_files,
            entry_symbols,
            hub_symbols,
            key_types,
            symbol_locations,
            outbound_deps,
            inbound_deps,
            coverage_note,
        });
    }

    // 汇总语言分布与覆盖概况。
    let mut lang_counts: BTreeMap<String, usize> = BTreeMap::new();
    for f in files.values().filter(|f| !f.is_vendor) {
        *lang_counts.entry(f.ext.clone()).or_default() += 1;
    }
    let mut indexed_languages: Vec<(String, usize)> = lang_counts.into_iter().collect();
    indexed_languages.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let coverage_summary = read_index_stats(db_path)
        .ok()
        .flatten()
        .map(|stats| {
            format!(
                "{} files · {} symbols · {} call edges",
                stats.files, stats.symbols, stats.calls
            )
        })
        .unwrap_or_else(|| format!("{} files · {} symbols", files.len(), non_test_symbol_count));

    Ok(Some(RepoClusterGraph {
        commit_oid: commit_oid.to_string(),
        mode: ClusterMode::CodeGraph,
        total_files: files.len(),
        total_symbols: non_test_symbol_count,
        indexed_languages,
        coverage_summary,
        clusters,
    }))
}

/// 纯目录骨架降级模式：适用于非 12 种 AST 语言仓库或文件数超过 `MAX_INDEX_FILES` 的大仓。
pub fn build_directory_fallback_graph(
    repo: &Repository,
    commit_oid: &str,
    reason: Option<&str>,
) -> Result<RepoClusterGraph> {
    let oid = crate::git::object_id::full_oid(repo.object_format(), commit_oid).map_err(|err| {
        wiki_error(
            domain_ui_resources::WIKI_BASE_COMMIT_UNAVAILABLE,
            &[("commit", commit_oid), ("error", &err.to_string())],
        )
    })?;
    let commit = repo.find_commit(oid)?;
    let tree = commit.tree()?;

    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut ext_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_files = 0usize;

    let mut limit_hit = false;
    let walked = tree.walk(TreeWalkMode::PreOrder, |prefix, entry| {
        if total_files >= FALLBACK_MAX_FILES {
            limit_hit = true;
            return TreeWalkResult::Abort;
        }
        let Ok(name) = entry.name() else {
            return TreeWalkResult::Skip;
        };
        let rel = format!("{prefix}{name}");
        if entry.kind() == Some(ObjectType::Tree) {
            if name.starts_with('.') || is_vendor_or_generated_path(&rel) {
                return TreeWalkResult::Skip;
            }
            let depth = rel.split('/').count();
            if depth > FALLBACK_MAX_DEPTH {
                return TreeWalkResult::Skip;
            }
            return TreeWalkResult::Ok;
        }
        if entry.kind() != Some(ObjectType::Blob) {
            return TreeWalkResult::Ok;
        }
        if is_sensitive_path(&rel) || is_vendor_or_generated_path(&rel) {
            return TreeWalkResult::Ok;
        }
        total_files += 1;
        *ext_counts.entry(file_extension(&rel)).or_default() += 1;
        let bucket = top_bucket(&rel);
        groups.entry(bucket).or_default().push(rel);
        TreeWalkResult::Ok
    });
    // git2 将回调主动 Abort 也表示为错误；只在本次确实触顶时接收已收集的样本。
    if !limit_hit {
        walked?;
    }

    let mut used_ids = HashSet::new();
    let mut clusters = Vec::new();
    for (bucket, mut file_list) in groups {
        file_list.sort();
        let id = unique_cluster_id(&bucket, &mut used_ids);
        let test_count = file_list.iter().filter(|f| is_test_path(f)).count();
        let top_files = file_list.iter().take(15).cloned().collect();
        clusters.push(ModuleCluster {
            id,
            suggested_name: bucket.clone(),
            root_prefixes: vec![bucket],
            file_count: file_list.len(),
            test_file_count: test_count,
            symbol_count: 0,
            top_files,
            all_files: file_list,
            entry_symbols: Vec::new(),
            hub_symbols: Vec::new(),
            key_types: Vec::new(),
            symbol_locations: BTreeMap::new(),
            outbound_deps: Vec::new(),
            inbound_deps: Vec::new(),
            coverage_note: reason
                .unwrap_or("Directory fallback mode (no AST graph)")
                .to_string(),
        });
    }

    let mut indexed_languages: Vec<(String, usize)> = ext_counts.into_iter().collect();
    indexed_languages.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    Ok(RepoClusterGraph {
        commit_oid: commit_oid.to_string(),
        mode: ClusterMode::DirectoryFallback,
        total_files,
        total_symbols: 0,
        indexed_languages,
        coverage_summary: reason
            .unwrap_or("Directory fallback mode (limited AST coverage)")
            .to_string(),
        clusters,
    })
}

/// 采集顶层项目元信息摘要（`README*`、`Cargo.toml`、`package.json` 等），供大纲规划补充领域背景。
/// 自动跳过敏感文件与超预算内容。
pub fn collect_repo_meta_snippets(
    repo: &Repository,
    commit_oid: &str,
    max_total_chars: usize,
) -> Result<Vec<(String, String)>> {
    let oid = crate::git::object_id::full_oid(repo.object_format(), commit_oid)?;
    let tree = repo.find_commit(oid)?.tree()?;
    const CANDIDATES: &[&str] = &[
        "README.md",
        "readme.md",
        "README.zh-CN.md",
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "go.mod",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "composer.json",
    ];
    let mut out = Vec::new();
    let mut used = 0usize;
    for name in CANDIDATES {
        if used >= max_total_chars {
            break;
        }
        if is_sensitive_path(name) {
            continue;
        }
        let Ok(entry) = tree.get_path(Path::new(name)) else {
            continue;
        };
        let Ok(obj) = entry.to_object(repo) else {
            continue;
        };
        let Some(blob) = obj.as_blob() else {
            continue;
        };
        let text = String::from_utf8_lossy(blob.content());
        let remain = max_total_chars.saturating_sub(used);
        let snippet: String = text.chars().take(remain.min(2_500)).collect();
        if !snippet.trim().is_empty() {
            used += snippet.chars().count();
            out.push(((*name).to_string(), snippet));
        }
    }
    Ok(out)
}

/// 第一步：目录自底向上归约，合并过碎目录（文件数 < 3 且符号数 < 15）。
fn coalesce_directories(files: &[&FileNodeInfo]) -> BTreeMap<String, Vec<String>> {
    let mut by_dir: BTreeMap<String, Vec<&FileNodeInfo>> = BTreeMap::new();
    for file in files {
        let dir = parent_dir(&file.rel_path);
        by_dir.entry(dir).or_default().push(*file);
    }

    // 按目录深度降序逐层合并过碎叶子目录到父目录。
    let mut dirs_by_depth: Vec<String> = by_dir.keys().cloned().collect();
    dirs_by_depth.sort_by(|a, b| dir_depth(b).cmp(&dir_depth(a)).then_with(|| a.cmp(b)));

    for dir in dirs_by_depth {
        if dir == "(root)" {
            continue;
        }
        let Some(items) = by_dir.get(&dir) else {
            continue;
        };
        let file_count = items.len();
        let sym_count: usize = items.iter().map(|f| f.symbol_count).sum();
        if file_count < MIN_CLUSTER_FILES && sym_count < MIN_CLUSTER_SYMBOLS {
            let parent = parent_dir(&dir);
            if let Some(moved) = by_dir.remove(&dir) {
                by_dir.entry(parent).or_default().extend(moved);
            }
        }
    }

    by_dir
        .into_iter()
        .map(|(k, list)| (k, list.into_iter().map(|f| f.rel_path.clone()).collect()))
        .collect()
}

/// 第二步：超大扁平目录按「文件主干首词根 + 耦合边权重」确定性细分。
fn split_large_flat_groups(
    groups: BTreeMap<String, Vec<String>>,
    coupling: &FileCoupling<'_>,
) -> BTreeMap<String, Vec<String>> {
    let mut result: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (dir, mut files) in groups {
        files.sort();
        if files.len() <= MAX_FLAT_DIR_FILES {
            result.insert(dir, files);
            continue;
        }

        // 1. 按文件名主干首词根分组。
        let mut by_stem: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for f in &files {
            let root = file_stem_root(f);
            by_stem.entry(root).or_default().push(f.clone());
        }

        let mut seeded: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut orphans: Vec<String> = Vec::new();
        for (stem, list) in by_stem {
            if list.len() >= 2 {
                seeded.insert(stem, list);
            } else {
                orphans.extend(list);
            }
        }

        // 若所有文件词根都不重复，保留原目录组不强行拆碎。
        if seeded.is_empty() {
            result.insert(dir, files);
            continue;
        }

        // 2. 孤立文件按耦合边权重并入最高耦合小组（平手按字典序取第一个）。
        let mut misc: Vec<String> = Vec::new();
        let mut owners = group_owners(&seeded);
        for orphan in orphans {
            let best = strongest_neighbor(std::slice::from_ref(&orphan), coupling, &owners, None);
            if let Some(stem) = best {
                // 已并入的孤立文件会影响后续计分；未分配的 misc 仍不参与竞争。
                owners.insert(orphan.clone(), stem.clone());
                seeded.entry(stem).or_default().push(orphan);
            } else {
                misc.push(orphan);
            }
        }
        if !misc.is_empty() {
            seeded.insert("misc".to_string(), misc);
        }

        for (stem, list) in seeded {
            let key = if dir == "(root)" {
                stem
            } else {
                format!("{dir}/{stem}")
            };
            result.insert(key, list);
        }
    }
    result
}

/// 第三步：若模块簇仍超过 `max_clusters`，将最小簇按耦合度或字典序合并至邻近簇。
fn clamp_cluster_count(
    mut groups: BTreeMap<String, Vec<String>>,
    coupling: &FileCoupling<'_>,
    max_clusters: usize,
) -> BTreeMap<String, Vec<String>> {
    if groups.len() <= max_clusters {
        return groups;
    }
    let mut owners = group_owners(&groups);
    let mut sizes = BTreeSet::new();
    let mut siblings: HashMap<String, BTreeSet<String>> = HashMap::new();
    for (key, files) in &groups {
        sizes.insert((files.len(), Reverse(key.clone())));
        siblings.entry(parent_dir(key)).or_default().insert(key.clone());
    }
    while groups.len() > max_clusters {
        // 最小簇平手取字典序最后；无跨簇边时优先同父目录，再取全局字典序最小。
        let Some((_, Reverse(key))) = sizes.pop_first() else { break };
        let files = groups.remove(&key).unwrap();
        let peers = siblings.get_mut(&parent_dir(&key)).unwrap();
        peers.remove(&key);
        let Some(target) = strongest_neighbor(&files, coupling, &owners, Some(&key))
            .or_else(|| peers.first().cloned())
            .or_else(|| groups.keys().next().cloned())
        else { break };
        for file in &files {
            owners.insert(file.clone(), target.clone());
        }
        let members = groups.get_mut(&target).unwrap();
        sizes.remove(&(members.len(), Reverse(target.clone())));
        members.extend(files);
        sizes.insert((members.len(), Reverse(target)));
    }
    groups
}

/// 提取文件名主干首词根（按 `_`、`-` 与驼峰切分首段，确定性纯函数）。
pub fn file_stem_root(rel_path: &str) -> String {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let stem = file_name.split('.').next().unwrap_or(file_name);
    let first_part = stem.split(['_', '-']).find(|seg| !seg.is_empty()).unwrap_or(stem);
    // 驼峰首词切分：遇到首个大写转折点截止（保留全大写缩写）。
    let chars: Vec<char> = first_part.chars().collect();
    let mut end = chars.len();
    for idx in 1..chars.len() {
        if chars[idx].is_uppercase() && chars[idx - 1].is_lowercase() {
            end = idx;
            break;
        }
    }
    let root: String = chars[..end].iter().collect::<String>().to_lowercase();
    if root.is_empty() {
        "misc".to_string()
    } else {
        root
    }
}

type FileCoupling<'a> = HashMap<&'a str, Vec<(&'a str, usize)>>;

fn group_owners(groups: &BTreeMap<String, Vec<String>>) -> HashMap<String, String> {
    groups.iter().flat_map(|(key, files)| {
        files.iter().map(move |file| (file.clone(), key.clone()))
    }).collect()
}

/// 仅遍历待合并文件的邻接边，不枚举与所有候选簇之间的文件笛卡尔积。
fn strongest_neighbor(
    files: &[String],
    coupling: &FileCoupling<'_>,
    owners: &HashMap<String, String>,
    source: Option<&str>,
) -> Option<String> {
    let mut scores: HashMap<&str, usize> = HashMap::new();
    for file in files {
        if let Some(edges) = coupling.get(file.as_str()) {
            for &(neighbor, weight) in edges {
                if let Some(owner) = owners.get(neighbor)
                    && Some(owner.as_str()) != source
                {
                    *scores.entry(owner).or_default() += weight;
                }
            }
        }
    }
    let parent = source.map(parent_dir);
    scores.into_iter()
        .filter(|(_, score)| *score > 0)
        .map(|(key, score)| {
            let same_parent = parent.as_ref().is_some_and(|p| p == &parent_dir(key));
            (score, same_parent, Reverse(key))
        })
        .max()
        .map(|(_, _, Reverse(key))| key.to_string())
}

fn parent_dir(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((parent, _)) if !parent.is_empty() => parent.to_string(),
        _ => "(root)".to_string(),
    }
}

fn dir_depth(dir: &str) -> usize {
    if dir == "(root)" {
        0
    } else {
        dir.split('/').count()
    }
}

fn top_bucket(rel_path: &str) -> String {
    match rel_path.split_once('/') {
        Some((top, _)) if !top.is_empty() => top.to_string(),
        _ => "(root)".to_string(),
    }
}

fn file_extension(rel_path: &str) -> String {
    let name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_lowercase())
        .filter(|ext| !ext.is_empty())
        .unwrap_or_else(|| "other".to_string())
}

fn best_group_for_test_file(test_path: &str, groups: &[String]) -> Option<String> {
    let stem = file_stem_root(test_path);
    groups
        .iter()
        .find(|g| g.to_lowercase().contains(&stem))
        .or_else(|| groups.first())
        .cloned()
}

fn unique_cluster_id(label: &str, used: &mut HashSet<String>) -> String {
    let mut base = String::from("cluster-");
    let mut prev_dash = true;
    for ch in label.chars() {
        if ch.is_ascii_alphanumeric() {
            base.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash {
            base.push('-');
            prev_dash = true;
        }
    }
    let base = base.trim_end_matches('-').to_string();
    let base = if base == "cluster" || base.is_empty() {
        "cluster-root".to_string()
    } else {
        base
    };
    if used.insert(base.clone()) {
        return base;
    }
    for n in 2usize.. {
        let candidate = format!("{base}-{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}

fn collect_dep_edges(
    cross: &HashMap<(String, String), (usize, BTreeSet<String>)>,
    cid: &str,
    outbound: bool,
) -> Vec<ModuleDepEdge> {
    let mut edges: Vec<ModuleDepEdge> = cross
        .iter()
        .filter_map(|((src, dst), (count, samples))| {
            let matched = if outbound { src == cid } else { dst == cid };
            matched.then(|| ModuleDepEdge {
                target_cluster_id: if outbound { dst.clone() } else { src.clone() },
                edge_count: *count,
                sample_symbols: samples.iter().take(4).cloned().collect(),
            })
        })
        .collect();
    edges.sort_by(|a, b| {
        b.edge_count
            .cmp(&a.edge_count)
            .then_with(|| a.target_cluster_id.cmp(&b.target_cluster_id))
    });
    edges
}

fn common_prefixes(files: &[String]) -> Vec<String> {
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    for f in files {
        dirs.insert(parent_dir(f));
    }
    dirs.into_iter().take(6).collect()
}

fn format_unparsed_note(unparsed_exts: &BTreeMap<String, usize>) -> String {
    if unparsed_exts.is_empty() {
        return String::new();
    }
    let total: usize = unparsed_exts.values().sum();
    let top: Vec<String> = unparsed_exts
        .iter()
        .take(4)
        .map(|(ext, count)| format!(".{ext}({count})"))
        .collect();
    format!("{total} non-AST files: {}", top.join(", "))
}

fn dedup_take<I: Iterator<Item = String>>(iter: I, limit: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in iter {
        if seen.insert(item.clone()) {
            out.push(item);
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

/// 确定性 Hub Dampening 耦合权重：目标文件被大量不同文件依赖时按 `1 / (1 + ln(in_peers))` 对数衰减。
pub(crate) fn dampened_coupling_weight(raw_weight: usize, dst_in_peers: usize) -> usize {
    let scaled = raw_weight as f64 * COUPLING_WEIGHT_SCALE;
    if dst_in_peers < HUB_DAMPENING_MIN_IN_PEERS {
        return scaled as usize;
    }
    let factor = 1.0 + (dst_in_peers as f64).ln();
    (scaled / factor).round().max(1.0) as usize
}
