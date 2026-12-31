use super::*;
use super::IndexAvailability::*;
use crate::git::test_support::git_test_support::{cli_repo, commit_all, init_repo, write_file};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::fs;

fn workspace(data: &Path, root: &Path) -> PathBuf {
    open_index_db_path(data, &crate::ai::review_store::repo_key(&root.to_string_lossy())).unwrap()
}

fn run(root: &Path, db: &Path, full: bool) -> usize {
    let total = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&total);
    let mut options = PipelineOptions::new(Arc::new(AtomicBool::new(false)), Box::new(move |p| {
        if p.phase == IndexPhase::Parse { count.fetch_max(p.total, Ordering::Relaxed); }
    }));
    run_index(root, db, full, &mut options).unwrap();
    total.load(Ordering::Relaxed)
}

fn ensure(data: &Path, root: &Path, oid: &str, allow_full: bool) -> (IndexAvailability, usize) {
    let mut parsed = 0;
    let state = ensure_wiki_index(data, root, oid, allow_full, &AtomicBool::new(false), &mut |p| {
        if p.phase == IndexPhase::Parse { parsed = parsed.max(p.total); }
    }).unwrap();
    (state, parsed)
}

fn inventory(data: &Path) -> Vec<PathBuf> {
    fn walk(path: &Path, result: &mut Vec<PathBuf>) {
        for entry in path.read_dir().unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() { walk(&path, result); }
            result.push(path);
        }
    }
    let mut result = Vec::new();
    walk(data, &mut result);
    result.sort();
    result
}

#[test]
fn probe_does_not_create_anything_and_workspace_snapshot_reuse_is_bidirectional() {
    for format in ["sha1", "sha256"] {
        let (dir, repo, _) = cli_repo(format);
        let data = tempfile::tempdir().unwrap();
        let root = dir.path();
        let data = data.path();
        write_file(root, "lib.rs", "fn target() {}\nfn caller() { target(); }\n");
        write_file(root, "readme.md", "text");
        let oid = commit_all(&repo, "version").to_string();
        assert_eq!(probe_index(data, root, &oid).unwrap(), NeedsConfirmation);
        assert_eq!(ensure(data, root, &oid, false), (NeedsConfirmation, 0));
        assert!(probe_index(data, root, "../../outside").is_err());
        assert!(inventory(data).is_empty());
        let db = workspace(data, root);
        assert_eq!(run(root, &db, false), 1);
        let files = inventory(data);
        assert_eq!(probe_index(data, root, &oid).unwrap(), Syncable);
        assert_eq!(inventory(data), files);
        assert_eq!(ensure(data, root, &oid, false), (Ready, 0));
        let (snapshot, guard) = existing_commit_snapshot(data, root, &oid).unwrap();
        assert_ne!(snapshot, db);
        let files = inventory(data);
        assert_eq!(probe_index(data, root, &oid).unwrap(), Ready);
        assert_eq!(inventory(data), files);
        let previous = index_generation(&snapshot).unwrap();
        assert_eq!(ensure(data, root, &oid, false), (Ready, 0));
        assert_eq!(index_generation(&snapshot).unwrap(), previous);
        assert_eq!(prune_commit_snapshots(data, root, &Default::default(), 0), 0);
        drop(guard);
        let fresh = tempfile::tempdir().unwrap();
        assert_eq!(ensure(fresh.path(), root, &oid, true), (Ready, 1));
        let canonical = root.canonicalize().unwrap();
        let back = workspace(fresh.path(), &canonical);
        assert_eq!(run(&canonical, &back, false), 0);
        assert_eq!(read_index_stats(&back).unwrap().unwrap().calls, 1);
        assert_eq!(run(root, &back, true), 1);
    }
}

#[test]
fn dirty_staged_untracked_renamed_and_deleted_files_never_enter_snapshot() {
    let (dir, repo, _) = init_repo();
    let root = dir.path();
    let data = tempfile::tempdir().unwrap();
    let data = data.path();
    let db = workspace(data, root);
    for name in ["stable", "dirty", "staged", "deleted", "renamed", "eol"] {
        write_file(root, &format!("{name}.rs"), &format!("fn original_{name}() {{}}\n"));
    }
    let oid = commit_all(&repo, "target").to_string();
    write_file(root, "dirty.rs", "fn secret_dirty() {}\n");
    write_file(root, "staged.rs", "fn secret_staged() {}\n");
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("staged.rs")).unwrap();
    index.write().unwrap();
    write_file(root, "untracked.rs", "fn secret_untracked() {}\n");
    fs::remove_file(root.join("deleted.rs")).unwrap();
    fs::rename(root.join("renamed.rs"), root.join("other.rs")).unwrap();
    write_file(root, "eol.rs", "fn original_eol() {}\r\n");
    run(root, &db, false);
    let generation = index_generation(&db).unwrap();
    assert_eq!(ensure(data, root, &oid, false), (Ready, 5));
    let (snapshot, _guard) = existing_commit_snapshot(data, root, &oid).unwrap();
    assert!(search_symbols(&snapshot, "secret", 30).unwrap().is_empty());
    assert_eq!(search_symbols(&snapshot, "original", 30).unwrap().len(), 6);
    assert_eq!(find_symbol_candidates(&snapshot, "original_renamed").unwrap()[0].file_path, "renamed.rs");
    assert_eq!(index_generation(&db).unwrap(), generation);
    assert_eq!(search_symbols(&db, "secret", 30).unwrap().len(), 3);
}

#[test]
fn same_size_and_time_do_not_reuse_changed_bytes_and_legacy_requires_consent() {
    let (dir, repo, _) = init_repo();
    let root = dir.path();
    let data = tempfile::tempdir().unwrap();
    let data = data.path();
    let db = workspace(data, root);
    write_file(root, "lib.rs", "fn aaa() {}\n");
    let oid = commit_all(&repo, "original").to_string();
    run(root, &db, true);
    let path = root.join("lib.rs");
    let mtime = path.metadata().unwrap().modified().unwrap();
    write_file(root, "lib.rs", "fn bbb() {}\n");
    fs::File::options().write(true).open(&path).unwrap().set_times(fs::FileTimes::new().set_modified(mtime)).unwrap();
    let DetailOutcome::Found(detail) = symbol_detail(&db, Some(root), "aaa").unwrap() else { panic!() };
    assert!(detail.source.is_none());
    assert_eq!(detail.source_freshness, "content_changed");
    assert_eq!(run(root, &db, false), 1);
    assert_eq!(search_symbols(&db, "bbb", 10).unwrap().len(), 1);
    assert_eq!(ensure(data, root, &oid, false), (NeedsConfirmation, 0));
    assert_eq!(ensure(data, root, &oid, true), (Ready, 1));
    let snapshot = commit_index_path(data, root, &oid).unwrap();
    let conn = rusqlite::Connection::open(&snapshot).unwrap();
    conn.execute_batch("DELETE FROM meta WHERE key='parse_format'; UPDATE file_hashes SET sha256='' ").unwrap();
    drop(conn);
    let old = fs::read(&snapshot).unwrap();
    assert_eq!(probe_index(data, root, &oid).unwrap(), NeedsConfirmation);
    assert_eq!(ensure(data, root, &oid, false), (NeedsConfirmation, 0));
    assert_eq!(fs::read(&snapshot).unwrap(), old);
    let cancelled = AtomicBool::new(false);
    assert_eq!(ensure_wiki_index(data, root, &oid, true, &cancelled, &mut |event| {
        if event.phase == IndexPhase::Write { cancelled.store(true, Ordering::Relaxed); }
    }).unwrap(), Incomplete);
    assert_eq!(fs::read(&snapshot).unwrap(), old);
    assert_eq!(ensure(data, root, &oid, true), (Ready, 1));
    assert_eq!(probe_index(data, root, &oid).unwrap(), Ready);
    assert_eq!(ensure(data, root, &oid, false), (Ready, 0));
}

#[test]
fn incomplete_and_invalid_databases_are_distinct_from_missing() {
    let (dir, repo, _) = init_repo();
    let root = dir.path();
    let data = tempfile::tempdir().unwrap();
    let data = data.path();
    write_file(root, "lib.rs", "fn original() {}\n");
    let oid = commit_all(&repo, "original").to_string();
    assert_eq!(ensure(data, root, &oid, true), (Ready, 1));
    let snapshot = commit_index_path(data, root, &oid).unwrap();
    let conn = rusqlite::Connection::open(&snapshot).unwrap();
    conn.execute_batch("UPDATE nodes SET properties=json_set(properties,'$.coverage.status','read_failed') WHERE label='File'").unwrap();
    assert_eq!(probe_index(data, root, &oid).unwrap(), Incomplete);
    assert!(existing_commit_snapshot(data, root, &oid).is_none());
    assert_eq!(ensure(data, root, &oid, false), (NeedsConfirmation, 0));
    conn.execute_batch("UPDATE meta SET value='somewhere-else' WHERE key='repo_path'").unwrap();
    drop(conn);
    assert!(probe_index(data, root, &oid).is_err());
    assert!(ensure_wiki_index(data, root, &oid, true, &AtomicBool::new(false), &mut |_| {}).is_err());
    fs::write(&snapshot, b"bad database").unwrap();
    assert!(probe_index(data, root, &oid).is_err());
    assert!(ensure_wiki_index(data, root, &oid, true, &AtomicBool::new(false), &mut |_| {}).is_err());
    assert_eq!(fs::read(&snapshot).unwrap(), b"bad database");
}

// 按限定名、文件、行号、属性和边比较。数据库自增编号不属于跨版本身份。
fn equivalent(db: &Path) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
    let store = open_read_only_if_exists(db).unwrap().unwrap();
    let query = |sql: &str| store.connection().prepare(sql).unwrap().query_map([], |r| r.get::<_, String>(0))
        .unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
    let nodes = query("SELECT json_array(label,qualified_name,file_path,start_line,end_line,properties)
        FROM nodes ORDER BY qualified_name");
    let edges = query("SELECT json_array(s.qualified_name,t.qualified_name,e.type,e.properties)
        FROM edges e JOIN nodes s ON s.id=e.source_id JOIN nodes t ON t.id=e.target_id ORDER BY 1");
    let raw = query("SELECT json_array(path,hex(data)) FROM file_parses ORDER BY path");
    let mut hits: Vec<_> = search_symbols(db, "Child", 20).unwrap().into_iter().map(|h| h.qualified_name).collect();
    hits.sort();
    (nodes, edges, raw, hits)
}

#[test]
fn unchanged_children_gain_and_lose_ambiguous_relationships_like_clean_full_builds() {
    let (dir, repo, _) = init_repo();
    let root = dir.path();
    let data = tempfile::tempdir().unwrap();
    let history = tempfile::tempdir().unwrap();
    let db = workspace(data.path(), root);
    write_file(root, "Child.java", "class Unrelated {} class Child extends Base implements Api {}
");
    write_file(root, "caller.rs", "fn caller() { target(); }
");
    for step in 0..=4 {
        if step != 0 {
            let folder = if step == 1 || step == 4 { "a" } else { "b" };
            for (name, text) in [("Base.java", "class Base {} interface Api {}
"), ("target.rs", "fn target() {}
")] {
                let path = format!("{folder}/{name}");
                if step <= 2 { write_file(root, &path, text); }
                else {
                    fs::remove_file(root.join(&path)).unwrap();
                    let mut index = repo.index().unwrap();
                    index.remove_path(Path::new(&path)).unwrap();
                    index.write().unwrap();
                }
            }
        }
        let oid = commit_all(&repo, "change candidates").to_string();
        let parsed = if step <= 2 { 2 } else { 0 };
        assert_eq!(run(root, &db, false), parsed);
        assert_eq!(ensure(history.path(), root, &oid, step == 0), (Ready, parsed));
        let (snapshot, _guard) = existing_commit_snapshot(history.path(), root, &oid).unwrap();
        let fresh = tempfile::tempdir().unwrap();
        let independent = workspace(fresh.path(), root);
        run(root, &independent, true);
        assert_eq!(equivalent(&db), equivalent(&independent));
        let clean_history = tempfile::tempdir().unwrap();
        ensure(clean_history.path(), root, &oid, true);
        let (clean, _guard) = existing_commit_snapshot(clean_history.path(), root, &oid).unwrap();
        assert_eq!(equivalent(&snapshot), equivalent(&clean));
        for path in [&db, &snapshot] {
            let graph = CodeIndexStore::open(path).unwrap().load_graph().unwrap();
            let expected = usize::from(step == 1 || step == 3);
            for kind in [EdgeType::Calls, EdgeType::Inherits, EdgeType::Implements] {
                let edges: Vec<_> = graph.edges.iter().filter(|edge| edge.etype == kind).collect();
                assert_eq!(edges.len(), expected, "{kind:?}, step={step}");
                if expected == 1 && kind != EdgeType::Calls { assert_eq!(graph.get(edges[0].source).name, "Child"); }
            }
            let coverage = read_index_stats(path).unwrap().unwrap().coverage;
            assert_eq!(coverage["unresolved_calls"], 1 - expected);
        }
    }
}

#[test]
fn exact_file_limit_is_inclusive_and_excess_never_creates_a_database() {
    let (dir, repo, _) = init_repo();
    let data = tempfile::tempdir().unwrap();
    let data = data.path();
    let mut tree = repo.treebuilder(None).unwrap();
    let blob = repo.blob(b"entry").unwrap();
    let sig = repo.signature().unwrap();
    tree.insert("ignored.png", blob, 0o100644).unwrap();
    for i in 1..=MAX_INDEX_FILES+1 {
        tree.insert(format!("f{i}.txt"), blob, 0o100644).unwrap();
        if i < MAX_INDEX_FILES-1 { continue; }
        let tree = repo.find_tree(tree.write().unwrap()).unwrap();
        let oid = repo.commit(None, &sig, &sig, "limit", &tree, &[]).unwrap().to_string();
        let expected = if i > MAX_INDEX_FILES { LimitExceeded } else { NeedsConfirmation };
        assert_eq!(probe_index(data, dir.path(), &oid).unwrap(), expected);
        if expected == LimitExceeded {
            assert_eq!(ensure(data, dir.path(), &oid, true), (LimitExceeded, 0));
            assert_eq!(probe_index(data, dir.path(), &oid).unwrap(), LimitExceeded);
            assert!(inventory(data).is_empty());
        }
    }
}

#[test]
fn resource_versions_guard_same_size_edits_rebuilds_and_unrelated_publications() {
    crate::ui_i18n::validate(&[reuse::MISMATCH, reuse::INVALID]).unwrap();
    let (dir, repo, _) = init_repo();
    let root = dir.path();
    let data = tempfile::tempdir().unwrap();
    let db = workspace(data.path(), root);
    let cancelled = AtomicBool::new(false);
    write_file(root, "one.xml", "<old/>");
    write_file(root, "two.xml", "<two/>");
    let oid = commit_all(&repo, "xml").to_string();
    run(root, &db, true);
    let path = root.join("one.xml");
    let modified = path.metadata().unwrap().modified().unwrap();
    let initial = index_resource_version(&db, root, None, "one.xml").unwrap();
    assert!(initial.matches_bytes(b"<old/>"));
    write_file(root, "one.xml", "<new/>");
    fs::File::options().write(true).open(&path).unwrap().set_times(fs::FileTimes::new().set_modified(modified)).unwrap();
    assert!(!index_resource_is_current(&db, root, &initial).unwrap());
    assert!(publish_index_resource_version(&db, root, &initial, &cancelled).unwrap().is_none());
    let v = index_resource_version(&db, root, None, "one.xml").unwrap();
    let v = publish_index_resource_version(&db, root, &v, &cancelled).unwrap().unwrap();
    let other = index_resource_version(&db, root, None, "two.xml").unwrap();
    assert!(publish_index_resource_version(&db, root, &other, &AtomicBool::new(true)).unwrap().is_none());
    publish_index_resource_version(&db, root, &other, &cancelled).unwrap().unwrap();
    assert!(index_resource_is_current(&db, root, &v).unwrap());
    assert_eq!(index_generation(&db).unwrap().as_ref(), Some(&v.generation));
    run(root, &db, true);
    assert!(!index_resource_is_current(&db, root, &v).unwrap());
    assert!(publish_index_resource_version(&db, root, &v, &cancelled).unwrap().is_none());
    assert_eq!(ensure(data.path(), root, &oid, true), (Ready, 0));
    let (snapshot, _guard) = existing_commit_snapshot(data.path(), root, &oid).unwrap();
    let fixed = index_resource_version(&snapshot, root, Some(&oid), "one.xml").unwrap();
    assert!(fixed.matches_bytes(b"<old/>"));
    let fixed = publish_index_resource_version(&snapshot, root, &fixed, &cancelled).unwrap().unwrap();
    assert!(index_resource_is_current(&snapshot, root, &fixed).unwrap());
    rusqlite::Connection::open(&snapshot).unwrap().execute("DELETE FROM meta WHERE key='parse_format'", []).unwrap();
    assert_eq!(ensure(data.path(), root, &oid, true), (Ready, 0));
    assert!(!index_resource_is_current(&snapshot, root, &fixed).unwrap());
    assert!(publish_index_resource_version(&snapshot, root, &fixed, &cancelled).unwrap().is_none());
}

#[test]
fn cancelled_waiter_and_lost_baseline_cannot_authorize_a_rebuild() {
    let (dir, repo, _) = init_repo();
    let root = dir.path();
    let data = tempfile::tempdir().unwrap();
    let data = data.path();
    let db = workspace(data, root);
    write_file(root, "lib.rs", "fn original() {}
");
    let oid = commit_all(&repo, "target").to_string();
    run(root, &db, false);
    assert_eq!(probe_index(data, root, &oid).unwrap(), Syncable);
    let owner = jobs::repository_lock(data, root, &oid, &AtomicBool::new(false), &mut |_| {}, true).unwrap().unwrap();
    assert_eq!(probe_index(data, root, &oid).unwrap(), Building);
    assert!(remove_workspace_index(root, &db).is_err());
    let cancelled = AtomicBool::new(false);
    let wait = || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !owner.subscribed() && std::time::Instant::now() < deadline { std::thread::yield_now(); }
        assert!(owner.subscribed());
    };
    std::thread::scope(|scope| {
        let thread = scope.spawn(|| ensure_wiki_index(data, root, &oid, true, &cancelled, &mut |_| {}).unwrap());
        wait();
        cancelled.store(true, Ordering::Relaxed);
        assert_eq!(thread.join().unwrap(), Incomplete);
        assert!(!owner.subscribed());
    });
    let owner = Some(owner);
    std::thread::scope(|scope| {
        let thread = scope.spawn(|| ensure(data, root, &oid, false));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !owner.as_ref().unwrap().subscribed() && std::time::Instant::now() < deadline { std::thread::yield_now(); }
        assert!(owner.as_ref().unwrap().subscribed());
        fs::remove_file(&db).unwrap();
        drop(owner);
        assert_eq!(thread.join().unwrap(), (NeedsConfirmation, 0));
    });
    assert!(existing_commit_snapshot(data, root, &oid).is_none());
    assert_eq!(probe_index(data, root, &oid).unwrap(), NeedsConfirmation);
}

#[test]
fn competing_process() {
    let Some(data) = std::env::var_os("KLADO_SHARED_INDEX_DIR") else { return; };
    let data = Path::new(&data);
    let root = std::env::var_os("KLADO_SHARED_INDEX_REPO").unwrap();
    let root = Path::new(&root);
    let oid = std::env::var("KLADO_SHARED_INDEX_COMMIT").unwrap();
    assert_eq!(probe_index(data, root, &oid).unwrap(), Building);
    fs::write(data.join("entered"), b"ready").unwrap();
    if std::env::var_os("KLADO_WORKSPACE_WAITER").is_some() {
        let db = workspace(data, root);
        assert_eq!(run(root, &db, false), 0);
        assert_eq!(read_index_stats(&db).unwrap().unwrap().symbols, 1);
    } else {
        assert_eq!(ensure(data, root, &oid, false), (Ready, 0));
    }
}

#[test]
fn separate_processes_in_either_order_only_parse_once() {
    use std::time::{Duration, Instant};
    let (dir, repo, _) = init_repo();
    let root = dir.path();
    write_file(root, "lib.rs", "fn original() {}
");
    let oid = commit_all(&repo, "original").to_string();
    for workspace_first in [true, false] {
        let data = tempfile::tempdir().unwrap();
        let data = data.path();
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "code_index::shared_tests::competing_process", "--quiet"])
            .env("KLADO_SHARED_INDEX_DIR", data).env("KLADO_SHARED_INDEX_REPO", root).env("KLADO_SHARED_INDEX_COMMIT", &oid);
        if !workspace_first { cmd.env("KLADO_WORKSPACE_WAITER", "1"); }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let child = Arc::new(std::sync::Mutex::new(None));
        let started = child.clone();
        let marker = data.join("entered");
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut start = move |event: IndexProgress| {
            if event.phase == IndexPhase::Parse && event.done == 0 {
                assert_eq!(event.total, 1);
                *started.lock().unwrap() = Some(cmd.spawn().unwrap());
                while !marker.is_file() && Instant::now() < deadline { std::thread::sleep(Duration::from_millis(10)); }
                assert!(marker.is_file());
            }
        };
        if workspace_first {
            let mut options = PipelineOptions::new(Arc::new(AtomicBool::new(false)), Box::new(start));
            run_index(root, &workspace(data, root), false, &mut options).unwrap();
        } else {
            assert_eq!(ensure_wiki_index(data, root, &oid, true, &AtomicBool::new(false), &mut start).unwrap(), Ready);
        }
        let mut child = child.lock().unwrap().take().unwrap();
        loop {
            if let Some(status) = child.try_wait().unwrap() { assert!(status.success()); break; }
            if Instant::now() >= deadline {
                child.kill().ok();
                child.wait().ok();
                panic!("跨进程等待未结束");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let db = workspace(data, root);
        let other = db.with_file_name("notes.txt");
        fs::write(&other, "keep").unwrap();
        remove_workspace_index(root, &db).unwrap();
        assert!(!db.exists() && other.exists());
        assert_eq!(probe_index(data, root, &oid).unwrap(), Ready);
    }
}

#[test]
fn shared_progress_keeps_build_alive_when_owner_cancels() {
    let (dir, repo, _) = init_repo();
    let root = dir.path();
    let data = tempfile::tempdir().unwrap();
    let data = data.path();
    write_file(root, "lib.rs", "fn original() {}
");
    let oid = commit_all(&repo, "target").to_string();
    let cancel = AtomicBool::new(false);
    let (started, wait) = std::sync::mpsc::channel();
    let (listening, received) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let task = scope.spawn(|| {
            let flag = &cancel;
            ensure_wiki_index(data, root, &oid, true, flag, &mut move |p| {
                if p.phase == IndexPhase::Parse && p.done == 0 {
                    started.send(()).unwrap();
                    received.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
                    flag.store(true, Ordering::Relaxed);
                }
            }).unwrap()
        });
        wait.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        let mut sent = false;
        let state = ensure_wiki_index(data, root, &oid, false, &AtomicBool::new(false), &mut |event| {
            if !sent && event.phase == IndexPhase::Parse { sent = true; listening.send(()).unwrap(); }
        }).unwrap();
        assert!(sent);
        assert_eq!(task.join().unwrap(), Incomplete);
        assert_eq!(state, Ready);
    });
}
