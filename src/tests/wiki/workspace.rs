use super::*;
use crate::language::Language;
use crate::wiki::workspace::{
    WikiHead, WikiRevision, authorize_symbol_wiki, load_wiki_workspace_data, sync_branch,
};

#[test]
fn queued_request_rejects_another_branch_even_at_the_same_oid_and_a_moved_head() {
    let (dir, repo, _) = init_repo();
    let root = dir.path();
    write_file(root, "lib.rs", "fn one() {}\n");
    commit_all(&repo, "first");
    let revision = WikiRevision::read(root, None).unwrap();
    revision.verify(root, None).unwrap();
    let original = repo.head().unwrap();
    repo.branch("other", &original.peel_to_commit().unwrap(), false)
        .unwrap();
    repo.set_head("refs/heads/other").unwrap();
    assert_eq!(WikiHead::read(root).unwrap().oid, revision.head.oid);
    assert!(
        revision
            .verify(root, None)
            .unwrap_err()
            .is_message(domain_ui_resources::WIKI_WORKSPACE_CHANGED.key)
    );
    repo.set_head(original.name().unwrap()).unwrap();
    write_file(root, "lib.rs", "fn two() {}\n");
    commit_all(&repo, "second");
    assert!(revision.verify(root, None).is_err());
    let latest = WikiHead::read(root).unwrap();
    std::fs::write(repo.path().join("MERGE_HEAD"), &revision.head.oid).unwrap();
    assert!(latest.verify(root).is_err());
    assert!(WikiHead::read(root).unwrap().verify(root).is_err());
}

#[test]
fn first_symbol_authorization_survives_reopen_and_state_changes_invalidate_queued_writes() {
    let (dir, repo, _) = init_repo();
    let root = dir.path();
    let data = tempfile::tempdir().unwrap();
    write_file(root, "lib.rs", "pub fn entry() {}\n");
    commit_all(&repo, "initial");
    let head = WikiHead::read(root).unwrap();
    let store = WikiStore::open(data.path(), root).unwrap();
    let before = WikiRevision::read(root, Some(&store)).unwrap();
    authorize_symbol_wiki(&store, root, &head, Language::En, "fixture").unwrap();
    drop(store);
    let store = WikiStore::open(data.path(), root).unwrap();
    assert!(before.verify(root, Some(&store)).is_err());
    let saved = store.load_state().unwrap().unwrap();
    assert!(saved.ai_authorized);
    assert_eq!(saved.branch_name, head.branch);
    assert_eq!(saved.outline_commit_oid, head.oid);
    assert_eq!(saved.language, "en");
    assert_eq!(saved.repo_path, root.to_string_lossy());
    let version = store.data_version().unwrap();
    authorize_symbol_wiki(&store, root, &head, Language::ZhCn, "other").unwrap();
    assert_eq!(store.data_version().unwrap(), version);
    assert_eq!(store.load_state().unwrap().unwrap().language, "en");
}

#[test]
fn reload_replaces_symbol_lines_and_database_together_and_sync_uses_current_revision() {
    let (dir, repo, _) = init_repo();
    let root = dir.path();
    let data = tempfile::tempdir().unwrap();
    write_file(root, "lib.rs", "pub fn entry() {}\n");
    commit_all(&repo, "base");
    let store = WikiStore::open(data.path(), root).unwrap();
    authorize_symbol_wiki(
        &store,
        root,
        &WikiHead::read(root).unwrap(),
        Language::En,
        "test",
    )
    .unwrap();
    let load = || load_wiki_workspace_data(root, Some(data.path()), false, |_| {}).unwrap();
    let original = load();
    repo.branch(
        "feature",
        &repo.head().unwrap().peel_to_commit().unwrap(),
        false,
    )
    .unwrap();
    repo.set_head("refs/heads/feature").unwrap();
    write_file(root, "lib.rs", "// first\n// second\npub fn entry() {}\n");
    let new_oid = commit_all(&repo, "move entry");
    assert!(sync_branch(data.path(), root, &original.revision).is_err());
    let changed = load();
    assert!(changed.report.branch_mismatch.is_some());
    assert_ne!(
        original.snapshot.unwrap().db_path,
        changed.snapshot.as_ref().unwrap().db_path
    );
    assert_eq!(changed.snapshot.as_ref().unwrap().commit_oid, new_oid);
    assert_eq!(changed.symbol_tree[0].symbols[0].start_line, 3);
    sync_branch(data.path(), root, &changed.revision).unwrap();
    let synced = load();
    assert!(synced.report.branch_mismatch.is_none());
    assert_eq!(synced.cluster_graph.commit_oid, new_oid);
    assert_eq!(synced.state.unwrap().branch_name, "feature");
}
