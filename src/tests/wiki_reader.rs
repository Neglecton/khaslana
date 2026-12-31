use super::*;
use gpui::AppContext as _;
use khaslana::wiki::{CitationKind, VerifiedCitation};

fn page(slug: &str, markdown: String) -> WikiPageRecord {
    WikiPageRecord {
        slug: slug.into(), title: slug.into(), parent_slug: None, order_index: 0,
        kind: if slug == "overview" { WikiPageKind::Overview } else { WikiPageKind::Module },
        summary: String::new(), cluster_ids: vec![], owned_files: vec![], focus_symbols: vec![],
        status: WikiPageStatus::Ready, base_commit_oid: "abc1234".into(), language: String::new(),
        model: String::new(), prompt_version: 0, markdown, verified_citations: vec![],
        invalid_citations: vec![], error_message: String::new(), generated_at_millis: 0, updated_at_millis: 0,
    }
}

fn sources(count: usize) -> Vec<VerifiedCitation> {
    (0..count).map(|i| VerifiedCitation {
        kind: CitationKind::Source, label: format!("Source {i}"), uri: format!("klado-src://src/{i}.rs"),
        file_path: format!("src/{i}.rs"), start_line: Some(1), end_line: Some(10), qualified_name: None,
    }).collect()
}

#[test]
fn reader_separates_preview_and_published_versions_and_restores_only_the_same_text() {
    let mut reader = Reader::default();
    let mut page = page("overview", "# Heading\n\nText\n\nLast".into());
    page.verified_citations = sources(5);
    let doc = reader.install(Document::new(&page, 0, &page.markdown, None));
    doc.list.scroll_to(ListOffset { item_ix: 2, offset_in_item: px(8.) });
    reader.invalidate(Some("unrelated"));
    assert!(reader.is_current(&doc));
    reader.invalidate(None);
    let restored = reader.install(Document::new(&page, 1, &page.markdown, None));
    assert_eq!(restored.list.logical_scroll_top().item_ix, 2);
    assert_eq!(restored.list.logical_scroll_top().offset_in_item, px(8.));
    page.markdown = page.markdown.replace("Text", "Edit");
    let changed = reader.install(Document::new(&page, 1, &page.markdown, None));
    assert_eq!(changed.list.logical_scroll_top().item_ix, 0);
    assert_eq!(changed.citations.len(), 5);
    let job = ActiveWikiJob::new(1, WikiJobKind::Pages, "overview", 1, "abc1234".into());
    let preview = reader.install(Document::new(&page, 1, "# Live\n\nNew", Some(&job)));
    assert!(preview.toc.is_empty() && preview.symbols.is_empty() && preview.citations.is_empty());
    assert_eq!(&*preview.offsets("Edit", true), &[0, 0, 0]);
    assert_eq!(&*preview.offsets("new", false), &[0, 0, 1]);
    assert_eq!(&*preview.offsets("new", true), &[0, 0, 0]);
}

#[gpui::test]
fn overview_reader_indexes_current_navigation_but_never_appends_it_to_preview(cx: &mut gpui::TestAppContext) {
    use khaslana::wiki::catalog::CatalogNode;
    cx.update(gpui_kit::init);
    let entity = cx.new(RepositoryView::in_memory_for_test);
    entity.update(cx, |view, _| {
        view.repo_path = Some(PathBuf::from("wiki-test"));
        let mut target = page("target", String::new());
        target.status = WikiPageStatus::Pending;
        view.wiki.catalog.nodes = vec![
            CatalogNode { id: "group".into(), title: "Core services".into(), ..Default::default() },
            CatalogNode { id: "item".into(), title: "Chapter title".into(),
                slug: Some(target.slug.clone()), parent: Some("group".into()) },
        ];
        view.wiki.install_pages(vec![page("overview", "# Saved".into()), target]);
        let saved = view.wiki_document().unwrap();
        assert_eq!(saved.offsets("Chapter title", true).last(), Some(&1));
        assert!(saved.toc.iter().any(|h| h.level == 3 && h.text == "Core services"));
        assert_eq!(view.wiki.pages[0].markdown, "# Saved");
        let key = view.active_wiki_repo_key().unwrap();
        let mut job = ActiveWikiJob::new(7, WikiJobKind::Pages, "overview", 1, String::new());
        job.update_progress(7, "overview".into(), 0, 1, String::new(), Some("Live draft".into()), false);
        view.active_wiki_jobs.insert(key, job);
        let preview = view.wiki_document().unwrap();
        assert_eq!(preview.offsets("Chapter title", true).last(), Some(&0));
    });
}

#[gpui::test]
fn overview_table_link_opens_pending_chapter_at_narrow_and_regular_width(cx: &mut gpui::TestAppContext) {
    use khaslana::wiki::catalog::CatalogNode;
    use std::sync::Mutex;

    struct Preview(MdRows, MdSearchHighlight, MdLinkHandler);
    impl Render for Preview {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().flex().flex_col().w_full().children((0..self.0.len()).map(|i| {
                self.0.render(i, "overview-test", Some(&self.2), None, Some(&self.1), 0)
            }))
        }
    }

    cx.update(gpui_kit::init);
    for (language, width, title) in [("zh-CN", 380., "仓库核心与操作编排"), ("en", 760., "Repository operations and state")] {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        let rows = entity.update(cx, |view, _| {
            let mut overview = page("overview", "## Architecture\n\nEntry".into());
            overview.language = language.into();
            let mut target = page("chapter", String::new());
            target.status = WikiPageStatus::Pending;
            target.summary = "Repository state and the lifetime of a background operation".into();
            view.wiki.catalog.nodes = vec![CatalogNode { id: "chapter-id".into(), title: title.into(),
                slug: Some(target.slug.clone()), parent: None }];
            view.wiki.install_pages(vec![overview, target]);
            let source = view.wiki.catalog.reading_markdown(&view.wiki.pages[0], &view.wiki.pages);
            MdRows::new(Arc::new(parse_markdown_blocks(&source)))
        });
        // 以实际绘出的命中文字定位，避免依赖主题、列宽和字体的固定坐标。
        let anchor = Arc::new(Mutex::new(None));
        let marker = anchor.clone();
        let search = MdSearchHighlight { query: title.into(), case_sensitive: true, active_match: 0,
            on_match_paint: Arc::new(move |_, bounds| *marker.lock().unwrap() = Some(bounds.origin)) };
        let weak = entity.downgrade();
        let handler: MdLinkHandler = Arc::new(move |uri, _, app| {
            weak.update(app, |view, _| view.wiki_handle_uri(uri)).unwrap();
        });
        let (_, window) = cx.add_window_view(|_, _| Preview(rows, search, handler));
        window.simulate_resize(gpui::size(px(width), px(500.)));
        window.update(|window, app| window.draw(app).clear(app));
        let position = anchor.lock().unwrap().expect("chapter link was painted");
        window.simulate_click(position + point(px(1.), px(6.)), Default::default());
        assert!(window.read(|app| matches!(&entity.read(app).wiki.active_view, WikiActiveView::Module(slug) if slug == "chapter")), "{language}");
    }
}

#[gpui::test]
fn retry_replaces_same_length_preview_without_an_intermediate_frame(cx: &mut gpui::TestAppContext) {
    cx.update(gpui_kit::init);
    let entity = cx.new(RepositoryView::in_memory_for_test);
    entity.update(cx, |view, _| {
        view.repo_path = Some(PathBuf::from("wiki-test"));
        view.wiki.install_pages(vec![page("overview", "# Saved".into())]);
        let key = view.active_wiki_repo_key().unwrap();
        view.active_wiki_jobs.insert(key.clone(), ActiveWikiJob::new(7, WikiJobKind::Pages, "overview", 1, String::new()));
        for text in ["first", "retry"] {
            let job = view.active_wiki_jobs.get_mut(&key).unwrap();
            job.update_progress(7, "overview".into(), 0, 1, String::new(), None, true);
            job.update_progress(7, "overview".into(), 0, 1, String::new(), Some(text.into()), false);
            let doc = view.wiki_document().unwrap();
            assert_eq!(&*doc.offsets(text, true), &[0, 1]);
            assert!(Rc::ptr_eq(&doc, &view.wiki_document().unwrap()));
            assert!(doc.toc.is_empty());
        }
        view.active_wiki_jobs.get_mut(&key).unwrap().cancel();
        let doc = view.wiki_document().unwrap();
        assert_eq!(doc.toc[0].text, "Saved");
        assert_eq!(&*doc.offsets("retry", true), &[0, 0]);
    });
}

#[gpui::test]
fn reader_only_draws_nearby_rows_and_can_seek_to_unseen_text(cx: &mut gpui::TestAppContext) {
    struct Preview(gpui::Entity<RepositoryView>);
    impl Render for Preview {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |view, cx| {
                view.ensure_kit_fields(window, cx);
                div().flex().size_full().child(view.render_wiki_center_pane(window, false, cx))
            })
        }
    }
    cx.update(gpui_kit::init);
    let entity = cx.new(RepositoryView::in_memory_for_test);
    let mut overview = page("overview", format!("# Start\n\n{}## End\n\n{}",
        "Paragraph with **emphasis**.\n\n".repeat(10_000), "- 远端命中\n".repeat(100)));
    overview.verified_citations = sources(1_000);
    entity.update(cx, |view, _| {
        view.wiki.install_pages(vec![overview, page("other", "# Other".into())]);
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let preview = cx.new(|_| Preview(entity.clone()));
        gpui_kit::component::Root::new(preview, window, cx).bordered(false)
    });
    cx.simulate_resize(gpui::size(px(760.), px(540.)));
    let draw = |cx: &mut gpui::VisualTestContext| cx.update(|window, app| window.draw(app).clear(app));
    draw(cx);
    let doc = cx.read(|app| entity.read(app).wiki.reader.document().unwrap().clone());
    assert!(doc.list.item_count() > 11_000);
    assert!(doc.list.max_offset_for_scrollbar().y > px(100_000.));
    let wheel = gpui::ScrollWheelEvent {
        position: doc.list.viewport_bounds().center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-240.))), ..Default::default()
    };
    cx.simulate_mouse_move(wheel.position, None, Default::default());
    cx.simulate_event(wheel);
    draw(cx);
    assert!(doc.list.scroll_px_offset_for_scrollbar().y < px(0.));
    doc.rendered.set(0);
    doc.jump_to_heading(doc.toc[1].block_index);
    draw(cx);
    let heading = doc.list.logical_scroll_top().item_ix;
    assert_eq!(heading, 10_002);
    let drawn = doc.rendered.replace(0);
    eprintln!("Wiki: {drawn} row builds for {} items after a distant jump", doc.list.item_count());
    assert!((1..100).contains(&drawn));
    let hits = doc.offsets("远端命中", true);
    assert!(Rc::ptr_eq(&hits, &doc.offsets("远端命中", true)));
    doc.jump_to_match(&hits, 99);
    draw(cx);
    assert!(doc.list.logical_scroll_top().item_ix > heading);
    assert!(doc.rendered.get() < 100);
    cx.update(|window, app| entity.update(app, |view, cx| {
        view.main_mode = MainMode::Wiki;
        view.wiki_find.set_value("远端命中");
        view.open_wiki_find(window, cx);
    }));
    draw(cx);
    cx.simulate_keystrokes("shift-enter");
    draw(cx);
    assert_eq!(cx.read(|app| entity.read(app).wiki.find_current), 99);
    assert!(doc.list.logical_scroll_top().item_ix > heading);
    cx.simulate_keystrokes("enter");
    draw(cx);
    assert_eq!(cx.read(|app| entity.read(app).wiki.find_current), 0);
    cx.simulate_keystrokes("escape");
    draw(cx);
    assert!(!cx.read(|app| entity.read(app).wiki.find_open));
    let before = doc.list.logical_scroll_top();
    cx.update(|_, app| entity.update(app, |view, _| {
        view.wiki_open_module_page("other".into(), true);
        assert_eq!(view.wiki_document().unwrap().list.logical_scroll_top().item_ix, 0);
        view.wiki_navigate_back();
        let restored = view.wiki_document().unwrap();
        assert_eq!(restored.list.logical_scroll_top().item_ix, before.item_ix);
        assert_eq!(restored.list.logical_scroll_top().offset_in_item, before.offset_in_item);
    }));
}

#[test]
fn catalog_neighbor_pages_and_active_toc_follow_outline_order_and_scroll() {
    use khaslana::wiki::catalog::{CatalogNode, WikiCatalog};

    let catalog = WikiCatalog {
        nodes: vec![
            CatalogNode { id: "ov".into(), title: "项目总览".into(), slug: Some("overview".into()), parent: None },
            CatalogNode { id: "grp".into(), title: "核心模块".into(), slug: None, parent: None },
            CatalogNode { id: "a".into(), title: "模块 A".into(), slug: Some("mod-a".into()), parent: Some("grp".into()) },
            CatalogNode { id: "missing".into(), title: "缺失页".into(), slug: Some("ghost".into()), parent: Some("grp".into()) },
            CatalogNode { id: "b".into(), title: "模块 B".into(), slug: Some("mod-b".into()), parent: Some("grp".into()) },
        ],
        ..Default::default()
    };
    let pages = vec![
        page("overview", "# 一级标题\n\n导语\n\n## 二级标题\n\n内容\n\n### 三级标题\n\n结尾".into()),
        page("mod-a", "# A".into()),
        page("mod-b", "# B".into()),
    ];

    // 首项无上一页，自动跳过纯分组和缺失页面，指向实际存在的下一文档。
    assert_eq!(
        catalog_neighbor_pages(&catalog, &pages, "overview"),
        (None, Some(("mod-a".into(), "模块 A".into())))
    );
    assert_eq!(
        catalog_neighbor_pages(&catalog, &pages, "mod-a"),
        (
            Some(("overview".into(), "项目总览".into())),
            Some(("mod-b".into(), "模块 B".into())),
        )
    );
    assert_eq!(
        catalog_neighbor_pages(&catalog, &pages, "mod-b"),
        (Some(("mod-a".into(), "模块 A".into())), None)
    );

    // 挂载翻页卡只追加列表末项，不影响正文标题行索引与 TOC 激活追踪。
    let (prev, next) = catalog_neighbor_pages(&catalog, &pages, "overview");
    let doc = Document::new(&pages[0], 0, &pages[0].markdown, None).with_neighbors(prev, next);
    assert!(doc.has_pager());
    assert_eq!(doc.toc.len(), 3);
    assert_eq!(doc.active_toc_block(), Some(doc.toc[0].block_index));
    doc.jump_to_heading(doc.toc[1].block_index);
    assert_eq!(doc.active_toc_block(), Some(doc.toc[1].block_index));
    doc.jump_to_heading(doc.toc[2].block_index);
    assert_eq!(doc.active_toc_block(), Some(doc.toc[2].block_index));
}
