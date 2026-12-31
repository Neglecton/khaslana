//! 只发现范围内的工程特征和可选说明，链接仅解析为同一 Git 树内的文档与章节。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::json;

use super::content::extension;
use super::document::heading;
use super::query::{Snapshot, budget_error, clip, record};
use crate::types::Result;

static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[[^\]\n]*\]\(([^)\n]+)\)").unwrap());

fn slug(s: &str) -> String {
    s.trim().to_lowercase().replace(' ', "-")
}

fn relative(source: &str, link: &str) -> Option<(String, String)> {
    let decoded = percent_encoding::percent_decode_str(link.trim().trim_matches(['<', '>'])).decode_utf8().ok()?;
    if decoded.contains([':', '?', '\\', '%']) || decoded.starts_with('/') || decoded.chars().any(char::is_control) { return None; }
    let (rel, fragment) = decoded.split_once('#').unwrap_or((&decoded, ""));
    let mut parts = source.split('/').collect::<Vec<_>>();
    if !rel.is_empty() {
        parts.pop();
        for part in rel.split('/') {
            match part {
                "" | "." => {}
                ".." => { parts.pop()?; }
                name => parts.push(name),
            }
        }
    }
    let path = parts.join("/");
    if !matches!(extension(&path).as_str(), "md" | "markdown" | "txt" | "rst") { return None; }
    Some((path, slug(fragment)))
}

pub(super) fn collect(view: &Snapshot<'_>, budget: usize) -> Result<String> {
    let mut candidates = Vec::new();
    let mut guides = Vec::new();
    let mut fallback = Vec::new();
    let mut clues = Vec::new();
    let mut counts = BTreeMap::new();
    let mut scanned = 0;
    let mut gaps = BTreeSet::new();
    let partial = view.walk("", true, |path, _| {
        if scanned >= 50_000 { gaps.insert("scan_limit"); return Ok(false); }
        scanned += 1;
        let name = path.rsplit('/').next().unwrap_or_default().to_ascii_lowercase();
        let ext = extension(path);
        if matches!(ext.as_str(), "kt" | "rs" | "go" | "java" | "cs" | "cpp" | "py" | "js" | "ts" | "tsx" | "vue" | "jsp" | "html" | "xml" | "json" | "sql" | "md") {
            *counts.entry(ext.clone()).or_insert(0usize) += 1;
        }
        if fallback.len() < 12 { fallback.push(path.to_owned()); }
        if guides.len() < 8 && matches!(ext.as_str(), "md" | "rst" | "txt" | "markdown")
            && ["architecture", "overview", "menu", "guide", "routing", "项目说明", "菜单", "架构", "业务说明"].iter().any(|k| name.contains(k))
        {
            guides.push((path.matches('/').count(), path.to_owned()));
        }
        if name == "agents.md" || name == "readme" || name.starts_with("readme.") && matches!(ext.as_str(), "md" | "rst" | "txt" | "markdown") {
            candidates.push((path.matches('/').count(), path.to_owned()));
        } else if clues.len() < 48 && (matches!(name.as_str(), "pom.xml" | "cargo.toml" | "package.json" | "build.gradle" | "go.mod" | "pyproject.toml" | "web.xml")
            || matches!(ext.as_str(), "xml" | "jsp" | "sql" | "json" | "html" | "vue")
            || ["main.", "index.", "route", "menu", "controller", "handler", "service", "菜单", "字典", "架构"].iter().any(|s| name.contains(s))) {
            clues.push(path.to_owned());
        }
        Ok(true)
    })?;
    if partial { gaps.insert("unsupported_tree_entry"); }
    if candidates.is_empty() { candidates = guides; }
    if clues.is_empty() { clues = fallback; }
    candidates.sort();
    if candidates.len() > 12 { gaps.insert("document_limit"); }
    let mut queue = candidates.into_iter().take(12).map(|(_, p)| (p, String::new(), 0)).collect::<VecDeque<_>>();
    let mut visited = BTreeSet::new();
    let mut docs = Vec::new();
    let mut bytes = 0;
    while let Some((path, section, depth)) = queue.pop_front() {
        view.check()?;
        if !view.policy.allows(&path) || !visited.insert((path.clone(), section.clone())) { continue; }
        if visited.len() > 20 || bytes >= 3 * 1024 * 1024 { gaps.insert("document_limit"); break; }
        let (raw, encoding, _) = match view.read(&path, false) {
            Err(reason) => { gaps.insert(reason); continue; }
            Ok(data) => data,
        };
        bytes += raw.len();
        let mut start = 0;
        let mut end = 0;
        let mut text = String::new();
        let mut selected = section.is_empty().then_some(0);
        for (i, original) in raw.split_inclusive('\n').enumerate() {
            if i % 256 == 0 { view.check()?; }
            let line = original.trim_end_matches(['\r', '\n']);
            if let Some((level, title)) = heading(line) {
                if selected.is_some_and(|min| level <= min) { break; }
                if selected.is_none() && slug(title) == section { selected = Some(level); }
            }
            if selected.is_none() { continue; }
            // 摘录保留链接原文。只有跟读目标时才解析相对路径并复核授权。
            if depth < 2 && queue.len() < 48 && line.len() < 4096 {
                for caps in LINK.captures_iter(line).take(8) {
                    if let Some((target, anchor)) = relative(&path, &caps[1]) && view.policy.allows(&target) {
                        queue.push_back((target, anchor, depth+1));
                    }
                }
            }
            if start == 0 { start = i + 1; }
            let remaining = 1000 - text.chars().count();
            if remaining == 0 { gaps.insert("excerpt"); break; }
            end = i + 1;
            let fragment = clip(original, remaining);
            text.push_str(&fragment);
            if fragment.len() < original.len() { gaps.insert("excerpt"); break; }
        }
        if start > 0 {
            docs.push(json!({"path":path,"start_line":start,"end_line":end,"encoding":encoding,
                "evidence_id":format!("{path}#L{start}-L{end}"),"excerpt":text}));
        } else { gaps.insert("missing_section"); }
    }
    if docs.is_empty() { gaps.insert("no_project_notes"); }
    let mut data = json!({"target_commit":view.commit,"files":scanned,"extensions":counts,
        "entry_candidates":clues,"documents":docs,"coverage_gaps":gaps});
    loop {
        let text = data.to_string();
        if text.chars().count() <= budget {
            view.check()?;
            record(view.policy, &data);
            return Ok(text);
        }
        data["truncated"] = json!(true);
        if data["documents"].as_array().unwrap().len() > 1 { data["documents"].as_array_mut().unwrap().pop(); }
        else if data["entry_candidates"].as_array_mut().unwrap().pop().is_none() {
            if data["documents"].as_array_mut().unwrap().pop().is_none() { return Ok(budget_error(budget)); }
        }
    }
}
