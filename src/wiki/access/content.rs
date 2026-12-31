//! 普通读取和规划检索共用原文匹配与片段预算，不按文件格式改写内容。

use regex::Regex;
use serde_json::{Value, json};

use super::query::clip;

pub(super) fn extension(path: &str) -> String {
    path.rsplit_once('.').map_or_else(String::new, |(_, ext)| ext.to_ascii_lowercase())
}

pub(super) fn matched_line(pattern: &Regex, line: &str, encoding: &str) -> Option<Value> {
    let hit = pattern.find(line)?;
    let start = line[..hit.start()].char_indices().rev().nth(100).map_or(0, |(i, _)| i);
    let mut row = json!({"line":clip(&line[start..], 400), "encoding":encoding});
    if line.chars().count() > 400 { row["truncated"] = json!(true); }
    Some(row)
}
