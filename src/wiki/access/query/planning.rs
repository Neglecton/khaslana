//! 规划会话只查询固定提交。游标保存 Git 目录下标或 SQL 排序键，翻页不重放之前的扫描。

use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use git2::Repository;
use lru::LruCache;
use serde_json::{Value, json};

use super::{Page, Snapshot, WikiAccessPolicy, budget_error, digest, error, read_lines, record};
use crate::ai::{client::ToolSchema, prompt::text};
use crate::language::Language;
use crate::types::Result;

mod files;
mod symbols;

#[derive(Clone, Debug, Default)]
enum Position {
    #[default]
    First,
    Tree(Vec<usize>, usize),
    Symbol(String, i64),
    Edge(bool, i64),
}

pub(crate) struct Planning {
    cursors: LruCache<String, (String, Position)>,
    // 只缓存少量已截断的 Git 结果。更换策略时连同游标一起丢弃，索引每次复核代际。
    recent: LruCache<String, (String, Option<String>)>,
}

impl Default for Planning {
    fn default() -> Self {
        Self {
            cursors: LruCache::new(NonZeroUsize::new(128).unwrap()),
            recent: LruCache::new(NonZeroUsize::new(16).unwrap()),
        }
    }
}

impl Planning {
    pub(crate) fn schemas(language: Language, indexed: bool) -> Vec<ToolSchema> {
        let mut tools = Vec::new();
        for (name, zh, en, fields, required) in [
            ("get_file_tree", "列出固定提交目录的直接子项，kind 为 directory 或 file。传 path_prefix 或 path，省略为根。每页最多检查 4096 项。",
                "List direct children (kind directory or file) at the pinned commit. Use path_prefix or path, omit for root. Scan up to 4096 entries per page.",
                &["path_prefix", "path"][..], None),
            ("search_files", "按仓库相对路径递归搜索普通文件，省略 query 则列出文件。每页最多检查 4096 项。",
                "Find regular files recursively by repository-relative path. Omit query to list. Scan up to 4096 entries per page.",
                &["query", "path_prefix", "is_regex", "exact"][..], None),
            ("search_text", "逐行搜索文件原文。优先传 path_prefix，每页最多检查 64 个文件、4096 个树条目，累计读取 2 MiB 后停止。",
                "Search file contents line by line. Prefer path_prefix. Scan at most 64 files and 4096 tree entries per page, stopping after 2 MiB of input.",
                &["query", "path_prefix", "is_regex", "exact"][..], Some("query")),
            ("read_lines", "读取固定提交的单个普通文件，start、end 为从 1 开始的闭区间，默认从第 1 行开始。",
                "Read one regular file at the pinned commit. Optional start and end are inclusive, starting at line 1 by default.",
                &["path", "start", "end"][..], Some("path")),
            ("search_symbols", "按区分大小写的名称前缀查定义，每页最多检查 256 个候选。用 qualified_name 继续查询。",
                "Find definitions by case-sensitive symbol name prefix. Inspect up to 256 candidates per page. Follow up with qualified_name.",
                &["query", "path_prefix", "label"][..], Some("query")),
            ("get_symbol_detail", "按 qualified_name 或唯一名称查定义和源码片段。完整内容用 read_lines 查看。",
                "Look up a definition and source excerpt by qualified_name or unique name. Use read_lines for more source.",
                &["name"][..], Some("name")),
            ("trace_path", "按 qualified_name 或唯一名称查询一跳调用关系，每页最多检查 256 条边。沿结果中的 qualified_name 继续追踪。",
                "Trace one hop by qualified_name or unique name, inspecting up to 256 edges per page. Repeat on a returned qualified_name for another hop.",
                &["function_name", "direction", "depth"][..], Some("function_name")),
        ] {
            if !indexed && name == "search_symbols" { break; }
            let mut properties = json!({});
            for key in fields {
                properties[*key] = match *key {
                    "path_prefix" => json!({"type":"string", "description":text(language, "仓库相对目录，省略为根目录", "Repository-relative directory, omit for root")}),
                    "path" => json!({"type":"string", "description":text(language, "仓库相对路径", "Repository-relative path")}),
                    "is_regex" | "exact" => json!({"type":"boolean"}),
                    "start" | "end" => json!({"type":"integer", "minimum":1}),
                    "depth" => json!({"type":"integer", "enum":[1]}),
                    "direction" => json!({"type":"string", "enum":["inbound", "outbound", "both"]}),
                    _ => json!({"type":"string"}),
                };
            }
            if name != "get_symbol_detail" {
                properties["limit"] = json!({"type":"integer", "minimum":1, "maximum":if name == "read_lines" {800} else {100}});
                properties["cursor"] = json!({"type":"string", "description":text(language,
                    "has_more 为真时沿用相同条件传回 next_cursor，扫描受限时当前页可能为空。",
                    "If has_more, pass next_cursor with the same filters. A bounded scan may return an empty page.")});
            }
            tools.push(ToolSchema { name, description: text(language, zh, en), parameters: json!({
                "type":"object", "properties":properties, "required":required.as_slice(), "additionalProperties":false,
            }) });
        }
        tools
    }

    // 在触碰快照前拒绝未知字段和错误类型，特别是不能把无效目录参数悄悄解释为全仓。
    pub(crate) fn parse(name: &str, arguments: &str) -> Result<Value> {
        use std::sync::LazyLock;
        static SCHEMAS: LazyLock<Vec<ToolSchema>> = LazyLock::new(|| Planning::schemas(Language::En, true));
        let schema = SCHEMAS.iter().find(|t| t.name == name).ok_or_else(|| error("unknown_tool"))?;
        if arguments.len() > 32 * 1024 { return Err(error("invalid_arguments")); }
        let args: Value = serde_json::from_str(arguments).map_err(|_| error("invalid_arguments"))?;
        let map = args.as_object().ok_or_else(|| error("invalid_arguments"))?;
        for key in schema.parameters["required"].as_array().unwrap().iter().filter_map(Value::as_str) {
            if map.get(key).and_then(Value::as_str).is_none_or(|s| s.trim().is_empty()) { return Err(error("invalid_arguments")); }
        }
        for (key, value) in map {
            let spec = &schema.parameters["properties"][key];
            let valid = match spec["type"].as_str() {
                Some("string") => value.is_string(),
                Some("boolean") => value.is_boolean(),
                Some("integer") => value.as_u64().is_some_and(|n| n > 0 && spec["maximum"].as_u64().is_none_or(|max| n <= max)),
                _ => false,
            };
            if !valid || spec["enum"].as_array().is_some_and(|values| !values.contains(value)) { return Err(error("invalid_arguments")); }
        }
        Ok(args)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dispatch(&mut self, repo: &Repository, commit: &str, mut policy: WikiAccessPolicy,
        cancelled: &AtomicBool, db: Option<(&Path, &str)>, name: &str, mut args: Value, budget: usize) -> Result<String> {
        policy.planning = true;
        let cache_key = digest(&format!("{name}:{budget}:{args}"));
        let cursor = (name != "read_lines").then(|| args.as_object_mut().unwrap().remove("cursor")).flatten();
        let view = Snapshot::new(repo, commit, &policy, cancelled)?;
        let page = Page::from_args(&view, name, args, Some(db.map_or("planning", |(_, generation)| generation)))?;
        let start = match cursor {
            None => Position::First,
            Some(cursor) => {
                let id = cursor.as_str().ok_or_else(|| error("invalid_cursor"))?;
                self.cursors.get(id).filter(|(binding, _)| binding == &page.binding)
                    .ok_or_else(|| error("stale_cursor"))?.1.clone()
            }
        };
        if db.is_none() && let Some((result, next)) = self.recent.get(&cache_key)
            && next.as_ref().is_none_or(|id| self.cursors.contains(id))
        {
            view.check()?;
            return Ok(result.clone());
        }
        let (result, next) = if name == "read_lines" {
            let mut page = page;
            let path = page.required("path")?.to_owned();
            if !view.policy.allows(&path) { return Err(error("denied")); }
            match view.read(&path, false) {
                Ok((raw, encoding, _)) => {
                    page.data["encoding"] = json!(encoding);
                    read_lines(&mut page, &path, &raw)?;
                }
                Err(reason) => page.gap(reason),
            }
            (page.finish(&view, budget)?, None)
        } else {
            let mut window = Window { page, before: Vec::new() };
            match name {
                "get_file_tree" | "search_files" | "search_text" => files::run(&view, &mut window, name, start)?,
                "search_symbols" | "get_symbol_detail" | "trace_path" => {
                    symbols::run(&view, &mut window, name, start, db.ok_or_else(|| error("snapshot_unavailable"))?)?;
                }
                _ => return Err(error("unknown_tool")),
            }
            self.finish(&view, window, budget)?
        };
        if db.is_none() && result.len() <= 32 * 1024 { self.recent.put(cache_key, (result.clone(), next)); }
        Ok(result)
    }

    fn finish(&mut self, view: &Snapshot<'_>, window: Window, budget: usize) -> Result<(String, Option<String>)> {
        let Window { mut page, before } = window;
        page.data["target_commit"] = json!(view.commit);
        loop {
            let count = page.data["results"].as_array().unwrap().len();
            let resume = before.get(count);
            // 不向模型暴露未授权条目的下标、符号名称或 SQL 行号。
            let next = resume.map(|position| format!("p{}", &digest(&format!("{}:{position:?}", page.binding))[..24]));
            page.data["has_more"] = json!(resume.is_some());
            page.data["next_cursor"] = json!(next);
            if !page.gaps.is_empty() {
                page.data["coverage_gaps"] = json!(page.gaps);
                page.data["status"] = json!("partial");
            } else if page.data.get("status").is_none() {
                page.data["status"] = json!(if count == 0 { "no_match" } else { "ok" });
            }
            let result = page.data.to_string();
            let size = result.chars().count();
            if size <= budget {
                view.check()?;
                if let (Some(id), Some(pos)) = (&next, resume) {
                    self.cursors.put(id.clone(), (page.binding, pos.clone()));
                }
                record(view.policy, &page.data);
                return Ok((result, next));
            }
            if count > 1 {
                let keep = (count.saturating_mul(budget) / size).clamp(1, count - 1);
                page.data["results"].as_array_mut().unwrap().truncate(keep);
            } else if count == 1 && page.data["results"][0].get("source").is_some() {
                page.data["results"][0].as_object_mut().unwrap().remove("source");
            } else {
                return Ok((budget_error(budget), None));
            }
            page.gap("result_budget");
        }
    }
}

// 逐项保存命中前的位置，单次结果预算裁剪后从第一条未发出的记录继续。
struct Window {
    page: Page,
    before: Vec<Position>,
}

impl Window {
    fn push(&mut self, position: Position, row: Value) -> bool {
        self.before.push(position);
        if self.before.len() > self.page.limit { return false; }
        self.page.push(row);
        true
    }

    fn pause(&mut self, position: Position) {
        self.page.gap("scan_limit");
        self.before.push(position);
    }
}
