//! 规划只做有索引的名称范围与单跳邻接查询，不排序或统计全部命中，不让未授权节点充当跳板。

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use super::{Position, Snapshot, Window, error};
use super::super::{clip, index::candidate};
use crate::{code_index, types::{GitError, Result}};

const SCAN_LIMIT: usize = 256;
const COLUMNS: &str = "n.id,n.name,n.qualified_name,n.file_path,n.start_line,n.end_line,n.label";

fn unavailable<T>(_: T) -> GitError { error("snapshot_query_failed") }

pub(super) fn run(view: &Snapshot<'_>, window: &mut Window, name: &str, start: Position, (db, version): (&Path, &str)) -> Result<()> {
    let store = code_index::open_read_only_if_exists(db).map_err(unavailable)?.ok_or_else(|| error("snapshot_unavailable"))?;
    let tx = store.connection().unchecked_transaction().map_err(unavailable)?;
    let generation: String = tx.query_row("SELECT value FROM meta WHERE key='generation'", [], |row| row.get(0)).map_err(unavailable)?;
    if generation != version { return Err(error("snapshot_changed")); }
    if name == "search_symbols" {
        search(view, &tx, window, start)?;
    } else {
        let detail = name == "get_symbol_detail";
        let target = window.page.required(if detail { "name" } else { "function_name" })?.to_owned();
        if let Some((id, mut row)) = resolve(view, &tx, window, &target)? {
            if detail {
                let path = row["file_path"].as_str().unwrap();
                match view.read(path, false) {
                    Ok((raw, encoding, _)) => {
                        let first = row["start_line"].as_u64().unwrap() as usize;
                        let last = row["end_line"].as_u64().unwrap() as usize;
                        let excerpt = raw.lines().take(last).skip(first - 1).take(16).map(|s| clip(s, 240)).collect::<Vec<_>>();
                        row["source"] = json!({"start_line":first, "encoding":encoding, "lines":excerpt});
                    }
                    Err(reason) => window.page.gap(reason),
                }
                window.push(Position::First, row);
            } else {
                trace(view, &tx, window, start, id, &row)?;
            }
        }
    }
    drop(tx);
    if code_index::index_generation(db).map_err(unavailable)?.as_deref() != Some(version) {
        return Err(error("snapshot_changed"));
    }
    Ok(())
}

fn visible(view: &Snapshot<'_>, item: &Value) -> bool {
    let Some(path) = item["file_path"].as_str() else { return false };
    matches!(item["label"].as_str(), Some("Function" | "Method" | "Class" | "Struct" | "Interface" | "Enum" | "Trait" | "Type" | "Field"))
        && item["start_line"].as_u64().is_some_and(|start| start > 0 && item["end_line"].as_u64().is_some_and(|end| end >= start))
        && view.policy.allows(path)
        && ["name", "qualified_name"].iter().all(|key| item[*key].as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control)))
        && view.tree.get_path(Path::new(path)).is_ok_and(|entry| matches!(entry.filemode_raw(), 0o100644 | 0o100755))
}

fn search(view: &Snapshot<'_>, conn: &Connection, window: &mut Window, start: Position) -> Result<()> {
    let query = window.page.required("query")?.to_owned();
    if query.len() > 512 { return Err(error("invalid_query")); }
    let prefix = window.page.args["path_prefix"].as_str().unwrap_or("");
    if prefix.starts_with('/') { return Err(error("denied")); }
    let prefix = prefix.trim_end_matches('/').to_owned();
    if !view.policy.directory(&prefix) { return Err(error("denied")); }
    let (name, id) = match start {
        Position::First => (query.clone(), -1),
        Position::Symbol(name, id) => (name, id),
        _ => return Err(error("stale_cursor")),
    };
    let mut scanned = 0;
    let mut previous = Position::Symbol(name.clone(), id);
    // 两次范围定位分别处理同名余项和后续名称，避免大量同名定义使下一页重新跨过所有旧行。
    for filter in ["n.name=?1 AND n.id>?2", "n.name>?1"] {
        let sql = format!("SELECT {COLUMNS} FROM nodes AS n INDEXED BY idx_nodes_name
            WHERE {filter} ORDER BY n.name,n.id LIMIT {}", SCAN_LIMIT + 1);
        let mut stmt = conn.prepare(&sql).map_err(unavailable)?;
        let mut rows = if stmt.parameter_count() == 2 { stmt.query(params![name, id]) } else { stmt.query([&name]) }.map_err(unavailable)?;
        while let Some(raw) = rows.next().map_err(unavailable)? {
            let (node_id, item) = candidate(raw).map_err(unavailable)?;
            let node_name = item["name"].as_str().unwrap();
            if !node_name.starts_with(&query) { return Ok(()); }
            if scanned >= SCAN_LIMIT { window.pause(previous); return Ok(()); }
            if scanned % 32 == 0 { view.check()?; }
            scanned += 1;
            let next = Position::Symbol(node_name.to_owned(), node_id);
            if item["file_path"].as_str().is_some_and(|p| crate::wiki::access::below(p, &prefix))
                && window.page.args.get("label").is_none_or(|label| *label == item["label"])
                && visible(view, &item) && !window.push(previous, item) { return Ok(()); }
            previous = next;
        }
    }
    Ok(())
}

fn resolve(view: &Snapshot<'_>, conn: &Connection, window: &mut Window, target: &str) -> Result<Option<(i64, Value)>> {
    let exact = conn.query_row(&format!("SELECT {COLUMNS} FROM nodes n WHERE n.qualified_name=?1"), [target], candidate)
        .optional().map_err(unavailable)?;
    if let Some(found) = exact.filter(|(_, row)| visible(view, row)) { return Ok(Some(found)); }
    let mut matches = conn.prepare(&format!("SELECT {COLUMNS} FROM nodes AS n INDEXED BY idx_nodes_name
        WHERE n.name=?1 LIMIT {}", SCAN_LIMIT + 1)).map_err(unavailable)?;
    let mut result = None;
    for (i, entry) in matches.query_map([target], candidate).map_err(unavailable)?.enumerate() {
        if i >= SCAN_LIMIT { window.page.gap("scan_limit"); return Ok(None); }
        if i % 32 == 0 { view.check()?; }
        let entry = entry.map_err(unavailable)?;
        if !visible(view, &entry.1) { continue; }
        if result.is_some() {
            window.page.data["status"] = json!("ambiguous");
            return Ok(None);
        }
        result = Some(entry);
    }
    Ok(result)
}

fn trace(view: &Snapshot<'_>, conn: &Connection, window: &mut Window, start: Position, root: i64, definition: &Value) -> Result<()> {
    let direction = window.page.args["direction"].as_str().unwrap_or("both").to_owned();
    let mut scanned = 0;
    for (inbound, side, from, to) in [(true, "inbound", "target", "source"), (false, "outbound", "source", "target")] {
        if direction != "both" && direction != side { continue; }
        let mut previous = match start {
            Position::Edge(false, _) if inbound => continue,
            Position::Edge(which, id) if which == inbound => id,
            _ => -1,
        };
        // CROSS JOIN 固定从当前节点的邻接索引出发，顺序使用索引末尾隐含的 rowid。
        let sql = format!("SELECT {COLUMNS}, e.id, CASE WHEN length(CAST(e.properties AS BLOB))<=65536 THEN e.properties END
            FROM edges AS e INDEXED BY idx_edges_{from} CROSS JOIN nodes n ON n.id=e.{to}_id
            WHERE e.{from}_id=?1 AND e.type='CALLS' AND e.id>?2 ORDER BY e.id LIMIT {}", SCAN_LIMIT + 1);
        let mut stmt = conn.prepare(&sql).map_err(unavailable)?;
        let mut rows = stmt.query(params![root, previous]).map_err(unavailable)?;
        while let Some(raw) = rows.next().map_err(unavailable)? {
            let position = Position::Edge(inbound, previous);
            if scanned >= SCAN_LIMIT { window.pause(position); return Ok(()); }
            if scanned % 32 == 0 { view.check()?; }
            scanned += 1;
            previous = raw.get(7).map_err(unavailable)?;
            let (_, mut item) = candidate(raw).map_err(unavailable)?;
            if !visible(view, &item) { continue; }
            let Some(props) = raw.get::<_, Option<String>>(8).map_err(unavailable)?
                .and_then(|s| serde_json::from_str::<Value>(&s).ok()) else { continue };
            if let Some(site) = props.get("call_sites") {
                // 调用点只能属于已验证过的调用方，异常元数据不能引入另一条路径。
                let caller = if inbound { &item } else { definition };
                if site["file_path"] != caller["file_path"] { continue; }
                let lines = site["lines"].as_array().into_iter().flatten().filter_map(Value::as_u64)
                    .filter(|n| *n > 0 && *n <= u32::MAX as u64).take(64).collect::<Vec<_>>();
                item["call_sites"] = json!({"file_path":site["file_path"], "lines":lines});
            }
            item["direction"] = json!(side);
            item["hop"] = json!(1);
            if !window.push(position, item) { return Ok(()); }
        }
    }
    Ok(())
}
