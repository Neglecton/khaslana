use super::*;
use super::tree::{TreeAction, key_action, row_at, visible_rows};
use khaslana::types::BrowseEntry;
use khaslana::wiki::symbol_lens::FileSymbolLeaf;

fn fixture() -> WikiTabState {
    let mut wiki = WikiTabState::default();
    let entries = ["README.md", "a/b/src.rs", "tests/example.rs", "vendor/lib.js", ".env"]
        .into_iter().map(|path| BrowseEntry {
            path: path.into(), name: path.rsplit('/').next().unwrap().into(), kind: BrowseEntryKind::File, size: 0,
        }).collect();
    wiki.symbol_tree = vec![FileSymbolGroup {
        file_path: "a/b/src.rs".into(), module_slug: None,
        symbols: [(1, "Foo", None), (2, "Foo::run", Some(1)), (3, "Bar::run", None)]
            .into_iter().map(|(id, qn, owner_id)| FileSymbolLeaf {
                definition_id: id, owner_id, name: qn.rsplit("::").next().unwrap().into(),
                qualified_name: qn.into(), label: if id == 1 { "Struct" } else { "Method" }.into(),
                start_line: id as u32, end_line: id as u32, has_ai_note: false,
            }).collect(),
    }];
    wiki.project.data = Arc::new(ProjectTree::from_entries("abc", entries, &mut wiki.symbol_tree));
    wiki
}

#[test]
fn project_filter_expands_only_matching_ancestors_without_changing_permanent_folds() {
    let mut wiki = fixture();
    assert_eq!(visible_rows(&wiki, "").len(), 2);
    let rows = visible_rows(&wiki, "Foo::run");
    assert_eq!(rows.len(), 5);
    assert_eq!(row_at(&rows, 4).unwrap().depth, 4);
    assert_eq!(row_at(&rows, 4).unwrap().definition, Some(2));
    assert!(visible_rows(&wiki, "example").is_empty());
    wiki.project.show_extra = true;
    assert_eq!(visible_rows(&wiki, "example").len(), 2);
    assert!(visible_rows(&wiki, ".env").is_empty());
    assert!(wiki.project.expanded.is_empty());
    assert_eq!(visible_rows(&wiki, "").len(), 4);
}

#[test]
fn project_keys_separate_cursor_from_activation_and_skip_ambiguous_siblings() {
    let wiki = fixture();
    let collapsed = visible_rows(&wiki, "");
    assert_eq!(key_action(&collapsed, 0, "right"), Some(TreeAction::Toggle));
    assert_eq!(key_action(&collapsed, 1, "right"), None);
    let rows = visible_rows(&wiki, "run");
    assert_eq!(key_action(&rows, 2, "right"), Some(TreeAction::Move(3)));
    assert_eq!(key_action(&rows, 3, "space"), Some(TreeAction::Toggle));
    assert_eq!(key_action(&rows, 3, "left"), Some(TreeAction::Toggle));
    assert_eq!(key_action(&rows, 4, "left"), Some(TreeAction::Move(3)));
    assert_eq!(key_action(&rows, 5, "left"), Some(TreeAction::Move(2)));
    assert_eq!(key_action(&rows, 4, "enter"), Some(TreeAction::Open));
    assert_eq!(key_action(&rows, 2, "up"), Some(TreeAction::Move(1)));
    assert_eq!(key_action(&rows, 2, "down"), Some(TreeAction::Move(3)));
    assert_eq!(key_action(&rows, 2, "escape"), None);
    assert!(wiki.project.selection.is_none());
    assert!(wiki.project_definition("run").is_none());
    assert_eq!(wiki.project_definition("Foo::run").unwrap().1.definition_id, 2);
}

#[test]
fn project_preferences_exclude_session_filters_history_and_definition_ids() {
    let mut wiki = fixture();
    wiki.left_tab = WikiLeftTab::Symbols;
    wiki.project.selection = Some(Node::Path("README.md".into()));
    wiki.project.expanded.insert(Node::Path("a".into()));
    wiki.project.show_extra = true;
    let json = serde_json::to_string(&wiki.project_preferences()).unwrap();
    assert!(!json.contains("show_extra") && !json.contains("definition_id") && !json.contains("history"));
    let saved: Preferences = serde_json::from_str(&json).unwrap();
    assert!(saved.project_tab);
    assert_eq!(saved.expanded, wiki.project.expanded);
    assert_eq!(saved.selection, wiki.project.selection);
    assert!(serde_json::from_str::<Preferences>("{}").unwrap().knowledge.is_none());
}

#[test]
fn project_labels_have_bilingual_templates_and_preserve_raw_paths() {
    ui_i18n::validate(msg::ALL).unwrap();
    for lang in [Language::ZhCn, Language::En] {
        let rendered = ui_i18n::format_in(lang, msg::MATCH, &[("name", "run"), ("path", "src/{line}.rs"), ("line", "9")]);
        assert!(rendered.contains("src/{line}.rs") && rendered.contains('9'));
    }
}

#[test]
fn later_commit_replays_the_original_definition_file_or_overview_only() {
    let mut wiki = fixture();
    let mut next = fixture();
    Arc::get_mut(&mut next.project.data).unwrap().commit_oid = "def".into();
    wiki.pending_entry = Some(WikiEnterTarget::Symbol("Foo::run".into()));
    wiki.revalidate_project_entry(&next.project.data);
    assert!(matches!(&wiki.pending_entry, Some(WikiEnterTarget::File(path)) if path == "a/b/src.rs"));
    wiki.pending_entry = Some(WikiEnterTarget::Symbol("Foo::run".into()));
    wiki.revalidate_project_entry(&ProjectTree::default());
    assert!(matches!(&wiki.pending_entry, Some(WikiEnterTarget::Page(slug)) if slug == "overview"));
    assert!(wiki.error.is_some());
}
