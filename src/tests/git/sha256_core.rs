use std::fs;
use std::path::Path;

use git2::Repository;
use tempfile::TempDir;

#[cfg(windows)]
use super::test_support::git_test_support::windows_path_length;
use super::test_support::git_test_support::{cli_init, git, git_command, service, write_file};
use super::{DirectoryTarget, GitService};
use crate::types::{
    ChangeState, CommitMessage, DiffEncodingChoice, DiffLineKind, DiffScope, HistoryScope, RepoPath,
};

const FORMATS: [(&str, usize); 2] = [("sha1", 40), ("sha256", 64)];

#[test]
fn sha256_core_vendored_libgit2_version_and_protocols() {
    let version = git2::Version::get();
    eprintln!("{version:?}");
    assert_eq!(version.crate_version(), "0.21.0");
    assert_eq!(version.libgit2_version(), (1, 9, 8));
    assert!(version.vendored() && version.threads() && version.https() && version.ssh());
    #[cfg(windows)]
    {
        assert_eq!(libgit2_sys::GIT_OID_MAX_HEXSIZE, 64);
        assert_eq!(std::mem::size_of::<libgit2_sys::git_oid>(), 33);
        assert_eq!(std::mem::size_of::<git2::Oid>(), 33);
    }
}

fn cli_commit(root: &Path, body: &str) -> String {
    write_file(root, "src/file", body);
    git(root, &["add", "--", "src/file"]);
    git(root, &["commit", "-m", "CLI"]);
    git(root, &["rev-parse", "HEAD"]).trim().into()
}

#[test]
fn sha256_core_cli_repositories_empty_and_populated() {
    let service = service();
    let mut failures = Vec::new();
    for (format, width) in FORMATS {
        for populated in [false, true] {
            let dir = TempDir::new().unwrap();
            let root = dir.path();
            cli_init(root, format);
            let oid = populated.then(|| cli_commit(root, "CLI content\n"));
            assert_eq!(
                git(root, &["rev-parse", "--show-object-format"]).trim(),
                format
            );
            let head = fs::read_to_string(root.join(".git/HEAD")).unwrap();
            assert_eq!(head.trim(), "ref: refs/heads/main");
            let config = fs::read(root.join(".git/config")).unwrap();
            let path = RepoPath::new(root);
            let target = GitService::inspect_directory(root);
            let fast = service.open_fast(&path);
            let full = service.open(&path);
            eprintln!(
                "{format} path={} HEAD={} oid={oid:?} inspect={target:?} fast={fast:?} full={full:?}",
                root.display(),
                head.trim()
            );
            assert_eq!(fs::read(root.join(".git/config")).unwrap(), config);
            assert_eq!(fs::read_to_string(root.join(".git/HEAD")).unwrap(), head);
            let (Ok(DirectoryTarget::Repository(found)), Ok(fast), Ok(full)) = (target, fast, full)
            else {
                failures.push((format, populated));
                continue;
            };
            for actual in [&found, &fast.path, &full.path] {
                assert_eq!(actual.canonicalize().unwrap(), root.canonicalize().unwrap());
            }
            assert_eq!(fast.head.as_deref(), populated.then_some("main"));
            assert_eq!(full.head, fast.head);
            assert_eq!(full.branches, fast.branches);
            assert_eq!(full.branches.len(), usize::from(populated));
            assert!(full.changes.is_empty());
            let repo = Repository::open(root).unwrap();
            let history = service
                .commit_history(&repo, HistoryScope::CurrentBranch, 0, 10)
                .unwrap();
            assert_eq!(history.len(), usize::from(populated));
            if let Some(oid) = oid {
                assert_eq!(oid.len(), width);
                assert_eq!(history[0].oid, oid);
                assert_eq!(history[0].short_oid, oid[..8]);
                assert_eq!(full.branches[0].name, "main");
                assert!(full.branches[0].is_head);
            }
            git(root, &["fsck", "--full"]);
        }
    }
    assert!(failures.is_empty(), "无法打开 {failures:?}");
}

#[test]
fn sha256_core_service_stage_diff_commit_history_and_cli_round_trip() {
    for (format, width) in FORMATS {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        cli_init(root, format);
        let path = Path::new("src/file");
        let service = service();
        let mut repo = Repository::open(root).unwrap();
        let mut ids = Vec::new();
        for (i, body) in ["first\n", "second\n"].into_iter().enumerate() {
            write_file(root, "src/file", body);
            assert!(
                service
                    .open_fast(&RepoPath::new(root))
                    .unwrap()
                    .changes
                    .is_empty()
            );
            let changes = service.open(&RepoPath::new(root)).unwrap().changes;
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0].path, "src/file");
            assert_eq!(
                changes[0].unstaged,
                Some(if i == 0 {
                    ChangeState::Untracked
                } else {
                    ChangeState::Modified
                })
            );
            assert_eq!(changes[0].staged, None);
            let staged = if i == 0 {
                ChangeState::Added
            } else {
                ChangeState::Modified
            };
            for scope in [DiffScope::Unstaged, DiffScope::Staged] {
                if scope == DiffScope::Staged {
                    let snapshot = service.stage_path(&mut repo, path).unwrap();
                    assert_eq!(snapshot.changes[0].staged.as_ref(), Some(&staged));
                    assert_eq!(snapshot.changes[0].unstaged, None);
                    let blob = git(root, &["hash-object", "src/file"]);
                    assert_eq!(blob.trim().len(), width);
                    assert_eq!(
                        git(root, &["ls-files", "--stage"]),
                        format!("100644 {} 0\tsrc/file\n", blob.trim())
                    );
                    assert_eq!(git(root, &["show", ":src/file"]), body);
                }
                let diff = service
                    .diff_for_path(&repo, path, scope, false, DiffEncodingChoice::Auto)
                    .unwrap();
                assert!(
                    diff.lines
                        .iter()
                        .any(|line| line.kind == DiffLineKind::Added
                            && line.content.contains(body.trim())),
                    "{diff:?}"
                );
            }
            service.unstage_path(&mut repo, path).unwrap();
            assert_eq!(service.status(&repo).unwrap(), changes);
            service.stage_path(&mut repo, path).unwrap();
            let after = service
                .commit(&mut repo, &CommitMessage::new(body))
                .unwrap();
            assert!(after.changes.is_empty());
            assert_eq!(after.head.as_deref(), Some("main"));
            assert_eq!(
                git(root, &["rev-parse", "--show-object-format"]).trim(),
                format
            );
            let oid = git(root, &["rev-parse", "HEAD"]).trim().to_string();
            assert_eq!(oid.len(), width);
            assert_eq!(git(root, &["cat-file", "-p", "HEAD:src/file"]), body);
            assert_eq!(git(root, &["status", "--porcelain=v1"]), "");
            let raw = git(root, &["cat-file", "-p", "HEAD"]);
            let parents: Vec<_> = raw
                .lines()
                .filter_map(|s| s.strip_prefix("parent "))
                .collect();
            assert_eq!(parents, ids.last().into_iter().collect::<Vec<&String>>());
            let files = service.commit_files(&repo, &oid).unwrap();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].status, staged);
            assert_eq!(files[0].path, "src/file");
            let diff = service
                .commit_file_diff(&repo, &oid, path, false, DiffEncodingChoice::Auto)
                .unwrap();
            assert!(
                diff.lines
                    .iter()
                    .any(|line| line.kind == DiffLineKind::Added
                        && line.content.contains(body.trim()))
            );
            ids.push(oid);
        }
        drop(repo);
        ids.push(cli_commit(root, "third\n"));
        let repo = Repository::open(root).unwrap();
        assert_eq!(
            service.open(&RepoPath::new(root)).unwrap().head.as_deref(),
            Some("main")
        );
        for scope in [HistoryScope::CurrentBranch, HistoryScope::AllRefs] {
            let history = service.commit_history(&repo, scope, 0, 10).unwrap();
            assert_eq!(history.len(), ids.len());
            for (i, entry) in history.iter().rev().enumerate() {
                assert_eq!(entry.oid, ids[i]);
                assert_eq!(entry.parents, ids[i.saturating_sub(1)..i]);
                assert_eq!(entry.short_oid, ids[i][..8]);
            }
        }
        git(root, &["fsck", "--full"]);
    }
}

#[test]
fn sha256_core_staged_and_unstaged_diff_use_their_own_blobs() {
    let service = service();
    for (format, _) in FORMATS {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        cli_init(root, format);
        let original = cli_commit(root, "original\n");
        let mut repo = Repository::open(root).unwrap();
        let path = Path::new("src/file");
        write_file(root, "src/file", "pending\n");
        service.stage_path(&mut repo, path).unwrap();
        write_file(root, "src/file", "working\n");
        let snapshot = service.snapshot(&mut repo).unwrap();
        let changes = &snapshot.changes;
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].staged, Some(ChangeState::Modified));
        assert_eq!(changes[0].unstaged, Some(ChangeState::Modified));
        assert_eq!(git(root, &["status", "--porcelain=v1"]), "MM src/file\n");
        for (scope, removed, added) in [
            (DiffScope::Staged, "original", "pending"),
            (DiffScope::Unstaged, "pending", "working"),
        ] {
            let diff = service
                .diff_for_path(&repo, path, scope, false, DiffEncodingChoice::Auto)
                .unwrap();
            let line = |kind| {
                diff.lines
                    .iter()
                    .find(|line| line.kind == kind)
                    .unwrap()
                    .content
                    .trim()
            };
            assert_eq!(line(DiffLineKind::Removed), removed);
            assert_eq!(line(DiffLineKind::Added), added);
        }
        // 在 Windows 实际经过 git_checkout_index，确认新 ABI 下仍按索引恢复工作区。
        let restored = service.discard_unstaged_path(&mut repo, path).unwrap();
        assert_eq!(restored.changes[0].unstaged, None);
        assert_eq!(restored.changes[0].staged, Some(ChangeState::Modified));
        assert_eq!(fs::read(root.join(path)).unwrap(), b"pending\n");
        assert_eq!(git(root, &["show", ":src/file"]), "pending\n");
        assert_eq!(git(root, &["rev-parse", "HEAD"]).trim(), original);
        git(root, &["fsck", "--full"]);
    }
}

#[test]
fn sha256_core_full_ids_prefixes_and_zero_follow_the_repository() {
    use super::object_id::{full_oid, hex_len, zero_oid};
    use crate::types::GitError;
    let service = service();
    for (format, width) in FORMATS {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        cli_init(root, format);
        let oid = cli_commit(root, "object\n");
        let blob = git(root, &["rev-parse", "HEAD:src/file"]);
        for packed in [false, true] {
            if packed {
                git(root, &["repack", "-ad"]);
                git(root, &["pack-refs", "--all"]);
            }
            let repo = Repository::open(root).unwrap();
            let actual = repo.object_format();
            assert_eq!(actual.str(), format);
            assert_eq!(hex_len(actual), width);
            let zero = zero_oid(actual);
            assert_eq!(zero.object_format(), actual);
            assert_eq!(zero.as_bytes(), vec![0; width / 2]);
            assert!(zero.is_zero());
            assert_eq!(full_oid(actual, &"0".repeat(width)).unwrap(), zero);
            assert!(service.commit_files(&repo, &zero.to_string()).is_err());
            assert!(service.commit_files(&repo, blob.trim()).is_err());
            let id = full_oid(actual, &oid.to_uppercase()).unwrap();
            assert_eq!(id.object_format(), actual);
            assert_eq!(id.as_bytes().len(), width / 2);
            assert_eq!(id.to_string(), oid);
            assert_eq!(repo.head().unwrap().target(), Some(id));
            for size in [7, 8, width - 1] {
                let prefix = &oid[..size];
                assert_eq!(service.resolve_commit_prefix(&repo, prefix).unwrap(), id);
                assert!(service.commit_files(&repo, prefix).is_err());
            }
            assert!(
                matches!(service.resolve_commit_prefix(&repo, &oid[..3]), Err(GitError::Git(error)) if error.code() == git2::ErrorCode::Ambiguous)
            );
            assert!(
                matches!(service.resolve_commit_prefix(&repo, &"f".repeat(width-1)), Err(GitError::Git(error)) if error.code() == git2::ErrorCode::NotFound)
            );
            let foreign = if width == 64 {
                oid[..40].to_string()
            } else {
                format!("{oid}{}", "0".repeat(24))
            };
            assert!(service.resolve_commit_prefix(&repo, &foreign).is_err());
            for bad in [
                foreign,
                String::new(),
                "g".repeat(width),
                "〇".repeat(width / 3),
                format!("{oid}0"),
                format!(" {oid}"),
            ] {
                assert!(full_oid(actual, &bad).is_err());
                assert!(
                    service
                        .commit_files(&repo, &bad)
                        .unwrap_err()
                        .is_message(crate::types::domain_ui_resources::INVALID_COMMIT_ID.key)
                );
            }
            assert_eq!(
                service.commit_files(&repo, &oid.to_uppercase()).unwrap()[0].path,
                "src/file"
            );
            assert_eq!(git(root, &["rev-parse", "HEAD"]).trim(), oid);
            git(root, &["fsck", "--full"]);
        }
    }
}

#[test]
fn sha256_core_corrupt_head_never_becomes_an_initial_commit() {
    for (format, width) in FORMATS {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        cli_init(root, format);
        let oid = cli_commit(root, "original\n");
        let branch = root.join(".git/refs/heads/main");
        let path = Path::new("src/file");
        write_file(root, "src/file", "staged\n");
        git(root, &["add", "--", "src/file"]);
        let index = fs::read(root.join(".git/index")).unwrap();
        let service = service();
        let repo_path = RepoPath::new(root);
        for bad in [
            "1".repeat(width),
            "0".repeat(width),
            "2".repeat(104 - width),
            "invalid".into(),
        ] {
            fs::write(&branch, format!("{bad}\n")).unwrap();
            let mut repo = Repository::open(root).unwrap();
            assert!(
                GitService::inspect_directory(root).is_err(),
                "{format} {bad}"
            );
            assert!(service.open_fast(&repo_path).is_err());
            assert!(service.open(&repo_path).is_err());
            assert!(service.head_commit_message(&repo).is_err());
            assert!(
                service
                    .commit_history(&repo, HistoryScope::CurrentBranch, 0, 10)
                    .is_err()
            );
            assert!(
                service
                    .diff_for_path(
                        &repo,
                        path,
                        DiffScope::Staged,
                        false,
                        DiffEncodingChoice::Auto
                    )
                    .is_err()
            );
            assert!(service.stage_path(&mut repo, path).is_err());
            assert!(service.unstage_path(&mut repo, path).is_err());
            assert!(service.discard_unstaged_path(&mut repo, path).is_err());
            assert!(service.discard_all_path(&mut repo, path).is_err());
            assert!(
                service
                    .commit(&mut repo, &CommitMessage::new("unexpected"))
                    .is_err()
            );
            assert_eq!(fs::read_to_string(&branch).unwrap(), format!("{bad}\n"));
            assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
            assert_eq!(fs::read(root.join(path)).unwrap(), b"staged\n");
        }
        fs::write(&branch, format!("{oid}\n")).unwrap();
        fs::write(root.join(".git/HEAD"), "ref: refs/tags/missing\n").unwrap();
        assert!(GitService::inspect_directory(root).is_err());
        assert!(service.open_fast(&repo_path).is_err());
        let mut repo = Repository::open(root).unwrap();
        assert!(
            service
                .commit(&mut repo, &CommitMessage::new("unexpected"))
                .is_err()
        );
        assert!(!root.join(".git/refs/tags/missing").exists());
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        assert_eq!(git(root, &["rev-parse", "HEAD"]).trim(), oid);
        git(root, &["fsck", "--full"]);
    }
}

// 比对整个自建样本，包含工作区、HEAD、所有引用、日志、索引、配置和对象文件。
fn repository_files(root: &Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut files = std::collections::BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            } else {
                files.insert(
                    entry.path().strip_prefix(root).unwrap().to_owned(),
                    fs::read(entry.path()).unwrap(),
                );
            }
        }
    }
    files
}

fn assert_invalid_repository_is_read_only(root: &Path, repo: &mut Repository) {
    let service = service();
    let path = RepoPath::new(root);
    let file = Path::new("src/file");
    let before = repository_files(root);
    assert!(GitService::inspect_directory(root).is_err());
    assert!(GitService::inspect_directory(&root.join("src")).is_err());
    assert!(service.open_fast(&path).is_err());
    assert!(service.open(&path).is_err());
    assert!(service.fast_snapshot(repo).is_err());
    assert!(service.snapshot(repo).is_err());
    assert_eq!(repository_files(root), before);
    assert!(service.stage_path(repo, file).is_err());
    assert_eq!(repository_files(root), before);
    assert!(service.unstage_path(repo, file).is_err());
    assert_eq!(repository_files(root), before);
    assert!(service.discard_unstaged_path(repo, file).is_err());
    assert_eq!(repository_files(root), before);
    assert!(service.discard_all_path(repo, file).is_err());
    assert_eq!(repository_files(root), before);
    assert!(
        service
            .commit(repo, &CommitMessage::new("blocked"))
            .is_err()
    );
    assert_eq!(repository_files(root), before);
    assert!(
        service
            .amend_commit(repo, Some(&CommitMessage::new("blocked")))
            .is_err()
    );
    assert_eq!(repository_files(root), before);
}

#[test]
fn sha256_core_open_worktree_rejects_a_tag_head_before_loading() {
    use crate::types::domain_ui_resources as messages;
    let mut failures = Vec::new();
    for (format, _) in FORMATS {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("work");
        let original = super::test_support::cli::tag_head(&root, format);
        let before = repository_files(&root);
        let result = GitService::open_worktree(&root).map(|_| ());
        if !matches!(&result, Err(error) if error.is_message(messages::INVALID_HEAD_REFERENCE.key)) {
            failures.push((format, result));
        }
        assert_eq!(repository_files(&root), before);
        git(&root, &["update-ref", "--no-deref", "HEAD", &original]);
        let detached = GitService::open_worktree(&root).unwrap();
        assert!(detached.head_detached().unwrap());
        assert_eq!(detached.head().unwrap().target().unwrap().to_string(), original);
        drop(detached);
        git(&root, &["symbolic-ref", "HEAD", "refs/heads/unborn"]);
        let unborn = GitService::open_worktree(&root).unwrap();
        assert_eq!(unborn.head().err().unwrap().code(), git2::ErrorCode::UnbornBranch);
        assert_eq!(git(&root, &["rev-parse", "refs/tags/frozen"]).trim(), original);
        git(&root, &["fsck", "--full"]);
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn sha256_core_existing_tag_or_remote_is_not_a_branch_head() {
    let service = service();
    let mut rejected = Vec::new();
    for (format, _) in FORMATS {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        cli_init(root, format);
        let original = cli_commit(root, "original\n");
        git(root, &["tag", "frozen"]);
        write_file(root, "src/file", "index\n");
        git(root, &["add", "--", "src/file"]);
        write_file(root, "src/file", "worktree\n");
        let mut repo = Repository::open(root).unwrap();
        git(root, &["symbolic-ref", "HEAD", "refs/tags/frozen"]);
        let fsck = git_command(root).args(["fsck", "--full"]).output().unwrap();
        assert_eq!(fsck.status.code(), Some(8), "{fsck:?}");
        let before = repository_files(root);
        let result = service.commit(&mut repo, &CommitMessage::new("blocked"));
        let tag = git(root, &["rev-parse", "refs/tags/frozen"]);
        let branch = git(root, &["rev-parse", "refs/heads/main"]);
        eprintln!(
            "{format} commit={result:?} original={original} tag={} main={}",
            tag.trim(),
            branch.trim()
        );
        rejected.push((
            result.is_err_and(|error| {
                error.is_message(crate::types::domain_ui_resources::INVALID_HEAD_REFERENCE.key)
            }),
            tag.trim() == original,
            branch.trim() == original,
            repository_files(root) == before,
        ));
    }
    assert_eq!(rejected, [(true, true, true, true); 2]);
    for (format, _) in FORMATS {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        cli_init(root, format);
        let original = cli_commit(root, "original\n");
        git(root, &["tag", "frozen"]);
        git(root, &["update-ref", "refs/remotes/origin/main", &original]);
        git(
            root,
            &["symbolic-ref", "refs/heads/alias", "refs/tags/frozen"],
        );
        write_file(root, "src/file", "index\n");
        git(root, &["add", "--", "src/file"]);
        write_file(root, "src/file", "worktree\n");
        for target in [
            "refs/tags/frozen",
            "refs/remotes/origin/main",
            "refs/heads/alias",
        ] {
            git(root, &["symbolic-ref", "HEAD", target]);
            let mut repo = Repository::open(root).unwrap();
            assert_invalid_repository_is_read_only(root, &mut repo);
        }
        git(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        assert_eq!(git(root, &["rev-parse", "HEAD"]).trim(), original);
        assert_eq!(
            git(root, &["rev-parse", "refs/tags/frozen"]).trim(),
            original
        );
        // 直接指向提交的游离 HEAD 可提交，不应修改任一分支或标签。
        git(root, &["update-ref", "--no-deref", "HEAD", &original]);
        let mut detached = Repository::open(root).unwrap();
        assert!(detached.head_detached().unwrap());
        service
            .commit(&mut detached, &CommitMessage::new("detached"))
            .unwrap();
        assert_eq!(git(root, &["rev-parse", "HEAD^"]).trim(), original);
        assert_eq!(
            git(root, &["rev-parse", "refs/heads/main"]).trim(),
            original
        );
        assert_eq!(
            git(root, &["rev-parse", "refs/tags/frozen"]).trim(),
            original
        );
        git(root, &["fsck", "--full"]);
    }
}

#[test]
fn sha256_core_conflicting_local_format_rejects_writes_and_allows_retry() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    cli_init(root, "sha256");
    let service = service();
    let config = root.join(".git/config");
    let valid = fs::read(&config).unwrap();
    let mut existing = Repository::open(root).unwrap();
    write_file(root, "src/file", "content\n");
    git(
        root,
        &["config", "--local", "core.repositoryformatversion", "0"],
    );
    for args in [["rev-parse", "--show-object-format"], ["fsck", "--full"]] {
        let cli = git_command(root).args(args).output().unwrap();
        assert_eq!(cli.status.code(), Some(128), "{cli:?}");
    }
    let before = repository_files(root);
    let mut invalid = Repository::open(root).unwrap();
    let path = Path::new("src/file");
    let result = service.stage_path(&mut invalid, path);
    eprintln!(
        "version=0 extensions.objectFormat=sha256 actual={} stage={result:?} index={:?} files={:?}",
        invalid.object_format(),
        fs::metadata(root.join(".git/index")).map(|index| index.len()),
        repository_files(root).keys()
    );
    let error = result.unwrap_err();
    assert!(error.is_message(crate::types::domain_ui_resources::INCONSISTENT_OBJECT_FORMAT.key));
    for language in [
        crate::language::Language::ZhCn,
        crate::language::Language::En,
    ] {
        let message = error.display_in(language);
        assert!(message.contains("core.repositoryformatversion"));
        assert!(message.contains("extensions.objectformat"));
    }
    assert_eq!(repository_files(root), before);
    assert_invalid_repository_is_read_only(root, &mut invalid);
    assert_invalid_repository_is_read_only(root, &mut existing);
    assert!(!root.join(".git/index").exists());
    // 仅恢复本测试注入故障之前的样本配置。损坏时打开的句柄仍然不能用于写入。
    fs::write(&config, &valid).unwrap();
    let repaired = repository_files(root);
    assert!(service.stage_path(&mut invalid, path).is_err());
    assert_eq!(repository_files(root), repaired);
    let mut reopened = Repository::open(root).unwrap();
    service.open(&RepoPath::new(root)).unwrap();
    service.stage_path(&mut reopened, path).unwrap();
    service
        .commit(&mut reopened, &CommitMessage::new("retry"))
        .unwrap();
    assert_eq!(git(root, &["rev-parse", "HEAD"]).trim().len(), 64);
    assert_eq!(git(root, &["show", "HEAD:src/file"]), "content\n");
    git(root, &["fsck", "--full"]);
}

#[test]
fn sha256_core_sha1_rejects_included_sha256_handle() {
    check_included_format_conflict("sha1", "sha256", 40);
}

#[test]
fn sha256_core_sha256_rejects_included_sha1_handle() {
    check_included_format_conflict("sha256", "sha1", 64);
}

fn check_included_format_conflict(format: &str, other: &str, width: usize) {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    cli_init(root, format);
    git(
        root,
        &["config", "--local", "core.repositoryformatversion", "1"],
    );
    write_file(root, "src/file", "content\n");
    let path = Path::new("src/file");
    let service = service();
    let mut original = Repository::open(root).unwrap();
    assert_eq!(original.object_format().str(), format);
    let partial = root.join(".git/partial");
    fs::write(&partial, format!("[extensions]\nobjectformat={other}\n")).unwrap();
    git(root, &["config", "--local", "include.path", "partial"]);
    let config = fs::read(root.join(".git/config")).unwrap();
    assert_eq!(
        git(root, &["rev-parse", "--show-object-format"]).trim(),
        format
    );
    assert_eq!(
        git(
            root,
            &["config", "--includes", "--get", "extensions.objectformat"]
        )
        .trim(),
        other
    );
    git(root, &["fsck", "--full"]);
    let before = repository_files(root);
    let mut wrong = Repository::open(root).unwrap();
    assert_eq!(wrong.object_format().str(), other);
    let result = service.stage_path(&mut wrong, path);
    let fsck = git_command(root).args(["fsck", "--full"]).output().unwrap();
    eprintln!(
        "main={format} included={other} libgit2={} stage={result:?} index={:?} files={:?} fsck={} {}",
        wrong.object_format(),
        fs::metadata(root.join(".git/index")).map(|index| index.len()),
        repository_files(root).keys(),
        fsck.status,
        String::from_utf8_lossy(&fsck.stderr),
    );
    assert!(
        result
            .unwrap_err()
            .is_message(crate::types::domain_ui_resources::INCONSISTENT_OBJECT_FORMAT.key)
    );
    assert!(fsck.status.success());
    assert!(!root.join(".git/index").exists());
    assert_eq!(repository_files(root), before);
    assert_invalid_repository_is_read_only(root, &mut wrong);
    assert_invalid_repository_is_read_only(root, &mut original);

    // 只替换样本的包含文件，保留主配置和 include.path，确认正常包含仍实际生效。
    let ordinary = "[user]\nname=Included User\n[core]\nfilemode\n";
    fs::write(&partial, ordinary).unwrap();
    let repaired = repository_files(root);
    assert!(service.stage_path(&mut wrong, path).is_err());
    assert_eq!(repository_files(root), repaired);
    GitService::inspect_directory(root).unwrap();
    service.open_fast(&RepoPath::new(root)).unwrap();
    service.open(&RepoPath::new(root)).unwrap();
    let mut reopened = Repository::open(root).unwrap();
    assert_eq!(reopened.object_format().str(), format);
    service.stage_path(&mut reopened, path).unwrap();
    assert_eq!(git(root, &["rev-parse", ":src/file"]).trim().len(), width);
    service
        .commit(&mut reopened, &CommitMessage::new("retry"))
        .unwrap();
    assert_eq!(git(root, &["rev-parse", "HEAD"]).trim().len(), width);
    assert_eq!(
        git(root, &["show", "-s", "--format=%an", "HEAD"]).trim(),
        "Included User"
    );
    assert_eq!(git(root, &["show", "HEAD:src/file"]), "content\n");
    assert_eq!(fs::read(root.join(".git/config")).unwrap(), config);
    assert_eq!(fs::read_to_string(&partial).unwrap(), ordinary);
    git(root, &["fsck", "--full"]);
}

#[test]
fn sha256_core_nested_include_cannot_mask_invalid_main_declarations() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    cli_init(root, "sha256");
    let head = cli_commit(root, "base\n");
    write_file(root, "src/file", "staged\n");
    git(root, &["add", "--", "src/file"]);
    write_file(root, "src/file", "worktree\n");
    let config = root.join(".git/config");
    let original = fs::read_to_string(&config).unwrap();
    write_file(root, ".git/partial", "[include]\npath=inner\n");
    write_file(
        root,
        ".git/inner",
        "[core]\nrepositoryformatversion=1\n[extensions]\nobjectformat=sha256\n",
    );
    // 嵌套包含使 libgit2 仍读到有效的 SHA-256 声明，不能据此放行无值或矛盾的主配置。
    for invalid in [
        "[core]\nrepositoryformatversion=0",
        "[core]\nrepositoryformatversion",
        "[extensions]\nobjectformat",
    ] {
        fs::write(
            &config,
            format!("{original}\n{invalid}\n[include]\npath=partial\n"),
        )
        .unwrap();
        let before = repository_files(root);
        let mut repo = Repository::open(root).unwrap();
        assert_eq!(repo.object_format().str(), "sha256");
        let error = service().open_fast(&RepoPath::new(root)).unwrap_err();
        assert!(
            error.is_message(crate::types::domain_ui_resources::INCONSISTENT_OBJECT_FORMAT.key)
        );
        assert_invalid_repository_is_read_only(root, &mut repo);
        assert_eq!(repository_files(root), before);
    }
    fs::write(config, original).unwrap();
    let snapshot = service().open(&RepoPath::new(root)).unwrap();
    assert_eq!(snapshot.changes[0].staged, Some(ChangeState::Modified));
    assert_eq!(snapshot.changes[0].unstaged, Some(ChangeState::Modified));
    assert_eq!(git(root, &["rev-parse", "HEAD"]).trim(), head);
    assert_eq!(git(root, &["show", ":src/file"]), "staged\n");
    assert_eq!(
        fs::read_to_string(root.join("src/file")).unwrap(),
        "worktree\n"
    );
    git(root, &["fsck", "--full"]);
}

#[test]
fn sha256_core_valueless_format_is_rejected_before_native_open() {
    // 原生库空指针访问会直接终止进程。子进程只读父进程准备的样本，父进程核对退出码和文件。
    const CHILD: &str = "KLADO_SHA256_CORE_INVALID_FORMAT_CHILD";
    const DONE: &str = "checked all invalid-format entry points";
    if let Some(path) = std::env::var_os(CHILD) {
        let root = Path::new(&path);
        let service = service();
        let path = RepoPath::new(root);
        let git_dir = Repository::discover_path(root, root.parent()).unwrap();
        for error in [
            GitService::inspect_directory(&root.join("src")).unwrap_err(),
            GitService::inspect_directory(root).unwrap_err(),
            GitService::open_repository(root).err().unwrap(),
            GitService::open_bare_repository(&git_dir.join("."))
                .err()
                .unwrap(),
            service.open_fast(&path).unwrap_err(),
            service.open(&path).unwrap_err(),
        ] {
            assert!(
                error.is_message(crate::types::domain_ui_resources::INCONSISTENT_OBJECT_FORMAT.key),
                "{error:?}"
            );
        }
        // 同名测试被重命名时，--exact 找不到用例也会返回 0，必须确认子进程执行到此处。
        eprintln!("{DONE}");
    } else {
        let dir = TempDir::new().unwrap();
        // 版本 1 的空仓库未声明任何算法，随后只加入一条无值声明。
        let empty = dir.path().join("empty");
        fs::create_dir(&empty).unwrap();
        cli_init(&empty, "sha1");
        git(
            &empty,
            &["config", "--local", "core.repositoryformatversion", "1"],
        );
        fs::create_dir(empty.join("src")).unwrap();
        let root = dir.path().join("main");
        fs::create_dir(&root).unwrap();
        cli_init(&root, "sha256");
        let head = cli_commit(&root, "original\n");
        let linked = dir.path().join("linked");
        git(
            &root,
            &[
                "worktree",
                "add",
                "--detach",
                linked.to_str().unwrap(),
                "HEAD",
            ],
        );
        let separate = dir.path().join("separate");
        fs::create_dir(&separate).unwrap();
        let gitdir = dir.path().join("metadata");
        git(
            &separate,
            &[
                "init",
                "--template=",
                "-b",
                "main",
                "--object-format=sha256",
                "--separate-git-dir",
                gitdir.to_str().unwrap(),
            ],
        );
        write_file(&separate, "src/file", "content\n");
        let linked_gitdir = Repository::open(&linked).unwrap().path().to_owned();
        let config = root.join(".git/config");
        let original = fs::read_to_string(&config).unwrap();
        let bad = "[extensions]\nobjectformat\n";
        write_file(&root, ".git/inner", bad);
        write_file(&root, ".git/partial", "[include]\npath=inner\n");
        #[cfg(windows)]
        write_file(&root, ".git/profiles/branch", "[include]\npath=inner\n");
        write_file(&linked_gitdir, "config.worktree", bad);
        let mut failures = Vec::new();
        for (case, worktree, target, suffix) in [
            ("empty", &empty, empty.join(".git/config"), bad),
            ("main", &root, config.clone(), bad),
            ("gitfile", &separate, gitdir.join("config"), bad),
            ("linked", &linked, config.clone(), bad),
            ("nested", &root, config.clone(), "[include]\npath=partial\n"),
            (
                "branch",
                &root,
                config.clone(),
                "[includeIf \"onbranch:main\"]\npath=partial\n",
            ),
            #[cfg(windows)]
            (
                "backslash include",
                &root,
                config.clone(),
                "[includeIf \"onbranch:main\"]\npath=profiles\\\\branch\n",
            ),
            (
                "gitdir",
                &root,
                config.clone(),
                "[includeIf \"gitdir:main/.git\"]\npath=partial\n",
            ),
            (
                "gitdir/i",
                &root,
                config.clone(),
                "[includeIf \"gitdir/i:MAIN/\"]\npath=partial\n",
            ),
            (
                "escaped gitdir",
                &root,
                config.clone(),
                "[includeIf \"gitdir:main/\\\\.git\"]\npath=partial\n",
            ),
            (
                "linked gitdir",
                &linked,
                config.clone(),
                "[includeIf \"gitdir:worktrees/linked\"]\npath=partial\n",
            ),
            (
                "linked relative",
                &linked,
                config.clone(),
                "[includeIf \"gitdir:./worktrees/linked\"]\npath=partial\n",
            ),
            (
                "worktree",
                &linked,
                config.clone(),
                "[extensions]\nworktreeConfig=true\n",
            ),
        ] {
            let valid = fs::read_to_string(&target).unwrap();
            fs::write(&target, format!("{valid}\n{suffix}")).unwrap();
            if suffix == bad {
                let cli = git_command(worktree)
                    .args(["rev-parse", "--show-object-format"])
                    .output()
                    .unwrap();
                assert_eq!(cli.status.code(), Some(128), "{cli:?}");
            }
            let before = repository_files(dir.path());
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "git::sha256_core::sha256_core_valueless_format_is_rejected_before_native_open",
                    "--nocapture",
                ])
                .env(CHILD, worktree)
                .current_dir(dir.path())
                .output()
                .unwrap();
            eprintln!("invalid format {case} child={:?}", output.status.code());
            let stderr = String::from_utf8_lossy(&output.stderr);
            if !output.status.success() || !stderr.lines().any(|line| line == DONE) {
                failures.push((case, output.status, stderr.into_owned()));
            }
            assert_eq!(repository_files(dir.path()), before);
            fs::write(&target, valid).unwrap();
            service().open(&RepoPath::new(worktree)).unwrap();
            git(worktree, &["fsck", "--full"]);
        }
        assert_eq!(fs::read_to_string(config).unwrap(), original);
        assert_eq!(git(&root, &["rev-parse", "HEAD"]).trim(), head);
        assert!(failures.is_empty(), "{failures:?}");
    }
}

#[test]
fn sha256_core_rechecks_active_includes_and_worktree_before_writes() {
    let mut failures = Vec::new();
    for (format, width) in FORMATS {
        for (case, activate) in [
            ("branch", "[includeIf \"onbranch:main\"]\npath=partial\n"),
            ("gitdir", "[includeIf \"gitdir:project/\"]\npath=partial\n"),
            ("worktree", "[extensions]\nworktreeConfig=true\n"),
        ] {
            let dir = TempDir::new().unwrap();
            let root = &dir.path().join("project");
            fs::create_dir(root).unwrap();
            cli_init(root, format);
            git(
                root,
                &["config", "--local", "core.repositoryformatversion", "1"],
            );
            git(
                root,
                &["config", "--local", "extensions.objectformat", format],
            );
            let head = cli_commit(root, "before\n");
            write_file(root, "src/file", "after\n");
            let config = root.join(".git/config");
            let valid = fs::read_to_string(&config).unwrap();
            let opposite = if format == "sha1" { "sha256" } else { "sha1" };
            let conflict = format!("[extensions]\nobjectformat={opposite}\n");
            write_file(root, ".git/partial", "[include]\npath=inner\n");
            write_file(root, ".git/inner", &conflict);
            write_file(root, ".git/config.worktree", &conflict);
            // 不匹配的条件和未启用的工作树配置不能改变格式，普通条件包含仍须生效。
            write_file(root, ".git/profile", "[user]\nname=Branch User\n");
            let inactive = format!(
                "{valid}\n[includeIf \"gitdir:other/\"]\npath=partial\n[includeIf \"onbranch:other\"]\npath=partial\n[includeIf \"onbranch:ma*\"]\npath=profile\n"
            );
            fs::write(&config, &inactive).unwrap();
            let mut old = GitService::open_repository(root).unwrap();
            assert_eq!(old.object_format().str(), format);
            assert_eq!(
                old.config().unwrap().get_string("user.name").unwrap(),
                "Branch User"
            );
            let service = service();
            service.open_fast(&RepoPath::new(root)).unwrap();
            fs::write(&config, format!("{inactive}{activate}")).unwrap();
            let before = repository_files(root);
            assert_eq!(
                Repository::open(root).unwrap().object_format().str(),
                opposite
            );
            let stage = service.stage_path(&mut old, Path::new("src/file"));
            if stage.is_ok() || before != repository_files(root) {
                failures.push((format, case));
                continue;
            }
            assert!(
                stage
                    .unwrap_err()
                    .is_message(crate::types::domain_ui_resources::INCONSISTENT_OBJECT_FORMAT.key)
            );
            assert_invalid_repository_is_read_only(root, &mut old);
            assert_eq!(repository_files(root), before);
            fs::write(&config, &inactive).unwrap();
            assert_eq!(git(root, &["rev-parse", "HEAD"]).trim(), head);
            let mut reopened = GitService::open_repository(root).unwrap();
            service
                .stage_path(&mut reopened, Path::new("src/file"))
                .unwrap();
            service
                .commit(&mut reopened, &CommitMessage::new("retry"))
                .unwrap();
            assert_eq!(git(root, &["rev-parse", "HEAD"]).trim().len(), width);
            assert_eq!(git(root, &["show", "HEAD:src/file"]), "after\n");
            assert_eq!(
                git(root, &["show", "-s", "--format=%an", "HEAD"]).trim(),
                "Branch User"
            );
            git(root, &["fsck", "--full"]);
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn sha256_core_accepts_unconditional_includeif_key_and_superseded_version() {
    let mut failures = Vec::new();
    for (format, width) in FORMATS {
        for case in ["includeIf.path", "version"] {
            let dir = TempDir::new().unwrap();
            let root = dir.path();
            cli_init(root, format);
            let config = root.join(".git/config");
            let valid = fs::read_to_string(&config).unwrap();
            let version = git(root, &["config", "--local", "core.repositoryformatversion"]);
            if case == "includeIf.path" {
                // 无条件子节的 includeIf.path 不会被解析为 include.path。
                write_file(root, ".git/unused", "[extensions]\nobjectformat=unknown\n");
                git(root, &["config", "--local", "includeIf.path", "unused"]);
            } else {
                fs::write(&config, format!("{valid}\n[core]\nrepositoryformatversion=2\nrepositoryformatversion={version}")).unwrap();
            }
            let head = cli_commit(root, "CLI\n");
            assert_eq!(
                git(root, &["rev-parse", "--show-object-format"]).trim(),
                format
            );
            git(root, &["fsck", "--full"]);
            let before = repository_files(root);
            let path = RepoPath::new(root);
            let service = service();
            let child = GitService::inspect_directory(&root.join("src"));
            let top = GitService::inspect_directory(root);
            let direct = GitService::open_repository(root);
            let bare = GitService::open_bare_repository(&root.join(".git"));
            let fast = service.open_fast(&path);
            let full = service.open(&path);
            assert_eq!(repository_files(root), before);
            let errors = [
                child.as_ref().err(),
                top.as_ref().err(),
                direct.as_ref().err(),
                bare.as_ref().err(),
                fast.as_ref().err(),
                full.as_ref().err(),
            ];
            if errors.iter().any(Option::is_some) {
                failures.push((
                    format,
                    case,
                    errors.map(|error| error.and_then(crate::GitError::message_key)),
                ));
                continue;
            }
            for result in [child, top] {
                let DirectoryTarget::Repository(actual) = result.unwrap() else {
                    panic!("{case}")
                };
                assert_eq!(actual.canonicalize().unwrap(), root.canonicalize().unwrap());
            }
            assert_eq!(fast.unwrap().head.as_deref(), Some("main"));
            assert_eq!(full.unwrap().head.as_deref(), Some("main"));
            assert_eq!(bare.unwrap().object_format().str(), format);
            let mut repo = direct.unwrap();
            assert_eq!(repo.object_format().str(), format);
            write_file(root, "src/file", "service\n");
            service
                .stage_path(&mut repo, Path::new("src/file"))
                .unwrap();
            service
                .commit(&mut repo, &CommitMessage::new("service"))
                .unwrap();
            assert_eq!(git(root, &["rev-parse", "HEAD"]).trim().len(), width);
            assert_eq!(git(root, &["rev-parse", "HEAD^"]).trim(), head);
            assert_eq!(git(root, &["show", "HEAD:src/file"]), "service\n");
            assert_eq!(fs::read(&config).unwrap(), before[Path::new(".git/config")]);
            git(root, &["fsck", "--full"]);
            if case == "version" {
                // 最终值仍然非法时不得打开或通过旧句柄写入。
                fs::write(
                    &config,
                    format!("{valid}\n[core]\nrepositoryformatversion=2\n"),
                )
                .unwrap();
                let cli = git_command(root)
                    .args(["rev-parse", "--show-object-format"])
                    .output()
                    .unwrap();
                assert!(!cli.status.success(), "{cli:?}");
                assert_invalid_repository_is_read_only(root, &mut repo);
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn sha256_core_invalid_format_before_valid_value_cannot_write() {
    let mut failures = Vec::new();
    for (format, width) in FORMATS {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        cli_init(root, format);
        git(
            root,
            &["config", "--local", "core.repositoryformatversion", "1"],
        );
        git(
            root,
            &["config", "--local", "extensions.objectformat", format],
        );
        write_file(root, "src/file", "content\n");
        let config = root.join(".git/config");
        let valid = fs::read_to_string(&config).unwrap();
        let mut old = Repository::open(root).unwrap();
        fs::write(
            &config,
            format!("[extensions]\nobjectformat=unknown\n{valid}"),
        )
        .unwrap();
        for args in [["rev-parse", "--show-object-format"], ["fsck", "--full"]] {
            let cli = git_command(root).args(args).output().unwrap();
            assert_eq!(cli.status.code(), Some(128), "{cli:?}");
        }
        let mut repo = Repository::open(root).unwrap();
        assert_eq!(repo.object_format().str(), format);
        let before = repository_files(root);
        let service = service();
        let stage = service.stage_path(&mut repo, Path::new("src/file"));
        eprintln!(
            "unknown then {format} stage={stage:?} index={:?} files={:?}",
            fs::metadata(root.join(".git/index")).map(|m| m.len()),
            repository_files(root).keys()
        );
        if stage.is_ok() || before != repository_files(root) {
            failures.push(format);
            continue;
        }
        assert!(
            stage
                .unwrap_err()
                .is_message(crate::types::domain_ui_resources::INCONSISTENT_OBJECT_FORMAT.key)
        );
        assert_invalid_repository_is_read_only(root, &mut repo);
        assert_invalid_repository_is_read_only(root, &mut old);
        fs::write(&config, valid).unwrap();
        let mut reopened = Repository::open(root).unwrap();
        service
            .stage_path(&mut reopened, Path::new("src/file"))
            .unwrap();
        service
            .commit(&mut reopened, &CommitMessage::new("retry"))
            .unwrap();
        assert_eq!(git(root, &["rev-parse", "HEAD"]).trim().len(), width);
        assert_eq!(git(root, &["show", "HEAD:src/file"]), "content\n");
        git(root, &["fsck", "--full"]);
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
fn sha256_core_rechecks_nonempty_repository_configuration_before_writes() {
    for (format, _) in FORMATS {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        cli_init(root, format);
        let oid = cli_commit(root, "base\n");
        write_file(root, "src/file", "index\n");
        git(root, &["add", "--", "src/file"]);
        write_file(root, "src/file", "worktree\n");
        let config = root.join(".git/config");
        let valid = fs::read(&config).unwrap();
        let mut repo = Repository::open(root).unwrap();
        // 错误配置不一定改变 libgit2 返回的格式。即使显式声明 sha1，版本 0 也不允许该扩展。
        if format == "sha1" {
            git(
                root,
                &["config", "--local", "extensions.objectformat", "sha1"],
            );
        } else {
            git(
                root,
                &["config", "--local", "core.repositoryformatversion", "0"],
            );
        }
        let cli = git_command(root)
            .args(["rev-parse", "--show-object-format"])
            .output()
            .unwrap();
        assert_eq!(cli.status.code(), Some(128), "{cli:?}");
        assert_invalid_repository_is_read_only(root, &mut repo);
        fs::write(&config, valid).unwrap();
        let service = service();
        let snapshot = service.open(&RepoPath::new(root)).unwrap();
        assert_eq!(snapshot.changes[0].staged, Some(ChangeState::Modified));
        assert_eq!(snapshot.changes[0].unstaged, Some(ChangeState::Modified));
        assert_eq!(git(root, &["rev-parse", "HEAD"]).trim(), oid);
        git(root, &["fsck", "--full"]);
    }
}

#[test]
fn sha256_core_directory_identity_nested_and_detached_worktrees() {
    for (format, _) in FORMATS {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("项目");
        fs::create_dir(&root).unwrap();
        let DirectoryTarget::NeedsInit(target) = GitService::inspect_directory(&root).unwrap()
        else {
            panic!()
        };
        fs::rename(&root, dir.path().join("old")).unwrap();
        fs::create_dir(&root).unwrap();
        cli_init(&root, format);
        let oid = cli_commit(&root, "project\n");
        let config = fs::read(root.join(".git/config")).unwrap();
        assert!(
            GitService::init_directory(&target)
                .unwrap_err()
                .is_message(crate::types::domain_ui_resources::INIT_DIRECTORY_CHANGED.key)
        );
        assert_eq!(fs::read(root.join(".git/config")).unwrap(), config);
        let linked = dir.path().join("linked");
        git(
            &root,
            &[
                "worktree",
                "add",
                "--detach",
                linked.to_str().unwrap(),
                "HEAD",
            ],
        );
        let service = service();
        for path in [&root, &linked] {
            let DirectoryTarget::Repository(found) =
                GitService::inspect_directory(&path.join("src")).unwrap()
            else {
                panic!()
            };
            assert_eq!(found.canonicalize().unwrap(), path.canonicalize().unwrap());
            let snapshot = service.open(&RepoPath::new(path)).unwrap();
            assert_eq!(
                snapshot.path.canonicalize().unwrap(),
                path.canonicalize().unwrap()
            );
            let repo = Repository::open(path).unwrap();
            assert_eq!(repo.object_format().str(), format);
            assert_eq!(repo.head_detached().unwrap(), path == &linked);
            assert_eq!(
                snapshot.head.as_deref(),
                Some(if path == &linked { "HEAD" } else { "main" })
            );
            assert_eq!(
                service
                    .commit_history(&repo, HistoryScope::CurrentBranch, 0, 10)
                    .unwrap()[0]
                    .oid,
                oid
            );
        }
        let nested = root.join("nested");
        fs::create_dir(&nested).unwrap();
        let other = if format == "sha1" { "sha256" } else { "sha1" };
        cli_init(&nested, other);
        let inner = cli_commit(&nested, "inner\n");
        let DirectoryTarget::Repository(found) =
            GitService::inspect_directory(&nested.join("src")).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            found.canonicalize().unwrap(),
            nested.canonicalize().unwrap()
        );
        let repo = Repository::open(&root).unwrap();
        let refs = service.commit_history_refs(&repo).unwrap();
        let inner_repo = Repository::open(&found).unwrap();
        let (history, _) = service
            .commit_history_with_refs(&inner_repo, HistoryScope::AllRefs, 0, 10, Some(&refs))
            .unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].oid, inner);
        let (files, _) = service
            .file_history(
                &inner_repo,
                HistoryScope::AllRefs,
                "src/file",
                0,
                10,
                Some(&refs),
            )
            .unwrap();
        assert_eq!(files, history);
        git(&nested, &["fsck", "--full"]);
        fs::remove_file(nested.join(".git/HEAD")).unwrap();
        assert!(GitService::inspect_directory(&nested.join("src")).is_err());
        assert!(!nested.join("src/.git").exists());
        let bare = root.join("bare.git");
        fs::create_dir(&bare).unwrap();
        git(
            &bare,
            &[
                "init",
                "--bare",
                "--template=",
                &format!("--object-format={format}"),
            ],
        );
        let opened = GitService::open_bare_repository(&bare).unwrap();
        assert!(opened.is_bare());
        assert_eq!(opened.object_format().str(), format);
        let bare_path = RepoPath::new(&bare);
        for error in [
            GitService::inspect_directory(&bare).unwrap_err(),
            service.open_fast(&bare_path).unwrap_err(),
            service.open(&bare_path).unwrap_err(),
        ] {
            assert!(error.is_message(
                crate::types::domain_ui_resources::A_BARE_REPOSITORY_HAS_NO_WORKING_TREE.key
            ));
        }
        assert_eq!(git(&root, &["rev-parse", "HEAD"]).trim(), oid);
        git(&root, &["fsck", "--full"]);
    }
}

#[test]
fn sha256_core_history_pagination_restarts_after_directory_replacement() {
    let service = service();
    let mut failures = Vec::new();
    for (previous, next) in [("sha1", "sha256"), ("sha256", "sha1"), ("sha256", "sha256")] {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("project");
        fs::create_dir(&root).unwrap();
        cli_init(&root, previous);
        cli_commit(&root, "first\n");
        let old_tip = cli_commit(&root, "second\n");
        let repo = Repository::open(&root).unwrap();
        let (first, cache) = service
            .commit_history_with_refs(&repo, HistoryScope::AllRefs, 0, 1, None)
            .unwrap();
        assert_eq!(first[0].oid, old_tip);
        drop(repo);
        fs::rename(&root, dir.path().join("previous")).unwrap();
        fs::create_dir(&root).unwrap();
        cli_init(&root, next);
        let new_base = cli_commit(&root, "new base\n");
        let new_tip = cli_commit(&root, "new tip\n");
        let repo = Repository::open(&root).unwrap();
        for scope in [HistoryScope::CurrentBranch, HistoryScope::AllRefs] {
            for file in [false, true] {
                let page = if file {
                    service.file_history(&repo, scope, "src/file", first.len(), 1, Some(&cache))
                } else {
                    service.commit_history_with_refs(&repo, scope, first.len(), 1, Some(&cache))
                };
                match page {
                    Ok((entries, refreshed)) if entries.len() == 1 && entries[0].oid == new_tip => {
                        assert_eq!(refreshed.page_offset(), 0);
                        let (second, reused) = service.commit_history_with_refs(&repo, scope, 1, 1, Some(&refreshed)).unwrap();
                        assert_eq!(reused.page_offset(), 1);
                        assert_eq!(second[0].oid, new_base);
                    }
                    result => failures.push(format!("{previous}->{next} scope={scope:?} file={file} first={old_tip} new_tip={new_tip} new_base={new_base} page={:?}", result.map(|(commits, _)| commits.into_iter().map(|c| c.oid).collect::<Vec<_>>()))),
                }
            }
        }
        git(&root, &["fsck", "--full"]);
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[cfg(windows)]
fn long_path(dir: &TempDir, length: usize) -> std::path::PathBuf {
    let root = fs::canonicalize(dir.path()).unwrap();
    let base = windows_path_length(&root) + 1;
    assert!(length > base);
    let path = root.join("长".repeat(length - base));
    fs::create_dir(&path).unwrap();
    path
}

#[cfg(windows)]
#[test]
fn sha256_core_open_short_worktree_reports_the_actual_long_metadata_path() {
    use crate::language::Language;
    use crate::types::domain_ui_resources as messages;
    let mut failures = Vec::new();
    let service = service();
    for (format, _) in FORMATS {
        let dir = TempDir::new().unwrap();
        let paths = super::test_support::cli::long_metadata(&dir.path().join(format), format);
        let before = repository_files(dir.path());
        for work in paths {
            let raw = Repository::open(&work).err().unwrap();
            assert_eq!(raw.class(), git2::ErrorClass::Filesystem);
            assert_eq!(raw.code(), git2::ErrorCode::GenericError);
            eprintln!("{format} work={} native={raw}", work.display());
            let path = RepoPath::new(&work);
            for (entry, error) in [
                ("inspect", GitService::inspect_directory(&work).unwrap_err()),
                ("worktree", GitService::open_worktree(&work).err().unwrap()),
                ("fast", service.open_fast(&path).unwrap_err()),
                ("full", service.open(&path).unwrap_err()),
            ] {
                let zh = error.display_in(Language::ZhCn);
                let en = error.display_in(Language::En);
                assert!(zh.contains(&raw.to_string()) && en.contains(&raw.to_string()));
                if !error.is_message(messages::REPOSITORY_PATH_TOO_LONG.key)
                    || !zh.contains("缩短") || !en.contains("Shorten")
                {
                    failures.push((work.clone(), entry, error.message_key()));
                }
            }
        }
        assert_eq!(repository_files(dir.path()), before);
    }
    assert!(failures.is_empty(), "{failures:?}");
}

#[cfg(windows)]
#[test]
fn sha256_core_windows_legacy_186_character_sha1_repository_is_preserved() {
    use crate::language::Language;
    use crate::types::domain_ui_resources as messages;
    let dir = TempDir::new().unwrap();
    let root = long_path(&dir, 186);
    let err = GitService::inspect_directory(&root).unwrap_err();
    assert!(err.is_message(messages::INIT_DIRECTORY_TOO_LONG.key));
    assert!(!root.join(".git").exists());
    cli_init(&root, "sha1");
    git(&root, &["config", "--local", "core.longpaths", "true"]);
    let oid = cli_commit(&root, "preserve\n");
    let metadata = || {
        ["config", "HEAD", "refs/heads/main", "index"]
            .map(|file| fs::read(root.join(".git").join(file)).unwrap())
    };
    let before = metadata();
    let service = service();
    let path = RepoPath::new(&root);
    let raw = Repository::open(&root).map(|_| ()).unwrap_err();
    assert_eq!(raw.class(), git2::ErrorClass::Filesystem);
    for error in [
        GitService::inspect_directory(&root.join("src")).unwrap_err(),
        service.open_fast(&path).unwrap_err(),
        service.open(&path).unwrap_err(),
    ] {
        assert!(error.is_message(messages::REPOSITORY_PATH_TOO_LONG.key));
        assert!(error.display_in(Language::ZhCn).contains("缩短"));
        assert!(error.display_in(Language::En).contains("Shorten"));
        assert!(error.display_in(Language::En).contains(raw.message()));
    }
    assert_eq!(metadata(), before);
    assert!(!root.join("src/.git").exists());
    assert_eq!(git(&root, &["rev-parse", "HEAD"]).trim(), oid);
    assert_eq!(
        git(&root, &["cat-file", "-p", "HEAD:src/file"]),
        "preserve\n"
    );
    git(&root, &["fsck", "--full"]);
}

#[cfg(windows)]
#[test]
fn sha256_core_windows_path_limits_compare_native_and_preflight() {
    use git2::RepositoryInitOptions;
    let version = git2::Version::get();
    for length in [162, 163, 186, 187] {
        let native_dir = TempDir::new().unwrap();
        let native_path = long_path(&native_dir, length);
        let mut options = RepositoryInitOptions::new();
        options
            .no_reinit(true)
            .mkdir(false)
            .mkpath(false)
            .external_template(false);
        let native = Repository::init_opts(&native_path, &options).map(|_| ());
        let cli_dir = TempDir::new().unwrap();
        let cli_path = long_path(&cli_dir, length);
        cli_init(&cli_path, "sha1");
        let open = Repository::open(&cli_path).map(|_| ());
        let existing = GitService::inspect_directory(&cli_path)
            .map(|t| matches!(t, DirectoryTarget::Repository(_)));
        let app_dir = TempDir::new().unwrap();
        let app_path = long_path(&app_dir, length);
        let inspect = GitService::inspect_directory(&app_path)
            .map(|t| matches!(t, DirectoryTarget::NeedsInit(_)));
        eprintln!(
            "libgit2={:?} width={} length={length} native={} open={} existing={} inspect={}",
            version.libgit2_version(),
            libgit2_sys::GIT_OID_MAX_HEXSIZE,
            native.is_ok(),
            open.is_ok(),
            existing.is_ok(),
            inspect.is_ok()
        );
        assert!(!app_path.join(".git").exists());
        let allowed = length + "/.git/objects/pack/pack-.pack.lock".len() + 64 <= 260;
        if allowed {
            native.unwrap();
            open.unwrap();
            assert!(existing.unwrap());
            assert!(inspect.unwrap());
        } else {
            use crate::types::domain_ui_resources as messages;
            assert_eq!(native.unwrap_err().class(), git2::ErrorClass::Filesystem);
            assert_eq!(open.unwrap_err().class(), git2::ErrorClass::Filesystem);
            assert!(
                existing
                    .unwrap_err()
                    .is_message(messages::REPOSITORY_PATH_TOO_LONG.key)
            );
            assert!(
                inspect
                    .unwrap_err()
                    .is_message(messages::INIT_DIRECTORY_TOO_LONG.key)
            );
        }
    }
}
