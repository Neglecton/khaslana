//! 先验证拒绝写入的时机，再修复临时仓库并重试同一操作。
use super::*;

#[path = "head_config.rs"]
mod head_config;

#[path = "linked_sources.rs"]
mod linked_sources;

#[test]
fn sha256_operations_target_branch_config_before_writes() {
    let mut failures = Vec::new();
    for format in ["sha1", "sha256"] {
        for action in [
            "checkout",
            "create",
            "rename",
            "remote",
            "carry",
            "carry-remote",
        ] {
            let (dir, repo, service, main, feature) = diverged(format);
            drop(repo);
            let root = dir.path();
            git(
                root,
                &["config", "--local", "core.repositoryformatversion", "1"],
            );
            git(
                root,
                &[
                    "config",
                    "--local",
                    "includeIf.onbranch:target.path",
                    "partial",
                ],
            );
            let other = if format == "sha1" { "sha256" } else { "sha1" };
            let set_profile = |name| {
                write_file(
                    root,
                    ".git/partial",
                    &format!("[extensions]\nobjectformat={name}\n"),
                )
            };
            set_profile(other);
            let mut repo = GitService::open_repository(root).unwrap();
            let target = BranchName::new("target");
            let from = BranchName::new("feature");
            let remote = BranchName::new("origin/target");
            match action {
                "checkout" => service
                    .create_branch_from(&mut repo, &target, Some(&from), false)
                    .map(drop)
                    .unwrap(),
                "carry" => service
                    .rename_branch(&mut repo, &from, &target)
                    .map(drop)
                    .unwrap(),
                "remote" | "carry-remote" => {
                    git(root, &["remote", "add", "origin", "."]);
                    git(
                        root,
                        &["update-ref", "refs/remotes/origin/target", &feature],
                    );
                }
                _ => {}
            }
            if action.starts_with("carry") {
                write_file(root, "dirty", "untracked");
            }
            let run = |repo: &mut Repository| match action {
                "checkout" => service.checkout_branch(repo, &target).map(drop),
                "create" => service
                    .create_branch_from(repo, &target, Some(&from), true)
                    .map(drop),
                "rename" => service
                    .rename_branch(repo, &BranchName::new("main"), &target)
                    .map(drop),
                "remote" => service.checkout_remote_branch(repo, &remote).map(drop),
                "carry" => service
                    .checkout_branch_carrying_changes(repo, &target, true)
                    .map(drop),
                "carry-remote" => service
                    .checkout_remote_branch_carrying_changes(repo, &remote, true)
                    .map(drop),
                _ => unreachable!(),
            };
            let before = contents(root);
            let result = run(&mut repo);
            let diff = changes(root, &before);
            let reopen = GitService::open_repository(root).is_ok();
            if !diff.is_empty()
                || !reopen
                || !result
                    .as_ref()
                    .is_err_and(|e| e.is_message(messages::INCONSISTENT_OBJECT_FORMAT.key))
            {
                failures.push(format!(
                    "{format} {action} reopen={reopen} {result:?} {diff:?}"
                ));
                continue;
            }
            set_profile(format);
            run(&mut repo).unwrap();
            let reopened = GitService::open_repository(root).unwrap();
            assert_eq!(
                reopened.head().unwrap().name().unwrap(),
                "refs/heads/target"
            );
            assert_eq!(
                revision(root, "HEAD"),
                if action == "rename" { main } else { feature }
            );
            assert_eq!(
                fs::read_to_string(root.join("file")).unwrap(),
                git(root, &["show", "HEAD:file"])
            );
            if action.starts_with("carry") {
                assert_eq!(fs::read(root.join("dirty")).unwrap(), b"untracked");
            }
            check(root, format);
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn sha256_operations_rename_updates_linked_worktree_head() {
    for format in ["sha1", "sha256"] {
        let (dir, mut repo, service, _, feature) = diverged(format);
        let root = dir.path();
        let linked = TempDir::new().unwrap();
        let worktree = linked.path().join("linked");
        git(
            root,
            &["worktree", "add", worktree.to_str().unwrap(), "feature"],
        );
        git(
            root,
            &["config", "--local", "core.repositoryformatversion", "1"],
        );
        git(
            root,
            &[
                "config",
                "--local",
                "includeIf.onbranch:target.path",
                "partial",
            ],
        );
        let other = if format == "sha1" { "sha256" } else { "sha1" };
        write_file(
            root,
            ".git/partial",
            &format!("[extensions]\nobjectformat={other}\n"),
        );
        let before = contents(root);
        let run = |repo: &mut Repository| {
            service.rename_branch(
                repo,
                &BranchName::new("feature"),
                &BranchName::new("target"),
            )
        };
        let result = run(&mut repo);
        assert_eq!(
            changes(root, &before),
            Vec::<PathBuf>::new(),
            "{:?}",
            result.err()
        );
        assert!(
            result
                .unwrap_err()
                .is_message(messages::INCONSISTENT_OBJECT_FORMAT.key)
        );
        GitService::open_repository(&worktree).unwrap();
        write_file(
            root,
            ".git/partial",
            &format!("[extensions]\nobjectformat={format}\n"),
        );
        run(&mut repo).unwrap();
        let reopened = GitService::open_repository(&worktree).unwrap();
        assert_eq!(
            reopened.head().unwrap().name().unwrap(),
            "refs/heads/target"
        );
        assert_eq!(revision(&worktree, "HEAD"), feature);
    }
}

fn frozen_head(root: &Path) {
    git(root, &["tag", "frozen"]);
    git(root, &["symbolic-ref", "HEAD", "refs/tags/frozen"]);
}

#[test]
fn sha256_operations_parent_head_before_initialization() {
    let Some((_, case)) = isolated_submodule_case(
        "git::sha256_operations::guards::write_guards::sha256_operations_parent_head_before_initialization",
        &["recorded", "all", "one"],
    ) else {
        return;
    };
    let (format, operation) = case.split_once(':').unwrap();
    let (dir, repo, service, _remote, pin) = parent_with_pin(format);
    let root = dir.path();
    drop(repo);
    frozen_head(root);
    let mut repo = GitService::open_repository(root).unwrap();
    let run = |repo: &mut Repository| match operation {
        "recorded" => service.update_submodules(repo),
        "all" => service.update_submodules_to_remote_latest(repo),
        "one" => service.update_submodule_to_remote_latest(repo, "child"),
        _ => unreachable!(),
    };
    let before = contents(root);
    let err = run(&mut repo).unwrap_err();
    assert!(
        err.is_message(messages::INVALID_HEAD_REFERENCE.key),
        "{err:?}"
    );
    assert_eq!(changes(root, &before), Vec::<PathBuf>::new());
    assert!(!repo.path().join("modules").exists());
    let child = root.join("deps/child");
    assert_eq!(child.read_dir().unwrap().count(), 0);
    git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    run(&mut repo).unwrap();
    assert_eq!(revision(&child, "HEAD"), pin);
    assert_eq!(fs::read(child.join("file")).unwrap(), b"pin");
}

fn parent_with_pin(format: &str) -> (TempDir, Repository, GitService, TempDir, String) {
    let (remote, source, _) = cli_repo(format);
    write_file(remote.path(), "file", "pin");
    let pin = commit_all(&source, "pin").to_string();
    let (dir, repo, service) = submodule_fixture(format, remote.path(), &pin);
    (dir, repo, service, remote, pin)
}

fn make_conflict(
    repo: &mut Repository,
    service: &GitService,
    path: &str,
    rebase: bool,
) -> crate::types::Result<()> {
    let root = repo.workdir().unwrap().to_owned();
    let prefix = if path == ".gitmodules" {
        let manifest = fs::read_to_string(root.join(path)).unwrap();
        manifest.strip_suffix("main\n").unwrap().to_owned()
    } else {
        write_file(&root, path, "base\n");
        commit_all(repo, "base");
        String::new()
    };
    let feature = BranchName::new("feature");
    service
        .create_branch_from(repo, &feature, None, true)
        .unwrap();
    write_file(&root, path, &format!("{prefix}feature\n"));
    commit_all(repo, "feature");
    service
        .checkout_branch(repo, &BranchName::new("main"))
        .unwrap();
    write_file(&root, path, &format!("{prefix}local\n"));
    commit_all(repo, "local");
    let started = if rebase {
        service.rebase_branch(repo, &feature).map(|outcome| {
            assert!(matches!(outcome, RebaseOutcome::Conflicts { .. }));
        })
    } else {
        let err = service.merge_branch(repo, &feature).unwrap_err();
        assert!(
            matches!(err, GitError::Conflicts(ref paths) if paths == &[path]),
            "{err:?}"
        );
        Ok(())
    };
    assert_eq!(
        git(&root, &["ls-files", "-u", "--", path]).lines().count(),
        3
    );
    started
}

#[test]
fn sha256_operations_conflict_write_before_snapshot() {
    let Some((_, case)) = isolated_submodule_case(
        "git::sha256_operations::guards::write_guards::sha256_operations_conflict_write_before_snapshot",
        &[
            "head-draft",
            "head-resolve",
            "head-side",
            "head-mark",
            "child-draft",
            "child-resolve",
            "child-side",
            "child-mark",
        ],
    ) else {
        return;
    };
    let (format, operation) = case.split_once(':').unwrap();
    let (fault, action) = operation.split_once('-').unwrap();
    let (dir, mut repo, service, _remote, _) = parent_with_pin(format);
    let root = dir.path();
    service.update_submodules(&mut repo).unwrap();
    make_conflict(&mut repo, &service, "f", false).unwrap();
    drop(repo);
    write_file(root, "f", "user edit\n");
    let config = root.join(".git/modules/deps/child/config");
    let original = if fault == "head" {
        frozen_head(root);
        None
    } else {
        Some(invalid_format(&config))
    };
    let expected = if original.is_some() {
        messages::INCONSISTENT_OBJECT_FORMAT
    } else {
        messages::INVALID_HEAD_REFERENCE
    };
    let mut repo = GitService::open_repository(root).unwrap();
    let path = Path::new("f");
    let run = |repo: &mut Repository| match action {
        "draft" => service.apply_conflict_draft(repo, path, "draft\n"),
        "resolve" => service.apply_conflict_draft_and_resolve(repo, path, "draft\n"),
        "side" => service.resolve_conflict_with_side(repo, path, ConflictResolutionSide::Theirs),
        "mark" => service.mark_conflict_resolved(repo, path),
        _ => unreachable!(),
    };
    let stages = git(root, &["ls-files", "-u"]);
    let before = contents(root);
    let err = run(&mut repo).unwrap_err();
    assert!(err.is_message(expected.key), "{err:?}");
    let after = git(root, &["ls-files", "-u"]);
    assert_eq!(
        changes(root, &before),
        Vec::<PathBuf>::new(),
        "stages={}",
        after.lines().count()
    );
    assert_eq!(after, stages);
    if let Some(original) = original {
        fs::write(config, original).unwrap();
    } else {
        git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    }
    run(&mut repo).unwrap();
    let text = match action {
        "mark" => "user edit\n",
        "side" => "feature\n",
        _ => "draft\n",
    };
    assert_eq!(fs::read_to_string(root.join(path)).unwrap(), text);
    if action == "draft" {
        assert_eq!(git(root, &["ls-files", "-u"]), stages);
    } else {
        assert!(git(root, &["ls-files", "-u"]).is_empty());
        assert_eq!(git(root, &["show", ":f"]), text);
    }
}

#[test]
fn sha256_operations_gitmodules_conflict_recovery() {
    let Some((_, case)) = isolated_submodule_case(
        "git::sha256_operations::guards::write_guards::sha256_operations_gitmodules_conflict_recovery",
        &["merge", "abort", "skip", "resolve"],
    ) else {
        return;
    };
    let (format, operation) = case.split_once(':').unwrap();
    let (dir, mut repo, service, _remote, pin) = parent_with_pin(format);
    let root = dir.path();
    service.update_submodules(&mut repo).unwrap();
    // 单独检查冲突快照及重开后的恢复，避免快照失败掩盖中止或跳过失败。
    let started = make_conflict(
        &mut repo,
        &service,
        ".gitmodules",
        matches!(operation, "abort" | "skip"),
    );
    drop(repo);
    let mut repo = GitService::open_repository(root).unwrap();
    let main = revision(root, "main");
    let feature = revision(root, "feature");
    let run = |repo: &mut Repository| match operation {
        "merge" => service.abort_merge(repo).map(drop),
        "abort" => service.rebase_abort(repo).map(drop),
        "skip" => service
            .rebase_skip(repo)
            .map(|outcome| assert!(matches!(outcome, RebaseOutcome::Completed(_)))),
        "resolve" => service
            .resolve_conflict_with_side(
                repo,
                Path::new(".gitmodules"),
                ConflictResolutionSide::Theirs,
            )
            .map(drop),
        _ => unreachable!(),
    };
    assert!(service.submodules(&repo).is_err());
    let metadata = service.snapshot_metadata(&mut repo).unwrap();
    assert_eq!(metadata.conflicts, [".gitmodules"]);
    write_file(root, "deps/child/file", "dirty");
    write_file(root, "untracked", "untracked");
    let snapshot = service.snapshot(&mut repo).unwrap();
    assert!(snapshot.changes.iter().any(
        |c| c.path == ".gitmodules" && c.staged == Some(crate::types::ChangeState::Conflicted)
    ));
    assert!(
        snapshot
            .changes
            .iter()
            .any(|c| c.path == "deps/child"
                && c.unstaged == Some(crate::types::ChangeState::Modified))
    );
    assert!(
        snapshot
            .changes
            .iter()
            .any(|c| c.path == "untracked"
                && c.unstaged == Some(crate::types::ChangeState::Untracked))
    );
    write_file(root, "deps/child/file", "pin");
    fs::remove_file(root.join("untracked")).unwrap();
    assert_eq!(service.status_fast(&repo).unwrap().len(), 1);
    write_file(root, ".git/modules/deps/child/info/exclude", "ignored\n");
    write_file(root, "deps/child/ignored", "local build");
    let changes_with_ignored = service.status_full(&repo).unwrap();
    assert_eq!(changes_with_ignored.len(), 1, "{changes_with_ignored:?}");
    let config = root.join(".git/modules/deps/child/config");
    let original = invalid_format(&config);
    let before = contents(root);
    let rejected = run(&mut repo);
    assert_eq!(changes(root, &before), Vec::<PathBuf>::new());
    fs::write(config, original).unwrap();
    let retry = run(&mut repo);
    assert!(
        retry.is_ok(),
        "{retry:?}, invalid child: {rejected:?}, start: {started:?}"
    );
    started.unwrap();
    assert!(
        rejected
            .unwrap_err()
            .is_message(messages::INCONSISTENT_OBJECT_FORMAT.key)
    );
    assert!(git(root, &["ls-files", "-u"]).is_empty());
    if operation == "resolve" {
        service
            .finish_merge(&mut repo, &CommitMessage::new("merged"))
            .unwrap();
        assert_eq!(revision(root, "HEAD^1"), main);
        assert_eq!(revision(root, "HEAD^2"), feature);
    } else {
        assert_eq!(
            revision(root, "HEAD"),
            if operation == "skip" { feature } else { main }
        );
    }
    assert_eq!(repo.state(), RepositoryState::Clean);
    assert_eq!(
        git(root, &["symbolic-ref", "HEAD"]).trim(),
        "refs/heads/main"
    );
    assert_eq!(
        git(root, &["show", "HEAD:.gitmodules"]),
        fs::read_to_string(root.join(".gitmodules")).unwrap()
    );
    assert_eq!(revision(root, ":deps/child"), pin);
    assert_eq!(revision(&root.join("deps/child"), "HEAD"), pin);
    check(root, format);
}
