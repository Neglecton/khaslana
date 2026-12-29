use super::*;

fn commit(root: &Path, body: &str) -> String {
    write_file(root, "a", body);
    cli(root, &["add", "a"]);
    cli(root, &["commit", "-m", body]);
    cli(root, &["rev-parse", "HEAD"]).trim().to_owned()
}

#[test]
fn same_xy_different_staged_or_worktree_blob_and_same_oid_different_branch_are_stale() {
    let (dir, root, exec) = repo("sha1");
    let path = dir.path();
    let base = commit(path, "initial");
    cli(path, &["branch", "another"]);
    write_file(path, "a", "before");
    cli(path, &["add", "a"]);
    let previous = snapshot(&exec, &root).unwrap();
    write_file(path, "a", "after");
    cli(path, &["add", "a"]);
    let op = WriteAction::Commit("stale".into());
    let err = write(&exec, &root, &previous.revision, &op).unwrap_err();
    assert!(err.is_message(messages::STALE.key));
    assert_eq!(cli(path, &["rev-parse", "HEAD"]).trim(), base);
    assert_eq!(cli(path, &["show", ":a"]), "after");
    write_file(path, "a", "same length 1");
    let previous = snapshot(&exec, &root).unwrap();
    write_file(path, "a", "same length 2");
    let stage = WriteAction::Stage(vec!["a".into()]);
    assert!(
        write(&exec, &root, &previous.revision, &stage)
            .unwrap_err()
            .is_message(messages::STALE.key)
    );
    assert_eq!(cli(path, &["show", ":a"]), "after");
    let previous = snapshot(&exec, &root).unwrap();
    cli(path, &["switch", "another"]);
    assert!(
        write(&exec, &root, &previous.revision, &op)
            .unwrap_err()
            .is_message(messages::STALE.key)
    );
}

#[test]
fn same_length_edit_to_untracked_file_rejects_stale_stage() {
    let (dir, root, exec) = repo("sha1");
    let name = "nested/新文件 '1'.txt";
    write_file(dir.path(), name, "draft A");
    let before = snapshot(&exec, &root).unwrap();
    write_file(dir.path(), name, "draft B");
    let stage = WriteAction::Stage(vec![name.into()]);
    let error = write(&exec, &root, &before.revision, &stage).unwrap_err();
    assert!(error.is_message(messages::STALE.key));
    assert_eq!(exec.writes.load(Ordering::SeqCst), 0);
    assert!(cli(dir.path(), &["ls-files"]).is_empty());
    let refreshed = snapshot(&exec, &root).unwrap();
    write(&exec, &root, &refreshed.revision, &stage).unwrap();
    assert_eq!(cli(dir.path(), &["show", &format!(":{name}")]), "draft B");
}

#[test]
fn dirty_switch_resolved_merge_rebase_lock_and_tampered_head_protect_index() {
    let (dir, root, exec) = repo("sha1");
    let path = dir.path();
    let base = commit(path, "base");
    cli(path, &["branch", "topic"]);
    write_file(path, "a", "edited");
    cli(path, &["add", "a"]);
    let op = WriteAction::Checkout("topic".into());
    let state = snapshot(&exec, &root).unwrap();
    assert!(
        write(&exec, &root, &state.revision, &op)
            .unwrap_err()
            .is_message(messages::DIRTY.key)
    );
    let op = WriteAction::Commit("blocked".into());
    let merge = path.join(".git/MERGE_HEAD");
    fs::write(&merge, format!("{base}\n")).unwrap();
    let state = snapshot(&exec, &root).unwrap();
    assert!(state.snapshot.merge_in_progress);
    assert!(
        write(&exec, &root, &state.revision, &op)
            .unwrap_err()
            .is_message(messages::BUSY.key)
    );
    fs::remove_file(merge).unwrap();
    let rebase = path.join(".git/rebase-merge");
    fs::create_dir(&rebase).unwrap();
    let state = snapshot(&exec, &root).unwrap();
    assert!(state.snapshot.rebase_in_progress);
    assert!(
        write(&exec, &root, &state.revision, &op)
            .unwrap_err()
            .is_message(messages::BUSY.key)
    );
    fs::remove_dir(rebase).unwrap();
    let lock = path.join(".git/index.lock");
    fs::write(&lock, b"held").unwrap();
    let state = snapshot(&exec, &root).unwrap();
    assert!(
        write(&exec, &root, &state.revision, &op)
            .unwrap_err()
            .is_message(messages::BUSY.key)
    );
    assert_eq!(fs::read(&lock).unwrap(), b"held");
    fs::remove_file(lock).unwrap();
    cli(path, &["tag", "frozen"]);
    cli(path, &["symbolic-ref", "HEAD", "refs/tags/frozen"]);
    assert!(snapshot(&exec, &root).is_err());
    assert_eq!(cli(path, &["show", ":a"]), "edited");
    assert_eq!(cli(path, &["rev-parse", "HEAD"]).trim(), base);
}

#[test]
fn binary_large_untracked_and_ignored_whitespace_diffs() {
    let (dir, root, exec) = repo("sha1");
    let path = dir.path();
    commit(path, "old text\n");
    fs::write(path.join("binary"), b"\0not text").unwrap();
    let show = |name, full, ignore| {
        diff(
            &exec,
            &root,
            name,
            DiffScope::Unstaged,
            full,
            ignore,
            DiffEncodingChoice::Auto,
        )
    };
    let binary = show("binary", false, false).unwrap();
    assert!(binary.is_binary && binary.lines.is_empty());
    let file = fs::File::create(path.join("large")).unwrap();
    file.set_len(crate::git::FULL_FILE_MAX_BYTES + 1).unwrap();
    assert!(
        show("large", true, false)
            .unwrap_err()
            .is_message(domain::FULL_FILE_TOO_LARGE.key)
    );
    write_file(path, "a", "old  text\n");
    let shown = show("a", false, true).unwrap();
    assert!(!shown.lines.iter().any(|r| r.kind == DiffLineKind::Added));
    assert!(
        show("a", false, false)
            .unwrap()
            .lines
            .iter()
            .any(|r| r.kind == DiffLineKind::Added)
    );
}

#[test]
fn changing_a_file_to_a_directory_never_updates_an_unselected_parent() {
    let (dir, root, exec) = repo("sha1");
    let path = dir.path();
    commit(path, "base");
    write_file(path, "a", "index only");
    cli(path, &["add", "a"]);
    fs::remove_file(path.join("a")).unwrap();
    write_file(path, "a/x", "child");
    let before = snapshot(&exec, &root).unwrap();
    let stage = WriteAction::Stage(vec!["a/x".into()]);
    assert!(write(&exec, &root, &before.revision, &stage).unwrap_err().is_message(messages::PATH.key));
    assert_eq!(cli(path, &["show", ":a"]), "index only");

    cli(path, &["add", "--all"]);
    cli(path, &["commit", "-m", "directory"]);
    fs::remove_file(path.join("a/x")).unwrap();
    fs::remove_dir(path.join("a")).unwrap();
    write_file(path, "a", "replacement");
    cli(path, &["add", "--all"]);
    let before = snapshot(&exec, &root).unwrap();
    let unstage = WriteAction::Unstage(vec!["a/x".into()]);
    assert!(write(&exec, &root, &before.revision, &unstage).unwrap_err().is_message(messages::PATH.key));
    assert_eq!(cli(path, &["show", ":a"]), "replacement");
}

#[test]
fn snapshot_distinguishes_fetch_and_push_urls_without_exposing_credentials() {
    let (dir, root, exec) = repo("sha1");
    let path = dir.path();
    cli(path, &["remote", "add", "origin", "https://read.invalid/team/project"]);
    cli(path, &["config", "url.https://write.invalid/.pushInsteadOf", "https://read.invalid/"]);
    let rewritten = snapshot(&exec, &root).unwrap();
    assert_eq!(rewritten.snapshot.remotes[0].url, "https://read.invalid/team/project");
    assert_eq!(rewritten.revision.push_url("origin"), Some("https://write.invalid/team/project"));
    cli(path, &["config", "remote.origin.pushurl", "https://user:secret@publish.invalid/app?key=hidden"]);
    let explicit = snapshot(&exec, &root).unwrap();
    assert_eq!(explicit.snapshot.remotes[0].url, "https://read.invalid/team/project");
    assert_eq!(explicit.revision.push_url("origin"), Some("https://publish.invalid/app"));
    let debug = format!("{explicit:?}");
    assert!(!debug.contains("secret") && !debug.contains("hidden"));
}

#[test]
fn push_never_rewrites_local_branches_through_fetch_mappings() {
    let (dir, root, exec) = repo("sha1");
    let path = dir.path();
    let base = commit(path, "base");
    cli(path, &["branch", "published"]);
    commit(path, "local");
    let other = TempDir::new().unwrap();
    cli_init(other.path(), "sha1");
    cli(path, &["remote", "add", "origin", other.path().to_str().unwrap()]);
    let push = WriteAction::Push {
        remote: "origin".into(), local: "main".into(), branch: "published".into(),
    };
    let expect_blocked = || {
        let revision = snapshot(&exec, &root).unwrap().revision;
        let err = write(&exec, &root, &revision, &push).unwrap_err();
        assert!(err.is_message(messages::UNSAFE_TRACKING.key));
        assert_eq!(cli(path, &["rev-parse", "published"]).trim(), base);
        assert!(cli(other.path(), &["for-each-ref"]).is_empty());
    };
    for spec in [
        "+refs/heads/*:refs/heads/*",
        "+refs/*:refs/heads/*",
        "refs/heads/pub*:refs/remotes/other/pub*",
        "refs/heads/published:refs/remotes/other/published",
    ] {
        cli(path, &["config", "remote.origin.fetch", spec]);
        expect_blocked();
    }
    cli(path, &["config", "remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*"]);
    cli(path, &["symbolic-ref", "refs/remotes/origin/published", "refs/heads/published"]);
    expect_blocked();
}

#[test]
fn a_submodule_head_change_cannot_be_staged_from_ambiguous_status() {
    let (dir, root, exec) = repo("sha1");
    let path = dir.path();
    let child = path.join("module");
    fs::create_dir(&child).unwrap();
    cli_init(&child, "sha1");
    let base = commit(&child, "base");
    cli(path, &["add", "module"]);
    cli(path, &["commit", "-m", "track module"]);
    commit(&child, "first");
    let before = snapshot(&exec, &root).unwrap();
    commit(&child, "second");
    let stage = WriteAction::Stage(vec!["module".into()]);
    let err = write(&exec, &root, &before.revision, &stage).unwrap_err();
    assert!(err.is_message(messages::SUBMODULE.key));
    assert_eq!(cli(path, &["rev-parse", ":module"]).trim(), base);
}

#[test]
fn commit_and_push_rejects_a_replaced_upstream_or_an_extra_commit() {
    let (dir, root, exec) = repo("sha1");
    let path = dir.path();
    commit(path, "base");
    cli(path, &["remote", "add", "origin", "./missing.git"]);
    write_file(path, "a", "prepared");
    cli(path, &["add", "a"]);
    let staged = snapshot(&exec, &root).unwrap();
    let push = WriteAction::Push {
        remote: "origin".into(),
        local: "main".into(),
        branch: "main".into(),
    };
    write(&exec, &root, &staged.revision, &WriteAction::Commit("prepared".into())).unwrap();
    let expect_stale = || {
        let err = push_after_commit(&exec, &root, &staged.revision, &push).unwrap_err();
        assert!(err.is_message(messages::STALE.key));
    };
    cli(path, &["remote", "set-url", "origin", "./other.git"]);
    expect_stale();
    cli(path, &["remote", "set-url", "origin", "./missing.git"]);
    cli(path, &["commit", "--allow-empty", "-m", "concurrent"]);
    expect_stale();
}

#[test]
fn local_only_remote_fetch_pull_and_non_force_push_use_explicit_refs() {
    let (dir, root, exec) = repo("sha1");
    let path = dir.path();
    let base = commit(path, "base");
    let upstream = TempDir::new().unwrap();
    let other = upstream.path();
    cli_init(other, "sha1");
    cli(path, &["remote", "add", "origin", other.to_str().unwrap()]);
    cli(path, &["branch", "not-pushed"]);
    cli(path, &["tag", "-a", "not-pushed", "-m", "test"]);
    cli(path, &["config", "push.followTags", "true"]);
    // 独立获取标签或归档其他分支，不应阻止发布当前分支，也不能把标签一起推送。
    cli(path, &["config", "--add", "remote.origin.fetch", "+refs/tags/*:refs/tags/*"]);
    cli(path, &["config", "--add", "remote.origin.fetch", "+refs/heads/archive/*:refs/archive/*"]);
    let push = WriteAction::Push {
        remote: "origin".into(),
        local: "main".into(),
        branch: "published".into(),
    };
    let pull = WriteAction::Pull {
        remote: "origin".into(),
        branch: "published".into(),
    };
    let initial = snapshot(&exec, &root).unwrap();
    let pushed = apply(&exec, &root, &initial, push.clone());
    assert_eq!(
        pushed.sync.as_ref().unwrap().upstream.as_deref(),
        Some("origin/published")
    );
    assert_eq!(
        cli(other, &["for-each-ref", "--format=%(refname)"]).trim(),
        "refs/heads/published"
    );
    assert_eq!(cli(other, &["rev-parse", "published"]).trim(), base);
    cli(other, &["switch", "published"]);
    let latest = commit(other, "new peer commit");
    let pulled = apply(&exec, &root, &pushed, pull.clone());
    assert_eq!(cli(path, &["rev-parse", "HEAD"]).trim(), latest);
    assert_eq!(
        fs::read_to_string(path.join("a")).unwrap(),
        "new peer commit"
    );
    assert_eq!(pulled.sync.as_ref().unwrap().behind, 0);
    let local = commit(path, "my local work");
    let sync = sync_for_remote(&exec, &root, "origin").unwrap().unwrap();
    assert_eq!((sync.ahead, sync.behind), (1, 0));
    assert_eq!(sync.unpushed_oids, [local.clone()]);
    assert!(sync_for_remote(&exec, &root, "other").unwrap().is_none());
    let remote = commit(other, "new remote work");
    let ahead = snapshot(&exec, &root).unwrap();
    assert!(
        write(&exec, &root, &ahead.revision, &pull)
            .unwrap_err()
            .is_message(messages::NOT_FF.key)
    );
    let diverged = snapshot(&exec, &root).unwrap();
    let sync = diverged.sync.as_ref().unwrap();
    assert_eq!((sync.ahead, sync.behind), (1, 1));
    assert!(write(&exec, &root, &diverged.revision, &push).is_err());
    assert_eq!(cli(path, &["rev-parse", "HEAD"]).trim(), local);
    assert_eq!(cli(other, &["rev-parse", "published"]).trim(), remote);
    let invalid = WriteAction::Push {
        remote: "origin".into(),
        local: "main".into(),
        branch: "+x:refs/heads/y".into(),
    };
    assert!(write(&exec, &root, &diverged.revision, &invalid).is_err());
    assert!(
        write(
            &exec,
            &root,
            &diverged.revision,
            &WriteAction::Fetch("../bad".into())
        )
        .is_err()
    );
}

#[cfg(unix)]
#[test]
fn untracked_link_and_non_utf8_name_never_become_write_targets() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;
    let (dir, root, exec) = repo("sha1");
    symlink("does-not-exist", dir.path().join("link")).unwrap();
    let state = snapshot(&exec, &root).unwrap();
    assert!(
        diff(
            &exec,
            &root,
            "link",
            DiffScope::Unstaged,
            false,
            false,
            DiffEncodingChoice::Auto
        )
        .unwrap_err()
        .is_message(messages::SPECIAL.key)
    );
    assert!(
        write(
            &exec,
            &root,
            &state.revision,
            &WriteAction::Stage(vec!["link".into()])
        )
        .is_err()
    );
    fs::write(
        dir.path().join(std::ffi::OsStr::from_bytes(b"bad\xff")),
        b"bad",
    )
    .unwrap();
    let state = snapshot(&exec, &root).unwrap();
    assert!(
        write(
            &exec,
            &root,
            &state.revision,
            &WriteAction::Stage(vec!["bad\u{fffd}".into()])
        )
        .unwrap_err()
        .is_message(messages::ENCODING.key)
    );
    assert_eq!(exec.writes.load(Ordering::SeqCst), 0);
}
