use super::*;
use crate::code_index::{commit_index_path, ensure_commit_index};
use crate::git::test_support::git_test_support::{commit_all, init_repo, write_file};
use crate::wiki::symbol_lens::{build_symbol_lens, build_symbol_lens_checked, list_project_symbols, list_symbols_in_file, search_project_omni};
use std::sync::atomic::AtomicBool;

fn entry(path: &str) -> BrowseEntry {
    BrowseEntry { name: path.rsplit('/').next().unwrap().into(), path: path.into(), kind: BrowseEntryKind::File, size: 0 }
}

#[test]
fn project_tree_uses_git_paths_keeps_submodules_and_rejects_secrets_in_every_filter() {
    let mut entries: Vec<_> = ["README.md", "a/b/c/d.rs", "a/B.rs", "a/b.rs", "tests/a.rs", "vendor/v.js",
        ".env", "a/secret.pem", "../bad", "C:/bad", ".git/config", ".ssh/key", "%2e%2e/key"]
        .into_iter().map(entry).collect();
    entries.push(BrowseEntry { kind: BrowseEntryKind::Submodule, ..entry("external") });
    let tree = ProjectTree::from_entries("head", entries, &mut Vec::new());
    assert_eq!(tree.files.len(), 7);
    assert!(tree.files["external"].submodule);
    assert_eq!(tree.entries_by_dir[Path::new("a")].iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["b", "B.rs", "b.rs"]);
    assert_eq!(tree.entries_by_dir[Path::new("a/b/c")][0].path, "a/b/c/d.rs");
    assert!(tree.matching_files("tests", false, 10).is_empty());
    assert_eq!(tree.matching_files("tests", true, 10), ["tests/a.rs"]);
    assert!(tree.matching_files(".env", true, 10).is_empty());
    assert!(tree.matching_files(".pem", true, 10).is_empty());
    assert_eq!(tree.matching_files("readme", false, 10), ["README.md"]);
}

#[test]
fn commit_tree_ignores_working_copy_and_search_includes_unindexed_files() {
    let (dir, repo, _) = init_repo();
    write_file(dir.path(), "README.md", "# Committed");
    write_file(dir.path(), "docs/sub/guide.txt", "v1");
    let oid = commit_all(&repo, "docs").to_string();
    std::fs::remove_file(dir.path().join("README.md")).unwrap();
    write_file(dir.path(), "work.txt", "untracked");
    let tree = ProjectTree::load(dir.path(), &oid, None, &mut Vec::new(), &[], &HashMap::new(), &BTreeSet::new()).unwrap();
    assert_eq!(tree.commit_oid, oid);
    assert!(!tree.index_available);
    assert!(!tree.files.contains_key("work.txt"));
    let results = search_project_omni(None, None, &tree, false, "readme", 8).unwrap();
    assert_eq!(results.files[0].file_path, "README.md");
    assert_eq!(results.files[0].symbol_count, 0);
    assert!(results.files[0].first_symbol_qn.is_none());
}

#[test]
fn same_named_definitions_do_not_select_first_or_reuse_another_definition_id() {
    let (dir, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(dir.path(), "src/a.rs", "pub fn shared() {}\n");
    write_file(dir.path(), "src/b.rs", "pub fn shared() {}\n");
    let oid = commit_all(&repo, "two definitions").to_string();
    let db = commit_index_path(data.path(), dir.path(), &oid).unwrap();
    assert!(ensure_commit_index(dir.path(), &oid, &db, &AtomicBool::new(false)).unwrap());
    let mut groups = list_project_symbols(&db, None).unwrap();
    let tree = ProjectTree::load(dir.path(), &oid, Some(&db), &mut groups, &[], &HashMap::new(), &BTreeSet::new()).unwrap();
    let ids = tree.candidates("shared");
    assert_eq!(ids.len(), 2);
    assert!(build_symbol_lens(dir.path(), &oid, &db, None, "shared").is_err());
    let summary = crate::wiki::downstream::build_downstream_tree(&db, &["shared".into()], false, 3, 12, 2048);
    assert_eq!(summary.root_count, 0);
    let (path, leaf) = tree.definition(&groups, ids[1]).unwrap();
    assert_eq!(path, "src/b.rs");
    assert_eq!(list_symbols_in_file(&db, path, &Default::default()).unwrap()[0], *leaf);
    let lens = |id| build_symbol_lens_checked(dir.path(), &oid, &db, None, &leaf.qualified_name, Some((path, id)));
    assert_eq!(lens(ids[1]).unwrap().file_path, path);
    assert!(lens(ids[0]).is_err());
    assert!(definition_at_line(&[leaf.clone(), leaf.clone()], 1).is_none());
    let results = search_project_omni(Some(&db), None, &tree, false, "shared", 8).unwrap();
    assert_eq!(results.symbols.len(), 2);
    assert_eq!(results.symbols[1].hit.file_path, path);
}

#[test]
fn reverse_lookup_prefers_symbol_evidence_and_deduplicates_file_links() {
    let mut tree = ProjectTree::from_entries("oid", vec![entry("src/a.rs")], &mut Vec::new());
    let file = tree.files.get_mut("src/a.rs").unwrap();
    file.pages = vec!["owner".into(), "flow".into(), "api".into()];
    file.cited_pages = vec!["flow".into(), "api".into()];
    file.cited_symbols.insert("A::call".into(), vec!["api".into()]);
    assert_eq!(tree.related_pages("src/a.rs", Some("A::call")), ["api", "flow", "owner"]);
    assert_eq!(tree.related_pages("src/a.rs", None), ["flow", "api", "owner"]);
    assert!(tree.related_pages("src/b.rs", Some("A::call")).is_empty());
}
