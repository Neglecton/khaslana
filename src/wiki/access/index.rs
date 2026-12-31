//! 快照索引只读适配。调用链每一跳先验证定义与调用点，再决定是否继续展开。

use std::collections::{BTreeSet, VecDeque};
use std::path::Path;

use rusqlite::Connection;
use serde_json::{Value, json};

use super::query::{Page, Snapshot, clip};
use super::{below, error};
use crate::code_index::{self, CodeIndexStore, SearchOptions};
use crate::types::{GitError, Result};

fn unavailable<T>(_: T) -> GitError { error("snapshot_query_failed") }

fn store(db: &Path) -> Result<CodeIndexStore> {
    code_index::open_read_only_if_exists(db).map_err(unavailable)?.ok_or_else(|| error("snapshot_unavailable"))
}

pub(super) fn run(view: &Snapshot<'_>, page: &mut Page, name: &str, db: &Path) -> Result<()> {
    match name {
        "check_index_coverage" => {
            let list = |key: &str| -> Result<Vec<String>> {
                match page.args.get(key) {
                    None => Ok(Vec::new()),
                    Some(v) => serde_json::from_value(v.clone()).map_err(|_| error("invalid_arguments")),
                }
            };
            let mut data = CodeIndexStore::check_snapshot_coverage(db, &list("paths")?, &list("scopes")?,
                page.offset, page.limit, |path| view.policy.allows(path)).map_err(unavailable)?;
            if let Some(results) = data["results"].as_array_mut() {
                for row in results {
                    if let Some(map) = row.as_object_mut() {
                        map.retain(|key, _| matches!(key.as_str(), "path" | "status" | "reason" | "freshness" | "error_ranges" |
                            "error_ranges_truncated" | "unresolved_calls" | "unresolved_no_candidate" | "unresolved_with_candidates" | "call_sites"));
                    }
                }
            }
            page.data = data;
        }
        "search_symbols" => symbols(view, page, db)?,
        _ => {
            let store = store(db)?;
            let tx = store.connection().unchecked_transaction().map_err(unavailable)?;
            let detail = name == "get_symbol_detail";
            let target = page.required(if detail { "name" } else { "function_name" })?.to_owned();
            let roots = resolve(view, &tx, &target, !detail)?;
            if roots.len() != 1 {
                page.data["status"] = json!(if roots.is_empty() { "not_found" } else { "ambiguous" });
                for (_, row) in roots { page.push(row); }
                return Ok(());
            }
            let (id, mut root) = roots.into_iter().next().unwrap();
            let depth = if detail { 1 } else { page.args["depth"].as_u64().unwrap_or(2).clamp(1, 8) as usize };
            let direction = page.args["direction"].as_str().unwrap_or("both").to_owned();
            let mut more = false;
            for (key, inbound) in [("callers", true), ("callees", false)] {
                if !detail && ((inbound && direction == "outbound") || (!inbound && direction == "inbound")) { continue; }
                let hops = traverse(view, page, &tx, id, inbound, depth)?;
                let limit = if detail { if inbound { 20 } else { 40 } } else { page.limit };
                root[format!("{key}_total")] = json!(hops.len());
                more |= hops.len() > page.offset.saturating_add(limit);
                root[key] = Value::Array(hops.into_iter().skip(page.offset).take(limit).collect());
            }
            root["has_more"] = json!(more);
            if detail {
                let props: String = tx.query_row("SELECT properties FROM nodes WHERE id=?1", [id], |r| r.get(0)).map_err(unavailable)?;
                let props: Value = serde_json::from_str(&props).unwrap_or_default();
                for key in ["signature", "docstring"] {
                    if let Some(text) = props[key].as_str() { root[key] = json!(clip(text, 1200)); }
                }
                let path = root["file_path"].as_str().unwrap_or_default();
                match view.read(path, false) {
                    Ok((raw, encoding, _)) => {
                        let start = root["start_line"].as_u64().unwrap_or(1) as usize;
                        let span = (root["end_line"].as_u64().unwrap_or(0) as usize).saturating_sub(start)+1;
                        let lines = raw.lines().skip(start.saturating_sub(1)).take(span.min(400)).collect::<Vec<_>>();
                        root["source"] = json!({"start_line":start,"encoding":encoding,"lines":lines,"truncated":span>lines.len()});
                        root["source_freshness"] = json!("commit_snapshot");
                    }
                    Err(reason) => page.gap(reason),
                }
            }
            page.data = root;
        }
    }
    Ok(())
}

fn symbols(view: &Snapshot<'_>, page: &mut Page, db: &Path) -> Result<()> {
    let args = page.args.clone();
    let query = page.required("query")?.to_owned();
    let mut options = SearchOptions { query:Some(&query), label:args["label"].as_str(), file_pattern:args["file_pattern"].as_str(),
        name_pattern:args["name_pattern"].as_str(), qn_pattern:None, offset:0, limit:128 };
    loop {
        view.check()?;
        let (batch, total) = code_index::search_symbols_with_options(db, &options).map_err(unavailable)?;
        if batch.is_empty() { break; }
        options.offset += batch.len();
        for mut hit in batch {
            if !view.policy.allows(&hit.file_path) { continue; }
            hit.signature = clip(&hit.signature, 800);
            hit.docstring = clip(&hit.docstring, 800);
            let mut row = json!(hit);
            add_evidence_id(&mut row);
            page.push(row);
            if page.full() { return Ok(()); }
        }
        if options.offset >= total { break; }
    }
    Ok(())
}

fn add_evidence_id(row: &mut Value) {
    if let (Some(path), Some(start), Some(end)) = (row["file_path"].as_str(), row["start_line"].as_u64(), row["end_line"].as_u64()) {
        row["evidence_id"] = json!(format!("{path}#L{start}-L{end}"));
    }
}

pub(super) fn candidate(row: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, Value)> {
    let mut item = json!({"name":row.get::<_,String>(1)?,"qualified_name":row.get::<_,String>(2)?,
        "file_path":row.get::<_,String>(3)?,"start_line":row.get::<_,u32>(4)?,"end_line":row.get::<_,u32>(5)?,
        "label":row.get::<_,String>(6)?});
    add_evidence_id(&mut item);
    Ok((row.get(0)?, item))
}

fn visible(view: &Snapshot<'_>, row: &Value) -> bool {
    row["file_path"].as_str().is_some_and(|p| view.policy.allows(p))
}

fn resolve(view: &Snapshot<'_>, conn: &Connection, target: &str, callable: bool) -> Result<Vec<(i64, Value)>> {
    let mut stmt = conn.prepare("SELECT id,name,qualified_name,file_path,start_line,end_line,label FROM nodes
        WHERE (name=?1 OR qualified_name=?1) AND label IN ('Function','Method','Class','Struct','Interface','Enum','Trait','Type','Field')
        ORDER BY qualified_name,id").map_err(unavailable)?;
    let mut roots = Vec::new();
    for candidate in stmt.query_map([target], candidate).map_err(unavailable)? {
        let (id, row) = candidate.map_err(unavailable)?;
        if visible(view, &row) && (!callable || row["label"] == "Function" || row["label"] == "Method") {
            roots.push((id, row));
        }
    }
    if roots.iter().any(|(_, row)| row["qualified_name"] == target) { roots.retain(|(_, row)| row["qualified_name"] == target); }
    Ok(roots)
}

fn traverse(view: &Snapshot<'_>, page: &mut Page, conn: &Connection, root: i64, inbound: bool, depth: usize) -> Result<Vec<Value>> {
    let (from, to) = if inbound { ("target_id", "source_id") } else { ("source_id", "target_id") };
    let mut stmt = conn.prepare_cached(&format!("SELECT n.id,n.name,n.qualified_name,n.file_path,n.start_line,n.end_line,n.label,e.properties
        FROM edges e JOIN nodes n ON e.{to}=n.id WHERE e.type='CALLS' AND e.{from}=?1 ORDER BY n.qualified_name,n.id")).map_err(unavailable)?;
    let mut queue = VecDeque::from([(root, 1)]);
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    while let Some((current, hop)) = queue.pop_front() {
        view.check()?;
        let mut rows = stmt.query([current]).map_err(unavailable)?;
        while let Some(row) = rows.next().map_err(unavailable)? {
            let (id, mut item) = candidate(row).map_err(unavailable)?;
            if !visible(view, &item) || id == root && hop > 1 { continue; }
            let props: String = row.get(7).map_err(unavailable)?;
            let props: Value = serde_json::from_str(&props).unwrap_or_default();
            if let Some(site) = props.get("call_sites") {
                let Some(path) = site["file_path"].as_str().filter(|path| view.policy.allows(path)) else { continue };
                let lines = site["lines"].as_array().into_iter().flatten().filter_map(Value::as_u64)
                    .filter(|n| *n > 0 && *n <= u32::MAX as u64).take(128).collect::<Vec<_>>();
                item["call_sites"] = json!({"file_path":path,"lines":lines,"count":lines.len(),
                    "truncated":site["truncated"]==true || site["count"].as_u64().is_some_and(|n| n>lines.len() as u64)});
            }
            if !seen.insert(id) { continue; }
            if result.len() >= 4096 { page.gap("traversal_limit"); return Ok(result); }
            if hop < depth && id != root { queue.push_back((id, hop+1)); }
            item["hop"] = json!(hop);
            item["source"] = json!("static_index");
            item["strategy"] = json!(clip(props["strategy"].as_str().unwrap_or("unknown"), 256));
            result.push(item);
        }
    }
    Ok(result)
}

pub(super) fn references(view: &Snapshot<'_>, page: &mut Page, db: &Path, prefix: &str) -> Result<()> {
    let store = store(db)?;
    let tx = store.connection().unchecked_transaction().map_err(unavailable)?;
    let roots = resolve(view, &tx, page.required("query")?, true)?;
    if roots.len() > 1 { page.gap("ambiguous_symbol"); return Ok(()); }
    if let Some((id, _)) = roots.first() {
        for item in traverse(view, page, &tx, *id, true, 1)? {
            if item["file_path"].as_str().is_some_and(|p| below(p, prefix)) && item["call_sites"]["file_path"].as_str().is_none_or(|p| below(p, prefix)) {
                page.push(item);
                if page.full() { break; }
            }
        }
    }
    Ok(())
}
