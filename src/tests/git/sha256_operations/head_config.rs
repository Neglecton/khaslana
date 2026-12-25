//! HEAD 切换后才生效的条件配置，必须在第一次写入之前验证。
use super::*;
use crate::types::RemoteName;

fn profile(path: &Path, format: &str) {
    fs::write(path, format!("[extensions]\nobjectformat={format}\n")).unwrap();
}

// 切向游离状态时，main 上的正确覆盖将失效。回到 main 时则让错误声明生效。
fn conflicting_profile(root: &Path, format: &str, entering_detached: bool) -> PathBuf {
    let metadata = GitService::open_repository(root).unwrap().path().to_owned();
    git(
        root,
        &["config", "--local", "core.repositoryformatversion", "1"],
    );
    if entering_detached {
        profile(&metadata.join("actual"), format);
        git(root, &["config", "--local", "include.path", "other"]);
    }
    git(
        root,
        &[
            "config",
            "--local",
            "includeIf.onbranch:main.path",
            if entering_detached { "actual" } else { "other" },
        ],
    );
    let path = metadata.join("other");
    profile(&path, if format == "sha1" { "sha256" } else { "sha1" });
    path
}

fn refusal(
    root: &Path,
    before: &BTreeMap<PathBuf, Vec<u8>>,
    result: crate::types::Result<()>,
) -> Option<String> {
    let diff = changes(root, before);
    let reopen = GitService::open_repository(root).is_ok();
    if !diff.is_empty()
        || !reopen
        || !result
            .as_ref()
            .is_err_and(|e| e.is_message(messages::INCONSISTENT_OBJECT_FORMAT.key))
    {
        return Some(format!("reopen={reopen} {result:?} {diff:?}"));
    }
    None
}

#[test]
fn sha256_operations_detach_before_tag_stash_and_rebase() {
    let mut failures = Vec::new();
    for format in ["sha1", "sha256"] {
        for action in ["tag", "checked", "carry", "rebase", "pull"] {
            let (dir, repo, service, main, feature) = diverged(format);
            drop(repo);
            let root = dir.path();
            let base = revision(root, "main^");
            git(root, &["tag", "old", &base]);
            if action == "pull" {
                git(root, &["remote", "add", "origin", root.to_str().unwrap()]);
            }
            if action == "carry" {
                write_file(root, "dirty", "untracked");
            }
            let wrong = conflicting_profile(root, format, true);
            let mut repo = GitService::open_repository(root).unwrap();
            let tag = TagName::new("old");
            let onto = BranchName::new("feature");
            let run = |repo: &mut Repository| match action {
                "tag" => service.checkout_tag(repo, &tag).map(drop),
                "checked" => service.checkout_tag_checked(repo, &tag).map(drop),
                "carry" => service
                    .checkout_tag_carrying_changes(repo, &tag, true)
                    .map(drop),
                "rebase" => service.rebase_branch(repo, &onto).map(|outcome| {
                    assert!(matches!(outcome, RebaseOutcome::Conflicts { .. }));
                }),
                "pull" => service
                    .pull_branch_rebase(repo, &RemoteName::new("origin"), &onto)
                    .map(drop),
                _ => unreachable!(),
            };
            let before = contents(root);
            if let Some(error) = refusal(root, &before, run(&mut repo)) {
                failures.push(format!("{format} {action} {error}"));
                continue;
            }
            assert!(!repo.path().join("rebase-merge").exists());
            assert_eq!(revision(root, "HEAD"), main);
            assert!(git(root, &["stash", "list"]).is_empty());
            profile(&wrong, format);
            let result = run(&mut repo);
            if action == "pull" {
                assert!(matches!(result, Err(GitError::Conflicts(_))), "{result:?}");
            } else {
                result.unwrap();
            }
            let mut reopened = GitService::open_repository(root).unwrap();
            assert!(reopened.head_detached().unwrap());
            assert_eq!(revision(root, "main"), main);
            if matches!(action, "rebase" | "pull") {
                assert_eq!(revision(root, "HEAD"), feature);
                assert_eq!(git(root, &["ls-files", "-u"]).lines().count(), 3);
                service.rebase_abort(&mut reopened).unwrap();
                assert_eq!(revision(root, "HEAD"), main);
            } else {
                assert_eq!(revision(root, "HEAD"), base);
                assert_eq!(fs::read(root.join("file")).unwrap(), b"base\n");
                if action == "carry" {
                    assert_eq!(fs::read(root.join("dirty")).unwrap(), b"untracked");
                    assert!(git(root, &["stash", "list"]).is_empty());
                }
            }
            check(root, format);
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

// HEAD 直接指向 alias，原生接口从已解析的引用获取返回分支 main。
#[test]
fn sha256_operations_resolved_branch_config_before_head_change() {
    let mut failures = Vec::new();
    for format in ["sha1", "sha256"] {
        for action in ["merge", "rebase", "pull"] {
            let (dir, repo, service) = cli_repo(format);
            let root = dir.path();
            write_file(root, "file", "base");
            commit_all(&repo, "base");
            git(root, &["checkout", "-b", "feature"]);
            write_file(root, "file", "feature");
            let feature = commit_all(&repo, "feature").to_string();
            git(root, &["checkout", "main"]);
            if action != "merge" {
                write_file(root, "extra", "local");
                commit_all(&repo, "local");
            }
            drop(repo);
            if action == "pull" {
                git(root, &["remote", "add", "origin", root.to_str().unwrap()]);
            }
            git(
                root,
                &["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
            );
            git(root, &["symbolic-ref", "HEAD", "refs/heads/alias"]);
            let wrong = conflicting_profile(root, format, false);
            let mut repo = GitService::open_repository(root).unwrap();
            let onto = BranchName::new("feature");
            let run = |repo: &mut Repository| match action {
                "merge" => service.merge_branch(repo, &onto).map(drop),
                "rebase" => service.rebase_branch(repo, &onto).map(drop),
                "pull" => service
                    .pull_branch_rebase(repo, &RemoteName::new("origin"), &onto)
                    .map(drop),
                _ => unreachable!(),
            };
            let before = contents(root);
            if let Some(error) = refusal(root, &before, run(&mut repo)) {
                failures.push(format!("{format} {action} {error}"));
                continue;
            }
            profile(&wrong, format);
            run(&mut repo).unwrap();
            let reopened = GitService::open_repository(root).unwrap();
            assert_eq!(reopened.state(), RepositoryState::Clean);
            assert_eq!(
                revision(root, if action == "merge" { "HEAD" } else { "HEAD^" }),
                feature
            );
            assert_eq!(fs::read(root.join("file")).unwrap(), b"feature");
            if action != "merge" {
                assert_eq!(fs::read(root.join("extra")).unwrap(), b"local");
            }
            check(root, format);
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn sha256_operations_rebase_original_branch_before_resume() {
    let mut failures = Vec::new();
    for format in ["sha1", "sha256"] {
        for action in ["abort", "skip", "continue", "detached"] {
            let (dir, mut repo, service, main, feature) = diverged(format);
            let root = dir.path();
            if action == "detached" {
                repo.set_head_detached(repo.head().unwrap().target().unwrap())
                    .unwrap();
            }
            assert!(matches!(
                service
                    .rebase_branch(&mut repo, &BranchName::new("feature"))
                    .unwrap(),
                RebaseOutcome::Conflicts { .. }
            ));
            assert_eq!(git(root, &["ls-files", "-u"]).lines().count(), 3);
            if action == "continue" {
                service
                    .apply_conflict_draft_and_resolve(&mut repo, Path::new("file"), "resolved\n")
                    .unwrap();
            }
            drop(repo);
            let wrong = conflicting_profile(root, format, false);
            let mut repo = GitService::open_repository(root).unwrap();
            assert!(repo.head_detached().unwrap());
            let run = |repo: &mut Repository| match action {
                "abort" | "detached" => service.rebase_abort(repo).map(drop),
                "skip" => service.rebase_skip(repo).map(drop),
                "continue" => service.rebase_continue(repo).map(drop),
                _ => unreachable!(),
            };
            // 起点已游离时，中止会回到游离提交，不应误用 main 的配置。
            if action != "detached" {
                let before = contents(root);
                if let Some(error) = refusal(root, &before, run(&mut repo)) {
                    failures.push(format!("{format} {action} {error}"));
                    continue;
                }
                assert!(repo.path().join("rebase-merge").is_dir());
                assert_eq!(revision(root, "HEAD"), feature);
                assert_eq!(revision(root, "main"), main);
                profile(&wrong, format);
            }
            run(&mut repo).unwrap();
            let reopened = GitService::open_repository(root).unwrap();
            assert_eq!(reopened.state(), RepositoryState::Clean);
            assert!(!reopened.index().unwrap().has_conflicts());
            assert_eq!(reopened.head_detached().unwrap(), action == "detached");
            if action != "detached" {
                assert_eq!(reopened.head().unwrap().name().unwrap(), "refs/heads/main");
            }
            let expected = match action {
                "continue" => {
                    assert_eq!(revision(root, "HEAD^"), feature);
                    "resolved\n"
                }
                "skip" => {
                    assert_eq!(revision(root, "HEAD"), feature);
                    "feature\n"
                }
                _ => {
                    assert_eq!(revision(root, "HEAD"), main);
                    "main\n"
                }
            };
            assert_eq!(fs::read_to_string(root.join("file")).unwrap(), expected);
            assert!(git(root, &["status", "--porcelain"]).is_empty());
            check(root, format);
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn sha256_operations_resolved_submodule_before_fast_forward() {
    let Some((_, case)) = isolated_submodule_case(
        "git::sha256_operations::guards::write_guards::head_config::sha256_operations_resolved_submodule_before_fast_forward",
        &["latest"],
    ) else {
        return;
    };
    let (format, _) = case.split_once(':').unwrap();
    let (dir, mut repo, service, remote, pin) = parent_with_pin(format);
    let root = dir.path();
    service.update_submodules(&mut repo).unwrap();
    let child = root.join("deps/child");
    git(&child, &["checkout", "-B", "main", &pin]);
    git(
        &child,
        &["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
    );
    git(&child, &["symbolic-ref", "HEAD", "refs/heads/alias"]);
    let wrong = conflicting_profile(&child, format, false);
    write_file(remote.path(), "file", "newer");
    git(remote.path(), &["commit", "-am", "newer"]);
    let newer = revision(remote.path(), "main");
    let before = contents(root);
    let run = |repo: &mut Repository| {
        service
            .update_submodule_to_remote_latest(repo, "child")
            .map(drop)
    };
    let error = refusal(root, &before, run(&mut repo));
    let reopen = GitService::open_repository(&child).is_ok();
    assert!(error.is_none() && reopen, "child={reopen} {error:?}");
    profile(&wrong, format);
    run(&mut repo).unwrap();
    assert!(
        !GitService::open_repository(&child)
            .unwrap()
            .head_detached()
            .unwrap()
    );
    assert_eq!(revision(root, ":deps/child"), pin);
    assert_eq!(revision(&child, "HEAD"), newer);
    assert_eq!(revision(&child, "main"), newer);
    assert_eq!(fs::read(child.join("file")).unwrap(), b"newer");
    check(&child, format);
    check(root, format);
}

#[test]
fn sha256_operations_recorded_submodule_before_detach() {
    let Some((_, case)) = isolated_submodule_case(
        "git::sha256_operations::guards::write_guards::head_config::sha256_operations_recorded_submodule_before_detach",
        &["same", "newer"],
    ) else {
        return;
    };
    let (format, action) = case.split_once(':').unwrap();
    let (dir, mut repo, service, _remote, pin) = parent_with_pin(format);
    let root = dir.path();
    service.update_submodules(&mut repo).unwrap();
    let child = root.join("deps/child");
    git(&child, &["checkout", "-B", "main", &pin]);
    if action == "newer" {
        write_file(&child, "file", "newer");
        git(&child, &["commit", "-am", "newer"]);
    }
    let main = revision(&child, "HEAD");
    let wrong = conflicting_profile(&child, format, true);
    let opened = GitService::open_repository(&child).unwrap();
    assert_eq!(opened.head().unwrap().name().unwrap(), "refs/heads/main");
    drop(opened);
    let mut repo = GitService::open_repository(root).unwrap();
    let before = contents(root);
    let result = service.update_submodules(&mut repo).map(drop);
    let error = refusal(root, &before, result);
    let reopen = GitService::open_repository(&child).is_ok();
    assert!(error.is_none() && reopen, "child={reopen} {error:?}");
    assert_eq!(revision(&child, "HEAD"), main);
    profile(&wrong, format);
    service.update_submodules(&mut repo).unwrap();
    assert!(
        GitService::open_repository(&child)
            .unwrap()
            .head_detached()
            .unwrap()
    );
    assert_eq!(revision(root, ":deps/child"), pin);
    assert_eq!(revision(&child, "HEAD"), pin);
    assert_eq!(revision(&child, "main"), main);
    assert_eq!(fs::read(child.join("file")).unwrap(), b"pin");
    check(&child, format);
    check(root, format);
}
