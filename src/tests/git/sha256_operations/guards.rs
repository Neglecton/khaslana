//! 写入失败时逐文件核对工作区、索引、引用、配置及子仓库元数据。
use std::collections::BTreeMap;
use std::path::PathBuf;

use super::*;
use crate::git::{LineSelection, SelectedDiffLine, SelectionSide};
#[cfg(windows)]
use crate::git::test_support::git_test_support::windows_path_length;
use crate::types::{RepoPath, domain_ui_resources as messages};

fn contents(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(root: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, files);
            } else {
                files.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    let mut files = BTreeMap::new();
    visit(root, root, &mut files);
    files
}

fn changes(root: &Path, before: &BTreeMap<PathBuf, Vec<u8>>) -> Vec<PathBuf> {
    let after = contents(root);
    let mut diff: Vec<_> = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .cloned()
        .collect();
    diff.sort();
    diff.dedup();
    diff
}

fn invalid_format(config: &Path) -> Vec<u8> {
    let original = fs::read(config).unwrap();
    let mut bad = original.clone();
    bad.extend_from_slice(b"\n[core]\nrepositoryformatversion=1\n[extensions]\nobjectformat\n");
    fs::write(config, bad).unwrap();
    original
}

#[test]
fn sha256_operations_reject_bad_head_and_changed_format_before_partial_apply() {
    let mut failures = Vec::new();
    for format in ["sha1", "sha256"] {
        for action in ["stage", "unstage", "discard"] {
            for bad_head in [true, false] {
                let (dir, mut repo, service) = cli_repo(format);
                let root = dir.path();
                write_file(root, "file", "base\nend\n");
                let head = commit_all(&repo, "base");
                write_file(root, "file", "base\nadded\nend\n");
                let selection = LineSelection::from([SelectedDiffLine {
                    side: SelectionSide::Added,
                    lineno: 2,
                }]);
                let path = Path::new("file");
                if action == "unstage" {
                    service.stage_lines(&mut repo, path, &selection).unwrap();
                }
                let expected = if bad_head {
                    repo.reference("refs/tags/keep", head, false, "tag")
                        .unwrap();
                    write_file(root, ".git/HEAD", "ref: refs/tags/keep\n");
                    messages::INVALID_HEAD_REFERENCE
                } else {
                    invalid_format(&repo.path().join("config"));
                    messages::INCONSISTENT_OBJECT_FORMAT
                };
                let before = contents(root);
                let result = match action {
                    "stage" => service.stage_lines(&mut repo, path, &selection),
                    "unstage" => service.unstage_lines(&mut repo, path, &selection),
                    _ => service.discard_unstaged_lines(&mut repo, path, &selection),
                };
                let diff = changes(root, &before);
                if !diff.is_empty() || !result.as_ref().is_err_and(|e| e.is_message(expected.key)) {
                    failures.push(format!(
                        "{format} {action} bad_head={bad_head} {:?} {diff:?}",
                        result.err()
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn sha256_operations_reject_tag_head_before_reset() {
    let mut failures = Vec::new();
    for format in ["sha1", "sha256"] {
        for mode in [ResetMode::Soft, ResetMode::Mixed, ResetMode::Hard] {
            let (dir, mut repo, service) = cli_repo(format);
            let root = dir.path();
            write_file(root, "file", "base\n");
            let base = commit_all(&repo, "base").to_string();
            write_file(root, "file", "target\n");
            let target = commit_all(&repo, "target");
            repo.reference("refs/tags/keep", target, false, "tag")
                .unwrap();
            write_file(root, ".git/HEAD", "ref: refs/tags/keep\n");
            write_file(root, "file", "dirty\n");
            let before = contents(root);
            let result = service.reset_to_commit(&mut repo, &base, mode);
            let diff = changes(root, &before);
            if !diff.is_empty()
                || !result
                    .as_ref()
                    .is_err_and(|e| e.is_message(messages::INVALID_HEAD_REFERENCE.key))
            {
                failures.push(format!("{format} {mode:?} {:?} {diff:?}", result.err()));
            }
            assert_eq!(revision(root, "main"), target.to_string());
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn sha256_operations_reject_tag_head_before_merge_revert_and_pick() {
    let mut failures = Vec::new();
    for format in ["sha1", "sha256"] {
        for operation in ["merge", "revert", "pick"] {
            let (dir, mut repo, service) = cli_repo(format);
            let root = dir.path();
            write_file(root, "file", "base");
            let base = commit_all(&repo, "base");
            write_file(root, "file", "next");
            let next = commit_all(&repo, "next").to_string();
            git(root, &["branch", "next"]);
            if operation != "revert" {
                service
                    .reset_to_commit(&mut repo, &base.to_string(), ResetMode::Hard)
                    .unwrap();
            }
            git(root, &["tag", "keep"]);
            git(root, &["symbolic-ref", "HEAD", "refs/tags/keep"]);
            let before = contents(root);
            let result = match operation {
                "merge" => service.merge_branch(&mut repo, &BranchName::new("next")),
                "revert" => service.revert_commit(&mut repo, &next),
                _ => service.cherry_pick_commit(&mut repo, &next),
            };
            let diff = changes(root, &before);
            if !diff.is_empty()
                || !result.is_err_and(|err| err.is_message(messages::INVALID_HEAD_REFERENCE.key))
            {
                failures.push(format!("{format} {operation} {diff:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn sha256_operations_untracked_gitmodules_draft_keeps_normal_files_usable() {
    for format in ["sha1", "sha256"] {
        let (dir, mut repo, service) = cli_repo(format);
        let root = dir.path();
        write_file(root, "file", "base");
        commit_all(&repo, "base");
        write_file(root, ".gitmodules", "[submodule \"draft\"");
        write_file(root, "file", "after");
        assert!(service.submodules(&repo).is_err());
        let snapshot = service.open(&RepoPath::new(root)).unwrap();
        assert!(snapshot.changes.iter().any(|c| c.path == "file"));
        let path = Path::new("file");
        service.stage_path(&mut repo, path).unwrap();
        service.unstage_path(&mut repo, path).unwrap();
        service.stage_path(&mut repo, path).unwrap();
        service
            .commit(&mut repo, &CommitMessage::new("after"))
            .unwrap();
        assert_eq!(git(root, &["show", "HEAD:file"]), "after");
        assert!(git(root, &["ls-files", ".gitmodules"]).is_empty());
        assert_eq!(
            fs::read(root.join(".gitmodules")).unwrap(),
            b"[submodule \"draft\""
        );
        // 用户主动暂存草稿时，后续普通刷新也不能在索引已写入后报错。
        service.stage_path(&mut repo, Path::new(".")).unwrap();
        assert_eq!(git(root, &["show", ":.gitmodules"]), "[submodule \"draft\"");
        assert!(service.submodules(&repo).is_err());
        service
            .unstage_path(&mut repo, Path::new(".gitmodules"))
            .unwrap();
        assert!(git(root, &["ls-files", ".gitmodules"]).is_empty());
    }
}

fn check_gitlink_staging(format: &str, remote: &Path, pin: &str) {
    let mut failures = Vec::new();
    for registered in [true, false] {
        for all in [true, false] {
            for same in [false, true] {
                let (dir, mut repo, service) = if registered {
                    submodule_fixture(format, remote, pin)
                } else {
                    let fixture = cli_repo(format);
                    write_file(fixture.0.path(), "base", "file");
                    commit_all(&fixture.1, "base");
                    fixture
                };
                let root = dir.path();
                let child = root.join("deps/child");
                fs::create_dir_all(&child).unwrap();
                let other = if format == "sha1" { "sha256" } else { "sha1" };
                crate::git::test_support::git_test_support::cli_init(
                    &child,
                    if same { format } else { other },
                );
                write_file(&child, "file", "child");
                git(&child, &["add", "file"]);
                git(&child, &["commit", "-m", "child"]);
                let target = revision(&child, "HEAD");
                write_file(root, "a", "before child");
                let before = contents(root);
                let staged = if all {
                    service.stage_path(&mut repo, Path::new("."))
                } else {
                    service.stage_paths(&mut repo, [Path::new("a"), Path::new("deps/child")])
                };
                let mut reopened = GitService::open_repository(root).unwrap();
                let case = format!("registered={registered} all={all} same={same}");
                if !same {
                    let diff = changes(root, &before);
                    let refused = staged
                        .is_err_and(|err| err.is_message(messages::SUBMODULE_FORMAT_MISMATCH.key));
                    if !refused
                        || !diff.is_empty()
                        || repo.index().unwrap().get_path(Path::new("a"), 0).is_some()
                    {
                        let stored = reopened
                            .index()
                            .unwrap()
                            .get_path(Path::new("deps/child"), 0)
                            .map(|entry| entry.id.to_string());
                        failures.push(format!(
                            "stage {case} stored={stored:?} child={target} {diff:?}"
                        ));
                    }
                    // 模拟已由旧客户端写入的错误 gitlink，重开后提交也应拒绝。
                    let mut wrong = target.clone();
                    wrong.truncate(pin.len());
                    wrong.push_str(&"0".repeat(pin.len() - wrong.len()));
                    git(
                        root,
                        &[
                            "update-index",
                            "--add",
                            "--cacheinfo",
                            "160000",
                            &wrong,
                            "deps/child",
                        ],
                    );
                    reopened = GitService::open_repository(root).unwrap();
                    let before = contents(root);
                    let committed = service.commit(&mut reopened, &CommitMessage::new("reject"));
                    let diff = changes(root, &before);
                    if !committed
                        .is_err_and(|err| err.is_message(messages::SUBMODULE_FORMAT_MISMATCH.key))
                        || !diff.is_empty()
                    {
                        failures.push(format!("commit {case} {diff:?}"));
                    }
                } else {
                    if let Err(error) = staged {
                        failures.push(format!("stage {case} {error:?}"));
                        continue;
                    }
                    assert_eq!(revision(root, ":deps/child"), target);
                    service
                        .commit(&mut reopened, &CommitMessage::new("link"))
                        .unwrap();
                    assert_eq!(revision(root, "HEAD:deps/child"), target);
                    check(root, format);
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[path = "write_guards.rs"]
mod write_guards;

// 访问冲突不能拖垮并行测试进程。每个原生入口单独执行，临时仓库由父进程兜底回收。
fn isolated_submodule_case(test: &str, operations: &[&str]) -> Option<(PathBuf, String)> {
    const CASE: &str = "KLADO_TEST_SUBMODULE_PREFLIGHT";
    const CWD: &str = "KLADO_TEST_SUBMODULE_PREFLIGHT_DIR";
    let Some(case) = std::env::var_os(CASE) else {
        let mut failures = Vec::new();
        for format in ["sha1", "sha256"] {
            for operation in operations {
                let isolated = TempDir::new().unwrap();
                let temp = TempDir::new().unwrap();
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .current_dir(isolated.path())
                    .env(CWD, isolated.path())
                    .env(CASE, format!("{format}:{operation}"))
                    .env("TEMP", temp.path())
                    .env("TMP", temp.path())
                    .env("TMPDIR", temp.path())
                    .args(["--exact", test, "--nocapture"])
                    .output()
                    .unwrap();
                if !output.status.success() {
                    failures.push(format!(
                        "{format} {operation} {} {}",
                        output.status,
                        String::from_utf8_lossy(&output.stderr)
                    ));
                }
                assert_eq!(
                    fs::read(isolated.path().join("deps/child/sentinel")).unwrap(),
                    b"protected"
                );
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
        return None;
    };
    let cwd = PathBuf::from(std::env::var_os(CWD).unwrap())
        .canonicalize()
        .unwrap();
    assert_eq!(
        cwd,
        std::env::current_dir().unwrap().canonicalize().unwrap()
    );
    assert_eq!(cwd.read_dir().unwrap().count(), 0);
    write_file(&cwd, "deps/child/sentinel", "protected");
    Some((cwd, case.into_string().unwrap()))
}

#[test]
fn sha256_operations_submodule_preflight() {
    let Some((cwd, case)) = isolated_submodule_case(
        "git::sha256_operations::guards::sha256_operations_submodule_preflight",
        &[
            "open",
            "list",
            "checkout",
            "apply",
            "pop",
            "drop",
            "commit",
            "unstage",
            "discard",
            "gitlink",
            "refs",
            "recorded",
            "latest",
            "file",
            "encoded",
            "path",
            #[cfg(windows)]
            "limit",
        ],
    ) else {
        return;
    };
    let (format, operation) = case.split_once(':').unwrap();
    let (remote, source, _) = cli_repo(format);
    write_file(remote.path(), "file", "pin");
    let pin = commit_all(&source, "pin").to_string();
    #[cfg(windows)]
    if operation == "limit" {
        write_file(&cwd, "x/sentinel", "protected");
        for name in ["deps/child", "x"] {
            let (dir, repo, service) = submodule_fixture_at(format, remote.path(), &pin, name);
            drop(repo);
            let mut path = dir.path().to_owned();
            let metadata = Path::new(".git/modules").join(name);
            for length in [168, 170, 167] {
                let count = length
                    - windows_path_length(&cwd.join("x").join(&metadata))
                    + 1;
                let moved = cwd.join("p".repeat(count));
                fs::rename(path, &moved).unwrap();
                path = moved;
                let mut parent_repo = GitService::open_repository(&path).unwrap();
                let target = path.join(&metadata);
                assert_eq!(windows_path_length(&target), length);
                let before = contents(&path);
                let result = service.update_submodules(&mut parent_repo);
                let work = path.join(name);
                if length == 167 {
                    result.unwrap();
                    assert_eq!(revision(&work, "HEAD"), pin);
                    assert_eq!(fs::read(work.join("file")).unwrap(), b"pin");
                } else {
                    assert!(
                        result
                            .unwrap_err()
                            .is_message(messages::REPOSITORY_PATH_TOO_LONG.key)
                    );
                    assert_eq!(changes(&path, &before), Vec::<PathBuf>::new());
                    assert!(!target.exists());
                    assert_eq!(work.read_dir().unwrap().count(), 0);
                }
                assert_eq!(
                    fs::read(cwd.join(name).join("sentinel")).unwrap(),
                    b"protected"
                );
            }
        }
        return;
    }
    if operation == "gitlink" {
        return check_gitlink_staging(format, remote.path(), &pin);
    }
    if operation == "refs" {
        let (dir, mut repo, service) = submodule_fixture(format, remote.path(), &pin);
        let root = dir.path();
        write_file(root, "f", "base");
        git(root, &["add", "f"]);
        git(root, &["commit", "-m", "base"]);
        git(root, &["branch", "delete"]);
        git(root, &["branch", "rename"]);
        git(root, &["tag", "delete"]);
        repo.index().unwrap().read(true).unwrap();
        service.update_submodules(&mut repo).unwrap();
        let head = revision(root, "HEAD");
        let config = root.join(".git/modules/deps/child/config");
        let original = invalid_format(&config);
        let mut failures = Vec::new();
        for action in [
            "create", "remove", "rename", "tag", "untag", "amend", "uncommit",
        ] {
            let before = contents(root);
            let result = match action {
                "create" => {
                    service.create_branch_from(&mut repo, &BranchName::new("created"), None, true)
                }
                "remove" => service.delete_branch(&mut repo, &BranchName::new("delete")),
                "rename" => service.rename_branch(
                    &mut repo,
                    &BranchName::new("rename"),
                    &BranchName::new("renamed"),
                ),
                "tag" => service.create_tag(&mut repo, &TagName::new("created"), None, None),
                "untag" => service.delete_tag(&mut repo, &TagName::new("delete")),
                "amend" => service.amend_commit(&mut repo, Some(&CommitMessage::new("amend"))),
                _ => service.uncommit_to_staged(&mut repo, &head),
            };
            let diff = changes(root, &before);
            if !diff.is_empty()
                || !result
                    .is_err_and(|err| err.is_message(messages::INCONSISTENT_OBJECT_FORMAT.key))
            {
                failures.push(format!("{action} {diff:?}"));
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
        fs::write(config, original).unwrap();
        service
            .create_branch_from(&mut repo, &BranchName::new("created"), None, true)
            .unwrap();
        assert_eq!(revision(root, "created"), head);
        return;
    }
    let (dir, mut repo, service) = submodule_fixture(format, remote.path(), &pin);
    let root = dir.path();
    if matches!(
        operation,
        "checkout" | "apply" | "pop" | "drop" | "commit" | "unstage" | "discard"
    ) {
        git(root, &["branch", "prev"]);
        write_file(root, "f", "base");
        git(root, &["add", "f"]);
        git(root, &["commit", "-m", "base"]);
        repo.index().unwrap().read(true).unwrap();
        service.update_submodules(&mut repo).unwrap();
        write_file(root, "f", "saved");
        service.save_stash(&mut repo, "work", false, false).unwrap();
        if matches!(operation, "commit" | "unstage" | "discard") {
            write_file(root, "f", "changed");
            if operation != "discard" {
                service.stage_path(&mut repo, Path::new("f")).unwrap();
            }
        }
        let config = root.join(".git/modules/deps/child/config");
        let original = invalid_format(&config);
        let before = contents(root);
        let run = |repo: &mut Repository| match operation {
            "checkout" => service.checkout_branch(repo, &BranchName::new("prev")),
            "apply" => service.apply_stash(repo, 0),
            "pop" => service.pop_stash(repo, 0),
            "drop" => service.drop_stash(repo, 0),
            "unstage" => service.unstage_path(repo, Path::new("f")),
            "discard" => service.discard_unstaged_path(repo, Path::new("f")),
            _ => service.commit(repo, &CommitMessage::new("changed")),
        };
        let err = run(&mut repo).unwrap_err();
        assert!(
            err.is_message(messages::INCONSISTENT_OBJECT_FORMAT.key),
            "{err:?}"
        );
        assert_eq!(changes(root, &before), Vec::<PathBuf>::new());
        fs::write(config, original).unwrap();
        run(&mut repo).unwrap();
        match operation {
            "checkout" => assert_eq!(revision(root, "HEAD"), revision(root, "prev")),
            "apply" | "pop" => assert_eq!(fs::read(root.join("f")).unwrap(), b"saved"),
            "drop" => assert!(service.stashes(&mut repo).unwrap().is_empty()),
            "unstage" => assert_eq!(git(root, &["show", ":f"]), "base"),
            "discard" => assert_eq!(fs::read(root.join("f")).unwrap(), b"base"),
            _ => assert_eq!(git(root, &["show", "HEAD:f"]), "changed"),
        }
        return;
    }
    let child = root.join("deps/child");
    let parent = RepoPath::new(root);
    let local_source = matches!(operation, "file" | "encoded" | "path");
    let config = if local_source {
        if operation != "file" {
            let url = if operation == "encoded" {
                crate::git::test_support::git_test_support::path_url(remote.path())
                    .replacen("file:///", "file://localhost/", 1)
                    .replace('.', "%2E")
            } else {
                remote.path().to_str().unwrap().replace('\\', "/")
            };
            git(
                root,
                &["config", "-f", ".gitmodules", "submodule.child.url", &url],
            );
        }
        source.path().join("config")
    } else {
        service.update_submodules(&mut repo).unwrap();
        root.join(".git/modules/deps/child/config")
    };
    let original = invalid_format(&config);
    let before = contents(root);
    let source_before = contents(remote.path());
    let bad = if local_source { remote.path() } else { &child };
    assert!(
        GitService::open_repository(bad)
            .err()
            .unwrap()
            .is_message(messages::INCONSISTENT_OBJECT_FORMAT.key)
    );
    service.open_fast(&parent).unwrap();
    let error = match operation {
        "open" => service.open(&parent).unwrap_err(),
        "list" => service.submodules(&repo).unwrap_err(),
        "latest" => service
            .update_submodule_to_remote_latest(&mut repo, "child")
            .unwrap_err(),
        _ => service.update_submodules(&mut repo).unwrap_err(),
    };
    assert!(
        error.is_message(messages::INCONSISTENT_OBJECT_FORMAT.key),
        "{error:?}"
    );
    assert_eq!(changes(root, &before), Vec::<PathBuf>::new());
    assert_eq!(
        changes(remote.path(), &source_before),
        Vec::<PathBuf>::new()
    );
    if operation == "open" {
        // 未暂存删除 .gitmodules 时，原生状态仍可按索引中的 gitlink 进入子仓库。
        let modules = root.join(".gitmodules");
        let original = fs::read(&modules).unwrap();
        fs::remove_file(&modules).unwrap();
        assert!(
            service
                .open(&parent)
                .unwrap_err()
                .is_message(messages::INCONSISTENT_OBJECT_FORMAT.key)
        );
        fs::write(modules, original).unwrap();
    }
    fs::write(config, original).unwrap();
    service.update_submodules(&mut repo).unwrap();
    assert_eq!(revision(&child, "HEAD"), pin);
    assert_eq!(fs::read(child.join("file")).unwrap(), b"pin");

    if matches!(operation, "latest" | "recorded") {
        // 已初始化子模块更新时，缺失 pin 的原生 update 也会进入本地传输。
        write_file(remote.path(), "file", "new");
        let new = commit_all(&source, "new").to_string();
        if operation == "recorded" {
            git(
                root,
                &["update-index", "--cacheinfo", "160000", &new, "deps/child"],
            );
            repo.index().unwrap().read(true).unwrap();
        }
        let config = source.path().join("config");
        let original = invalid_format(&config);
        let before = contents(root);
        let update = |repo: &mut Repository| {
            if operation == "latest" {
                service.update_submodule_to_remote_latest(repo, "child")
            } else {
                service.update_submodules(repo)
            }
        };
        let error = update(&mut repo).unwrap_err();
        assert!(
            error.is_message(messages::INCONSISTENT_OBJECT_FORMAT.key),
            "{error:?}"
        );
        assert_eq!(changes(root, &before), Vec::<PathBuf>::new());
        fs::write(config, original).unwrap();
        update(&mut repo).unwrap();
        assert_eq!(revision(&child, "HEAD"), new);
        assert_eq!(fs::read(child.join("file")).unwrap(), b"new");
    }
}
