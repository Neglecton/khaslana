//! Git 树遍历按目录下标续查。目录只需一个可见文件证明，文件名查询不读取 Blob。

use std::path::Path;

use git2::{Tree, TreeEntry};
use regex::Regex;
use serde_json::json;

use super::{Position, Snapshot, Window, error};
use super::super::{content, matcher};
use crate::{GitService, types::Result};

const TREE_LIMIT: usize = 4096;
const FILE_LIMIT: usize = 64;
const BYTE_LIMIT: usize = 2 * 1024 * 1024;
const DEPTH_LIMIT: usize = 64;

struct Directory<'a> {
    path: String,
    tree: Tree<'a>,
    children: Option<Vec<String>>,
}

impl<'a> Directory<'a> {
    fn new(view: &Snapshot<'_>, tree: Tree<'a>, path: String) -> Self {
        // 受限范围的祖先目录只按名字定位授权子项，既不枚举兄弟，也不通过空页泄露兄弟数量。
        let children = view.policy.roots().filter(|_| !view.policy.allows(&path)).map(|roots| {
            let mut names = roots.iter().filter_map(|root| {
                let suffix = if path.is_empty() { root.as_str() } else { root.strip_prefix(&path)?.strip_prefix('/')? };
                suffix.split('/').next().map(str::to_owned)
            }).collect::<Vec<_>>();
            names.sort_unstable();
            names.dedup();
            names
        });
        Self { path, tree, children }
    }

    fn len(&self) -> usize {
        self.children.as_ref().map_or_else(|| self.tree.len(), Vec::len)
    }

    fn get(&self, index: usize) -> Option<TreeEntry<'_>> {
        match &self.children {
            None => self.tree.get(index),
            Some(names) => self.tree.get_name(names.get(index)?),
        }
    }

    fn child_path(&self, name: &str) -> String {
        if self.path.is_empty() { name.to_owned() } else { format!("{}/{name}", self.path) }
    }
}

pub(super) fn run(view: &Snapshot<'_>, window: &mut Window, name: &str, start: Position) -> Result<()> {
    let tree = name == "get_file_tree";
    let text = name == "search_text";
    let args = &window.page.args;
    if args.get("path").is_some() && (!tree || args.get("path_prefix").is_some_and(|p| p != &args["path"])) {
        return Err(error("invalid_arguments"));
    }
    let prefix = args.get("path_prefix").or_else(|| args.get("path")).map(|v| v.as_str().ok_or_else(|| error("invalid_arguments")))
        .transpose()?.unwrap_or("");
    if prefix.starts_with('/') { return Err(error("denied")); }
    let prefix = prefix.trim_end_matches('/');
    if !view.policy.directory(prefix) { return Err(error("denied")); }
    let pattern = matcher(&window.page, !text)?;
    let root = if prefix.is_empty() { view.tree.clone() } else {
        let entry = view.tree.get_path(Path::new(prefix)).map_err(|_| error("directory_unavailable"))?;
        if entry.filemode_raw() != 0o040000 { return Err(error("directory_unavailable")); }
        view.repo.find_tree(entry.id()).map_err(|_| error("directory_unavailable"))?
    };
    let mut stack = vec![Directory::new(view, root, prefix.to_owned())];
    let (mut indices, mut line) = match start {
        Position::First => (vec![0], 0),
        Position::Tree(indices, line) => (indices, line),
        _ => return Err(error("stale_cursor")),
    };
    // 下标指向下一项。恢复父目录时只需回看一个条目，即正在遍历的子树。
    for next in indices.iter().take(indices.len() - 1) {
        let parent = stack.last().unwrap();
        let entry = parent.get(next - 1).ok_or_else(|| error("stale_cursor"))?;
        let path = parent.child_path(entry.name().map_err(|_| error("stale_cursor"))?);
        let child = view.repo.find_tree(entry.id()).map_err(|_| error("stale_cursor"))?;
        drop(entry);
        stack.push(Directory::new(view, child, path));
    }
    let mut scanned = 0;
    let mut files = 0;
    let mut bytes = 0;
    while let Some(parent) = stack.last() {
        let index = *indices.last().unwrap();
        if index >= parent.len() {
            stack.pop();
            indices.pop();
            continue;
        }
        if scanned >= TREE_LIMIT || files >= FILE_LIMIT || bytes >= BYTE_LIMIT {
            window.pause(Position::Tree(indices, line));
            break;
        }
        if scanned % 128 == 0 { view.check()?; }
        scanned += 1;
        *indices.last_mut().unwrap() += 1;
        let Some(entry) = parent.get(index) else { continue };
        let Ok(name) = entry.name() else { continue };
        let path = parent.child_path(name);
        if entry.filemode_raw() == 0o040000 {
            if !view.policy.directory(&path) { continue; }
            if stack.len() >= DEPTH_LIMIT { window.page.gap("depth_limit"); continue; }
            let Ok(child) = view.repo.find_tree(entry.id()) else { window.page.gap("read_failed"); continue };
            drop(entry);
            stack.push(Directory::new(view, child, path));
            indices.push(0);
            continue;
        }
        if !matches!(entry.filemode_raw(), 0o100644 | 0o100755) || (!tree && !text && !pattern.is_match(&path))
            || !view.policy.allows(&path) { continue; }
        let id = entry.id();
        drop(entry);
        let checkpoint = |line| {
            let mut position = indices.clone();
            *position.last_mut().unwrap() = index;
            Position::Tree(position, line)
        };
        if !text {
            let directory = tree && stack.len() > 1;
            let child = if directory { &stack[1].path } else { &path };
            if !window.push(checkpoint(0), json!({"path":child,"kind":if directory {"directory"} else {"file"}})) { break; }
            if directory {
                stack.truncate(1);
                indices.truncate(1);
            }
            continue;
        }
        if files % 8 == 0 { view.check()?; }
        files += 1;
        let Ok((size, _)) = view.repo.odb().and_then(|odb| odb.read_header(id)) else {
            window.page.gap("read_failed");
            continue;
        };
        if size > BYTE_LIMIT { window.page.gap("file_too_large"); continue; }
        if size > BYTE_LIMIT - bytes {
            window.pause(checkpoint(line));
            break;
        }
        bytes += size;
        let (raw, encoding, _) = match GitService::wiki_blob_text(view.repo, id, false) {
            Ok(data) => data,
            Err(reason) => { window.page.gap(reason); continue; }
        };
        if !matches_in_file(window, &pattern, &path, &raw, encoding, std::mem::take(&mut line), checkpoint) { break; }
    }
    Ok(())
}

fn matches_in_file(window: &mut Window, pattern: &Regex, path: &str, raw: &str, encoding: &str,
    first: usize, checkpoint: impl Fn(usize) -> Position) -> bool {
    for (i, line) in raw.lines().enumerate().skip(first) {
        let Some(row) = content::matched_line(pattern, line, encoding) else { continue };
        window.before.push(checkpoint(i));
        if window.before.len() > window.page.limit { return false; }
        window.page.hit(path, i + 1, i + 1, row);
    }
    true
}
