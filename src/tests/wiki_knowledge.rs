use super::*;
use gpui::AppContext as _;
use khaslana::wiki::catalog::{CatalogNode, PageSpec};

fn node(id: &str, parent: Option<&str>, slug: Option<&str>) -> CatalogNode {
    CatalogNode { id: id.into(), parent: parent.map(str::to_owned), title: id.into(), slug: slug.map(str::to_owned) }
}

fn page(slug: &str) -> WikiPageRecord {
    WikiPageRecord {
        slug: slug.into(), title: slug.into(), parent_slug: None, order_index: 0,
        kind: if slug == "overview" { WikiPageKind::Overview } else { WikiPageKind::Module },
        summary: String::new(), cluster_ids: vec![], owned_files: vec![], focus_symbols: vec![],
        status: WikiPageStatus::Pending, base_commit_oid: String::new(), language: String::new(),
        model: String::new(), prompt_version: 0, markdown: String::new(), verified_citations: vec![],
        invalid_citations: vec![], error_message: String::new(), generated_at_millis: 0, updated_at_millis: 0,
    }
}

fn fixture() -> WikiTabState {
    let mut wiki = WikiTabState::default();
    wiki.catalog.nodes = vec![
        node("root", None, None), node("parent", Some("root"), Some("a")),
        node("child", Some("parent"), Some("b")), node("other", Some("root"), Some("c")),
    ];
    for slug in ["overview", "a", "b", "c", "unmounted"] {
        wiki.pages.push(page(slug));
        wiki.catalog.page_ids.insert(slug.to_owned(), format!("id-{slug}"));
    }
    wiki.knowledge.restore_expanded(vec!["node:root".into()]);
    wiki.staleness.insert("a".into(), PageStaleness::Touched { files: vec![] });
    wiki.staleness.insert("b".into(), PageStaleness::Direct { files: vec![] });
    wiki.staleness.insert("c".into(), PageStaleness::Indirect { symbols: vec![] });
    wiki.catalog.changed_specs.insert("b".into());
    wiki.catalog.review_required.insert("a".into());
    wiki
}

fn split_fixture() -> WikiTabState {
    let mut wiki = fixture();
    wiki.loaded = true;
    wiki.revision = Some(WikiRevision::default());
    for page in &wiki.pages {
        wiki.catalog.specs.insert(page.slug.clone(), PageSpec { template: "module".into(), ..Default::default() });
    }
    wiki
}

#[test]
fn split_only_accepts_mounted_chapter_leaves_even_when_a_filter_hides_children() {
    let mut wiki = split_fixture();
    wiki.catalog.nodes.push(node("intro", None, Some("overview")));
    assert_eq!(wiki.split_node("b").unwrap().id, "child");
    assert_eq!(tree::flatten(&wiki, "parent", tree::Filter::All).len(), 2);
    for slug in ["a", "overview", "unmounted", "unknown"] { assert!(wiki.split_node(slug).is_none(), "{slug}"); }
    for template in ["file", "symbol", "overview"] {
        wiki.catalog.specs.get_mut("b").unwrap().template = template.into();
        assert!(wiki.split_node("b").is_none(), "{template}");
    }
    wiki.catalog.specs.remove("b");
    assert!(wiki.split_node("b").is_none());
    wiki.pages.retain(|page| page.slug != "c");
    assert!(wiki.split_node("c").is_none());
}

#[test]
fn split_preview_rebases_only_the_selected_subtree_and_rejects_a_missing_target() {
    let mut plan = PlanPreview { split_slug: Some("a".into()), catalog: fixture().catalog, ..Default::default() };
    plan.catalog.nodes.push(node("nested", Some("child"), Some("details")));
    plan.catalog.nodes.push(node("second", Some("parent"), Some("next")));
    plan.diff.added = vec!["b".into(), "details".into(), "next".into()];
    plan.diff.removed.push("old".into());
    plan.spec_changes.insert("c".into(), PageSpec::default());
    assert!(matches!(preview::preview_entries(&plan).unwrap().as_slice(), [
        preview::Entry::Node(0, 1), preview::Entry::Node(1, 2), preview::Entry::Node(2, 4), preview::Entry::Node(1, 5)
    ]));
    for slug in ["missing", "c"] {
        plan.split_slug = Some(slug.into());
        assert!(preview::preview_entries(&plan).is_err());
    }
    plan.split_slug = None;
    assert_eq!(preview::preview_entries(&plan).unwrap().len(), 8);
}

#[test]
fn suggestions_paginate_children_without_losing_or_duplicating_chapters() {
    use suggestions::{PAGE_SIZE, visible_groups};
    // 第一页含多个章节，第二个章节跨三页，末页还要接上第三个章节。
    let counts = [2, PAGE_SIZE * 2, 3];
    let groups = |offset| visible_groups(counts.into_iter(), offset).collect::<Vec<_>>();
    assert_eq!(groups(0), [(0, 0..2), (1, 0..PAGE_SIZE - 2)]);
    assert_eq!(groups(PAGE_SIZE), [(1, PAGE_SIZE - 2..PAGE_SIZE * 2 - 2)]);
    assert_eq!(groups(PAGE_SIZE * 2), [(1, PAGE_SIZE * 2 - 2..PAGE_SIZE * 2), (2, 0..3)]);
    assert!(groups(PAGE_SIZE * 3).is_empty());
    assert!(visible_groups(std::iter::empty(), 0).next().is_none());
    assert_eq!(visible_groups([PAGE_SIZE, 2].into_iter(), PAGE_SIZE).collect::<Vec<_>>(), [(1, 0..2)]);
}

#[test]
fn review_choices_distinguish_no_selection_keep_all_and_cancellation() {
    use suggestions::Choice::{Cancel, KeepAll, Split};
    let mut selected = BTreeSet::new();
    assert_eq!(Split.disabled(None, false, &selected), None);
    assert_eq!(Split.disabled(None, true, &selected), Some(msg::REVIEW_NONE_SELECTED));
    assert_eq!(KeepAll.disabled(None, true, &selected), None);
    selected.insert("second-page".into());
    assert_eq!(Split.disabled(None, true, &selected), None);
    for blocker in [msg::BUSY, msg::READ_ONLY, msg::SPLIT_SYNC, msg::INDEX_GAP, review::EXPIRED] {
        for batch in [false, true] {
            assert_eq!(Split.disabled(Some(blocker), batch, &selected), Some(blocker));
            assert_eq!(KeepAll.disabled(Some(blocker), batch, &selected), Some(blocker));
            assert_eq!(Cancel.disabled(Some(blocker), batch, &selected), None);
        }
    }
}

#[test]
fn review_identity_resets_paging_only_when_the_session_changes() {
    let mut state = KnowledgeState::default();
    assert!(state.change_preview(Some(PreviewId::Plan("17".into()))));
    state.preview_entries.push(preview::Entry::Removed("old".into()));
    state.selected_specs.insert("old".into());
    state.preview_offset = 32;
    assert!(state.change_preview(Some(PreviewId::Review(17))));
    assert_eq!(state.preview_offset, 0);
    assert!(state.preview_entries.is_empty() && state.selected_specs.is_empty());
    state.preview_offset = suggestions::PAGE_SIZE;
    assert!(!state.change_preview(Some(PreviewId::Review(17))));
    assert_eq!(state.preview_offset, suggestions::PAGE_SIZE);
    assert!(state.change_preview(Some(PreviewId::Review(18))));
    assert_eq!(state.preview_offset, 0);
    state.close_plan();
    assert!(state.preview_id.is_none());
}

#[gpui::test]
fn preview_callbacks_require_the_rendered_session_tab_and_topmost_layer(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_kit::init);
    let entity = cx.new(RepositoryView::in_memory_for_test);
    entity.update(cx, |view, _| {
        let tab = Some(view.ensure_tab_for_path(PathBuf::from("preview-session")));
        view.open_plan_settings();
        let plan = PreviewId::Plan("17".into());
        view.wiki.plan_preview = Some(PlanPreview { plan_id: "17".into(), ..Default::default() });
        view.wiki.knowledge.change_preview(Some(plan.clone()));
        assert!(view.accepts_preview_action(tab, &plan));
        assert!(!view.accepts_preview_action(tab, &PreviewId::Review(17)));
        assert!(!view.accepts_preview_action(None, &plan));
        view.active_dialog = Some(DialogState::ConfirmWikiClear);
        assert!(!view.accepts_preview_action(tab, &plan));
        view.active_dialog = None;
        view.wiki.plan_preview.as_mut().unwrap().plan_id = "18".into();
        assert!(!view.accepts_preview_action(tab, &plan));
        assert!(!view.accepts_preview_action(tab, &PreviewId::Plan("18".into())));
        view.dismiss_wiki_plan();
        assert!(!view.accepts_preview_action(tab, &plan));
    });
}

#[test]
fn filter_keeps_ancestors_and_restores_previous_expansion() {
    let wiki = fixture();
    let before = tree::flatten(&wiki, "", tree::Filter::All);
    assert_eq!(before.len(), 4);
    let matches = tree::flatten(&wiki, "CHILD", tree::Filter::All);
    assert_eq!(matches.len(), 3);
    assert_eq!(matches.iter().map(|r| r.depth).collect::<Vec<_>>(), [0, 1, 2]);
    assert!(matches[1].expanded && !before[1].expanded);
    assert_eq!(tree::flatten(&wiki, "parent", tree::Filter::Stale).len(), 0);
    assert_eq!(tree::flatten(&wiki, "", tree::Filter::Stale).len(), 4);
    assert_eq!(tree::flatten(&wiki, "", tree::Filter::Changed).len(), 3);
    assert_eq!(tree::flatten(&wiki, "", tree::Filter::Review).len(), 2);
    assert_eq!(tree::flatten(&wiki, "", tree::Filter::All).len(), before.len());
    assert_eq!(wiki.knowledge.expanded_ids(), ["node:root"]);
}

#[test]
fn unlisted_pages_keep_their_identity_and_hidden_overview_stays_hidden() {
    let mut wiki = fixture();
    assert_eq!(tree::flatten(&wiki, "unmounted", tree::Filter::All).len(), 2);
    assert!(tree::flatten(&wiki, "overview", tree::Filter::All).is_empty());
    wiki.catalog.page_ids.insert("unmounted".into(), "id-b".into());
    assert!(tree::flatten(&wiki, "unmounted", tree::Filter::All).is_empty());
    assert_eq!(tree::flatten(&wiki, "", tree::Filter::All).len(), 3);
}

#[test]
fn grouped_stale_counts_deduplicate_page_identity_and_ignore_touched() {
    let mut wiki = fixture();
    let rows = tree::flatten(&wiki, "", tree::Filter::All);
    assert_eq!((rows[0].total, rows[0].stale), (3, 2));
    wiki.catalog.page_ids.insert("c".into(), "id-b".into());
    let rows = tree::flatten(&wiki, "", tree::Filter::Stale);
    assert_eq!((rows[0].total, rows[0].stale), (2, 1));
    assert_eq!(rows.len(), 3);
}

#[test]
fn history_and_panel_close_do_not_reset_saved_expansion() {
    let mut wiki = fixture();
    let history = wiki.knowledge.history(true);
    wiki.knowledge.restore_expanded(vec![]);
    assert!(wiki.knowledge.restore_history(history));
    wiki.knowledge.open = true;
    wiki.knowledge.selected_specs.insert("b".into());
    wiki.knowledge.close_plan();
    assert!(!wiki.knowledge.open);
    assert!(wiki.knowledge.selected_specs.is_empty());
    assert_eq!(wiki.knowledge.expanded_ids(), ["node:root"]);
}

#[gpui::test]
fn split_actions_recheck_tab_revision_node_and_write_guards(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_kit::init);
    let entity = cx.new(RepositoryView::in_memory_for_test);
    entity.update(cx, |view, cx| {
        view.ensure_tab_for_path(PathBuf::from("split-test"));
        view.wiki = split_fixture();
        let origin = tree::SplitOrigin::for_page(view, "b").unwrap();
        assert!(origin.matches(view, "b"));
        assert!(!origin.matches(view, "c"));
        view.wiki.catalog.revision += 1;
        assert!(!origin.matches(view, "b"));
        view.wiki = split_fixture();
        view.wiki.catalog.nodes[2].id = "remounted".into();
        assert!(!origin.matches(view, "b"));
        view.ensure_tab_for_path(PathBuf::from("other-split-test"));
        view.wiki = split_fixture();
        assert!(!origin.matches(view, "b"));
        let origin = tree::SplitOrigin::for_page(view, "b").unwrap();
        let mut chapter = page("b");
        for status in [WikiPageStatus::Pending, WikiPageStatus::Failed, WikiPageStatus::Ready] {
            chapter.status = status;
            assert_eq!(view.wiki_split_button(&chapter, cx).is_some(), status != WikiPageStatus::Ready);
        }
        view.ai_settings.enabled = true;
        view.ai_settings.base_url = "http://localhost".into();
        view.ai_settings.model = "test".into();
        assert_eq!(view.split_disabled_reason(), Some(msg::INDEX_GAP));
        view.open_wiki_split(&origin, "b");
        assert!(!view.wiki.knowledge.open);
        view.wiki.branch_mismatch = Some(BranchMismatchInfo {
            wiki_branch: "main".into(), current_branch: "dev".into(), wiki_commit_oid: "same".into(),
            current_commit_oid: "same".into(), changed_files: 0,
        });
        assert_eq!(view.split_disabled_reason(), Some(msg::SPLIT_SYNC));
        view.wiki.branch_mismatch = None;
        let key = view.active_wiki_repo_key().unwrap();
        view.active_wiki_jobs.insert(key, ActiveWikiJob::new(9, WikiJobKind::Pages, "c", 1, String::new()));
        assert_eq!(view.split_disabled_reason(), Some(msg::BUSY));
        view.open_wiki_split(&origin, "b");
        assert!(!view.wiki.knowledge.open);
    });
}

#[test]
fn preview_orders_parents_before_children_and_keeps_spec_proposals_separate() {
    let mut preview = PlanPreview::default();
    preview.catalog.nodes = vec![node("child", Some("group"), Some("b")), node("group", None, None)];
    preview.diff.removed.push("old".into());
    preview.spec_changes.insert("b".into(), PageSpec::default());
    let entries = preview::preview_entries(&preview).unwrap();
    assert!(matches!(entries.as_slice(), [preview::Entry::Node(0, 1), preview::Entry::Node(1, 0),
        preview::Entry::Removed(slug), preview::Entry::Spec(spec)] if slug == "old" && spec == "b"));
    assert!(KnowledgeState::default().selected_specs.is_empty());
    preview.catalog.nodes[1].parent = Some("child".into());
    assert!(preview::preview_entries(&preview).is_err());
}

#[test]
fn preview_keeps_large_evidence_lists_out_of_the_directory_rows() {
    let mut plan = PlanPreview::default();
    plan.catalog.nodes = vec![node("main", None, Some("page"))];
    plan.reason = "按入口文件 {paths} 组织".into();
    plan.evidence_count = 50_000;
    assert!(matches!(preview::preview_entries(&plan).unwrap().as_slice(), [preview::Entry::Node(0, 0)]));
    let paths = ["src/{count}.rs", "src/a.rs", "src/b.rs", "src/extra.rs"].map(str::to_owned);
    for language in [Language::ZhCn, Language::En] {
        let count = ui_i18n::format_in(language, msg::STAT_EVIDENCE, &[("count", &plan.evidence_count.to_string())]);
        assert!(count.contains("50000"));
        assert!(ui_i18n::format_in(language, msg::PLAN_REASON, &[("reason", &plan.reason)]).contains(&plan.reason));
        for (full, sample) in [(msg::EVIDENCE, msg::EVIDENCE_SAMPLE), (msg::SPEC_SCOPE, msg::SPEC_SCOPE_SAMPLE)] {
            let short = preview::path_summary(language, &paths[..3], full, sample);
            assert!(short.contains(&paths[..3].join(", ")));
            let long = preview::path_summary(language, &paths, full, sample);
            assert!(long.contains(&paths[..3].join(", ")) && !long.contains(&paths[3]));
            assert!(long.contains('3') && long.contains('4'));
        }
    }
}

#[test]
fn priority_paths_preserve_order_and_restricted_empty_scope_is_rejected() {
    assert_eq!(fields::parse_roots("\n src/ui \r\ndocs/a,b.md\nsrc/ui\n"), ["src/ui", "docs/a,b.md"]);
    assert_eq!(fields::parse_roots(".\\src\\ui\\\nsrc/ui\n./docs/"), ["src/ui", "docs"]);
    for path in ["/", "./", "..\\private", "C:\\repo\\src", "\\\\host\\share", "src/.env"] {
        let config = PlanConfig { restrict: true, roots: fields::parse_roots(path), ..Default::default() };
        assert!(config.validate().is_err(), "{path}");
    }
    let config = PlanConfig { restrict: true, roots: fields::parse_roots("  \n  "), ..Default::default() };
    assert!(config.validate().is_err());
}

#[gpui::test]
fn split_preview_closes_in_one_step_and_releases_the_local_target(cx: &mut gpui::TestAppContext) {
    struct Panel(gpui::Entity<RepositoryView>);
    impl Render for Panel {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |view, cx| div().flex().size_full().when(view.wiki.knowledge.open,
                |root| root.child(view.render_plan_panel(window, cx))))
        }
    }
    cx.update(gpui_kit::init);
    let entity = cx.new(RepositoryView::in_memory_for_test);
    entity.update(cx, |view, _| {
        view.ensure_tab_for_path(PathBuf::from("split-panel-test"));
        view.wiki = split_fixture();
        view.open_plan_settings();
        view.wiki.knowledge.split_slug = Some("b".into());
        view.wiki.knowledge.split_origin = tree::SplitOrigin::for_page(view, "b");
        let mut plan = PlanPreview { split_slug: Some("b".into()), catalog: view.wiki.catalog.clone(),
            plan_id: "split-plan".into(), ..Default::default() };
        plan.catalog.nodes.push(node("new", Some("child"), Some("new-page")));
        plan.diff.added.push("new-page".into());
        view.wiki.plan_preview = Some(plan);
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let panel = cx.new(|_| Panel(entity.clone()));
        gpui_kit::component::Root::new(panel, window, cx).bordered(false)
    });
    cx.simulate_resize(gpui::size(px(380.), px(460.)));
    cx.update(|window, app| window.draw(app).clear(app));
    cx.read(|app| {
        let state = &entity.read(app).wiki.knowledge;
        assert!(state.fields.is_none());
        assert_eq!(state.preview_entries.len(), 2);
    });
    cx.simulate_keystrokes("escape");
    cx.update(|_, app| entity.update(app, |view, _| {
        let state = &view.wiki.knowledge;
        assert!(!state.open && state.split_slug.is_none() && state.split_origin.is_none());
        assert!(state.preview_entries.is_empty() && view.wiki.plan_preview.is_none());
        view.open_plan_settings();
    }));
    cx.update(|window, app| window.draw(app).clear(app));
    cx.read(|app| assert!(entity.read(app).wiki.knowledge.fields.is_some()));
}

#[gpui::test]
fn revealing_split_clears_filters_expands_parent_and_keeps_arrow_independent(cx: &mut gpui::TestAppContext) {
    struct Parent(gpui::Entity<RepositoryView>);
    impl Render for Parent {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |view, cx| {
                let rows = tree::flatten(&view.wiki, "", tree::Filter::All);
                div().size_full().child(view.render_knowledge_row(&rows[1], cx))
            })
        }
    }
    cx.update(gpui_kit::init);
    let entity = cx.new(RepositoryView::in_memory_for_test);
    entity.update(cx, |view, _| view.wiki = split_fixture());
    let (_, cx) = cx.add_window_view(|_, _| Parent(entity.clone()));
    cx.update(|window, app| entity.update(app, |view, cx| {
        view.ensure_knowledge_filter(window, cx);
        view.wiki.knowledge.filter.as_mut().unwrap().truth.set_value("other".to_owned());
        view.wiki.filter_stale_only = true;
        view.wiki.knowledge.restore_expanded(vec![]);
        view.wiki.narrow_tab = WikiNarrowTab::Nav;
        view.wiki.left_tab = WikiLeftTab::Symbols;
        assert_eq!(view.knowledge_rows().len(), 2);
        view.reveal_wiki_split("a");
        assert_eq!(view.wiki.active_view, WikiActiveView::Module("a".into()));
        assert_eq!(view.wiki.left_tab, WikiLeftTab::Outline);
        assert_eq!(view.wiki.narrow_tab, WikiNarrowTab::Doc);
        assert!(!view.knowledge_is_filtering());
        assert_eq!(view.wiki.knowledge.expanded_ids(), ["node:parent", "node:root"]);
        assert_eq!(view.knowledge_rows().len(), 5);
        view.wiki_open_module_page("c".into(), false);
    }));
    cx.update(|window, app| window.draw(app).clear(app));
    cx.simulate_click(point(px(browse_tree_indent(1) + 10.), px(15.)), Default::default());
    cx.read(|app| {
        let wiki = &entity.read(app).wiki;
        assert_eq!(wiki.active_view, WikiActiveView::Module("c".into()));
        assert_eq!(wiki.knowledge.expanded_ids(), ["node:root"]);
    });
    cx.update(|window, app| window.draw(app).clear(app));
    cx.simulate_click(point(px(browse_tree_indent(1) + 45.), px(15.)), Default::default());
    cx.read(|app| {
        let wiki = &entity.read(app).wiki;
        assert_eq!(wiki.active_view, WikiActiveView::Module("a".into()));
        assert_eq!(wiki.knowledge.expanded_ids(), ["node:root"]);
    });
}

#[test]
fn resources_have_matching_placeholders_and_preserve_user_data() {
    ui_i18n::validate(msg::ALL).unwrap();
    let raw = "文档/{title}/A";
    for language in [Language::ZhCn, Language::En] {
        for message in [msg::SELECT_SPEC, msg::SPLIT_TARGET, msg::REVIEW_CHAPTER] {
            let value = ui_i18n::format_in(language, message, &[("title", raw)]);
            assert!(value.contains(raw));
        }
        let reason = "保留入口 {reason} · src/main.rs";
        assert!(ui_i18n::format_in(language, msg::REVIEW_REASON, &[("reason", reason)]).contains(reason));
        let counts = ui_i18n::format_in(language, msg::REVIEW_COUNT, &[("selected", "3"), ("total", "15")]);
        assert!(counts.contains('3') && counts.contains("15") && !counts.contains('{'));
        let range = ui_i18n::format_in(language, msg::REVIEW_CHILD_RANGE, &[("first", "13"), ("last", "24"), ("total", "36")]);
        assert!(["13", "24", "36"].iter().all(|part| range.contains(*part)) && !range.contains('{'));
        for (first, second) in [(msg::REVIEW_CONFIRM, msg::REVIEW_KEEP), (msg::REVIEW_CONFIRM_BATCH, msg::REVIEW_KEEP_ALL),
            (msg::REVIEW_PENDING_CHILDREN, msg::REVIEW_GENERATE_CHILDREN)] {
            assert_ne!(ui_i18n::text_in(language, first), ui_i18n::text_in(language, second));
        }
    }
    assert_ne!(ui_i18n::text_in(Language::ZhCn, msg::UNLISTED), ui_i18n::text_in(Language::En, msg::UNLISTED));
}

#[test]
fn subtree_batch_never_includes_siblings_or_unmounted_pages() {
    let mut wiki = fixture();
    assert_eq!(wiki.batch_targets(false, Some("parent")), vec![("a".into(), false), ("b".into(), false)]);
    assert_eq!(wiki.batch_targets(true, Some("parent")), vec![("b".into(), true)]);
    assert!(wiki.batch_targets(true, Some("gone")).is_empty());
    wiki.catalog.page_ids.insert("c".into(), "id-b".into());
    assert_eq!(wiki.batch_targets(true, None).len(), 1);
    assert_eq!(wiki.batch_targets(false, None).len(), 2);
}
