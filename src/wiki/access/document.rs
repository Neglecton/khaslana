//! 文档按原文和章节搜索。字典查询支持列名别名，也可按原始表头选列。

use serde_json::{Value, json};

use super::content::extension;
use super::query::{Page, Snapshot, clip};
use crate::types::Result;

pub(super) fn heading(line: &str) -> Option<(usize, &str)> {
    let line = line.trim_start();
    let level = line.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&level) || !line[level..].starts_with(char::is_whitespace) { return None; }
    Some((level, line[level..].trim().trim_end_matches('#').trim()))
}

fn column(key: &str) -> &str {
    match key.trim().to_lowercase().as_str() {
        "schema" | "库名" | "模式" | "模式名" | "数据库" => "schema",
        "table" | "表名" | "表" | "table_name" => "table",
        "column" | "field" | "字段名" | "字段" | "列名" | "列" | "column_name" => "column",
        "type" | "类型" | "数据类型" | "data_type" => "type",
        "description" | "comment" | "说明" | "描述" | "注释" | "字段说明" => "description",
        "key" | "键" | "键名" => "key",
        "menu" | "菜单" | "菜单路径" => "menu",
        "action" | "动作" => "action",
        _ => key.trim(),
    }
}

pub(super) fn search(view: &Snapshot<'_>, page: &mut Page, path: &str, raw: &str) -> Result<()> {
    let delim = match extension(path).as_str() {
        "csv" => ',', "tsv" => '\t', "md" | "markdown" | "txt" | "rst" => '|',
        _ => { page.gap("unsupported_document"); return Ok(()); }
    };
    let args = page.args.clone();
    let query = args["query"].as_str().unwrap_or("");
    let section = args["section"].as_str().unwrap_or("");
    let filter = ["schema", "table", "column"];
    let fields = args["fields"].as_array().map(|keys| keys.iter().filter_map(Value::as_str).map(column).collect::<Vec<_>>());
    let dictionary = fields.is_some() || filter.iter().any(|k| args[*k].is_string());
    let mut headings = Vec::<(usize, String)>::new();
    let mut columns = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        if idx % 256 == 0 { view.check()?; }
        if let Some((level, heading)) = heading(line) {
            headings.retain(|(old, _)| *old < level);
            headings.push((level, clip(heading, 160)));
            columns.clear();
        }
        let hierarchy = headings.iter().map(|(_, h)| h.as_str()).collect::<Vec<_>>().join("/");
        if !section.is_empty() && hierarchy != section && !hierarchy.starts_with(&format!("{section}/")) { continue; }
        let mut result = json!({"section":hierarchy});
        // 普通搜索保留表头、分隔行、带引号的记录与含竖线的正文，不要求它们能解析为字典。
        if !dictionary && (line.contains(query) || hierarchy == query) {
            result["line"] = json!(clip(line, 400));
            if line.chars().count() > 400 { result["truncated"] = json!(true); }
        }
        if !line.contains(delim) {
            columns.clear();
        } else if line.len() > 32 * 1024 {
            page.gap("long_line");
        } else if delim == '|' && line.contains("\\|") || delim != '|' && line.contains('"') {
            // 多行 CSV 或转义分隔符不能按单行拆分猜测字段位置。
            if dictionary { page.gap("unsupported_table"); }
        } else {
            let mut body = line;
            if delim == '|' {
                body = body.trim();
                body = body.strip_prefix('|').unwrap_or(body);
                body = body.strip_suffix('|').unwrap_or(body);
            }
            let cells = body.split(delim).map(str::trim).collect::<Vec<_>>();
            if columns.is_empty() {
                columns = cells.into_iter().map(column).collect();
            } else if !cells.iter().all(|s| s.trim_matches([':', '-']).is_empty()) {
                if columns.len() != cells.len() {
                    if dictionary { page.gap("unsupported_table"); }
                } else if !filter.iter().any(|key| args[*key].as_str().is_some_and(|s| {
                    !columns.iter().zip(&cells).any(|(name, value)| name == key && *value == s)
                })) {
                    let mut row = json!({});
                    let mut matched = false;
                    for (&key, value) in columns.iter().zip(cells) {
                        if fields.as_ref().is_some_and(|keys| !keys.contains(&key)) { continue; }
                        matched |= value.contains(query);
                        row[key] = json!(clip(value, 200));
                    }
                    if matched || result["line"].is_string() { result["fields"] = row; }
                }
            }
        }
        if result["line"].is_string() || result["fields"].is_object() {
            page.hit(path, idx+1, idx+1, result);
            if page.full() { break; }
        }
    }
    Ok(())
}
