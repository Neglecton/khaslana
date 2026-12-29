use super::commit_all;
use crate::code_index::{
    PipelineOptions, RunOutcome, commit_index_path, ensure_commit_index, guard_commit_snapshot,
    open_read_only_if_exists, prune_commit_snapshots, run_index,
};
use crate::git::test_support::git_test_support::{init_repo, write_file};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::AtomicBool};

fn build_snapshot(data: &Path, repo: &Path, oid: &str) -> PathBuf {
    let db = commit_index_path(data, repo, oid).unwrap();
    assert!(ensure_commit_index(repo, oid, &db, &AtomicBool::new(false)).unwrap());
    db
}

#[test]
fn gc_only_counts_verified_snapshots_and_never_recursively_removes_unknown_files() {
    let (dir, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_file(root, "lib.rs", "fn original() {}\n");
    let valid = commit_all(&repo, "valid");
    let db = build_snapshot(data.path(), root, &valid);
    let cache = db.parent().unwrap().parent().unwrap();
    let mut protected = HashSet::new();
    let mut untouched = Vec::new();

    // 即使目录名来自真实提交，也必须验证数据库身份。伪造的受保护项不能挤掉真快照。
    for (key, value) in [("mode", "incremental"), ("branch", valid.as_str()),
        ("repo_path", "elsewhere"), ("repo_name", "foreign")] {
        write_file(root, "lib.rs", &format!("fn changed_{key}() {{}}\n"));
        let oid = commit_all(&repo, key);
        let other = build_snapshot(data.path(), root, &oid);
        rusqlite::Connection::open(&other).unwrap()
            .execute("UPDATE meta SET value=?1 WHERE key=?2", [value, key]).unwrap();
        protected.insert(oid);
        untouched.push(other);
    }
    let mixed_oid = commit_all(&repo, "mixed");
    let mixed = build_snapshot(data.path(), root, &mixed_oid);
    let note = mixed.with_file_name("notes.txt");
    fs::write(&note, b"preserve").unwrap();
    protected.insert(mixed_oid);
    untouched.push(mixed);
    let stub_oid = commit_all(&repo, "stub");
    let stub = commit_index_path(data.path(), root, &stub_oid).unwrap();
    fs::write(&stub, b"not a database").unwrap();
    protected.insert(stub_oid);
    untouched.push(stub);
    for name in ["other".to_owned(), valid[..8].to_owned(), "f".repeat(64)] {
        let folder = cache.join(&name);
        fs::create_dir(&folder).unwrap();
        fs::copy(&db, folder.join("index.db")).unwrap();
        protected.insert(name);
        untouched.push(folder.join("index.db"));
    }
    assert_eq!(prune_commit_snapshots(data.path(), root, &protected, 1), 0);
    assert!(db.is_file());
    assert_eq!(prune_commit_snapshots(data.path(), root, &HashSet::new(), 0), 1);
    assert!(!db.parent().unwrap().exists());
    assert!(untouched.iter().all(|path| path.is_file()));
    assert_eq!(fs::read(note).unwrap(), b"preserve");
}

#[cfg(any(unix, windows))]
#[test]
fn gc_does_not_follow_a_link_to_an_otherwise_valid_snapshot() {
    let (dir, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(dir.path(), "lib.rs", "fn linked() {}\n");
    let oid = commit_all(&repo, "linked");
    let db = build_snapshot(data.path(), dir.path(), &oid);
    let folder = db.parent().unwrap();
    let outside = data.path().join("outside");
    fs::rename(folder, &outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, folder).unwrap();
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_dir(&outside, folder) {
        // 未开启开发者模式的 Windows 普通账户可能缺少创建符号链接的权限。
        if error.raw_os_error() == Some(1314) { return; }
        panic!("{error}");
    }
    assert_eq!(prune_commit_snapshots(data.path(), dir.path(), &HashSet::new(), 0), 0);
    assert!(crate::code_index::existing_commit_snapshot(data.path(), dir.path(), &oid).is_none());
    assert!(folder.is_symlink() && outside.join("index.db").is_file());
}

#[test]
fn protected_commits_and_shared_guards_survive_gc_and_can_be_released_independently() {
    let (dir, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(dir.path(), "lib.rs", "fn original() {}\n");
    let first = commit_all(&repo, "protected");
    let first_db = build_snapshot(data.path(), dir.path(), &first);
    let active = commit_all(&repo, "active");
    let active_db = build_snapshot(data.path(), dir.path(), &active);
    let spare = commit_all(&repo, "spare");
    let spare_db = build_snapshot(data.path(), dir.path(), &spare);
    let guard = guard_commit_snapshot(&active_db).unwrap();
    let second = guard_commit_snapshot(&active_db).unwrap();
    let protected = HashSet::from([first]);
    assert_eq!(prune_commit_snapshots(data.path(), dir.path(), &protected, 2), 1);
    assert!(first_db.is_file() && active_db.is_file() && !spare_db.exists());
    drop(guard);
    assert_eq!(prune_commit_snapshots(data.path(), dir.path(), &protected, 0), 0);
    drop(second);
    assert_eq!(prune_commit_snapshots(data.path(), dir.path(), &protected, 0), 1);
    assert!(first_db.is_file() && !active_db.exists());
    // 路径解析与建库之间发生过 GC，建库仍能在锁内安全重建。
    assert!(ensure_commit_index(dir.path(), &active, &active_db, &AtomicBool::new(false)).unwrap());
    assert!(active_db.is_file());
}

#[test]
fn deletion_gate_blocks_readers_and_cache_hits_even_after_inner_locks_are_closed() {
    let (dir, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(dir.path(), "lib.rs", "fn cached() {}\n");
    let oid = commit_all(&repo, "cached");
    let db = build_snapshot(data.path(), dir.path(), &oid);
    let root = db.parent().unwrap().parent().unwrap();
    // 模拟 Windows 回收中已关闭目录内句柄、尚未移除目录的阶段。
    let gate = fs::File::options().read(true).write(true).open(root.join("gc.lock")).unwrap();
    gate.try_lock().unwrap();
    assert!(guard_commit_snapshot(&db).is_err());
    assert!(ensure_commit_index(dir.path(), &oid, &db, &AtomicBool::new(false)).is_err());
    drop(gate);
    assert!(ensure_commit_index(dir.path(), &oid, &db, &AtomicBool::new(false)).unwrap());
}

#[test]
fn snapshot_gc_child() {
    let Some(data) = std::env::var_os("KLADO_TEST_SNAPSHOT_GC_DATA") else { return; };
    let repo = std::env::var_os("KLADO_TEST_SNAPSHOT_GC_REPO").unwrap();
    let expected: usize = std::env::var("KLADO_TEST_SNAPSHOT_GC_EXPECTED").unwrap().parse().unwrap();
    assert_eq!(prune_commit_snapshots(Path::new(&data), Path::new(&repo), &HashSet::new(), 0), expected);
}

#[test]
fn another_process_cannot_collect_a_live_snapshot() {
    use std::process::Command;
    use std::time::{Duration, Instant};
    let (dir, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    write_file(dir.path(), "lib.rs", "fn shared() {}\n");
    let oid = commit_all(&repo, "shared");
    let db = build_snapshot(data.path(), dir.path(), &oid);
    let run_gc = |expected: usize| {
        let module = module_path!().split_once("::").unwrap().1;
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.arg("--exact").arg(format!("{module}::snapshot_gc_child")).arg("--quiet")
            .env("KLADO_TEST_SNAPSHOT_GC_DATA", data.path())
            .env("KLADO_TEST_SNAPSHOT_GC_REPO", dir.path())
            .env("KLADO_TEST_SNAPSHOT_GC_EXPECTED", expected.to_string());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            if Instant::now() >= deadline {
                child.kill().ok();
                child.wait().ok();
                panic!("GC 不应阻塞等待评审释放快照");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let guard = guard_commit_snapshot(&db).unwrap();
    run_gc(0);
    assert!(db.is_file());
    drop(guard);
    run_gc(1);
    assert!(!db.exists());
}

#[test]
fn replacing_a_folder_with_a_file_preserves_incremental_structure_and_definitions() {
    let (dir, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    let root = dir.path();
    let workspace = data.path().join("workspace.db");
    let index_workspace = || {
        let mut options = PipelineOptions::new(Arc::new(AtomicBool::new(false)), Box::new(|_| {}));
        assert!(matches!(run_index(root, &workspace, false, &mut options).unwrap(), RunOutcome::Completed(_)));
    };
    for i in 0..5 {
        write_file(root, &format!("src/keep{i}.rs"), &format!("fn keep{i}() {{}}\n"));
    }
    let old = "src/feature.rs/inner.rs";
    write_file(root, old, "fn old_feature() {}\n");
    let before = commit_all(&repo, "folder");
    let base = build_snapshot(data.path(), root, &before);
    index_workspace();

    fs::remove_file(root.join(old)).unwrap();
    fs::remove_dir(root.join("src/feature.rs")).unwrap();
    let mut index = repo.index().unwrap();
    index.remove_path(Path::new(old)).unwrap();
    index.write().unwrap();
    write_file(root, "src/feature.rs", "pub fn new_feature() {}\n");
    let after = commit_all(&repo, "file");
    let snapshot = commit_index_path(data.path(), root, &after).unwrap();
    let mut checked_base = false;
    assert!(crate::code_index::ensure_commit_index_with_progress(
        root, &after, &snapshot, &AtomicBool::new(false), &mut |progress| {
            if progress.phase == crate::code_index::IndexPhase::Parse && !checked_base {
                assert_eq!(prune_commit_snapshots(data.path(), root, &HashSet::new(), 0), 0);
                assert!(base.is_file(), "增量解析期间必须保留基准快照");
                checked_base = true;
            }
        },
    ).unwrap());
    assert!(checked_base);
    index_workspace();

    for (db, key, expected) in [(&workspace, "mode", "incremental"), (&snapshot, "reused_files", "5")] {
        let store = open_read_only_if_exists(db).unwrap().unwrap();
        let conn = store.connection();
        let value: String = conn.query_row("SELECT value FROM meta WHERE key=?1", [key], |row| row.get(0)).unwrap();
        assert_eq!(value, expected, "应走增量路径");
        let count: i64 = conn.query_row(
            "SELECT count(*) FROM nodes f
             JOIN edges parent ON parent.target_id=f.id AND parent.type='CONTAINS_FILE'
             JOIN edges def ON def.source_id=f.id AND def.type='DEFINES'
             JOIN nodes symbol ON symbol.id=def.target_id AND symbol.name='new_feature'
             WHERE f.label='File' AND f.file_path='src/feature.rs'", [], |row| row.get(0),
        ).unwrap();
        assert_eq!(count, 1, "新文件应连接父目录和函数定义");
        let stale: i64 = conn.query_row(
            "SELECT count(*) FROM nodes WHERE (label='Folder' AND name='feature.rs') OR file_path=?1",
            [old], |row| row.get(0),
        ).unwrap();
        assert_eq!(stale, 0);
    }
}
