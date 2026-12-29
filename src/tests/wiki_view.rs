use super::*;

#[test]
fn clearing_wiki_invalidates_every_pending_reader_and_pending_navigation() {
    let mut state = WikiTabState {
        loaded: true,
        loading: true,
        load_generation: 4,
        staleness_generation: 8,
        symbol_lens_loading: true,
        symbol_lens_request_id: 12,
        symbol_tree_generation: 16,
        omni_loading: true,
        omni_request_id: 20,
        omni_open: true,
        pending_reverse_lookup: Some(("src/lib.rs".into(), Some(2))),
        ..Default::default()
    };
    assert!(state.accepts_load(4));
    state.reset_after_clear();
    assert!(!state.accepts_load(4));
    assert!(!state.loaded && !state.loading && !state.symbol_lens_loading && !state.omni_loading);
    assert!(state.pending_reverse_lookup.is_none());
    assert!(!state.omni_open && !state.ready_to_write());
    assert_eq!(
        (
            state.staleness_generation,
            state.symbol_lens_request_id,
            state.omni_request_id
        ),
        (9, 13, 21)
    );
    assert_eq!(state.symbol_tree_generation, 17);
    state.loading = true;
    assert!(!state.accepts_load(4));
    assert!(state.accepts_load(5));
}

#[test]
fn finished_page_invalidates_older_load_without_dropping_pending_reverse_lookup() {
    let mut state = WikiTabState {
        loading: true,
        load_generation: 3,
        pending_reverse_lookup: Some(("lib.rs".into(), Some(8))),
        ..Default::default()
    };
    state.invalidate_workspace_load();
    assert!(!state.accepts_load(3));
    assert!(!state.loading);
    assert_eq!(
        state.pending_reverse_lookup,
        Some(("lib.rs".into(), Some(8)))
    );
}

#[test]
fn search_cannot_confirm_old_results_during_lookup() {
    let mut state = WikiTabState::default();
    state.omni_results.pages.push(WikiPageSearchHit {
        slug: "old".into(),
        title: "Old".into(),
        summary: String::new(),
        status: WikiPageStatus::Ready,
    });
    assert_eq!(state.omni_total_items(), 1);
    state.omni_loading = true;
    assert_eq!(state.omni_total_items(), 0);
}

#[test]
fn narrow_window_keeps_compact_commands_at_minimum_size() {
    assert!(compact_wiki_commands(crate::chrome_view::MIN_WINDOW_WIDTH));
    assert!(compact_wiki_commands(1000.0));
    assert!(!compact_wiki_commands(1440.0));
}

#[test]
fn note_links_use_note_baseline_and_never_fall_back_to_current_head() {
    let mut state = WikiTabState {
        active_view: WikiActiveView::Symbol("entry".into()),
        head_commit_oid: "head".into(),
        ..Default::default()
    };
    assert!(state.current_wiki_jump_commit_oid().is_empty());
    let note = khaslana::wiki::WikiSymbolNoteRecord {
        qualified_name: "entry".into(),
        symbol_name: "entry".into(),
        symbol_kind: "Function".into(),
        file_path: "src/lib.rs".into(),
        start_line: 1,
        end_line: 3,
        blob_oid: String::new(),
        module_slug: String::new(),
        base_commit_oid: "note".into(),
        language: "en".into(),
        model: String::new(),
        prompt_version: 1,
        status: WikiPageStatus::Ready,
        markdown: "note".into(),
        verified_citations: vec![],
        invalid_citations: vec![],
        error_message: String::new(),
        generated_at_millis: 1,
        updated_at_millis: 1,
    };
    state.symbol_lens = Some(SymbolLensModel {
        qualified_name: "entry".into(),
        name: "entry".into(),
        label: "Function".into(),
        file_path: "src/lib.rs".into(),
        start_line: 10,
        end_line: 12,
        commit_oid: "head".into(),
        signature: String::new(),
        docstring: String::new(),
        source_lines: vec![],
        source_truncated: false,
        members: vec![],
        callers: vec![],
        callees: vec![],
        module_slug: None,
        module_title: None,
        module_excerpt: None,
        ai_note: Some(note),
        ai_note_staleness: PageStaleness::Direct { files: vec![] },
    });
    assert_eq!(state.current_wiki_jump_commit_oid(), "note");
    state.symbol_lens.as_mut().unwrap().ai_note_staleness = PageStaleness::BaseUnavailable {
        commit_oid: "note".into(),
    };
    assert!(state.current_wiki_jump_commit_oid().is_empty());
}

#[test]
fn wiki_column_widths_respect_bounds_and_preserve_center_min_width() {
    // 宽屏充裕空间：忠实保留用户拖拽的左右栏宽度（钳制在合法区间内）。
    assert_eq!(
        resolve_wiki_column_widths(1400.0, 320.0, 260.0, true),
        (320.0, 260.0)
    );
    assert_eq!(
        resolve_wiki_column_widths(1400.0, 999.0, 999.0, true),
        (MAX_WIKI_LEFT_WIDTH, MAX_WIKI_RIGHT_WIDTH)
    );
    assert_eq!(
        resolve_wiki_column_widths(1400.0, 10.0, 10.0, true),
        (MIN_WIKI_LEFT_WIDTH, MIN_WIKI_RIGHT_WIDTH)
    );

    // 较窄三栏窗口：当左右栏偏好之和超过侧栏预算时温和等比压缩，且保证中栏 >= 360px、左右不低于下限。
    let (left, right) = resolve_wiki_column_widths(1000.0, 440.0, 380.0, true);
    assert!(left >= MIN_WIKI_LEFT_WIDTH && right >= MIN_WIKI_RIGHT_WIDTH);
    assert!(
        1000.0 - left - right - WIKI_SPLITTER_GAP * 2.0 >= MIN_WIKI_CENTER_WIDTH - 0.5,
        "中栏必须保留最小阅读宽度: left={left}, right={right}"
    );

    // 右栏隐藏时仅保留左栏并把剩余空间全给中栏。
    let (only_left, zero_right) = resolve_wiki_column_widths(900.0, 440.0, 260.0, false);
    assert_eq!(only_left, 440.0);
    assert_eq!(zero_right, 0.0);

    // 清空 Wiki 数据后同时退出聚焦最大化态。
    let mut state = WikiTabState {
        reader_maximized: true,
        ..Default::default()
    };
    state.reset_after_clear();
    assert!(!state.reader_maximized);
}
