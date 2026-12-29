use super::*;
use khaslana::{BranchKind, RemoteInfo, RepositorySnapshot};

fn snapshot() -> RepositorySnapshot {
    RepositorySnapshot {
        branches: vec![
            BranchInfo {
                name: "main".to_string(),
                kind: BranchKind::Local,
                is_head: true,
                upstream: Some("origin/trunk".to_string()),
                ahead: None,
                behind: None,
            },
            BranchInfo {
                name: "origin/trunk".to_string(),
                kind: BranchKind::Remote,
                is_head: false,
                upstream: None,
                ahead: None,
                behind: None,
            },
            BranchInfo {
                name: "origin/feature/a".to_string(),
                kind: BranchKind::Remote,
                is_head: false,
                upstream: None,
                ahead: None,
                behind: None,
            },
            BranchInfo {
                name: "upstream/main".to_string(),
                kind: BranchKind::Remote,
                is_head: false,
                upstream: None,
                ahead: None,
                behind: None,
            },
        ],
        remotes: vec![
            RemoteInfo {
                name: "origin".to_string(),
                url: "https://example.com/repo.git".to_string(),
                credential_record_id: None,
            },
            RemoteInfo {
                name: "upstream".to_string(),
                url: "https://example.com/upstream.git".to_string(),
                credential_record_id: None,
            },
        ],
        ..RepositorySnapshot::default()
    }
}

#[test]
fn remote_checkout_and_pull_require_no_staged_or_untracked_changes() {
    use khaslana::{ChangeState, WorktreeChange};
    let mut snapshot = snapshot();
    assert_eq!(clean_worktree_blocker(&snapshot), None);
    snapshot.changes.push(WorktreeChange {
        path: "new.txt".into(),
        staged: None,
        unstaged: Some(ChangeState::Untracked),
    });
    assert_eq!(clean_worktree_blocker(&snapshot), Some(remote_messages::DIRTY));
    snapshot.changes[0].unstaged = None;
    snapshot.changes[0].staged = Some(ChangeState::Added);
    assert_eq!(clean_worktree_blocker(&snapshot), Some(remote_messages::DIRTY));
}

#[test]
fn remote_pull_describes_fast_forward_only_and_push_keeps_upstream_help() {
    use khaslana::ui_i18n::text;
    let pull = RemoteBranchOperationKind::Pull;
    assert_eq!(pull.help(true), text(remote_messages::FF_ONLY));
    assert_eq!(pull.help(false), text(messages::PULL_FETCHES_THE_SELECTED_REMOTE_THEN_MERGES_THE_REMOTE_BRANCH));
    let push = RemoteBranchOperationKind::Push;
    assert_eq!(push.help(false), push.help(true));
}

#[test]
fn default_remote_branch_uses_matching_upstream() {
    let snapshot = snapshot();
    let local = current_local_branch(&snapshot).unwrap();

    assert_eq!(default_remote_branch_for(local, "origin"), "trunk");
    assert_eq!(default_remote_branch_for(local, "upstream"), "main");
}

#[test]
fn remote_branch_list_filters_by_remote() {
    let snapshot = snapshot();

    assert_eq!(
        remote_branch_names(&snapshot, "origin"),
        vec!["feature/a", "trunk"]
    );
    assert_eq!(remote_branch_names(&snapshot, "upstream"), vec!["main"]);
    assert!(remote_branch_exists(&snapshot, "origin", "feature/a"));
    assert!(!remote_branch_exists(&snapshot, "origin", "main"));
}

#[test]
fn dialog_defaults_fall_back_to_current_remote_and_upstream() {
    let snapshot = snapshot();
    let defaults = remote_branch_dialog_defaults(&snapshot, Some("origin".to_string())).unwrap();

    assert_eq!(defaults.local_branch, "main");
    assert_eq!(defaults.remote, "origin");
    assert_eq!(defaults.remote_branch, "trunk");
}
