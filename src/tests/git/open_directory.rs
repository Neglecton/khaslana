use std::fs;
use std::path::Path;

use git2::{ErrorCode, Repository};
use tempfile::TempDir;

use crate::git::test_support::git_test_support as git_support;
use crate::git::{DirectoryTarget, GitService, InitDirectory};
use crate::language::Language;
use crate::types::domain_ui_resources as messages;

fn needs_init(path: &Path) -> InitDirectory {
    let DirectoryTarget::NeedsInit(target) = GitService::inspect_directory(path).unwrap() else {
        panic!("普通目录应等待确认");
    };
    assert_eq!(target.path(), path);
    target
}

fn assert_workdir(path: &Path, expected: &Path) {
    let DirectoryTarget::Repository(root) = GitService::inspect_directory(path).unwrap() else {
        panic!("应打开已有工作区");
    };
    assert_eq!(
        root.canonicalize().unwrap(),
        expected.canonicalize().unwrap()
    );
}

#[test]
fn inspect_is_read_only_and_init_leaves_existing_files_untracked() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DirectoryTarget>();

    let dir = TempDir::new().unwrap();
    git_support::write_file(dir.path(), "原文件.txt", "unchanged");
    let target = needs_init(dir.path());
    assert!(!dir.path().join(".git").exists());

    let root = GitService::init_directory(&target).unwrap();
    assert_eq!(
        root.canonicalize().unwrap(),
        dir.path().canonicalize().unwrap()
    );
    let repo = Repository::open(root).unwrap();
    assert_eq!(repo.object_format(), git2::ObjectFormat::Sha1);
    assert!(matches!(repo.head(), Err(e) if e.code() == ErrorCode::UnbornBranch));
    assert!(repo.index().unwrap().is_empty());
    git_support::assert_file_text(dir.path(), "原文件.txt", "unchanged");
    assert_workdir(dir.path(), dir.path());
}

#[test]
fn sha256_init_cli_roundtrip_and_existing_repository_wins() {
    use git2::ObjectFormat::{Sha1, Sha256};
    for (format, other) in [(Sha1, Sha256), (Sha256, Sha1)] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        git_support::write_file(root, "file", "unchanged");
        let target = needs_init(root);
        let later = needs_init(root);
        GitService::init_directory_with_format(&target, format).unwrap();
        let repo = GitService::open_worktree(root).unwrap();
        assert_eq!(repo.object_format(), format);
        assert!(repo.index().unwrap().is_empty());
        assert_eq!(git_support::git(root, &["rev-parse", "--show-object-format"]).trim(), format.str());
        git_support::configure_user(&repo);
        let oid = git_support::commit_all(&repo, "initial").to_string();
        let config = fs::read(repo.path().join("config")).unwrap();
        GitService::init_directory_with_format(&later, other).unwrap();
        assert_eq!(config, fs::read(repo.path().join("config")).unwrap());
        assert_eq!(git_support::git(root, &["rev-parse", "HEAD"]).trim(), oid);
        git_support::git(root, &["fsck", "--full"]);
    }
}

#[test]
fn opens_nearest_workdir_for_root_nested_repo_and_submodule() {
    let (dir, repo, _) = git_support::init_repo();
    let nested = dir.path().join("nested");
    let child = nested.join("src");
    fs::create_dir_all(&child).unwrap();
    assert_workdir(dir.path(), dir.path());
    assert_workdir(&child, dir.path());
    Repository::init(&nested).unwrap();
    assert_workdir(&child, &nested);

    let (remote, _remote_repo, _) = git_support::init_repo();
    let url = git_support::path_url(remote.path());
    repo.submodule(&url, Path::new("sub"), true).unwrap();
    let sub = dir.path().join("sub");
    assert!(sub.join(".git").is_file());
    fs::create_dir(sub.join("src")).unwrap();
    assert_workdir(&sub.join("src"), &sub);
}

#[test]
fn linked_worktree_uses_its_own_workdir() {
    let (dir, repo, _) = git_support::init_repo();
    git_support::write_file(dir.path(), "src/file", "test");
    git_support::commit_all(&repo, "seed");
    let other = TempDir::new().unwrap();
    let linked = other.path().join("linked");
    repo.worktree("linked", &linked, None).unwrap();
    assert_workdir(&linked.join("src"), &linked);
}

#[test]
fn rejects_missing_paths_files_and_bare_repositories_even_inside_a_worktree() {
    let (dir, _repo, _) = git_support::init_repo();
    let missing = dir.path().join("missing");
    assert!(GitService::inspect_directory(&missing).is_err());
    assert!(!missing.exists());
    git_support::write_file(dir.path(), "file", "test");
    let error = GitService::inspect_directory(&dir.path().join("file")).unwrap_err();
    assert!(error.is_message(messages::THIS_PATH_IS_NOT_A_DIRECTORY.key));

    let bare = dir.path().join("bare.git");
    Repository::init_bare(&bare).unwrap();
    for path in [bare.clone(), bare.join("objects")] {
        let error = GitService::inspect_directory(&path).unwrap_err();
        assert!(error.is_message(messages::A_BARE_REPOSITORY_HAS_NO_WORKING_TREE.key));
    }
    fs::remove_file(bare.join("HEAD")).unwrap();
    assert!(GitService::inspect_directory(&bare).is_err());
}

#[test]
fn damaged_git_metadata_blocks_fallback_to_parent_and_initialization() {
    let (dir, _repo, _) = git_support::init_repo();
    let nested = dir.path().join("坏仓库-{path}");
    let child = nested.join("src");
    fs::create_dir_all(&child).unwrap();
    fs::create_dir(nested.join(".git")).unwrap();
    let error = GitService::inspect_directory(&child).unwrap_err();
    assert!(error.is_message(messages::DIRECTORY_GIT_METADATA_INVALID.key));
    for language in [Language::ZhCn, Language::En] {
        assert!(error.display_in(language).contains("坏仓库-{path}"));
    }
    fs::remove_dir(nested.join(".git")).unwrap();
    git_support::write_file(&nested, ".git", "gitdir: ../missing\n");
    assert!(GitService::inspect_directory(&child).is_err());
    assert!(!child.join(".git").exists());
}

#[test]
fn confirm_opens_a_new_repository_at_or_above_the_directory() {
    for init_parent in [false, true] {
        let dir = TempDir::new().unwrap();
        let child = dir.path().join("src");
        fs::create_dir(&child).unwrap();
        let target = needs_init(&child);
        let root = if init_parent {
            dir.path()
        } else {
            child.as_path()
        };
        let repo = Repository::init(root).unwrap();
        repo.set_head("refs/heads/selected").unwrap();
        let opened = GitService::init_directory(&target).unwrap();
        assert_eq!(opened.canonicalize().unwrap(), root.canonicalize().unwrap());
        assert_eq!(child.join(".git").exists(), !init_parent);
        let head = repo.find_reference("HEAD").unwrap();
        assert_eq!(head.symbolic_target().unwrap(), Some("refs/heads/selected"));
    }
}

#[test]
fn confirm_rejects_a_replacement_at_the_same_path_and_never_recreates_a_missing_directory() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("project");
    fs::create_dir(&path).unwrap();
    let target = needs_init(&path);
    fs::rename(&path, dir.path().join("original")).unwrap();
    assert!(GitService::init_directory(&target).is_err());
    assert!(!path.exists());
    fs::create_dir(&path).unwrap();
    let error = GitService::init_directory(&target).unwrap_err();
    assert!(error.is_message(messages::INIT_DIRECTORY_CHANGED.key));
    assert!(!path.join(".git").exists());
    assert!(!dir.path().join("original/.git").exists());
}

#[test]
fn confirm_does_not_repair_or_overwrite_a_new_invalid_git_directory() {
    let dir = TempDir::new().unwrap();
    let target = needs_init(dir.path());
    git_support::write_file(dir.path(), ".git/config", "preserve");
    assert!(GitService::init_directory(&target).is_err());
    git_support::assert_file_text(dir.path(), ".git/config", "preserve");
    assert!(!dir.path().join(".git/HEAD").exists());
}

#[cfg(windows)]
#[test]
fn windows_path_limit_is_checked_before_creating_git_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    let base = git_support::windows_path_length(&root) + 1;
    // 1.9.8 在读取仓库格式前为最长对象名预留空间。独立按 Windows 上限和真实后缀计算。
    const LIMIT: usize = 260 - "/.git/objects/pack/pack-.pack.lock".len() - 64;
    assert!(base < LIMIT);
    let too_long = root.join("长".repeat(LIMIT + 1 - base));
    fs::create_dir(&too_long).unwrap();
    let error = GitService::inspect_directory(&too_long).unwrap_err();
    assert!(error.is_message(messages::INIT_DIRECTORY_TOO_LONG.key));
    assert!(!too_long.join(".git").exists());

    let boundary = root.join("长".repeat(LIMIT - base));
    fs::create_dir(&boundary).unwrap();
    let opened = GitService::init_directory(&needs_init(&boundary)).unwrap();
    assert_eq!(
        fs::canonicalize(&opened).unwrap(),
        fs::canonicalize(&boundary).unwrap()
    );
    let nested = boundary.join("subdirectory");
    fs::create_dir(&nested).unwrap();
    assert_workdir(&nested, &boundary);
}

#[cfg(windows)]
#[test]
fn sha256_core_open_long_worktree_preserves_other_gitfile_errors() {
    use crate::types::GitError;
    for format in ["sha1", "sha256"] {
        let dir = TempDir::new().unwrap();
        let base = dir.path().to_string_lossy().chars().count() + 1;
        let work = dir.path().join("w".repeat(186 - base));
        fs::create_dir(&work).unwrap();
        let meta = dir.path().join("meta");
        git_support::git(&work, &[
            "init", "--template=", "-b", "main", &format!("--object-format={format}"),
            &format!("--separate-git-dir={}", meta.display()),
        ]);
        let repo = GitService::open_worktree(&work).unwrap();
        assert_eq!(repo.object_format().str(), format);
        assert_eq!(repo.path().canonicalize().unwrap(), meta.canonicalize().unwrap());
        drop(repo);

        let gitfile = work.join(".git");
        fs::write(&gitfile, "gitdir: ../path too long\n").unwrap();
        let raw = Repository::discover_path(&work, work.parent()).unwrap_err();
        let Err(GitError::Git(error)) = GitService::open_repository(&work) else {
            panic!("损坏的 gitfile 应保留原生错误");
        };
        assert_eq!(error.code(), raw.code());
        assert_eq!(error.class(), raw.class());
        assert_eq!(error.message(), raw.message());
        assert_eq!(fs::read_to_string(gitfile).unwrap(), "gitdir: ../path too long\n");
    }
}

#[cfg(windows)]
#[test]
fn sha256_core_windows_extended_paths_and_unc_count_native_characters() {
    // 只验证路径计算，不连接 UNC 共享。
    for (base, extended) in [(r"C:\", r"\\?\C:\"), (r"\\host\share\", r"\\?\UNC\host\share\")] {
        let suffix = "长".repeat(162 - base.chars().count());
        for prefix in [base, extended] {
            assert!(super::validate_init_path(Path::new(&format!("{prefix}{suffix}"))).is_ok());
            let error = super::validate_init_path(Path::new(&format!("{prefix}{suffix}长"))).unwrap_err();
            assert!(error.is_message(messages::INIT_DIRECTORY_TOO_LONG.key));
        }
    }
}

#[cfg(windows)]
#[test]
fn inaccessible_directory_never_offers_initialization() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

    let dir = TempDir::new().unwrap();
    let _lock = fs::File::options()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .share_mode(0)
        .open(dir.path())
        .unwrap();
    assert!(GitService::inspect_directory(dir.path()).is_err());
}

#[cfg(unix)]
#[test]
fn symlink_retargeting_and_dangling_git_links_block_initialization() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new().unwrap();
    let link = dir.path().join("link");
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    symlink(dir.path(), &link).unwrap();
    let target = needs_init(&link);
    fs::remove_file(&link).unwrap();
    symlink(&other, &link).unwrap();
    let error = GitService::init_directory(&target).unwrap_err();
    assert!(error.is_message(messages::INIT_DIRECTORY_CHANGED.key));
    assert!(!other.join(".git").exists());
    symlink("missing", other.join(".git")).unwrap();
    assert!(GitService::inspect_directory(&other).is_err());
}
