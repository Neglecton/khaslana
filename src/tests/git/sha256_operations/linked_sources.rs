use super::*;
use crate::git::test_support::git_test_support::path_url;
use crate::workflow::{WorkflowExecutor, WorkflowRunOptions, parse_workflow_json5};

fn linked_tree(root: &Path) -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let work = dir.path().join("linked");
    git(root, &["worktree", "add", "-b", "linked", work.to_str().unwrap(), "main"]);
    (dir, work)
}

#[test]
fn sha256_operations_linked_config_before_first_write() {
    let Some((_, case)) = isolated_submodule_case(
        "git::sha256_operations::guards::write_guards::linked_sources::sha256_operations_linked_config_before_first_write",
        &["checkout", "create", "delete", "carry", "merge", "child"],
    ) else { return };
    let (format, op) = case.split_once(':').unwrap();
    let (dir, mut repo, service, remote, pin) = parent_with_pin(format);
    let root = dir.path();
    let work = if op == "child" {
        service.update_submodules(&mut repo).unwrap();
        let child = root.join("deps/child");
        git(&child, &["checkout", "-B", "main", &pin]);
        write_file(remote.path(), "file", "newer");
        git(remote.path(), &["commit", "-am", "newer"]);
        child
    } else {
        git(root, &["checkout", "-b", "feature"]);
        write_file(root, "file", "feature");
        commit_all(&repo, "feature");
        git(root, &["checkout", "main"]);
        root.to_owned()
    };
    let (_tree, linked) = linked_tree(&work);
    if matches!(op, "merge" | "child") {
        git(&work, &["symbolic-ref", "refs/heads/alias", "refs/heads/main"]);
        git(&work, &["symbolic-ref", "HEAD", "refs/heads/alias"]);
    }
    if op == "carry" {
        write_file(root, "dirty", "untracked");
    }
    git(&work, &["config", "core.repositoryformatversion", "1"]);
    git(&work, &["config", "extensions.worktreeConfig", "true"]);
    let config = GitService::open_repository(&linked).unwrap().path().join("config.worktree");
    fs::write(&config, "[extensions]\nobjectformat\n").unwrap();
    let branch = BranchName::new("feature");
    let run = |repo: &mut Repository| match op {
        "checkout" => service.checkout_branch(repo, &branch).map(drop),
        "create" => service.create_branch_from(repo, &BranchName::new("new"), None, true).map(drop),
        "delete" => service.delete_branch(repo, &branch).map(drop),
        "carry" => service.checkout_branch_carrying_changes(repo, &branch, true).map(drop),
        "merge" => service.merge_branch(repo, &branch).map(drop),
        "child" => service.update_submodule_to_remote_latest(repo, "child").map(drop),
        _ => unreachable!(),
    };
    let before = contents(root);
    let linked_before = contents(&linked);
    let result = run(&mut repo);
    assert!(result.is_err_and(|e| e.is_message(messages::INCONSISTENT_OBJECT_FORMAT.key)));
    assert_eq!(changes(root, &before), Vec::<PathBuf>::new());
    assert!(changes(&linked, &linked_before).is_empty());
    fs::write(config, "").unwrap();
    run(&mut repo).unwrap();
    check(&work, format);
}

#[test]
fn sha256_operations_rename_preserves_indirect_heads() {
    for format in ["sha1", "sha256"] {
        for linked in [false, true] {
            let (dir, mut repo, service) = cli_repo(format);
            let root = dir.path();
            write_file(root, "file", "base");
            let oid = commit_all(&repo, "base").to_string();
            let (_tree, work) = linked_tree(root);
            let head_root = if linked { work.as_path() } else { root };
            let name = if linked { "linked" } else { "main" };
            let target = format!("refs/heads/{name}");
            git(head_root, &["symbolic-ref", "refs/heads/alias", &target]);
            git(head_root, &["symbolic-ref", "HEAD", "refs/heads/alias"]);
            let before = contents(root);
            let run = |repo: &mut Repository| service.rename_branch(repo, &BranchName::new(name), &BranchName::new("new"));
            assert!(run(&mut repo).is_err_and(|e| e.is_message(messages::INDIRECT_BRANCH_RENAME.key)));
            assert!(changes(root, &before).is_empty());
            assert_eq!(revision(head_root, "HEAD"), oid);
            git(head_root, &["symbolic-ref", "HEAD", &target]);
            git(head_root, &["symbolic-ref", "--delete", "refs/heads/alias"]);
            run(&mut repo).unwrap();
            assert_eq!(revision(head_root, "HEAD"), oid);
        }
    }
}

#[test]
fn sha256_operations_workflow_delete_before_refresh() {
    let definition = parse_workflow_json5(r#"{
        version: 1, defaults: { requireCleanWorktree: false },
        steps: [{op: 'deleteBranches', branches: 'to-delete', dryRun: false, skipCurrent: true}]
    }"#).unwrap();
    for format in ["sha1", "sha256"] {
        let (dir, mut repo, service, _remote, _) = parent_with_pin(format);
        let root = dir.path();
        service.update_submodules(&mut repo).unwrap();
        git(root, &["branch", "to-delete"]);
        let config = GitService::open_repository(root.join("deps/child")).unwrap().path().join("config");
        let original = fs::read(&config).unwrap();
        fs::write(&config, [original.as_slice(), b"\n[extensions]\nobjectformat=unknown\n"].concat()).unwrap();
        let before = contents(root);
        let run = |repo: &mut Repository| WorkflowExecutor::new(&service)
            .run(repo, &definition, WorkflowRunOptions::default(), |_| {});
        assert!(run(&mut repo).is_err());
        assert!(changes(root, &before).is_empty());
        fs::write(config, original).unwrap();
        run(&mut repo).unwrap();
        assert!(repo.find_reference("refs/heads/to-delete").is_err());
    }
}

#[test]
fn sha256_operations_changed_submodule_source_before_sync() {
    for format in ["sha1", "sha256"] {
        for latest in [true, false] {
            let (dir, mut repo, service, remote, _) = parent_with_pin(format);
            let root = dir.path();
            service.update_submodules(&mut repo).unwrap();
            write_file(remote.path(), "file", "newer");
            git(remote.path(), &["commit", "-am", "newer"]);
            let newer = revision(remote.path(), "main");
            if !latest {
                git(root, &["update-index", "--cacheinfo", "160000", &newer, "deps/child"]);
            }
            let (wrong, _, _) = cli_repo(if format == "sha1" { "sha256" } else { "sha1" });
            let set_url = |path: &Path| git(root, &["config", "-f", ".gitmodules", "submodule.child.url", &path_url(path)]);
            set_url(wrong.path());
            let before = contents(root);
            let run = |repo: &mut Repository| if latest {
                service.update_submodule_to_remote_latest(repo, "child")
            } else {
                service.update_submodules(repo)
            };
            let result = run(&mut repo).map(drop);
            assert!(result.as_ref().is_err_and(|e| e.is_message(messages::SUBMODULE_FORMAT_MISMATCH.key)), "{format} {latest} {result:?}");
            assert!(changes(root, &before).is_empty());
            set_url(remote.path());
            run(&mut repo).unwrap();
            assert_eq!(revision(&root.join("deps/child"), "HEAD"), newer);
        }
    }
}
