//! 由 Git CLI 建立两种格式的真实仓库，业务操作经过 GitService，结果由 CLI 独立核验。

use std::fs;
use std::path::Path;

use git2::{Repository, RepositoryState};
use tempfile::TempDir;

use super::test_support::git_test_support::{cli_repo, commit_all, git, write_file};
use super::{BrowseRefKind, GitService};
use crate::types::{
    BranchName, CommitMessage, ConflictResolutionSide, DiffEncodingChoice, GitError, RebaseOutcome,
    ResetMode, TagName,
};

fn revision(root: &Path, name: &str) -> String {
    git(root, &["rev-parse", name]).trim().to_string()
}

fn check(root: &Path, format: &str) {
    assert_eq!(revision(root, "--show-object-format"), format);
    git(root, &["fsck", "--full"]);
}

#[test]
fn sha256_operations_tags_browse_search_and_blame() {
    for format in ["sha1", "sha256"] {
        let (dir, mut repo, service) = cli_repo(format);
        let root = dir.path();
        let path = Path::new("file");
        write_file(root, "file", "first\noriginal\n");
        let old = commit_all(&repo, "old").to_string();
        write_file(root, "file", "first\nupdated\n");
        let new = commit_all(&repo, "new").to_string();
        for (name, message, kind) in [
            ("light", None, "commit"),
            ("annotated", Some("title"), "tag"),
        ] {
            service
                .create_tag(&mut repo, &TagName::new(name), Some(&old), message)
                .unwrap();
            assert_eq!(git(root, &["cat-file", "-t", name]).trim(), kind);
            assert_eq!(revision(root, &format!("{name}^{{commit}}")), old);
            let target = service
                .resolve_browse_target(&repo, name, BrowseRefKind::Tag)
                .unwrap();
            assert_eq!(target.commit_oid, old);
        }
        let text = service
            .browse_file_content(&repo, &old, path, DiffEncodingChoice::Auto)
            .unwrap();
        assert_eq!(text.lines[1], "original");
        assert_eq!(
            service
                .search_code(&repo, &old, "original", false, None, 10)
                .unwrap()
                .len(),
            1
        );
        assert!(
            service
                .search_code(&repo, &new, "original", false, None, 10)
                .unwrap()
                .is_empty()
        );
        write_file(root, "file", "first\nupdated\ndirty\n");
        let view = service
            .blame_file(&repo, path, DiffEncodingChoice::Auto)
            .unwrap();
        let owner = |i: usize| {
            view.hunks[view.line_hunk[i]]
                .commit
                .as_ref()
                .map(|c| &c.oid)
        };
        assert_eq!(owner(0), Some(&old));
        assert_eq!(owner(1), Some(&new));
        assert_eq!(owner(2), None);
        let wrong = if format == "sha256" {
            old[..40].into()
        } else {
            format!("{old}{}", "0".repeat(24))
        };
        assert!(
            service
                .create_tag(&mut repo, &TagName::new("bad"), Some(&wrong), None)
                .is_err()
        );
        assert!(
            service
                .reset_to_commit(&mut repo, &wrong, ResetMode::Hard)
                .is_err()
        );
        assert!(repo.find_reference("refs/tags/bad").is_err());
        assert_eq!(revision(root, "HEAD"), new);
        assert_eq!(
            fs::read(root.join(path)).unwrap(),
            b"first\nupdated\ndirty\n"
        );
        check(root, format);
    }
}

#[test]
fn sha256_operations_reset_revert_and_cherry_pick() {
    for format in ["sha1", "sha256"] {
        let (dir, mut repo, service) = cli_repo(format);
        let root = dir.path();
        write_file(root, "file", "before\n");
        let base = commit_all(&repo, "base").to_string();
        write_file(root, "file", "after\n");
        let change = commit_all(&repo, "change").to_string();
        service.revert_commit(&mut repo, &change).unwrap();
        assert_eq!(revision(root, "HEAD^"), change);
        assert_eq!(
            revision(root, "HEAD^{tree}"),
            revision(root, &format!("{base}^{{tree}}"))
        );
        let revert = revision(root, "HEAD");
        service.cherry_pick_commit(&mut repo, &change).unwrap();
        assert_eq!(revision(root, "HEAD^"), revert);
        assert_eq!(
            revision(root, "HEAD^{tree}"),
            revision(root, &format!("{change}^{{tree}}"))
        );
        service
            .reset_to_commit(&mut repo, &base, ResetMode::Soft)
            .unwrap();
        assert_eq!(revision(root, "HEAD"), base);
        assert_eq!(git(root, &["show", ":file"]), "after\n");
        assert_eq!(fs::read(root.join("file")).unwrap(), b"after\n");
        service
            .reset_to_commit(&mut repo, &base, ResetMode::Mixed)
            .unwrap();
        assert_eq!(git(root, &["show", ":file"]), "before\n");
        assert_eq!(fs::read(root.join("file")).unwrap(), b"after\n");
        service
            .reset_to_commit(&mut repo, &base, ResetMode::Hard)
            .unwrap();
        assert_eq!(fs::read(root.join("file")).unwrap(), b"before\n");
        assert!(git(root, &["status", "--porcelain=v1"]).is_empty());
        assert_eq!(repo.state(), RepositoryState::Clean);
        check(root, format);
    }
}

#[cfg(windows)]
#[test]
fn sha256_operations_checkout_tolerates_only_locked_empty_directories() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    for format in ["sha1", "sha256"] {
        let (dir, mut repo, service) = cli_repo(format);
        write_file(dir.path(), "base", "initial");
        commit_all(&repo, "base");
        service
            .create_branch_from(&mut repo, &BranchName::new("other"), None, true)
            .unwrap();
        write_file(dir.path(), "folder/file", "tracked");
        let other = commit_all(&repo, "other");
        let folder = dir.path().join("folder");
        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&folder)
            .unwrap();
        let file = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(folder.join("file"))
            .unwrap();
        assert!(
            service
                .checkout_branch(&mut repo, &BranchName::new("main"))
                .is_err()
        );
        assert_eq!(repo.head().unwrap().target(), Some(other));
        assert_eq!(fs::read(folder.join("file")).unwrap(), b"tracked");
        drop(file);
        service
            .checkout_branch(&mut repo, &BranchName::new("main"))
            .unwrap();
        assert_eq!(folder.read_dir().unwrap().count(), 0);
        drop(locked);
        check(dir.path(), format);
    }
}

fn submodule_fixture(format: &str, remote: &Path, oid: &str) -> (TempDir, Repository, GitService) {
    submodule_fixture_at(format, remote, oid, "deps/child")
}

fn submodule_fixture_at(
    format: &str,
    remote: &Path,
    oid: &str,
    path: &str,
) -> (TempDir, Repository, GitService) {
    let (dir, repo, service) = cli_repo(format);
    let url = super::test_support::git_test_support::path_url(remote);
    write_file(
        dir.path(),
        ".gitmodules",
        &format!("[submodule \"child\"]\n\tpath = {path}\n\turl = {url}\n\tbranch = main\n"),
    );
    git(dir.path(), &["add", ".gitmodules"]);
    git(
        dir.path(),
        &["update-index", "--add", "--cacheinfo", "160000", oid, path],
    );
    git(dir.path(), &["commit", "-m", "pin"]);
    fs::create_dir_all(dir.path().join(path)).unwrap();
    (dir, repo, service)
}

#[test]
fn sha256_transport_recursive_clone_keeps_relative_gitlinks() {
    use super::test_support::git_test_support::path_url;
    use crate::types::RepoPath;

    for format in ["sha1", "sha256"] {
        let (child, repo, service) = cli_repo(format);
        write_file(child.path(), "file", "child");
        let pin = commit_all(&repo, "child").to_string();
        let (middle, _, _) = submodule_fixture(format, child.path(), &pin);
        let middle_pin = revision(middle.path(), "HEAD");
        let (parent, _, _) = submodule_fixture_at(format, middle.path(), &middle_pin, "deps/mid");
        let dest = TempDir::new().unwrap();
        let url = path_url(parent.path());
        let target = dest.path().join("published");
        service.clone_repo(&url, &RepoPath::new(&target)).unwrap();
        // 再移动一次整个工作树，确保两级 gitfile 与 core.worktree 都不依赖克隆时的绝对路径。
        let moved = dest.path().join("moved");
        fs::rename(&target, &moved).unwrap();
        let mid = moved.join("deps/mid");
        let work = mid.join("deps/child");
        assert_eq!(revision(&mid, "HEAD"), middle_pin);
        assert_eq!(revision(&work, "HEAD"), pin);
        assert_eq!(fs::read_to_string(work.join("file")).unwrap(), "child");
        for dir in [&moved, &mid, &work] {
            // 将 Windows 检出时的 CRLF 和索引中的 LF 按 Git 规则比较。隔离 CLI 不继承系统配置。
            assert_eq!(git(dir, &["-c", "core.autocrlf=true", "status", "--porcelain"]), "");
            check(dir, format);
        }

        #[cfg(windows)]
        {
            // 父仓库能打开，但移动后子模块元数据会超限。发布前应整体拒绝。
            let long = dest.path().join("t".repeat(155 - dest.path().to_string_lossy().chars().count()));
            let err = service.clone_repo(&url, &RepoPath::new(&long)).unwrap_err();
            assert!(err.is_message(crate::types::domain_ui_resources::REPOSITORY_PATH_TOO_LONG.key), "{err}");
            assert!(!long.exists());
        }
    }
}

#[path = "sha256_operations/guards.rs"]
mod guards;

#[test]
fn sha256_operations_submodule_recorded_latest_dirty_and_mismatch() {
    // libgit2 的子模块克隆在错误收尾时可能用相对路径清理。整个用例仅在独立空目录的子进程中执行。
    const CHILD: &str = "KLADO_TEST_SUBMODULE_TEMP_CWD";
    let Some(cwd) = std::env::var_os(CHILD) else {
        let isolated = TempDir::new().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .current_dir(isolated.path()).env(CHILD, isolated.path())
            .args(["--exact", "git::sha256_operations::sha256_operations_submodule_recorded_latest_dirty_and_mismatch", "--nocapture"])
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            fs::read(isolated.path().join("deps/child/sentinel")).unwrap(),
            b"protected"
        );
        return;
    };
    let cwd = Path::new(&cwd);
    assert_eq!(
        cwd.canonicalize().unwrap(),
        std::env::current_dir().unwrap().canonicalize().unwrap()
    );
    assert_eq!(cwd.read_dir().unwrap().count(), 0);
    write_file(cwd, "deps/child/sentinel", "protected");
    for format in ["sha1", "sha256"] {
        let (remote, source, _) = cli_repo(format);
        // 子模块初次检出由新仓库读取用户的 autocrlf 默认值，通过仓库属性固定字节。
        write_file(remote.path(), ".gitattributes", "file -text\n");
        write_file(remote.path(), "file", "recorded\n");
        let old = commit_all(&source, "recorded").to_string();
        write_file(remote.path(), "file", "latest\n");
        let latest = commit_all(&source, "latest").to_string();
        let (dir, mut repo, service) = submodule_fixture(format, remote.path(), &old);
        let child = dir.path().join("deps/child");
        let parent = revision(dir.path(), "HEAD");
        service.update_submodules(&mut repo).unwrap();
        assert_eq!(revision(&child, "HEAD"), old);
        assert_eq!(fs::read(child.join("file")).unwrap(), b"recorded\n");
        service
            .update_submodule_to_remote_latest(&mut repo, "child")
            .unwrap();
        let info = service.submodules(&repo).unwrap().remove(0);
        assert_eq!(info.head_id.as_ref(), Some(&old));
        assert_eq!(info.index_id.as_ref(), Some(&old));
        assert_eq!(info.workdir_id.as_ref(), Some(&latest));
        assert_eq!(fs::read(child.join("file")).unwrap(), b"latest\n");
        write_file(&child, "file", "dirty\n");
        assert!(service.update_submodules(&mut repo).is_err());
        assert!(
            service
                .update_submodule_to_remote_latest(&mut repo, "child")
                .is_err()
        );
        assert_eq!(revision(&child, "HEAD"), latest);
        assert_eq!(fs::read(child.join("file")).unwrap(), b"dirty\n");
        write_file(&child, "file", "latest\n");
        service.update_submodules(&mut repo).unwrap();
        assert_eq!(revision(&child, "HEAD"), old);
        assert_eq!(revision(dir.path(), "HEAD"), parent);
        assert_eq!(revision(dir.path(), ":deps/child"), old);
        check(dir.path(), format);
        check(&child, format);
    }
    for format in ["sha1", "sha256"] {
        let (remote, source, _) = cli_repo(if format == "sha1" { "sha256" } else { "sha1" });
        write_file(remote.path(), "file", "wrong format");
        commit_all(&source, "wrong");
        let pin = "a".repeat(if format == "sha1" { 40 } else { 64 });
        // 同一远端直接调用原生更新作对照，必须拒绝错配。只观察上游可能留下的工作树链接。
        let (raw_dir, raw, _) = submodule_fixture(format, remote.path(), &pin);
        let raw_error = raw
            .find_submodule("child")
            .unwrap()
            .update(true, None)
            .unwrap_err();
        eprintln!(
            "{format} git2::Submodule::update {raw_error:?} gitlink={}",
            raw_dir.path().join("deps/child/.git").exists()
        );
        assert_eq!(revision(raw_dir.path(), ":deps/child"), pin);
        let (valid, valid_source, _) = cli_repo(format);
        write_file(valid.path(), "file", "restored");
        let valid_pin = commit_all(&valid_source, "correct").to_string();
        for url in [
            remote.path().to_path_buf(),
            remote.path().join("missing"),
            valid.path().to_path_buf(),
        ] {
            let (dir, mut repo, service) = submodule_fixture(format, &url, &pin);
            let parent = revision(dir.path(), "HEAD");
            let config = fs::read(repo.path().join("config")).unwrap();
            let index = fs::read(repo.path().join("index")).unwrap();
            let failure = service.update_submodules(&mut repo).unwrap_err();
            if url == remote.path() {
                assert!(
                    failure.is_message("domain.submodule_format_mismatch"),
                    "{failure:?}"
                );
            }
            assert_eq!(fs::read(repo.path().join("config")).unwrap(), config);
            assert_eq!(fs::read(repo.path().join("index")).unwrap(), index);
            assert!(!repo.path().join("modules/deps/child").exists());
            assert_eq!(
                fs::read(cwd.join("deps/child/sentinel")).unwrap(),
                b"protected"
            );
            assert_eq!(revision(dir.path(), "HEAD"), parent);
            assert_eq!(revision(dir.path(), ":deps/child"), pin);
            assert_eq!(dir.path().join("deps/child").read_dir().unwrap().count(), 0);
            check(dir.path(), format);
        }
        let missing = valid.path().join("unavailable");
        let (dir, mut repo, service) = submodule_fixture(format, &missing, &valid_pin);
        assert!(service.update_submodules(&mut repo).is_err());
        let url = super::test_support::git_test_support::path_url(valid.path());
        git(
            dir.path(),
            &[
                "config",
                "--file",
                ".gitmodules",
                "submodule.child.url",
                &url,
            ],
        );
        service.update_submodules(&mut repo).unwrap();
        let work = dir.path().join("deps/child");
        assert_eq!(revision(&work, "HEAD"), valid_pin);
        assert_eq!(fs::read(work.join("file")).unwrap(), b"restored");
        check(&work, format);

        // 父仓库配置被占用时，不留下缺文件的子模块，也不可清理其它进程的锁。
        let (locked, mut parent, service) = submodule_fixture(format, valid.path(), &valid_pin);
        let lock = parent.path().join("config.lock");
        fs::write(&lock, b"held").unwrap();
        assert!(service.update_submodules(&mut parent).is_err());
        assert_eq!(fs::read(&lock).unwrap(), b"held");
        assert_eq!(
            locked.path().join("deps/child").read_dir().unwrap().count(),
            0
        );
        assert!(!parent.path().join("modules/deps/child").exists());
        fs::remove_file(lock).unwrap();
        service.update_submodules(&mut parent).unwrap();
        assert_eq!(
            revision(&locked.path().join("deps/child"), "HEAD"),
            valid_pin
        );

        let (existing, mut parent, service) = submodule_fixture(format, valid.path(), &valid_pin);
        let work = existing.path().join("deps/child");
        let other = if format == "sha1" { "sha256" } else { "sha1" };
        super::test_support::git_test_support::cli_init(&work, other);
        write_file(&work, "file", "existing");
        git(&work, &["add", "file"]);
        git(&work, &["commit", "-m", "existing"]);
        let child_head = revision(&work, "HEAD");
        let parent_config = fs::read(parent.path().join("config")).unwrap();
        let child_config = fs::read(work.join(".git/config")).unwrap();
        assert!(service.update_submodules(&mut parent).is_err());
        assert!(
            service
                .update_submodule_to_remote_latest(&mut parent, "child")
                .is_err()
        );
        assert_eq!(
            fs::read(parent.path().join("config")).unwrap(),
            parent_config
        );
        assert_eq!(fs::read(work.join(".git/config")).unwrap(), child_config);
        assert_eq!(revision(&work, "HEAD"), child_head);
        assert_eq!(fs::read(work.join("file")).unwrap(), b"existing");
        check(&work, other);
    }
}

fn diverged(format: &str) -> (TempDir, Repository, GitService, String, String) {
    let (dir, mut repo, service) = cli_repo(format);
    write_file(dir.path(), "file", "base\n");
    commit_all(&repo, "base");
    service
        .create_branch_from(&mut repo, &BranchName::new("feature"), None, true)
        .unwrap();
    write_file(dir.path(), "file", "feature\n");
    let feature = commit_all(&repo, "feature").to_string();
    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    write_file(dir.path(), "file", "main\n");
    let main = commit_all(&repo, "main").to_string();
    (dir, repo, service, main, feature)
}

#[test]
fn sha256_operations_merge_conflict_abort_and_finish() {
    for format in ["sha1", "sha256"] {
        let (dir, mut repo, service, main, feature) = diverged(format);
        let root = dir.path();
        for abort in [true, false] {
            let error = service
                .merge_branch(&mut repo, &BranchName::new("feature"))
                .unwrap_err();
            assert!(
                matches!(error, GitError::Conflicts(ref paths) if paths == &["file"]),
                "{error:?}"
            );
            assert_eq!(repo.state(), RepositoryState::Merge);
            assert_eq!(revision(root, "MERGE_HEAD"), feature);
            for (stage, name) in [(1, "main^"), (2, "main"), (3, "feature")] {
                assert_eq!(
                    revision(root, &format!(":{stage}:file")),
                    revision(root, &format!("{name}:file"))
                );
            }
            assert!(
                service
                    .finish_merge(&mut repo, &CommitMessage::new("unresolved"))
                    .is_err()
            );
            if abort {
                service.abort_merge(&mut repo).unwrap();
                assert_eq!(revision(root, "HEAD"), main);
                assert_eq!(fs::read(root.join("file")).unwrap(), b"main\n");
            } else {
                service
                    .resolve_conflict_with_side(
                        &mut repo,
                        Path::new("file"),
                        ConflictResolutionSide::Theirs,
                    )
                    .unwrap();
                service
                    .finish_merge(&mut repo, &CommitMessage::new("merged"))
                    .unwrap();
                assert_eq!(revision(root, "HEAD^1"), main);
                assert_eq!(revision(root, "HEAD^2"), feature);
                assert_eq!(fs::read(root.join("file")).unwrap(), b"feature\n");
            }
            assert_eq!(repo.state(), RepositoryState::Clean);
            assert!(git(root, &["status", "--porcelain=v1"]).is_empty());
        }
        check(root, format);
    }
}

#[test]
fn sha256_operations_rebase_reopens_conflicts_to_abort_skip_and_continue() {
    for format in ["sha1", "sha256"] {
        for action in ["abort", "skip", "continue"] {
            let (dir, mut repo, service, main, feature) = diverged(format);
            let root = dir.path();
            let outcome = service
                .rebase_branch(&mut repo, &BranchName::new("feature"))
                .unwrap();
            assert!(matches!(
                outcome,
                RebaseOutcome::Conflicts {
                    current: 1,
                    total: 1,
                    ..
                }
            ));
            assert!(repo.index().unwrap().has_conflicts());
            drop(repo);
            let mut repo = GitService::open_repository(root).unwrap();
            let expected = match action {
                "abort" => {
                    service.rebase_abort(&mut repo).unwrap();
                    assert_eq!(revision(root, "HEAD"), main);
                    "main\n"
                }
                "skip" => {
                    assert!(matches!(
                        service.rebase_skip(&mut repo).unwrap(),
                        RebaseOutcome::Completed(_)
                    ));
                    assert_eq!(revision(root, "HEAD"), feature);
                    "feature\n"
                }
                _ => {
                    assert!(service.rebase_continue(&mut repo).is_err());
                    write_file(root, "file", "resolved\n");
                    service.stage_path(&mut repo, Path::new("file")).unwrap();
                    assert!(matches!(
                        service.rebase_continue(&mut repo).unwrap(),
                        RebaseOutcome::Completed(_)
                    ));
                    assert_eq!(revision(root, "HEAD^"), feature);
                    "resolved\n"
                }
            };
            assert_eq!(repo.state(), RepositoryState::Clean);
            assert_eq!(service.current_branch(&repo).as_deref(), Some("main"));
            assert_eq!(fs::read_to_string(root.join("file")).unwrap(), expected);
            assert!(git(root, &["status", "--porcelain=v1"]).is_empty());
            check(root, format);
        }
    }
}

#[test]
fn sha256_operations_stash_apply_pop_and_conflicting_pop_preserve_content() {
    for format in ["sha1", "sha256"] {
        let (dir, mut repo, service) = cli_repo(format);
        let root = dir.path();
        write_file(root, "file", "base\n");
        let base = commit_all(&repo, "base").to_string();
        write_file(root, "file", "saved\n");
        write_file(root, "extra", "new\n");
        let saved = service.save_stash(&mut repo, "work", true, false).unwrap();
        let id = &saved.stashes[0].oid;
        assert_eq!(revision(root, "refs/stash"), *id);
        assert_eq!(revision(root, "refs/stash^"), base);
        assert_eq!(service.stash_files(&repo, id).unwrap().len(), 2);
        assert!(!root.join("extra").exists());
        service.apply_stash(&mut repo, 0).unwrap();
        assert_eq!(fs::read(root.join("extra")).unwrap(), b"new\n");
        assert_eq!(fs::read(root.join("file")).unwrap(), b"saved\n");
        assert_eq!(revision(root, "refs/stash"), *id);
        fs::remove_file(root.join("extra")).unwrap();
        service
            .reset_to_commit(&mut repo, &base, ResetMode::Hard)
            .unwrap();
        service.pop_stash(&mut repo, 0).unwrap();
        assert!(service.stashes(&mut repo).unwrap().is_empty());
        assert_eq!(fs::read(root.join("file")).unwrap(), b"saved\n");
        let second = service.save_stash(&mut repo, "again", true, false).unwrap();
        write_file(root, "file", "other\n");
        let head = commit_all(&repo, "different");
        let conflict = service.pop_stash(&mut repo, 0).unwrap();
        assert_eq!(conflict.conflicts, ["file"]);
        assert_eq!(revision(root, "refs/stash"), second.stashes[0].oid);
        assert_eq!(git(root, &["show", "refs/stash:file"]), "saved\n");
        assert_eq!(repo.head().unwrap().target(), Some(head));
        check(root, format);
    }
}
