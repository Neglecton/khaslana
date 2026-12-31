//! 固定提交的查询与分页。页码只统计授权范围内符合查询条件的记录。

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use git2::{Repository, Tree};
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{WikiAccessPolicy, content, context, document, error, index, structure};
use crate::ai::{client::ToolSchema, prompt::text};
use crate::language::Language;
use crate::types::Result;
use crate::{GitService, code_index};

mod planning;
pub(crate) use planning::Planning;

pub(crate) fn schemas(tools: &mut Vec<ToolSchema>, language: Language) {
    // search_code 仍可分发，避免模型同时看到两套等价的全文检索入口。
    tools.retain(|tool| tool.name != "search_code");
    let search = ["query", "path_prefix", "is_regex", "exact"];
    for (name, zh, en, fields, required) in [
        ("search_text", "按目录搜索文件原文，支持精确标识或受限正则。", "Search file contents by directory, exact identifier or bounded regex.", &search[..], vec!["query"]),
        ("search_files", "按 Git 路径查找文件，省略 query 时列出文件。", "Find Git paths. Omit query to list files.", &search[..], vec![]),
        ("find_references", "汇总索引引用及文本候选，文本命中不证明调用。", "Find indexed references and text candidates. Text matches do not prove calls.", &["query", "path_prefix", "exact"][..], vec!["query"]),
        ("query_xml", "按节点、属性名、属性值或关键词检索 XML。", "Search XML by node, attribute, value or text.", &["path", "node", "attribute", "value", "query"][..], vec!["path"]),
        ("query_json", "按点分键路径（数组用数字或 *）及关键词查询 JSON 字段。", "Query JSON fields by dotted key_path (array index or *) and text.", &["path", "key_path", "query"][..], vec!["path"]),
        ("search_document", "按标题、章节路径或关键词定位说明。字典可用 schema、table、column 组合，fields 指定字段。", "Locate headings, section paths or text. Filter a dictionary by schema, table and column, projecting fields.", &["path", "query", "section", "schema", "table", "column", "fields"][..], vec!["path"]),
        ("get_project_context", "获取当前提交范围内的工程入口、说明和关联章节摘要。", "Read project entry points, guidance and linked sections in scope at this commit.", &[][..], vec![]),
    ] {
        let mut properties = json!({});
        for key in fields {
            properties[*key] = match *key {
                "exact" | "is_regex" => json!({"type":"boolean"}),
                "fields" => json!({"type":"array", "items":{"type":"string"}}),
                _ => json!({"type":"string"}),
            };
        }
        tools.push(ToolSchema { name, description: text(language, zh, en), parameters: json!({
            "type":"object", "properties":properties, "required":required
        }) });
    }
    for tool in tools.iter_mut().filter(|t| !matches!(t.name, "get_project_context" | "get_symbol_detail")) {
        let props = &mut tool.parameters["properties"];
        props["cursor"] = json!({"type":"string", "description":text(language, "沿用相同条件传回 next_cursor", "Pass next_cursor with the same query")});
        props["offset"] = json!({"type":"integer", "minimum":0});
        props["limit"] = json!({"type":"integer", "minimum":1, "maximum":if tool.name == "read_lines" {800} else {100}});
    }
}

pub(super) struct Snapshot<'a> {
    pub repo: &'a Repository,
    pub commit: &'a str,
    pub policy: &'a WikiAccessPolicy,
    pub tree: Tree<'a>,
    cancel: &'a AtomicBool,
}

impl<'a> Snapshot<'a> {
    pub fn new(repo: &'a Repository, commit: &'a str, policy: &'a WikiAccessPolicy, cancel: &'a AtomicBool) -> Result<Self> {
        policy.check()?;
        let oid = crate::git::object_id::full_oid(repo.object_format(), commit).map_err(|_| error("invalid_commit"))?;
        let tree = repo.find_commit(oid).and_then(|c| c.tree()).map_err(|_| error("commit_unavailable"))?;
        Ok(Self { repo, commit, policy, tree, cancel })
    }

    pub fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) { return Err(error("cancelled")); }
        self.policy.check()
    }

    pub fn read(&self, path: &str, dictionary: bool) -> std::result::Result<(String, &'static str, bool), &'static str> {
        if !self.policy.allows(path) { return Err("denied"); }
        let entry = self.tree.get_path(Path::new(path)).map_err(|_| "read_failed")?;
        if !matches!(entry.filemode(), 0o100644 | 0o100755) { return Err("unsupported"); }
        GitService::wiki_blob_text(self.repo, entry.id(), dictionary)
    }

    /// 不进入子模块、符号链接或无权限子树；非 UTF-8 路径不能有损归一化为另一个授权路径。
    pub fn walk(&self, prefix: &str, recursive: bool, mut visit: impl FnMut(&str, bool) -> Result<bool>) -> Result<bool> {
        if !self.policy.directory(prefix) { return Err(error("denied")); }
        let tree = if prefix.is_empty() { self.tree.clone() } else {
            let entry = self.tree.get_path(Path::new(prefix)).map_err(|_| error("directory_unavailable"))?;
            self.repo.find_tree(entry.id()).map_err(|_| error("directory_unavailable"))?
        };
        let mut stack = vec![(tree, prefix.to_owned(), 0usize)];
        let mut partial = false;
        while let Some((tree, parent, next)) = stack.last_mut() {
            let Some(entry) = tree.get(*next) else { stack.pop(); continue };
            *next += 1;
            if *next % 128 == 1 { self.check()?; }
            let Ok(name) = entry.name() else { partial = true; continue };
            if name.contains('\\') { partial = true; continue; }
            let path = if parent.is_empty() { name.to_owned() } else { format!("{parent}/{name}") };
            if entry.filemode() == 0o040000 {
                if !self.policy.directory(&path) { continue; }
                if !recursive {
                    if !visit(&path, true)? { break; }
                } else if path.matches('/').count() >= 64 {
                    partial = true;
                } else if let Ok(child) = self.repo.find_tree(entry.id()) {
                    drop(entry);
                    stack.push((child, path, 0));
                } else { partial = true; }
            } else if self.policy.allows(&path) {
                if !matches!(entry.filemode(), 0o100644 | 0o100755) { partial = true; continue; }
                if !visit(&path, false)? { break; }
            }
        }
        Ok(partial)
    }
}

pub(super) struct Page {
    pub args: Value,
    pub offset: usize,
    pub limit: usize,
    pub data: Value,
    pub gaps: BTreeSet<&'static str>,
    seen: usize,
    scan: usize,
    resume: Option<usize>,
    binding: String,
}

impl Page {
    fn new(view: &Snapshot<'_>, name: &str, arguments: &str, generation: Option<&str>) -> Result<Self> {
        if arguments.len() > 32 * 1024 { return Err(error("invalid_arguments")); }
        let args = serde_json::from_str(arguments).map_err(|_| error("invalid_arguments"))?;
        Self::from_args(view, name, args, generation)
    }

    fn from_args(view: &Snapshot<'_>, name: &str, mut args: Value, generation: Option<&str>) -> Result<Self> {
        let map = args.as_object_mut().ok_or_else(|| error("invalid_arguments"))?;
        let cursor = map.remove("cursor");
        let mut offset = map.remove("offset").map(|n| n.as_u64().ok_or_else(|| error("invalid_offset"))).transpose()?.unwrap_or(0) as usize;
        let max = if name == "read_lines" { 800 } else { 100 };
        let limit = (map.remove("limit").and_then(|n| n.as_u64()).unwrap_or(if max == 800 { 800 } else { 30 }) as usize).clamp(1, max);
        let binding = digest(&json!([view.commit, name, args, view.policy.roots.as_deref(), generation]).to_string());
        let mut scan = 0;
        if let Some(cursor) = cursor {
            let mut parts = cursor.as_str().ok_or_else(|| error("invalid_cursor"))?.split('.');
            let mut number = || parts.next().and_then(|v| v.parse::<usize>().ok()).ok_or_else(|| error("invalid_cursor"));
            scan = number()?;
            offset = number()?;
            if cursor.as_str() != Some(make_cursor(&binding, scan, offset).as_str()) { return Err(error("stale_cursor")); }
        }
        Ok(Self { args, offset, limit, data: json!({"results":[]}), gaps: BTreeSet::new(), seen: 0, scan, resume: None, binding })
    }

    pub fn required(&self, key: &str) -> Result<&str> {
        self.args[key].as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| error("invalid_arguments"))
    }

    pub fn full(&self) -> bool { self.seen > self.offset.saturating_add(self.limit) }

    pub fn push(&mut self, value: Value) {
        if self.seen >= self.offset && self.seen - self.offset < self.limit {
            self.data["results"].as_array_mut().unwrap().push(value);
        }
        self.seen += 1;
    }

    pub fn hit(&mut self, path: &str, start: usize, end: usize, mut row: Value) {
        row["path"] = json!(path);
        row["start_line"] = json!(start);
        row["end_line"] = json!(end);
        row["evidence_id"] = json!(format!("{path}#L{start}-L{end}"));
        self.push(row);
    }

    pub fn gap(&mut self, reason: &'static str) { self.gaps.insert(reason); }

    fn finish(mut self, view: &Snapshot<'_>, budget: usize) -> Result<String> {
        self.data["target_commit"] = json!(view.commit);
        let rows = self.data["results"].as_array().map_or(0, Vec::len);
        let more = self.full() || self.data["has_more"] == true;
        let total = (!more && self.resume.is_none()).then_some(self.seen);
        let paged = self.data.get("results").is_some() || self.data.get("callers").is_some();
        if paged {
            self.data["offset"] = json!(self.offset);
            if self.data.get("total").is_none() && self.data.get("results").is_some() { self.data["total"] = json!(total); }
        }
        let mut trimmed = false;
        loop {
            if paged {
                let count = ["results", "callers", "callees"].iter().map(|key| self.data[*key].as_array().map_or(0, Vec::len)).max().unwrap_or(0);
                let next = if more || trimmed { Some((self.scan, self.offset.saturating_add(count))) } else { self.resume.map(|scan| (scan, 0)) };
                self.data["has_more"] = json!(next.is_some());
                self.data["next_offset"] = json!(next.filter(|(scan, _)| *scan == self.scan).map(|(_, n)| n));
                self.data["next_cursor"] = json!(next.map(|(scan, n)| make_cursor(&self.binding, scan, n)));
            }
            if !self.gaps.is_empty() {
                self.data["coverage_gaps"] = json!(self.gaps);
                self.data["status"] = json!("partial");
            } else if self.data.get("status").is_none() {
                self.data["status"] = json!(if rows == 0 && self.data.get("results").is_some() { "no_match" } else { "ok" });
            }
            let result = self.data.to_string();
            let length = result.chars().count();
            if length <= budget {
                view.check()?;
                record(view.policy, &self.data);
                return Ok(result);
            }
            let size = ["results", "callers", "callees"].iter().map(|key| self.data[*key].as_array().map_or(0, Vec::len)).max().unwrap_or(0);
            if size > 1 {
                // 长行批次按实际占比收缩，避免 800 行逐条弹出、反复序列化整份 JSON。
                let keep = (size.saturating_mul(budget) / length).clamp(1, size - 1);
                for key in ["results", "callers", "callees"] {
                    if let Some(rows) = self.data.get_mut(key).and_then(Value::as_array_mut) { rows.truncate(keep); }
                }
                trimmed = true;
            } else if let Some(lines) = self.data["source"]["lines"].as_array_mut().filter(|v| !v.is_empty()) {
                lines.truncate(lines.len() / 2);
                self.data["source"]["truncated"] = json!(true);
            } else {
                return Ok(budget_error(budget));
            }
            self.gap("result_budget");
        }
    }
}

fn digest(input: &str) -> String {
    Sha256::digest(input).iter().map(|byte| format!("{byte:02x}")).collect()
}

fn make_cursor(binding: &str, scan: usize, offset: usize) -> String {
    let hash = digest(&format!("{binding}.{scan}.{offset}"));
    format!("{scan}.{offset}.{}", &hash[..24])
}

pub(super) fn budget_error(budget: usize) -> String {
    [r#"{"status":"result_budget"}"#, "{}", "0", ""].into_iter().find(|s| s.len() <= budget).unwrap().into()
}

// 预算裁剪结束后才登记，未发出的下一页与目录命中均不构成内容证据。
pub(super) fn record(policy: &WikiAccessPolicy, row: &Value) {
    if let Some(path) = row["path"].as_str().or_else(|| row["file_path"].as_str()) {
        if let Some(start) = row["start_line"].as_u64() {
            let end = row["end_line"].as_u64().unwrap_or(start);
            policy.record_evidence(path, start as u32, end as u32);
        }
        if let Some(lines) = row["lines"].as_array() {
            for line in lines.iter().filter_map(Value::as_u64) { policy.record_evidence(path, line as u32, line as u32); }
        }
    }
    for key in ["results", "callers", "callees", "documents"] {
        if let Some(items) = row[key].as_array() { for item in items { record(policy, item); } }
    }
    if row["call_sites"].is_object() { record(policy, &row["call_sites"]); }
}

pub(crate) fn dispatch(repo: &Repository, commit: &str, policy: &WikiAccessPolicy, cancelled: &AtomicBool,
    db: Option<&Path>, name: &str, arguments: &str, budget: usize) -> Result<String> {
    let view = Snapshot::new(repo, commit, policy, cancelled)?;
    view.check()?;
    if name == "get_project_context" { return context::collect(&view, budget); }
    let name = if name == "search_code" { "search_text" } else { name };
    let generation = db.map(code_index::index_generation).transpose().map_err(|_| error("snapshot_unavailable"))?.flatten();
    let mut page = Page::new(&view, name, arguments, generation.as_deref())?;
    match name {
        "get_file_tree" | "search_files" | "search_text" | "find_references" => search(&view, &mut page, name, db)?,
        "read_lines" | "query_json" | "query_xml" | "search_document" => {
            let path = page.required("path")?.replace('\\', "/");
            if !policy.allows(&path) { return Err(error("denied")); }
            match view.read(&path, name == "search_document") {
                Err(reason) => page.gap(reason),
                Ok((raw, encoding, partial)) => {
                    page.data["encoding"] = json!(encoding);
                    if partial { page.gap("file_window"); }
                    match name {
                        "read_lines" => read_lines(&mut page, &path, &raw)?,
                        "search_document" => document::search(&view, &mut page, &path, &raw)?,
                        _ => structure::query(&view, &mut page, &path, &raw, name)?,
                    }
                }
            }
        }
        "search_symbols" | "get_symbol_detail" | "trace_path" | "check_index_coverage" => {
            index::run(&view, &mut page, name, db.ok_or_else(|| error("snapshot_unavailable"))?)?;
        }
        _ => return Err(error("unknown_tool")),
    }
    if let Some(db) = db && code_index::index_generation(db).map_err(|_| error("snapshot_unavailable"))? != generation {
        return Err(error("snapshot_changed"));
    }
    page.finish(&view, budget)
}

fn read_lines(page: &mut Page, path: &str, raw: &str) -> Result<()> {
    let start = page.args["start"].as_u64().unwrap_or(1) as usize;
    let end = page.args["end"].as_u64().unwrap_or(u64::MAX) as usize;
    if start == 0 { return Err(error("invalid_line_range")); }
    let mut lines = raw.lines().enumerate().take(end).skip(start - 1).peekable();
    if !raw.is_empty() && lines.peek().is_none() { return Err(error("invalid_line_range")); }
    for (i, line) in lines {
        if page.full() { break; }
        page.hit(path, i + 1, i + 1, json!({"line":clip(line, 1600)}));
        if line.chars().count() > 1600 { page.gap("long_line"); }
    }
    Ok(())
}

pub(super) fn clip(s: &str, cap: usize) -> String { s.chars().take(cap).collect() }

fn matcher(page: &Page, files: bool) -> Result<Regex> {
    let query = if files { page.args["query"].as_str().unwrap_or("") } else { page.required("query")? };
    if query.len() > 512 { return Err(error("invalid_query")); }
    let pattern = if page.args["is_regex"] == true { query.to_owned() }
        else if page.args["exact"] == true { format!(r"(?:^|[^\w]){}(?:$|[^\w])", regex::escape(query)) }
        else { regex::escape(query) };
    RegexBuilder::new(&pattern).size_limit(256 * 1024).dfa_size_limit(512 * 1024).nest_limit(32)
        .build().map_err(|_| error("invalid_regex"))
}

fn search(view: &Snapshot<'_>, page: &mut Page, name: &str, db: Option<&Path>) -> Result<()> {
    let tree = name == "get_file_tree";
    let files = name == "search_files" || tree;
    let prefix = page.args[if tree { "path" } else { "path_prefix" }].as_str().unwrap_or("").replace('\\', "/");
    if prefix.starts_with('/') { return Err(error("denied")); }
    let prefix = prefix.trim_end_matches('/');
    if !view.policy.directory(prefix) { return Err(error("denied")); }
    let regex = matcher(page, files)?;
    if name == "find_references" && page.scan == 0 {
        if let Some(db) = db { index::references(view, page, db, prefix)?; } else { page.gap("index_unavailable"); }
    }
    let mut scanned = 0;
    let mut bytes = 0;
    let partial = view.walk(prefix, !tree, |path, dir| {
        if page.full() { return Ok(false); }
        scanned += 1;
        if scanned <= page.scan { return Ok(true); }
        if scanned - page.scan > (if files { 50_000 } else { 1000 }) || bytes >= 32 * 1024 * 1024 {
            page.gap("scan_limit");
            page.resume = Some(scanned - 1);
            return Ok(false);
        }
        if files {
            if regex.is_match(path) {
                page.push(json!({"path":path, "kind":if dir {"directory"} else {"file"}}));
            }
            return Ok(!page.full());
        }
        view.check()?;
        let (raw, encoding, _) = match view.read(path, false) {
            Ok(data) => data,
            Err(reason) => { page.gap(reason); return Ok(true); }
        };
        bytes += raw.len();
        for (i, line) in raw.lines().enumerate() {
            if let Some(mut row) = content::matched_line(&regex, line, encoding) {
                row["source"] = json!("text_candidate");
                page.hit(path, i + 1, i + 1, row);
                if page.full() { return Ok(false); }
            }
        }
        Ok(true)
    })?;
    if partial { page.gap("unsupported_tree_entry"); }
    Ok(())
}
