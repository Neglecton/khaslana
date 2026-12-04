use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use git2::Repository;
use tempfile::TempDir;

use super::*;
use crate::git::test_support::git_test_support as git_support;
use crate::{BranchName, CommitMessage, GitError};

static IDEA_ENV_LOCK: Mutex<()> = Mutex::new(());

struct IdeaEnvGuard {
    _guard: MutexGuard<'static, ()>,
    previous: Option<String>,
}

impl IdeaEnvGuard {
    fn set(path: &Path) -> Self {
        let guard = IDEA_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = std::env::var("KHASLANA_IDEA_PATH").ok();
        // 测试串行持有锁，避免进程级环境变量影响其它外部合并测试。
        unsafe {
            std::env::set_var("KHASLANA_IDEA_PATH", path);
        }
        Self {
            _guard: guard,
            previous,
        }
    }
}

impl Drop for IdeaEnvGuard {
    fn drop(&mut self) {
        unsafe {
            if let Some(previous) = self.previous.as_ref() {
                std::env::set_var("KHASLANA_IDEA_PATH", previous);
            } else {
                std::env::remove_var("KHASLANA_IDEA_PATH");
            }
        }
    }
}

fn fake_idea_tool(dir: &Path, behavior: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let path = dir.join(format!("{behavior}.cmd"));
        let body = match behavior {
            "copy_theirs" => {
                "@echo off\r\nif not \"%~1\"==\"merge\" exit /b 9\r\ntype \"%~3\" > \"%~5\"\r\n"
            }
            "no_result" => "@echo off\r\nexit /b 0\r\n",
            "fail" => "@echo off\r\nexit /b 7\r\n",
            _ => unreachable!(),
        };
        fs::write(&path, body).unwrap();
        path
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::PermissionsExt;

        let path = dir.join(behavior);
        let body = match behavior {
            "copy_theirs" => "#!/bin/sh\n[ \"$1\" = \"merge\" ] || exit 9\ncat \"$3\" > \"$5\"\n",
            "no_result" => "#!/bin/sh\nexit 0\n",
            "fail" => "#!/bin/sh\nexit 7\n",
            _ => unreachable!(),
        };
        fs::write(&path, body).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }
}

fn create_named_text_conflict(path: &str) -> (TempDir, Repository, GitService) {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), path, "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), path, "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), path, "main\n");
    git_support::commit_all(&repo, "main");

    let err = service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap_err();
    assert!(matches!(err, GitError::Conflicts(paths) if paths == vec![path]));
    (dir, repo, service)
}

fn create_text_conflict() -> (TempDir, Repository, GitService) {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "feature\n");
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "main\n");
    git_support::commit_all(&repo, "main");

    let err = service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap_err();
    assert!(matches!(err, GitError::Conflicts(paths) if paths == vec!["same.txt"]));
    (dir, repo, service)
}

fn create_multi_block_text_conflict() -> (TempDir, Repository, GitService) {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "start\none\nmiddle\ntwo\nend\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    git_support::write_file(
        dir.path(),
        "same.txt",
        "start\nfeature-one\nmiddle\nfeature-two\nend\n",
    );
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(
        dir.path(),
        "same.txt",
        "start\nmain-one\nmiddle\nmain-two\nend\n",
    );
    git_support::commit_all(&repo, "main");

    let err = service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap_err();
    assert!(matches!(err, GitError::Conflicts(paths) if paths == vec!["same.txt"]));
    (dir, repo, service)
}

fn create_modify_delete_conflict() -> (TempDir, Repository, GitService) {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    fs::remove_file(dir.path().join("same.txt")).unwrap();
    {
        let mut index = repo.index().unwrap();
        index.remove_path(Path::new("same.txt")).unwrap();
        index.write().unwrap();
    }
    git_support::commit_all(&repo, "feature deletes");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    git_support::write_file(dir.path(), "same.txt", "main\n");
    git_support::commit_all(&repo, "main modifies");

    let err = service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap_err();
    assert!(matches!(err, GitError::Conflicts(paths) if paths == vec!["same.txt"]));
    (dir, repo, service)
}

#[test]
fn resolve_conflict_with_ours_keeps_current_branch_version() {
    let (dir, mut repo, service) = create_text_conflict();

    let snapshot = service
        .resolve_conflict_with_side(
            &mut repo,
            Path::new("same.txt"),
            ConflictResolutionSide::Ours,
        )
        .unwrap();

    assert!(snapshot.conflicts.is_empty());
    git_support::assert_file_text(dir.path(), "same.txt", "main\n");
    service
        .commit(&mut repo, &CommitMessage::new("resolve with ours"))
        .unwrap();
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn resolve_conflict_with_theirs_keeps_incoming_branch_version() {
    let (dir, mut repo, service) = create_text_conflict();

    let snapshot = service
        .resolve_conflict_with_side(
            &mut repo,
            Path::new("same.txt"),
            ConflictResolutionSide::Theirs,
        )
        .unwrap();

    assert!(snapshot.conflicts.is_empty());
    git_support::assert_file_text(dir.path(), "same.txt", "feature\n");
    service
        .commit(&mut repo, &CommitMessage::new("resolve with theirs"))
        .unwrap();
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn mark_conflict_resolved_accepts_manual_resolution() {
    let (dir, mut repo, service) = create_text_conflict();
    git_support::write_file(dir.path(), "same.txt", "manual\n");

    let snapshot = service
        .mark_conflict_resolved(&mut repo, Path::new("same.txt"))
        .unwrap();

    assert!(snapshot.conflicts.is_empty());
    git_support::assert_file_text(dir.path(), "same.txt", "manual\n");
    service
        .commit(&mut repo, &CommitMessage::new("manual resolution"))
        .unwrap();
    assert!(service.status_full(&repo).unwrap().is_empty());
}

#[test]
fn resolve_modify_delete_conflict_can_keep_or_delete_file() {
    let (dir, mut repo, service) = create_modify_delete_conflict();
    service
        .resolve_conflict_with_side(
            &mut repo,
            Path::new("same.txt"),
            ConflictResolutionSide::Ours,
        )
        .unwrap();
    git_support::assert_file_text(dir.path(), "same.txt", "main\n");
    assert!(service.conflicts(&repo).unwrap().is_empty());

    let (dir, mut repo, service) = create_modify_delete_conflict();
    service
        .resolve_conflict_with_side(
            &mut repo,
            Path::new("same.txt"),
            ConflictResolutionSide::Theirs,
        )
        .unwrap();
    assert!(!dir.path().join("same.txt").exists());
    assert!(service.conflicts(&repo).unwrap().is_empty());
}

#[test]
fn resolve_conflict_rejects_non_conflicted_path() {
    let (dir, mut repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    let error = service
        .resolve_conflict_with_side(
            &mut repo,
            Path::new("same.txt"),
            ConflictResolutionSide::Ours,
        )
        .unwrap_err()
        .to_string();

    assert!(error.contains("不存在冲突"));
}

#[test]
fn conflict_file_view_parses_multiple_text_blocks_and_starts_with_base_result() {
    let (_dir, repo, service) = create_multi_block_text_conflict();

    let view = service
        .conflict_file_view(&repo, Path::new("same.txt"))
        .unwrap();

    assert_eq!(view.kind, crate::ConflictFileKind::Text);
    assert_eq!(view.blocks.len(), 2);
    assert_eq!(view.ours_text, "start\nmain-one\nmiddle\nmain-two\nend\n");
    assert_eq!(
        view.theirs_text,
        "start\nfeature-one\nmiddle\nfeature-two\nend\n"
    );
    assert_eq!(view.blocks[0].ours, "main-one\n");
    assert_eq!(view.blocks[0].theirs, "feature-one\n");
    assert_eq!(view.blocks[0].base.as_deref(), Some("one\n"));
    assert_eq!(view.blocks[1].ours, "main-two\n");
    assert_eq!(view.blocks[1].theirs, "feature-two\n");
    assert_eq!(view.draft, "start\none\nmiddle\ntwo\nend\n");
    assert_eq!(view.draft_status, crate::ConflictDraftStatus::Clean);
    assert_eq!(view.unresolved_block_count(), 2);
    assert!(view.requires_resolution_confirmation());
}

#[test]
fn conflict_file_view_block_actions_update_draft_and_shift_ranges() {
    let (_dir, repo, service) = create_multi_block_text_conflict();

    let mut view = service
        .conflict_file_view(&repo, Path::new("same.txt"))
        .unwrap();
    view.apply_block_resolution(0, crate::ConflictBlockResolution::Theirs);
    view.apply_block_resolution(1, crate::ConflictBlockResolution::BothOursFirst);

    assert_eq!(
        view.draft,
        "start\nfeature-one\nmiddle\nmain-two\nfeature-two\nend\n"
    );
    assert_eq!(
        view.blocks[0].status,
        crate::ConflictBlockStatus::Resolved(crate::ConflictBlockResolution::Theirs)
    );
    assert_eq!(
        view.blocks[1].status,
        crate::ConflictBlockStatus::Resolved(crate::ConflictBlockResolution::BothOursFirst)
    );
    assert_eq!(view.draft_status, crate::ConflictDraftStatus::Dirty);
    assert!(!view.requires_resolution_confirmation());
}

#[test]
fn ignoring_a_block_preserves_draft_and_marks_it_handled() {
    let (_dir, repo, service) = create_multi_block_text_conflict();

    let mut view = service
        .conflict_file_view(&repo, Path::new("same.txt"))
        .unwrap();
    let original = view.draft.clone();

    view.ignore_block(0);

    assert_eq!(view.draft, original);
    assert_eq!(view.unresolved_block_count(), 1);
    assert_eq!(view.ignored_block_count(), 1);
    assert_eq!(view.handled_block_count(), 1);
    assert_eq!(view.blocks[0].status, crate::ConflictBlockStatus::Ignored);
    assert!(view.requires_resolution_confirmation());
}

#[test]
fn apply_conflict_draft_writes_file_but_keeps_conflict_unresolved() {
    let (dir, mut repo, service) = create_text_conflict();

    let mut view = service
        .conflict_file_view(&repo, Path::new("same.txt"))
        .unwrap();
    view.apply_block_resolution(0, crate::ConflictBlockResolution::Theirs);
    let snapshot = service
        .apply_conflict_draft(&mut repo, Path::new("same.txt"), &view.draft)
        .unwrap();

    git_support::assert_file_text(dir.path(), "same.txt", "feature\n");
    assert_eq!(snapshot.conflicts, vec!["same.txt".to_string()]);
    assert_eq!(
        service.conflicts(&repo).unwrap(),
        vec!["same.txt".to_string()]
    );
}

#[test]
fn apply_conflict_draft_and_resolve_clears_conflict_and_allows_commit() {
    let (dir, mut repo, service) = create_text_conflict();

    let view = service
        .conflict_file_view(&repo, Path::new("same.txt"))
        .unwrap();
    let snapshot = service
        .apply_conflict_draft_and_resolve(&mut repo, Path::new("same.txt"), &view.draft)
        .unwrap();

    git_support::assert_file_text(dir.path(), "same.txt", "base\n");
    assert!(snapshot.conflicts.is_empty());
    let committed = service
        .commit(&mut repo, &CommitMessage::new("resolve from workbench"))
        .unwrap();
    assert!(!committed.merge_in_progress);
    let commit = repo.head().unwrap().peel_to_commit().unwrap();
    assert_eq!(commit.parent_count(), 2);
}

#[test]
fn mark_conflict_file_with_missing_side_as_unsupported() {
    let (_dir, repo, service) = create_modify_delete_conflict();

    let view = service
        .conflict_file_view(&repo, Path::new("same.txt"))
        .unwrap();

    assert_eq!(view.kind, crate::ConflictFileKind::Unsupported);
    assert!(view.blocks.is_empty());
    assert!(view.fallback_reason.is_some());
}

#[test]
fn intellij_external_merge_writes_result_and_clears_conflict() {
    let (dir, mut repo, service) = create_text_conflict();
    let tool = fake_idea_tool(dir.path(), "copy_theirs");
    let _env = IdeaEnvGuard::set(&tool);

    let snapshot = service
        .resolve_conflict_with_intellij_idea(&mut repo, Path::new("same.txt"))
        .unwrap();

    assert!(snapshot.conflicts.is_empty());
    git_support::assert_file_text(dir.path(), "same.txt", "feature\n");
    service
        .commit(&mut repo, &CommitMessage::new("resolve with intellij"))
        .unwrap();
}

#[test]
fn intellij_external_merge_errors_when_result_file_is_missing() {
    let (dir, mut repo, service) = create_text_conflict();
    let tool = fake_idea_tool(dir.path(), "no_result");
    let _env = IdeaEnvGuard::set(&tool);

    let error = service
        .resolve_conflict_with_intellij_idea(&mut repo, Path::new("same.txt"))
        .unwrap_err()
        .to_string();

    assert!(error.contains("IntelliJ IDEA 合并未生成结果文件"));
    assert_eq!(service.conflicts(&repo).unwrap(), vec!["same.txt"]);
}

#[test]
fn intellij_external_merge_errors_when_tool_exits_with_failure() {
    let (dir, mut repo, service) = create_text_conflict();
    let tool = fake_idea_tool(dir.path(), "fail");
    let _env = IdeaEnvGuard::set(&tool);

    let error = service
        .resolve_conflict_with_intellij_idea(&mut repo, Path::new("same.txt"))
        .unwrap_err()
        .to_string();

    assert!(error.contains("IntelliJ IDEA 合并工具退出失败"));
    assert_eq!(service.conflicts(&repo).unwrap(), vec!["same.txt"]);
}

#[test]
fn intellij_external_merge_rejects_modify_delete_conflict() {
    let (dir, mut repo, service) = create_modify_delete_conflict();
    let tool = fake_idea_tool(dir.path(), "copy_theirs");
    let _env = IdeaEnvGuard::set(&tool);

    let error = service
        .resolve_conflict_with_intellij_idea(&mut repo, Path::new("same.txt"))
        .unwrap_err()
        .to_string();

    assert!(error.contains("暂不能用 IntelliJ IDEA 三方合并"));
    assert_eq!(service.conflicts(&repo).unwrap(), vec!["same.txt"]);
}

#[test]
fn intellij_external_merge_handles_chinese_paths() {
    let (dir, mut repo, service) = create_named_text_conflict("目录/同名.txt");
    let tool = fake_idea_tool(dir.path(), "copy_theirs");
    let _env = IdeaEnvGuard::set(&tool);

    let snapshot = service
        .resolve_conflict_with_intellij_idea(&mut repo, Path::new("目录/同名.txt"))
        .unwrap();

    assert!(snapshot.conflicts.is_empty());
    git_support::assert_file_text(dir.path(), "目录/同名.txt", "feature\n");
}

#[test]
fn parse_diff3_treats_separator_like_content_as_content() {
    // BASE 段里出现 `========`（RST/Markdown 风格下划线）时，
    // 不能被误判为 `=======` 块边界（整行精确匹配，非前缀匹配）。
    let text = "before\n<<<<<<< OURS\nours line\n||||||| BASE\nbase line\n========\n=======\n>>>>>>> THEIRS\nafter\n";
    let (draft, ours_text, theirs_text, blocks) = parse_diff3_conflict_text(text).unwrap();

    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].base.as_deref(), Some("base line\n========\n"));
    assert_eq!(blocks[0].ours, "ours line\n");
    assert_eq!(blocks[0].theirs, "");
    // 结果以共同祖先起步，来源栏保持各自版本。
    assert_eq!(draft, "before\nbase line\n========\nafter\n");
    assert_eq!(ours_text, "before\nours line\nafter\n");
    assert_eq!(theirs_text, "before\nafter\n");
}

#[test]
fn parse_diff3_rejects_marker_prefixed_content_as_marker() {
    // 以标记为前缀的正文行（如 `<<<<<<< OTHER`）不能当作 OURS 开始标记。
    let text = "intro\n<<<<<<< OTHER branch\ntail\n";
    let (draft, _, _, blocks) = parse_diff3_conflict_text(text).unwrap();

    assert!(blocks.is_empty());
    assert_eq!(draft, text);
}

#[test]
fn parse_diff3_supports_crlf_endings() {
    let text =
        "a\r\n<<<<<<< OURS\r\no\r\n||||||| BASE\r\nb\r\n=======\r\nt\r\n>>>>>>> THEIRS\r\nz\r\n";
    let (draft, _, _, blocks) = parse_diff3_conflict_text(text).unwrap();

    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0].ours, "o\r\n");
    assert_eq!(blocks[0].theirs, "t\r\n");
    assert_eq!(draft, "a\r\nb\r\nz\r\n");
}

#[test]
fn conflict_diff3_text_returns_marker_text_for_text_conflict() {
    let (_dir, repo, service) = create_multi_block_text_conflict();

    let text = service
        .conflict_diff3_text(&repo, Path::new("same.txt"))
        .unwrap();

    // diff3 四类标记齐全，且两侧改动内容都在。
    assert!(text.contains("<<<<<<< OURS"));
    assert!(text.contains("||||||| BASE"));
    assert!(text.contains("======="));
    assert!(text.contains(">>>>>>> THEIRS"));
    assert!(text.contains("main-one"));
    assert!(text.contains("feature-one"));
}

#[test]
fn conflict_diff3_text_rejects_non_conflicted_path() {
    let (dir, repo, service) = git_support::init_repo();
    git_support::write_file(dir.path(), "same.txt", "base\n");
    git_support::commit_all(&repo, "initial");

    let error = service
        .conflict_diff3_text(&repo, Path::new("same.txt"))
        .unwrap_err()
        .to_string();

    assert!(error.contains("不存在冲突"));
}

#[test]
fn conflict_sources_keep_original_versions_and_map_after_non_conflicting_insertions() {
    let (dir, mut repo, service) = git_support::init_repo();
    let middle = (0..20).map(|i| format!("unchanged-{i}\n")).collect::<String>();
    let base = format!("header\n{middle}base-value\nfooter\n");
    let theirs = format!("header\nincoming-only\n{middle}theirs-value\nfooter\n");
    let ours = format!("header\n{middle}ours-value\nfooter\n");
    git_support::write_file(dir.path(), "same.txt", &base);
    git_support::commit_all(&repo, "base");
    service.create_branch(&mut repo, &BranchName::new("feature")).unwrap();
    service.checkout_branch(&mut repo, &BranchName::new("feature")).unwrap();
    git_support::write_file(dir.path(), "same.txt", &theirs);
    git_support::commit_all(&repo, "feature");
    service.checkout_branch(&mut repo, &BranchName::new("main")).unwrap();
    git_support::write_file(dir.path(), "same.txt", &ours);
    git_support::commit_all(&repo, "main");
    assert!(matches!(service.merge_branch(&mut repo, &BranchName::new("feature")), Err(GitError::Conflicts(_))));
    let view = service.conflict_file_view(&repo, Path::new("same.txt")).unwrap();
    assert_eq!(view.ours_text, ours);
    assert_eq!(view.theirs_text, theirs);
    assert_eq!(view.draft, format!("header\nincoming-only\n{middle}base-value\nfooter\n"));
    for block in &view.blocks {
        assert_eq!(&view.ours_text[block.ours_start..block.ours_end], block.ours);
        assert_eq!(&view.theirs_text[block.theirs_start..block.theirs_end], block.theirs);
    }
}

fn create_bytes_conflict(
    path: &str,
    base: &[u8],
    ours: &[u8],
    theirs: &[u8],
) -> (TempDir, Repository, GitService) {
    let (dir, mut repo, service) = git_support::init_repo();
    let full = dir.path().join(path);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&full, base).unwrap();
    git_support::commit_all(&repo, "base");

    service
        .create_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    service
        .checkout_branch(&mut repo, &BranchName::new("feature"))
        .unwrap();
    fs::write(&full, theirs).unwrap();
    git_support::commit_all(&repo, "feature");

    service
        .checkout_branch(&mut repo, &BranchName::new("main"))
        .unwrap();
    fs::write(&full, ours).unwrap();
    git_support::commit_all(&repo, "main");

    let error = service
        .merge_branch(&mut repo, &BranchName::new("feature"))
        .unwrap_err();
    assert!(matches!(error, GitError::Conflicts(_)));
    (dir, repo, service)
}

#[test]
fn gbk_properties_conflict_opens_in_visual_editor_and_saves_in_gbk() {
    let path = "src/main/resources/config.properties";
    let base_text = "# 数据库配置\nspring.datasource.url=jdbc:mysql://127.0.0.1:3306/app\ndb.remark=默认库\n";
    let ours_text = "# 数据库配置\nspring.datasource.url=jdbc:mysql://10.0.0.1:3306/app\ndb.remark=主库\n";
    let theirs_text = "# 数据库配置\nspring.datasource.url=jdbc:mysql://192.168.1.1:3306/app\ndb.remark=从库\n";

    let (base_bytes, _, base_err) = GB18030.encode(base_text);
    let (ours_bytes, _, ours_err) = GB18030.encode(ours_text);
    let (theirs_bytes, _, theirs_err) = GB18030.encode(theirs_text);
    assert!(!base_err && !ours_err && !theirs_err);

    let (dir, mut repo, service) =
        create_bytes_conflict(path, &base_bytes, &ours_bytes, &theirs_bytes);

    let mut view = service.conflict_file_view(&repo, Path::new(path)).unwrap();
    assert_eq!(view.kind, crate::ConflictFileKind::Text);
    assert_eq!(view.encoding.as_deref(), Some("GB18030/GBK"));
    assert_eq!(view.ours_text, ours_text);
    assert_eq!(view.theirs_text, theirs_text);
    assert_eq!(view.blocks.len(), 1);
    assert!(view.blocks[0].ours.contains("主库"));
    assert!(view.blocks[0].theirs.contains("从库"));

    // AI 合并建议读取的 diff3 文本同样应按 GB18030 解码成功。
    let diff3 = service.conflict_diff3_text(&repo, Path::new(path)).unwrap();
    assert!(diff3.contains("<<<<<<< OURS"));
    assert!(diff3.contains("主库"));
    assert!(diff3.contains("从库"));

    // 应用并解决后，工作区落盘字节必须保持 GB18030 编码，不能悄悄变成 UTF-8。
    view.apply_block_resolution(0, crate::ConflictBlockResolution::Theirs);
    let snapshot = service
        .apply_conflict_draft_and_resolve(&mut repo, Path::new(path), &view.draft)
        .unwrap();
    assert!(snapshot.conflicts.is_empty());
    let written = fs::read(dir.path().join(path)).unwrap();
    assert_eq!(written, theirs_bytes.as_ref());
    assert!(std::str::from_utf8(&written).is_err());
}

#[test]
fn windows1252_properties_conflict_decodes_and_rejects_unmappable_save() {
    let path = "config.properties";
    let base_text = "greeting=café\ncity=Köln\n";
    let ours_text = "greeting=café\ncity=München\n";
    let theirs_text = "greeting=café\ncity=Zürich\n";

    let (base_bytes, _, base_err) = WINDOWS_1252.encode(base_text);
    let (ours_bytes, _, ours_err) = WINDOWS_1252.encode(ours_text);
    let (theirs_bytes, _, theirs_err) = WINDOWS_1252.encode(theirs_text);
    assert!(!base_err && !ours_err && !theirs_err);

    let (dir, mut repo, service) =
        create_bytes_conflict(path, &base_bytes, &ours_bytes, &theirs_bytes);

    let mut view = service.conflict_file_view(&repo, Path::new(path)).unwrap();
    assert_eq!(view.kind, crate::ConflictFileKind::Text);
    assert_eq!(view.encoding.as_deref(), Some("windows-1252"));
    assert_eq!(view.ours_text, ours_text);
    assert_eq!(view.theirs_text, theirs_text);

    // 写入包含无法用 windows-1252 表示的汉字时，必须拒绝写盘，不能写出 &#xxxx; 实体。
    let err = service
        .apply_conflict_draft(&mut repo, Path::new(path), "greeting=café\ncity=北京\n")
        .unwrap_err();
    assert!(err.is_message(
        domain_ui_resources::CONFLICT_DRAFT_CONTAINS_UNMAPPABLE_CHARACTERS_FOR_ENCODING.key
    ));
    assert!(err.display_in(crate::language::Language::ZhCn).contains("windows-1252"));
    assert!(err.display_in(crate::language::Language::En).contains("windows-1252"));

    // 正常选择传入侧后，落盘字节必须与原 windows-1252 一致。
    view.apply_block_resolution(0, crate::ConflictBlockResolution::Theirs);
    let snapshot = service
        .apply_conflict_draft_and_resolve(&mut repo, Path::new(path), &view.draft)
        .unwrap();
    assert!(snapshot.conflicts.is_empty());
    assert_eq!(fs::read(dir.path().join(path)).unwrap(), theirs_bytes.as_ref());
}

#[test]
fn big5_conflict_decodes_and_writes_back_in_big5() {
    let path = "messages.properties";
    let base_text = "title=中文設定\nmode=預設\n";
    let ours_text = "title=中文設定\nmode=主要\n";
    let theirs_text = "title=中文設定\nmode=備援\n";

    let (base_bytes, _, base_err) = BIG5.encode(base_text);
    let (ours_bytes, _, ours_err) = BIG5.encode(ours_text);
    let (theirs_bytes, _, theirs_err) = BIG5.encode(theirs_text);
    assert!(!base_err && !ours_err && !theirs_err);

    let (dir, mut repo, service) =
        create_bytes_conflict(path, &base_bytes, &ours_bytes, &theirs_bytes);

    let mut view = service.conflict_file_view(&repo, Path::new(path)).unwrap();
    assert_eq!(view.kind, crate::ConflictFileKind::Text);
    assert_eq!(view.encoding.as_deref(), Some("Big5"));
    assert_eq!(view.ours_text, ours_text);
    assert_eq!(view.theirs_text, theirs_text);

    view.apply_block_resolution(0, crate::ConflictBlockResolution::Ours);
    service
        .apply_conflict_draft_and_resolve(&mut repo, Path::new(path), &view.draft)
        .unwrap();
    assert_eq!(fs::read(dir.path().join(path)).unwrap(), ours_bytes.as_ref());
}

#[test]
fn mixed_utf8_and_gbk_conflict_falls_back_gracefully_and_allows_idea() {
    let path = "mixed.properties";
    let base_bytes = b"key=base\n";
    let ours_bytes = "key=主分支配置\n".as_bytes();
    let (theirs_bytes, _, err) = GB18030.encode("key=特性分支配置\n");
    assert!(!err);

    let (dir, mut repo, service) =
        create_bytes_conflict(path, base_bytes, ours_bytes, &theirs_bytes);

    // 跨编码冲突不应返回 Err 卡死工作台，而应降级为 Unsupported 视图以保留快捷解决与 IDEA。
    let view = service.conflict_file_view(&repo, Path::new(path)).unwrap();
    assert_eq!(view.kind, crate::ConflictFileKind::Unsupported);
    assert!(view.encoding.is_none());
    let reason = view.fallback_reason.as_deref().unwrap();
    assert_eq!(
        crate::ui_i18n::message_key(reason).as_deref(),
        Some(domain_ui_resources::CONFLICT_TEXT_ENCODING_UNSUPPORTED_USE_EXTERNAL_OR_QUICK_RESOLUTION.key)
    );
    assert!(
        crate::ui_i18n::resolve_in(crate::language::Language::ZhCn, reason)
            .contains("IntelliJ IDEA")
    );
    assert!(
        crate::ui_i18n::resolve_in(crate::language::Language::En, reason)
            .contains("IntelliJ IDEA")
    );

    // AI 合并建议对混编码返回明确本地化错误。
    let ai_err = service
        .conflict_diff3_text(&repo, Path::new(path))
        .unwrap_err();
    assert!(ai_err.is_message(
        domain_ui_resources::UNSUPPORTED_CONFLICT_TEXT_ENCODING_AI_MERGE_UNAVAILABLE.key
    ));

    // IDEA 外部合并直接读写原始字节，跨编码冲突下仍应能正常调用并完成解决。
    let tool = fake_idea_tool(dir.path(), "copy_theirs");
    let _env = IdeaEnvGuard::set(&tool);
    let snapshot = service
        .resolve_conflict_with_intellij_idea(&mut repo, Path::new(path))
        .unwrap();
    assert!(snapshot.conflicts.is_empty());
    assert_eq!(fs::read(dir.path().join(path)).unwrap(), theirs_bytes.as_ref());
}

#[test]
fn non_utf8_worktree_only_stash_conflict_loads_without_utf8_error() {
    let (dir, repo, service) = git_support::init_repo();
    let (gbk_markers, _, err) = GB18030.encode(
        "<<<<<<< Updated upstream\n配置=旧值\n=======\n配置=新值\n>>>>>>> Stashed changes\n",
    );
    assert!(!err);
    fs::write(dir.path().join("config.properties"), &gbk_markers).unwrap();

    let view = service
        .conflict_file_view(&repo, Path::new("config.properties"))
        .unwrap();
    assert_eq!(view.kind, crate::ConflictFileKind::WorktreeOnly);
    assert!(view.fallback_reason.is_some());
}
