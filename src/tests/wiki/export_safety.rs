use std::fs;
use std::path::Path;

use crate::types::domain_ui_resources;
use crate::wiki::export::export_wiki_records_to_dir;
use crate::wiki::store::{
    WikiStore, acquire_wiki_process_lock, acquire_wiki_write_lock, clear_repo_wiki_data,
    wiki_db_path,
};
use crate::wiki::{WikiPageKind, WikiPageStatus, WikiStateRecord, WikiSymbolNoteRecord};

use super::sample_page;

fn state_for(repo: &Path) -> WikiStateRecord {
    WikiStateRecord {
        repo_path: repo.to_string_lossy().into_owned(),
        ..Default::default()
    }
}

fn symbol(name: &str, slug: &str) -> WikiSymbolNoteRecord {
    WikiSymbolNoteRecord {
        qualified_name: name.into(),
        symbol_name: name.into(),
        symbol_kind: "Function".into(),
        file_path: "src/lib.rs".into(),
        start_line: 1,
        end_line: 2,
        blob_oid: String::new(),
        module_slug: slug.into(),
        base_commit_oid: String::new(),
        language: "zh-CN".into(),
        model: "test".into(),
        prompt_version: 1,
        status: WikiPageStatus::Ready,
        markdown: format!("[module](klado-wiki://{slug})"),
        verified_citations: Vec::new(),
        invalid_citations: Vec::new(),
        error_message: String::new(),
        generated_at_millis: 1,
        updated_at_millis: 1,
    }
}

#[test]
fn export_isolates_repeated_runs_and_rolls_back_only_its_own_files() {
    let repo = tempfile::tempdir().unwrap();
    let parent = repo.path().join("docs");
    fs::create_dir_all(parent.join("pages")).unwrap();
    fs::write(parent.join("README.md"), "user readme").unwrap();
    fs::write(parent.join("pages/home.md"), "user page").unwrap();
    fs::write(parent.join("symbols"), "user file").unwrap();
    let state = state_for(repo.path());
    let mut page = sample_page("home", WikiPageKind::Overview, "", &[]);
    page.markdown = "[src](klado-src://src/a%20b.rs#L7)".into();
    let export = |pages: &[crate::wiki::WikiPageRecord]| {
        export_wiki_records_to_dir(repo.path(), &state, pages, &[], None, &parent)
    };
    let first = export(std::slice::from_ref(&page)).unwrap().output_dir;
    let second = export(std::slice::from_ref(&page)).unwrap().output_dir;
    assert_ne!(first, second);
    for site in [&first, &second] {
        assert_eq!(site.parent(), Some(parent.as_path()));
        assert!(site.join("README.md").is_file());
        let body = fs::read_to_string(site.join("pages/home.md")).unwrap();
        assert!(body.contains("[src](../../../src/a%20b.rs#L7)"));
    }

    // 重复主键迫使第二次创建同一路径失败，此时首个页面已经写出。
    let entries = || {
        fs::read_dir(&parent)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let before = entries();
    let err = export(&[page.clone(), page]).unwrap_err();
    assert_eq!(
        err.message_key(),
        Some(domain_ui_resources::WIKI_EXPORT_IO_FAILED.key)
    );
    assert_eq!(entries(), before);
    assert_eq!(
        fs::read_to_string(parent.join("README.md")).unwrap(),
        "user readme"
    );
    assert_eq!(
        fs::read_to_string(parent.join("pages/home.md")).unwrap(),
        "user page"
    );
    assert_eq!(
        fs::read_to_string(parent.join("symbols")).unwrap(),
        "user file"
    );
}

#[test]
fn long_page_and_symbol_collisions_use_the_same_links_everywhere() {
    let repo = tempfile::tempdir().unwrap();
    let stem = "a".repeat(80);
    let first = format!("{stem}-first");
    let second = format!("{stem}-second");
    let natural = format!("{}-2", "a".repeat(78));
    let renamed = format!("{}-3.md", "a".repeat(78));
    let mut page = sample_page(&first, WikiPageKind::Module, "", &[]);
    page.markdown = format!("[target](klado-wiki://{second}) [note](klado-sym://{second})");
    page.summary = page.markdown.clone();
    let pages = [
        page,
        sample_page(&natural, WikiPageKind::Module, "", &[]),
        sample_page(&second, WikiPageKind::Module, "", &[]),
        sample_page("con", WikiPageKind::Module, "", &[]),
    ];
    let mut notes = [
        symbol(&first, &first),
        symbol(&natural, &natural),
        symbol(&second, &second),
    ];
    notes[0].markdown = format!("[target](klado-sym://{second})");
    let result = export_wiki_records_to_dir(
        repo.path(),
        &state_for(repo.path()),
        &pages,
        &notes,
        None,
        repo.path(),
    )
    .unwrap();
    let site = result.output_dir;
    assert_eq!(fs::read_dir(site.join("pages")).unwrap().count(), 4);
    assert_eq!(fs::read_dir(site.join("symbols")).unwrap().count(), 3);
    let readme = fs::read_to_string(site.join("README.md")).unwrap();
    assert!(readme.contains(&format!("[Title {second}](pages/{renamed})")));
    assert!(readme.contains(&format!("[`{second}`](symbols/{renamed})")));
    assert!(readme.contains(&format!(
        "[target](pages/{renamed}) [note](symbols/{renamed})"
    )));
    assert!(site.join("pages/_con.md").is_file());
    let body = fs::read_to_string(site.join(format!("pages/{stem}.md"))).unwrap();
    assert_eq!(body.matches(&format!("[target](./{renamed})")).count(), 2);
    assert!(body.contains(&format!("[note](../symbols/{renamed})")));
    assert!(
        fs::read_to_string(site.join("pages").join(&renamed))
            .unwrap()
            .contains(&second)
    );
    let note = fs::read_to_string(site.join("symbols").join(&renamed)).unwrap();
    assert!(note.contains(&format!("- Module: [{second}](../pages/{renamed})")));
    assert!(note.contains(&format!("[module](../pages/{renamed})")));
    let original = fs::read_to_string(site.join(format!("symbols/{stem}.md"))).unwrap();
    assert!(original.contains(&format!("[target](./{renamed})")));
}

#[test]
fn clear_and_writers_share_a_persistent_lock_even_before_the_database_exists() {
    let data = tempfile::tempdir().unwrap();
    let repo = data.path().join("repo");
    let db = wiki_db_path(data.path(), &repo);
    let lock = acquire_wiki_write_lock(data.path(), &repo).unwrap();
    assert!(acquire_wiki_process_lock(&db).is_err());
    assert_eq!(
        clear_repo_wiki_data(data.path(), &repo, None)
            .unwrap_err()
            .message_key(),
        Some(domain_ui_resources::WIKI_LOCK_BUSY.key)
    );
    assert!(!db.exists());
    WikiStore::open(data.path(), &repo)
        .unwrap()
        .save_state(&state_for(&repo))
        .unwrap();
    drop(lock);
    let old_writer = acquire_wiki_process_lock(&db).unwrap();
    assert!(clear_repo_wiki_data(data.path(), &repo, None).is_err());
    assert!(db.is_file());
    drop(old_writer);

    let dir = db.parent().unwrap();
    fs::create_dir(dir.join("other")).unwrap();
    fs::write(dir.join("other/user.txt"), "keep").unwrap();
    fs::write(dir.join("wiki.db.bak"), "backup").unwrap();
    let lock_path = dir.join("wiki.db.lock");
    let original = fs::File::options()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    clear_repo_wiki_data(data.path(), &repo, None).unwrap();
    assert!(!db.exists());
    assert!(lock_path.is_file());
    original.try_lock().unwrap();
    assert!(acquire_wiki_write_lock(data.path(), &repo).is_err());
    drop(original);
    assert_eq!(clear_repo_wiki_data(data.path(), &repo, None).unwrap(), 0);
    assert_eq!(
        fs::read_to_string(dir.join("other/user.txt")).unwrap(),
        "keep"
    );
    assert_eq!(
        fs::read_to_string(dir.join("wiki.db.bak")).unwrap(),
        "backup"
    );
    assert!(
        WikiStore::open_if_exists(data.path(), &repo)
            .unwrap()
            .is_none()
    );
}

#[test]
fn missing_or_mismatched_identity_never_authorizes_clear_or_reassignment() {
    let data = tempfile::tempdir().unwrap();
    let repo = data.path().join("repo");
    let other = data.path().join("other");
    let db = wiki_db_path(data.path(), &repo);
    let mut store = WikiStore::open(data.path(), &repo).unwrap();
    assert!(WikiStore::open_at_path(&db, &other).is_err());
    assert!(store.save_state(&state_for(&other)).is_err());
    assert!(
        store
            .replace_outline_pages(&state_for(&other), &[], &[])
            .is_err()
    );
    assert!(store.load_state().unwrap().is_none());
    drop(store);
    assert!(clear_repo_wiki_data(data.path(), &repo, None).is_err());
    assert!(db.is_file());
    let store = WikiStore::open(data.path(), &repo).unwrap();
    store.save_state(&state_for(&repo)).unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "UPDATE wiki_state SET repo_path = ?1",
        [other.to_string_lossy().as_ref()],
    )
    .unwrap();
    drop(conn);
    assert!(store.save_state(&state_for(&repo)).is_err());
    drop(store);
    let err = clear_repo_wiki_data(data.path(), &repo, None).unwrap_err();
    assert_eq!(
        err.message_key(),
        Some(domain_ui_resources::WIKI_DB_REPO_MISMATCH.key)
    );
    assert!(db.is_file());
}

#[test]
fn clear_rejects_unexpected_sidecar_types_before_deleting_anything() {
    let data = tempfile::tempdir().unwrap();
    let repo = data.path().join("repo");
    let db = wiki_db_path(data.path(), &repo);
    WikiStore::open(data.path(), &repo)
        .unwrap()
        .save_state(&state_for(&repo))
        .unwrap();
    let journal = db.with_file_name("wiki.db-journal");
    fs::create_dir(&journal).unwrap();
    fs::write(journal.join("keep.txt"), "keep").unwrap();
    assert!(clear_repo_wiki_data(data.path(), &repo, None).is_err());
    assert!(db.is_file());
    assert!(journal.join("keep.txt").is_file());
}

#[test]
fn data_version_tracks_committed_writes_across_connections_and_recovery() {
    let data = tempfile::tempdir().unwrap();
    let repo = data.path().join("repo");
    let state = state_for(&repo);
    let mut writer = WikiStore::open(data.path(), &repo).unwrap();
    let initial = writer.data_version().unwrap();
    let reader = WikiStore::open_if_exists(data.path(), &repo)
        .unwrap()
        .unwrap();
    assert_eq!(reader.data_version().unwrap(), initial);
    let mut previous = initial;
    let mut advanced = || {
        let version = reader.data_version().unwrap();
        assert!(version > previous);
        previous = version;
    };
    writer.save_state(&state).unwrap();
    advanced();
    let page = sample_page("home", WikiPageKind::Overview, "", &[]);
    writer
        .replace_outline_pages(&state, std::slice::from_ref(&page), &[])
        .unwrap();
    advanced();
    writer.save_page_result(&page, &[]).unwrap();
    advanced();
    writer.save_symbol_note(&symbol("sym", "home")).unwrap();
    advanced();
    writer
        .update_page_status("home", WikiPageStatus::Generating, "")
        .unwrap();
    advanced();
    assert_eq!(writer.recover_interrupted_generating(false).unwrap(), 1);
    advanced();
    assert_eq!(writer.recover_interrupted_generating(false).unwrap(), 0);
    assert!(
        writer
            .replace_outline_pages(&state, &[page.clone(), page], &[])
            .is_err()
    );
    assert_eq!(writer.data_version().unwrap(), previous);
    assert_eq!(reader.data_version().unwrap(), previous);
    assert_eq!(reader.load_pages().unwrap().len(), 1);
}

fn restore_legacy_schema(conn: &rusqlite::Connection) {
    // 从当前表结构去掉版本元数据和触发器，保留原始 v1 表与已有记录。
    let names = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'trigger'")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    for name in names {
        conn.execute_batch(&format!("DROP TRIGGER {name}")).unwrap();
    }
    conn.execute_batch("DROP TABLE wiki_meta; PRAGMA user_version = 1;")
        .unwrap();
}

#[test]
fn legacy_notes_require_matching_git_objects_and_never_grant_authorization() {
    let (repo_dir, repo, _) = super::init_repo();
    let (unrelated, _, _) = super::init_repo();
    let data = tempfile::tempdir().unwrap();
    let mut note = symbol("method", "home");
    super::write_file(repo_dir.path(), &note.file_path, "fn method() {}\n");
    note.base_commit_oid = super::commit_all(&repo, "method");
    note.blob_oid = repo
        .head()
        .unwrap()
        .peel_to_tree()
        .unwrap()
        .get_path(Path::new(&note.file_path))
        .unwrap()
        .id()
        .to_string();
    let db = wiki_db_path(data.path(), repo_dir.path());
    WikiStore::open(data.path(), repo_dir.path())
        .unwrap()
        .save_symbol_note(&note)
        .unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    restore_legacy_schema(&conn);
    assert!(WikiStore::open_at_path(&db, unrelated.path()).is_err());
    conn.execute("UPDATE wiki_symbol_notes SET blob_oid = 'invalid'", [])
        .unwrap();
    assert!(WikiStore::open_if_exists(data.path(), repo_dir.path()).is_err());
    conn.execute(
        "UPDATE wiki_symbol_notes SET blob_oid = ?1",
        [&note.blob_oid],
    )
    .unwrap();
    let store = WikiStore::open_if_exists(data.path(), repo_dir.path())
        .unwrap()
        .unwrap();
    assert!(store.load_state().unwrap().is_none());
    assert_eq!(store.load_symbol_note("method").unwrap(), Some(note));
    assert!(WikiStore::open_at_path(&db, unrelated.path()).is_err());
    drop(store);
    drop(conn);
    clear_repo_wiki_data(data.path(), repo_dir.path(), None).unwrap();
    assert!(!db.exists());
}

#[test]
fn legacy_database_migrates_once_and_raw_writers_also_advance_data_version() {
    let data = tempfile::tempdir().unwrap();
    let repo = data.path().join("repo");
    let state = state_for(&repo);
    let db = wiki_db_path(data.path(), &repo);
    WikiStore::open(data.path(), &repo)
        .unwrap()
        .save_state(&state)
        .unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    restore_legacy_schema(&conn);
    assert!(WikiStore::open_at_path(&db, &data.path().join("wrong")).is_err());
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |r| r.get::<_, u32>(0))
            .unwrap(),
        1
    );
    let reader = WikiStore::open_if_exists(data.path(), &repo)
        .unwrap()
        .unwrap();
    assert_eq!(reader.load_state().unwrap(), Some(state));
    let version = reader.data_version().unwrap();
    conn.execute("UPDATE wiki_state SET branch_name = 'changed'", [])
        .unwrap();
    assert!(reader.data_version().unwrap() > version);
    let reopened = WikiStore::open(data.path(), &repo).unwrap();
    assert_eq!(
        reopened.data_version().unwrap(),
        reader.data_version().unwrap()
    );
    assert_eq!(
        reopened.load_state().unwrap().unwrap().branch_name,
        "changed"
    );
}
