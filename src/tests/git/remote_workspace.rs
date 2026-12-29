use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};

use tempfile::TempDir;

use super::*;
use crate::git::test_support::git_test_support::{cli_init, git as cli, git_command, write_file};
use crate::types::{
    ChangeState, CommitRefKind, DiffEncodingChoice, DiffLineKind, DiffScope, HistoryScope,
};

#[path = "remote_workspace_guards.rs"]
mod guards;

#[derive(Default)]
struct Local {
    disconnect_on_add: bool,
    writes: AtomicUsize,
    deny_metadata: bool,
    fixture_root: Option<std::path::PathBuf>,
    before_git: Option<fn(&Path, &[&str])>,
}

impl RemoteExecutor for Local {
    fn git(&self, workdir: &str, args: &[&str], stdin: &[u8]) -> Result<CommandOutput> {
        if let Some(before) = self.before_git {
            before(Path::new(workdir), args);
        }
        if args.contains(&"add") {
            self.writes.fetch_add(1, Ordering::SeqCst);
            if self.disconnect_on_add {
                return Err(GitError::WorkflowCancelled);
            }
        }
        // 隔离边界应当是临时仓库的父目录，允许在它的子目录中向上发现仓库。
        let root = self.fixture_root.as_deref().unwrap_or_else(|| Path::new(workdir));
        let mut child = git_command(root)
            .current_dir(workdir)
            .env("GIT_ALLOW_PROTOCOL", "file")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child.stdin.take().unwrap().write_all(stdin)?;
        let output = child.wait_with_output()?;
        Ok(CommandOutput {
            status: output.status.code().unwrap_or(-1),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn regular_file_size(&self, workdir: &str, path: &str) -> Result<Option<u64>> {
        if self.deny_metadata {
            return Ok(None);
        }
        let mut file = Path::new(workdir).to_path_buf();
        for part in path.split('/') {
            file.push(part);
            if fs::symlink_metadata(&file)?.file_type().is_symlink() {
                return Ok(None);
            }
        }
        let meta = fs::symlink_metadata(file)?;
        Ok(meta.is_file().then_some(meta.len()))
    }
}

fn repo(format: &str) -> (TempDir, String, Local) {
    let dir = TempDir::new().unwrap();
    cli_init(dir.path(), format);
    let exec = Local::default();
    let root = open(&exec, dir.path().to_str().unwrap()).unwrap();
    (dir, root, exec)
}

fn apply(
    exec: &Local,
    root: &str,
    previous: &RemoteSnapshot,
    action: WriteAction,
) -> RemoteSnapshot {
    write(exec, root, &previous.revision, &action).unwrap();
    snapshot(exec, root).unwrap()
}

#[test]
fn messages_are_bilingual_and_never_echo_credentials() {
    crate::ui_i18n::validate(messages::ALL).unwrap();
    let failure = CommandOutput {
        status: 128,
        stdout: Vec::new(),
        stderr: b"fatal: Authentication failed for https://secret@host/".to_vec(),
    };
    let err = command_failure("fetch", &failure);
    assert!(err.is_message(messages::AUTH.key));
    assert!(!err.to_string().contains("secret"));
    let git = CommandOutput {
        stderr: b"Author identity unknown".to_vec(),
        ..failure
    };
    assert!(command_failure("commit", &git).is_message(messages::IDENTITY.key));
}

#[test]
fn porcelain_preserves_literal_names_and_rename_order_and_rejects_truncation() {
    let id = "a".repeat(40);
    let prefix = format!("# branch.oid {id}\0# branch.head main\0");
    let old = " old\nfile [*].rs";
    let new = "-new\tfile\\.rs ";
    let row = format!("2 RM N... 100644 100644 100644 {id} {id} R098 {new}\0{old}\0");
    let conflict = format!("u UU N... 100644 100644 100644 100644 {id} {id} {id} 冲突\0");
    let data = format!("{prefix}{row}{conflict}? :(glob)**\0");
    let status = status::Status::parse(data.as_bytes()).unwrap();
    assert_eq!(status.files[new].old_path.as_deref(), Some(old));
    assert_eq!(status.files[new].change.staged, Some(ChangeState::Renamed));
    assert_eq!(
        status.files[new].change.unstaged,
        Some(ChangeState::Modified)
    );
    assert_eq!(status.conflicts(), ["冲突"]);
    assert_eq!(
        write::pathspec(&status, &[new.into()], false).unwrap(),
        format!("{old}\0{new}\0").as_bytes()
    );
    assert_eq!(
        write::pathspec(&status, &[new.into()], true).unwrap(),
        format!("{new}\0").as_bytes()
    );
    assert_eq!(
        write::pathspec(&status, &[":(glob)**".into()], true).unwrap(),
        b":(glob)**\0"
    );
    assert!(status::Status::parse(&data.as_bytes()[..data.len() - 1]).is_err());
    assert!(
        status::Status::parse(
            format!("{prefix}2 R. N... 100644 100644 100644 {id} {id} R100 new\0").as_bytes()
        )
        .is_err()
    );
    let mut invalid = prefix.into_bytes();
    invalid.extend_from_slice(b"? broken-\xff\0");
    assert!(status::Status::parse(&invalid).unwrap().lossy);
}

#[test]
fn raw_commit_records_preserve_parents_bodies_and_old_then_new_order() {
    let a = "1".repeat(64);
    let b = "2".repeat(64);
    let c = "3".repeat(64);
    let mut log = [
        a.as_str(),
        &format!("{b} {c}"),
        "-1",
        "A",
        "a@x",
        "C",
        "c@x",
        "s",
        "s\n\nbody\n",
    ]
    .join("\0");
    log.push('\0');
    let commits = history::parse_log(log.as_bytes(), BTreeMap::new()).unwrap();
    assert_eq!(commits[0].message, "s\n\nbody\n");
    assert_eq!(commits[0].parents, [b.clone(), c]);
    assert_eq!(commits[0].time, -1);
    assert!(history::parse_log(log.trim_end_matches('\0').as_bytes(), BTreeMap::new()).is_err());
    let data = format!(":100644 100644 {a} {b} R089\0 -before\t\0after\n新\0");
    let deltas = history::parse_deltas(data.as_bytes()).unwrap();
    assert_eq!(deltas[0].file.old_path.as_deref(), Some(" -before\t"));
    assert_eq!(deltas[0].file.path, "after\n新");
    assert_eq!(deltas[0].file.status, ChangeState::Renamed);
    for bad in [
        "-n",
        "HEAD",
        "HEAD:secret",
        "01234567",
        &"0".repeat(40),
        &"f".repeat(41),
    ] {
        assert!(oid(bad).is_err());
    }
    for bad in [
        "",
        "/abs",
        "./a",
        "../a",
        "a/../b",
        "a//b",
        "a/",
        "C:/x",
        ".git/HEAD",
        "a\0b",
    ] {
        assert!(check_path(bad).is_err());
    }
}

#[test]
fn patch_parsing_respects_hunk_ranges_encoding_and_literal_header_like_content() {
    let patch = b"diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -2,2 +2,2 @@ f\n same\r\n--- data\n+++ data\n@@ -20,0 +21 @@\n+\t\xd6\xd0\xce\xc4\n\\ No newline at end of file\n";
    let (lines, info) = diff::parse_patch(patch, DiffEncodingChoice::Gb18030, false).unwrap();
    assert_eq!(lines[4].content, "same");
    assert_eq!(lines[5].kind, DiffLineKind::Removed);
    assert_eq!(lines[5].old_lineno, Some(3));
    assert_eq!(lines[6].content, "++ data");
    assert_eq!(lines[6].new_lineno, Some(3));
    assert_eq!(lines[8].content, "    中文");
    assert_eq!(lines[8].hunk_index, 2);
    assert_eq!(lines[8].new_lineno, Some(21));
    assert!(!info.lossy);
    assert!(
        diff::parse_patch(patch, DiffEncodingChoice::Utf8, false)
            .unwrap()
            .1
            .lossy
    );
    assert!(diff::parse_patch(b"@@ -1 +1 @@\n-a\n", DiffEncodingChoice::Auto, false).is_err());
}

#[test]
fn bare_is_rejected_empty_worktree_open_normalizes_subdir_and_stages_only_literals() {
    let (dir, root, exec) = repo("sha1");
    let bare = TempDir::new().unwrap();
    cli(bare.path(), &["init", "--bare", "--template="]);
    assert!(open(&exec, bare.path().to_str().unwrap()).is_err());
    let nested = dir.path().join("nested");
    fs::create_dir(&nested).unwrap();
    let nested_exec = Local {
        fixture_root: Some(dir.path().to_owned()),
        ..Local::default()
    };
    assert_eq!(open(&nested_exec, nested.to_str().unwrap()).unwrap(), root);
    assert!(snapshot(&nested_exec, nested.to_str().unwrap()).is_err());
    let initial = snapshot(&exec, &root).unwrap();
    assert!(initial.snapshot.path.as_os_str().is_empty());
    assert_eq!(initial.snapshot.head.as_deref(), Some("main"));
    assert!(
        history(&exec, &root, HistoryScope::CurrentBranch, None, 0, 5)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        write(
            &exec,
            &root,
            &initial.revision,
            &WriteAction::Commit("x".into())
        ),
        Err(GitError::EmptyCommit)
    ));
    let path = "nested/-[A] 文.txt";
    write_file(dir.path(), path, "one\ntwo\n");
    write_file(dir.path(), "nested/-A 文.txt", "do not touch\n");
    let before = snapshot(&exec, &root).unwrap();
    let shown = diff(
        &exec,
        &root,
        path,
        DiffScope::Unstaged,
        false,
        false,
        DiffEncodingChoice::Auto,
    )
    .unwrap();
    assert!(shown.untracked);
    assert_eq!(shown.new_size, Some(8));
    assert_eq!(shown.lines.last().unwrap().content, "two");
    let staged = apply(&exec, &root, &before, WriteAction::Stage(vec![path.into()]));
    assert_eq!(
        staged
            .snapshot
            .changes
            .iter()
            .filter(|e| e.staged.is_some())
            .count(),
        1
    );
    let unstaged = apply(
        &exec,
        &root,
        &staged,
        WriteAction::Unstage(vec![path.into()]),
    );
    assert_eq!(unstaged.snapshot.changes, before.snapshot.changes);
    assert!(dir.path().join(path).is_file());
    let denied = Local {
        deny_metadata: true,
        before_git: Some(|_, args| assert!(!args.contains(&"hash-object"))),
        ..Local::default()
    };
    let unverified = snapshot(&denied, &root).unwrap();
    assert_eq!(unverified.snapshot.changes, before.snapshot.changes);
    let stage = WriteAction::Stage(vec![path.into()]);
    let err = write(&denied, &root, &unverified.revision, &stage).unwrap_err();
    assert!(err.is_message(messages::SPECIAL.key));
    assert!(
        write(
            &denied,
            &root,
            &before.revision,
            &WriteAction::Stage(vec![path.into()])
        )
        .is_err()
    );
    assert_eq!(denied.writes.load(Ordering::SeqCst), 0);
    assert!(
        diff(
            &denied,
            &root,
            path,
            DiffScope::Unstaged,
            false,
            false,
            DiffEncodingChoice::Auto
        )
        .is_err()
    );
    let offline = Local {
        disconnect_on_add: true,
        ..Local::default()
    };
    assert!(matches!(
        write(
            &offline,
            &root,
            &before.revision,
            &WriteAction::Stage(vec![path.into()])
        ),
        Err(GitError::WorkflowCancelled)
    ));
    assert_eq!(offline.writes.load(Ordering::SeqCst), 1);
}

#[test]
fn recursive_staged_and_history_diffs_stop_before_patch() {
    let (dir, root, exec) = repo("sha1");
    let repo = dir.path();
    write_file(repo, "item", "original\n");
    write_file(repo, "source", "renamed\n");
    cli(repo, &["add", "-A"]);
    cli(repo, &["commit", "-m", "initial"]);
    fs::remove_file(repo.join("item")).unwrap();
    cli(repo, &["mv", "source", "destination"]);
    for name in ["item", "source"] {
        write_file(repo, &format!("{name}/child"), "separate file\n");
    }
    cli(repo, &["add", "-A"]);

    // 删除路径和重命名的旧路径都可能递归命中子文件，拒绝前不应生成补丁。
    let preflight = Local {
        before_git: Some(|_, args| {
            assert!(!args.contains(&"--patch"));
            assert!(!args.iter().any(|arg| arg.starts_with("--unified=")));
        }),
        ..Local::default()
    };
    let staged = |exec: &Local, path: &str| {
        diff(
            exec,
            &root,
            path,
            DiffScope::Staged,
            false,
            false,
            DiffEncodingChoice::Auto,
        )
    };
    for name in ["item", "destination"] {
        let err = staged(&preflight, name).unwrap_err();
        assert!(err.is_message(messages::PATH.key));
    }
    let child = staged(&exec, "item/child").unwrap();
    assert!(child.lines.iter().any(|l| l.content == "separate file"));
    cli(repo, &["commit", "-m", "replace files with directories"]);
    let oid = cli(repo, &["rev-parse", "HEAD"]);
    for name in ["item", "destination"] {
        let err = commit_diff(
            &preflight,
            &root,
            oid.trim(),
            name,
            false,
            false,
            DiffEncodingChoice::Auto,
        )
        .unwrap_err();
        assert!(err.is_message(messages::PATH.key));
    }
}

#[test]
fn worktree_diff_checks_paths_before_and_during_patch() {
    let (dir, root, exec) = repo("sha1");
    let repo = dir.path();
    write_file(repo, "item", "original\n");
    cli(repo, &["add", "item"]);
    cli(repo, &["commit", "-m", "initial"]);
    fs::remove_file(repo.join("item")).unwrap();
    write_file(repo, "item/child", "unrelated\n");
    let show = |exec: &Local| {
        diff(
            exec,
            &root,
            "item",
            DiffScope::Unstaged,
            false,
            false,
            DiffEncodingChoice::Auto,
        )
    };
    let deletion = show(&exec).unwrap();
    assert!(deletion.lines.iter().any(|l| l.content == "original"));
    assert!(!deletion.lines.iter().any(|l| l.content == "unrelated"));

    // 子文件进入意向暂存后，diff -- item 仍只有一条统计，但路径变成了 item/child。
    let before_stat = Local {
        before_git: Some(|repo, args| {
            if args.contains(&"--numstat") {
                assert!(!args.contains(&"--patch"));
                cli(repo, &["add", "-N", "item/child"]);
            }
        }),
        ..Local::default()
    };
    let err = show(&before_stat).unwrap_err();
    assert!(err.is_message(messages::PATH.key));
    cli(repo, &["reset", "--quiet", "HEAD", "--", "item"]);
    let before_patch = Local {
        before_git: Some(|repo, args| {
            if args.contains(&"--patch") {
                cli(repo, &["add", "-N", "item/child"]);
            }
        }),
        ..Local::default()
    };
    let err = show(&before_patch).unwrap_err();
    assert!(err.is_message(messages::STALE.key));
}

#[test]
fn numstat_preserves_empty_untracked_binary_and_ignored_diffs() {
    let (dir, root, exec) = repo("sha1");
    let repo = dir.path();
    write_file(repo, "text", "a b\n");
    cli(repo, &["add", "text"]);
    cli(repo, &["commit", "-m", "initial"]);
    write_file(repo, "text", "a  b\n");
    write_file(repo, "empty", "");
    fs::write(repo.join("blob"), b"\0binary").unwrap();
    let show = |path: &str| {
        diff(
            &exec,
            &root,
            path,
            DiffScope::Unstaged,
            false,
            true,
            DiffEncodingChoice::Auto,
        )
        .unwrap()
    };
    let empty = show("empty");
    assert!(empty.untracked && !empty.is_binary && empty.new_size == Some(0));
    let binary = show("blob");
    assert!(binary.untracked && binary.is_binary && binary.lines.is_empty());
    let ignored = show("text");
    assert!(!ignored.is_binary && ignored.lines.is_empty());
}

#[test]
fn sha256_commit_rename_history_and_file_diffs_preserve_metadata() {
    let (dir, root, exec) = repo("sha256");
    let before = "old [x].txt";
    let after = "new [x].txt";
    write_file(dir.path(), before, "a\nb\nc\nd\ne\nf\n");
    cli(dir.path(), &["add", "-A"]);
    cli(dir.path(), &["commit", "-m", "initial"]);
    let initial = cli(dir.path(), &["rev-parse", "HEAD"]);
    assert_eq!(
        commit_files(&exec, &root, initial.trim()).unwrap()[0].status,
        ChangeState::Added
    );
    assert!(commit_files(&exec, &root, &initial[..40]).is_err());
    cli(dir.path(), &["mv", before, after]);
    write_file(dir.path(), after, "a\nb\nC\nd\ne\nf\n");
    cli(dir.path(), &["add", "-A"]);
    let staged = snapshot(&exec, &root).unwrap();
    assert_eq!(
        staged.snapshot.changes[0].staged,
        Some(ChangeState::Renamed)
    );
    let shown = diff(
        &exec,
        &root,
        after,
        DiffScope::Staged,
        true,
        false,
        DiffEncodingChoice::Auto,
    )
    .unwrap();
    assert_eq!(shown.old_size, Some(12));
    assert_eq!(shown.new_size, Some(12));
    assert!(
        shown
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Added && l.new_lineno == Some(3))
    );
    let committed = apply(
        &exec,
        &root,
        &staged,
        WriteAction::Commit("rename\n\n正文".into()),
    );
    assert!(committed.snapshot.changes.is_empty());
    cli(dir.path(), &["tag", "-a", "tag,1", "-m", "test"]);
    let log = history(&exec, &root, HistoryScope::AllRefs, Some(after), 0, 10).unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].oid.len(), 64);
    assert_eq!(log[0].parents, [initial.trim()]);
    assert!(
        log[0]
            .refs
            .iter()
            .any(|r| r.kind == CommitRefKind::Tag && r.name == "tag,1")
    );
    assert_eq!(
        history(&exec, &root, HistoryScope::CurrentBranch, None, 1, 1).unwrap()[0].oid,
        initial.trim()
    );
    let files = commit_files(&exec, &root, &log[0].oid).unwrap();
    assert_eq!(files[0].old_path.as_deref(), Some(before));
    let changed = commit_diff(
        &exec,
        &root,
        &log[0].oid,
        after,
        false,
        false,
        DiffEncodingChoice::Auto,
    )
    .unwrap();
    assert!(
        changed
            .lines
            .iter()
            .any(|l| l.kind == DiffLineKind::Added && l.content == "C")
    );
}
