use super::*;

#[test]
fn source_line_requires_the_same_blob_in_the_target_tree() {
    let root = tempfile::tempdir().unwrap();
    let repo = git2::Repository::init(root.path()).unwrap();
    let sig = git2::Signature::now("Wiki Test", "wiki@example.invalid").unwrap();
    let commit = |parent: Option<git2::Oid>, source: &[u8]| {
        let mut builder = repo.treebuilder(None).unwrap();
        builder.insert("entry.rs", repo.blob(source).unwrap(), 0o100644).unwrap();
        let tree = repo.find_tree(builder.write().unwrap()).unwrap();
        let parent = parent.map(|oid| repo.find_commit(oid).unwrap());
        repo.commit(Some("HEAD"), &sig, &sig, "test", &tree, &parent.iter().collect::<Vec<_>>()).unwrap()
    };
    let old = commit(None, b"fn a() {}\n");
    let same = commit(Some(old), b"fn a() {}\n");
    let changed = commit(Some(same), b"fn b() {}\nfn a() {}\n");
    assert!(same_source(root.path(), "entry.rs", Some(&old.to_string()), &same.to_string()));
    assert!(!same_source(root.path(), "entry.rs", Some(&old.to_string()), &changed.to_string()));
    assert!(!same_source(root.path(), "missing.rs", Some(&same.to_string()), &changed.to_string()));
    assert!(!same_source(root.path(), "entry.rs", None, &changed.to_string()));
}

#[gpui::test]
fn declining_a_cross_tab_entry_keeps_the_source_and_rejects_late_progress(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        let view = cx.new(RepositoryView::in_memory_for_test);
        view.update(cx, |view, cx| {
            let target = view.ensure_tab_for_path("D:/repos/target".into());
            let source = view.ensure_tab_for_path("D:/repos/source".into());
            view.main_mode = MainMode::Browse;
            view.browse.return_mode = Some(MainMode::Wiki);
            let cancelled = Arc::new(AtomicBool::new(false));
            view.wiki_entry.request = Some(Request {
                id: 9, source, mode: MainMode::Browse, tab: target, path: "D:/repos/target".into(),
                target: WikiEnterTarget::Home, cancelled: cancelled.clone(), approved: None,
            });
            view.handle_wiki_entry(WikiEntryEvent::Confirm(9, WikiHead::default()), cx);
            assert_eq!(view.active_dialog, Some(DialogState::WikiIndexPrompt));
            view.close_dialog();
            assert!(cancelled.load(Ordering::Acquire));
            view.handle_wiki_entry(WikiEntryEvent::Progress(9, String::new(), 0, 1), cx);
            assert_eq!(view.active_tab_id(), Some(source));
            assert_eq!(view.main_mode, MainMode::Browse);
            assert_eq!(view.browse.return_mode, Some(MainMode::Wiki));
            assert!(view.active_dialog.is_none());
            assert!(!view.tab(target).unwrap().wiki.loading);
            assert!(view.active_wiki_jobs.is_empty());
        });
    });
}
