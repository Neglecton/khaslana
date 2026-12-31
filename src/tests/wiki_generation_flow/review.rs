use super::*;
use khaslana::wiki::preferences::{WikiBatchSplitMode, WikiSplitMode};

fn fixture(cx: &mut gpui::TestAppContext, run: impl FnOnce(&mut RepositoryView, &mut Context<RepositoryView>, TcpListener, Vec<String>))
    -> (tempfile::TempDir, gpui::Entity<RepositoryView>) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = planning_repo(dir.path());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let settings = AiProviderSettings { enabled: true, api_key: "local-test".into(), model: "local".into(),
        base_url: format!("http://{}", listener.local_addr().unwrap()), request_timeout_secs: 5, ..Default::default() };
    let entity = cx.update(|cx| {
        gpui_kit::init(cx);
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, cx| {
            install_fixture(view, cx, workspace);
            view.ai_settings = settings;
            let server = std::thread::spawn(move || {
                reply_to_plan(&listener, "main.rs", "", json!({"strategy":"domain","items":[
                    {"title":"Wiki","files":["main.rs"]}, {"title":"Tools","files":["main.rs"]}]}));
                listener
            });
            view.request_wiki_plan(PlanConfig::default());
            wait_for_plan(view, cx);
            view.apply_wiki_plan(false);
            wait_for_plan(view, cx);
            let targets = ["Wiki", "Tools"].iter().map(|title| view.wiki.pages.iter()
                .find(|p| p.title == *title).unwrap().slug.clone()).collect();
            run(view, cx, server.join().unwrap(), targets);
        });
        entity
    });
    (dir, entity)
}

fn assess(listener: &TcpListener, title: &str) {
    reply(listener, |body| {
        assert!(body["messages"].to_string().contains(title));
        assert!(!body["messages"].to_string().contains("Menu::new()"));
        json!({"tool_calls":[{"index":0,"id":"inspect","type":"function","function":{"name":"read_lines",
            "arguments":json!({"path":"main.rs","start":1,"end":1}).to_string()}}]})
    });
    reply(listener, |body| {
        assert!(body["messages"].to_string().contains("Menu::new()"));
        json!({"content":json!({"reason":"REVIEW_ONLY","items":[
            {"title":format!("{title} entry"),"summary":"Entry point","files":["main.rs"]},
            {"title":format!("{title} export"),"summary":"Export flow","files":["main.rs"]}
        ]}).to_string()})
    });
}

fn body(listener: &TcpListener, reuse: bool, child: Option<&str>, content: &str) {
    reply(listener, |request| {
        let input = request["messages"].to_string();
        assert_eq!(input.contains("Menu::new()"), reuse);
        assert!(!input.contains("REVIEW_ONLY"));
        if let Some(child) = child { assert!(input.contains(child)); }
        json!({"content":format!("## {content}\n\n[main](klado-src://main.rs#L1)")})
    });
}

fn pending(view: &RepositoryView) -> u64 {
    assert!(view.active_wiki_job().is_none());
    assert!(view.wiki.knowledge.open, "{:?}", view.wiki.error);
    view.wiki.split_review.as_ref().unwrap().id
}

#[gpui::test]
fn suggestion_is_read_only_and_resumes_as_parent_with_the_same_evidence(cx: &mut gpui::TestAppContext) {
    let _ = fixture(cx, |view, cx, listener, slugs| {
        let server = std::thread::spawn(move || {
            assess(&listener, "Wiki");
            body(&listener, true, Some("Wiki export"), "Shared entry");
        });
        let slug = &slugs[0];
        let before = view.wiki.catalog.clone();
        let path = view.repo_path.clone().unwrap();
        let data = view.storage.data_dir().unwrap();
        view.wiki_start_single_page(slug.clone(), false);
        wait_for_plan(view, cx);
        let id = pending(view);
        let store = WikiStore::open(&data, &path).unwrap();
        assert_eq!(store.load_catalog().unwrap(), before);
        assert!(store.load_pages().unwrap().iter().all(|p| p.markdown.is_empty() && p.status == WikiPageStatus::Pending));
        drop(khaslana::wiki::store::acquire_wiki_write_lock(&data, &path).unwrap());
        view.resolve_split_review(id + 1, true);
        assert_eq!(pending(view), id);
        view.ai_settings.model = "other".into();
        view.resolve_split_review(id, false);
        assert_eq!(pending(view), id);
        assert!(view.wiki.knowledge.error.is_some());
        view.ai_settings.model = "local".into();
        view.resolve_split_review(id, false);
        wait_for_plan(view, cx);
        server.join().unwrap();
        assert!(view.wiki.split_review.is_none() && !view.wiki.knowledge.open);
        let store = WikiStore::open(&data, &path).unwrap();
        let catalog = store.load_catalog().unwrap();
        let pages = store.load_pages().unwrap();
        assert_eq!(catalog.page_ids[slug], before.page_ids[slug]);
        let children = catalog.chapter_context(slug).unwrap().children;
        assert_eq!(children.len(), 2);
        assert!(children.iter().all(|(id, _)| pages.iter().any(|p| p.slug == *id && p.status == WikiPageStatus::Pending)));
        assert!(pages.iter().any(|p| p.slug == *slug && p.markdown.contains("Shared entry")));
        assert!(pages.iter().all(|p| !p.markdown.contains("REVIEW_ONLY")));
    });
}

#[gpui::test]
fn cancelling_does_not_decline_and_keeping_one_remembers_only_this_page(cx: &mut gpui::TestAppContext) {
    let _ = fixture(cx, |view, cx, listener, slugs| {
        let server = std::thread::spawn(move || {
            assess(&listener, "Wiki");
            assess(&listener, "Wiki");
            body(&listener, true, None, "Single");
            body(&listener, false, None, "Still single");
            assess(&listener, "Tools");
        });
        let revision = view.wiki.revision.clone();
        view.wiki_start_single_page(slugs[0].clone(), false);
        wait_for_plan(view, cx);
        let old_id = pending(view);
        view.dismiss_wiki_plan();
        assert_eq!(view.wiki.revision, revision);
        view.wiki_start_single_page(slugs[0].clone(), false);
        wait_for_plan(view, cx);
        let id = pending(view);
        assert_ne!(id, old_id);
        view.resolve_split_review(id, true);
        wait_for_plan(view, cx);
        view.wiki_start_single_page(slugs[0].clone(), false);
        wait_for_plan(view, cx);
        assert!(view.wiki.split_review.is_none());
        assert!(!view.wiki.catalog.chapter_context(&slugs[0]).unwrap().is_parent);
        assert!(view.wiki.pages.iter().any(|p| p.markdown.contains("Still single")), "{:?}", view.wiki.error);
        view.wiki_start_single_page(slugs[1].clone(), false);
        wait_for_plan(view, cx);
        pending(view);
        view.dismiss_wiki_plan();
        server.join().unwrap();
    });
}

#[gpui::test]
fn batch_collects_then_applies_selected_chapters_and_remembers_the_others(cx: &mut gpui::TestAppContext) {
    let _ = fixture(cx, |view, cx, listener, slugs| {
        let server = std::thread::spawn(move || {
            assess(&listener, "Wiki");
            assess(&listener, "Tools");
            body(&listener, true, Some("Wiki entry"), "Parent");
            body(&listener, true, None, "Single");
            body(&listener, false, None, "Single again");
        });
        view.wiki_ai_preferences.split.mode = WikiSplitMode::Automatic;
        let targets = slugs.iter().map(|slug| (slug.clone(), false)).collect::<Vec<_>>();
        view.wiki_start_batch_queue(view.active_tab_id().unwrap(), &view.wiki.revision.clone().unwrap(), &targets);
        wait_for_plan(view, cx);
        let id = pending(view);
        let review = view.wiki.split_review.as_mut().unwrap();
        assert!(review.batch && review.proposals.len() == 2);
        assert!(review.selected.remove(&slugs[1]));
        view.resolve_split_review(id, false);
        wait_for_plan(view, cx);
        assert!(view.wiki.catalog.chapter_context(&slugs[0]).unwrap().is_parent);
        assert!(!view.wiki.catalog.chapter_context(&slugs[1]).unwrap().is_parent);
        view.wiki_start_single_page(slugs[1].clone(), false);
        wait_for_plan(view, cx);
        server.join().unwrap();
        assert!(view.wiki.pages.iter().any(|p| p.markdown.contains("Single again")));
    });
}

#[gpui::test]
fn automatic_split_generates_one_child_layer_and_one_target_batch_uses_its_own_mode(cx: &mut gpui::TestAppContext) {
    let _ = fixture(cx, |view, cx, listener, slugs| {
        let server = std::thread::spawn(move || {
            assess(&listener, "Wiki");
            body(&listener, true, Some("Wiki export"), "Parent");
            body(&listener, false, Some("Wiki entry"), "First child");
            body(&listener, false, Some("Wiki export"), "Second child");
            body(&listener, false, Some("Tools"), "No review");
        });
        view.wiki_ai_preferences.split.mode = WikiSplitMode::Automatic;
        view.wiki_ai_preferences.split.generate_children = true;
        view.wiki_start_single_page(slugs[0].clone(), false);
        wait_for_plan(view, cx);
        assert!(view.wiki.split_review.is_none());
        let children = view.wiki.catalog.chapter_context(&slugs[0]).unwrap().children;
        assert_eq!(children.len(), 2, "{:?}", view.wiki.error);
        for (slug, _) in &children {
            assert!(view.wiki.pages.iter().any(|p| p.slug == *slug && p.status == WikiPageStatus::Ready));
            assert!(!view.wiki.catalog.chapter_context(slug).unwrap().is_parent);
        }
        view.wiki_ai_preferences.split.batch = WikiBatchSplitMode::Single;
        view.wiki_start_batch_queue(view.active_tab_id().unwrap(), &view.wiki.revision.clone().unwrap(), &[(slugs[1].clone(), false)]);
        wait_for_plan(view, cx);
        server.join().unwrap();
        assert!(view.wiki.pages.iter().any(|p| p.markdown.contains("No review")));
    });
}

#[gpui::test]
fn review_rechecks_the_live_store_after_the_read_lock_is_released(cx: &mut gpui::TestAppContext) {
    let _ = fixture(cx, |view, cx, listener, slugs| {
        let server = std::thread::spawn(move || assess(&listener, "Wiki"));
        view.wiki_start_single_page(slugs[0].clone(), false);
        wait_for_plan(view, cx);
        let id = pending(view);
        server.join().unwrap();
        let data = view.storage.data_dir().unwrap();
        let path = view.repo_path.clone().unwrap();
        let mut store = WikiStore::open(&data, &path).unwrap();
        let pages = store.load_pages().unwrap();
        let mut config = view.wiki.plan_config.clone();
        config.instructions = "edited by another instance".into();
        store.save_plan_config(&serde_json::to_string(&config).unwrap()).unwrap();
        let before = store.load_catalog().unwrap();
        view.resolve_split_review(id, false);
        wait_for_plan(view, cx);
        assert!(view.wiki.split_review.is_none());
        assert_eq!(store.load_catalog().unwrap(), before);
        assert_eq!(store.load_pages().unwrap(), pages);
    });
}

#[gpui::test]
fn incremental_review_only_reopens_for_a_direct_change(cx: &mut gpui::TestAppContext) {
    let _ = fixture(cx, |view, cx, listener, slugs| {
        let server = std::thread::spawn(move || {
            reply(&listener, |_| json!({"content":"not JSON"}));
            body(&listener, false, Some("Wiki"), "Initial page");
            body(&listener, false, Some("Wiki"), "Incremental");
            assess(&listener, "Wiki");
        });
        let slug = slugs[0].clone();
        view.wiki_start_single_page(slug.clone(), false);
        wait_for_plan(view, cx);
        assert!(view.wiki.pages.iter().any(|p| p.markdown.contains("Initial page")));
        view.wiki.staleness.insert(slug.clone(), PageStaleness::Touched { files: vec!["main.rs".into()] });
        view.wiki_start_single_page(slug.clone(), true);
        wait_for_plan(view, cx);
        assert!(view.wiki.pages.iter().any(|p| p.markdown.contains("Incremental")));
        view.wiki.staleness.insert(slug.clone(), PageStaleness::Direct { files: vec!["main.rs".into()] });
        view.wiki_start_single_page(slug, true);
        wait_for_plan(view, cx);
        pending(view);
        view.dismiss_wiki_plan();
        server.join().unwrap();
    });
}

#[gpui::test]
fn review_panel_wraps_actions_and_cancels_without_a_write(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext as _, Entity, Render};
    struct Panel(Entity<RepositoryView>);
    impl Render for Panel {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |view, cx| div().flex().size_full().when(view.wiki.knowledge.open,
                |root| root.child(view.render_plan_panel(window, cx))))
        }
    }
    let (_dir, entity) = fixture(cx, |view, cx, listener, slugs| {
        view.prepare_wiki_layout_test(cx);
        let server = std::thread::spawn(move || assess(&listener, "Wiki"));
        view.wiki_start_batch_queue(view.active_tab_id().unwrap(), &view.wiki.revision.clone().unwrap(), &[(slugs[0].clone(), false)]);
        wait_for_plan(view, cx);
        pending(view);
        server.join().unwrap();
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let panel = cx.new(|_| Panel(entity.clone()));
        gpui_kit::component::Root::new(panel, window, cx).bordered(false)
    });
    let (slug, before) = cx.read(|app| {
        let view = entity.read(app);
        let review = view.wiki.split_review.as_ref().unwrap();
        assert!(review.batch);
        (review.proposals[0].slug().to_owned(), view.wiki.revision.clone())
    });
    for width in [720.0, 340.0] {
        cx.simulate_resize(gpui::size(px(width), px(460.)));
        cx.update(|window, app| window.draw(app).clear(app));
        for name in ["wiki-suggestion-cancel", "wiki-suggestion-keep", "wiki-suggestion-confirm"] {
            let bounds = cx.debug_bounds(name).unwrap();
            assert!(bounds.origin.x >= px(0.) && bounds.right() <= px(width), "{name} {bounds:?}");
            assert!(bounds.origin.y >= px(0.) && bounds.bottom() <= px(460.), "{name} {bounds:?}");
        }
    }
    // GPUI 测试窗口要求静态选择器，目录生成时才为此项分配真实 slug。
    static CHECKBOX: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let bounds = cx.debug_bounds(CHECKBOX.get_or_init(|| format!("wiki-suggestion-chapter-{slug}"))).unwrap();
    cx.simulate_click(bounds.center(), Default::default());
    cx.read(|app| assert!(entity.read(app).wiki.split_review.as_ref().unwrap().selected.is_empty()));
    cx.simulate_keystrokes("escape");
    cx.read(|app| {
        let view = entity.read(app);
        assert!(view.wiki.split_review.is_none() && !view.wiki.knowledge.open);
        assert!(view.active_wiki_job().is_none());
        assert_eq!(view.wiki.revision, before);
    });
}
