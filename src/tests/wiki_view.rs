use super::*;

fn apply_agent_event(job: &mut ActiveWikiJob, event: WikiAgentEvent) {
    let (tx, rx) = async_channel::unbounded();
    jobs::emit_agent_progress(&tx, "repo", job.job_id, &job.current_target, job.done, job.total, event);
    let UiEvent::WikiJobProgress { repo_key, job_id, current_target, done, total, phase_message,
        delta_content, reset_preview, plan_step, stream_chars } = rx.try_recv().unwrap() else { panic!() };
    assert_eq!(repo_key, "repo");
    job.update_progress_ex(job_id, current_target, done, total, phase_message, delta_content, reset_preview, plan_step, stream_chars);
}

#[test]
fn wiki_progress_keeps_body_and_tool_details_until_the_next_request() {
    use khaslana::ui_i18n::{encode, resolve_in};
    let mut job = ActiveWikiJob::new(7, WikiJobKind::Pages, "overview", 1, "head".into());
    assert_eq!(job.body_notice(true), messages::SHOWING_PREVIOUS);
    assert_eq!(job.body_notice(false), messages::WAITING_FOR_BODY);
    apply_agent_event(&mut job, WikiAgentEvent::RequestStarted);
    assert_eq!(job.activity, WikiActivity::Waiting);
    let start = job.phase_started;
    assert!(job.take_progress_tick(start));
    assert!(!job.take_progress_tick(start + Duration::from_millis(420)));
    assert!(job.take_progress_tick(start + Duration::from_secs(1)));
    let usage = encode(messages::JOB_WAITING, &[("seconds", "3")]);
    apply_agent_event(&mut job, WikiAgentEvent::Progress(usage.clone()));
    apply_agent_event(&mut job, WikiAgentEvent::Delta { content: Some("  ".into()), reasoning: None });
    assert!(job.preview().is_none());
    apply_agent_event(&mut job, WikiAgentEvent::Delta { content: Some("新正文".into()), reasoning: None });
    assert_eq!(job.activity, WikiActivity::Receiving);
    assert_eq!(job.body_notice(true), messages::STREAMING_PREVIEW_NOTE);
    assert_eq!(job.received_chars, 5);
    apply_agent_event(&mut job, WikiAgentEvent::ToolActivity("read_lines {name}.rs".into()));
    assert_eq!(resolve_in(Language::ZhCn, &job.last_query), "最近的工具查询 · read_lines {name}.rs");
    assert_eq!(resolve_in(Language::En, &job.last_query), "Latest tool query · read_lines {name}.rs");
    assert_eq!(job.phase_message, usage);
    apply_agent_event(&mut job, WikiAgentEvent::Progress(encode(messages::FINALIZING, &[])));
    assert_eq!(job.preview(), Some("  新正文"));
    apply_agent_event(&mut job, WikiAgentEvent::RequestStarted);
    assert_eq!(job.preview(), None);
    assert_eq!(job.received_chars, 0);
    assert!(job.phase_message.is_empty());
    assert_eq!(job.body_notice(true), messages::SHOWING_PREVIOUS);
}

#[test]
fn wiki_progress_separates_planning_publication_and_pages_and_rejects_late_results() {
    let mut job = ActiveWikiJob::new(8, WikiJobKind::Plan, "", 1, "head".into());
    assert_eq!(job.title(&[], Language::En), messages::PLAN_RUNNING.en);
    assert!(!job.matches_body(WikiJobKind::Pages, "overview", "head"));
    job.kind = WikiJobKind::Apply;
    assert_eq!(job.title(&[], Language::ZhCn), messages::APPLY_RUNNING.zh);
    job.begin_overview();
    assert_eq!(job.title(&[], Language::En), messages::OVERVIEW_RUNNING.en);
    assert!(job.matches_body(WikiJobKind::Pages, "overview", "head"));
    assert!(!job.matches_body(WikiJobKind::Symbol, "overview", "head"));
    assert!(!job.matches_body(WikiJobKind::Pages, "overview", "other"));
    job.update_progress(7, "overview".into(), 0, 1, String::new(), Some("late".into()), false);
    assert_eq!(job.preview(), None);
    let large = format!("{}结束", "正文".repeat(8000));
    apply_agent_event(&mut job, WikiAgentEvent::Delta { content: Some(large), reasoning: None });
    assert!(job.preview().unwrap().ends_with("结束"));
    assert!(job.streaming_preview.len() <= 24 * 1024);
    assert_eq!(job.body_notice(true), messages::STREAMING_TAIL_NOTE);
    job.cancel();
    apply_agent_event(&mut job, WikiAgentEvent::Progress("late".into()));
    apply_agent_event(&mut job, WikiAgentEvent::Delta { content: Some("late".into()), reasoning: None });
    assert_eq!(job.preview(), None);
    assert!(job.phase_message.is_empty());
    assert_eq!(job.title(&[], Language::En), messages::CANCELLING_JOB.en);
    assert!(!job.finish_target(8, WikiJobKind::Pages, "overview"));
}

#[test]
fn wiki_batch_progress_tracks_completed_pages_without_replaying_previous_deltas() {
    let mut job = ActiveWikiJob::new(9, WikiJobKind::Pages, "first", 2, "head".into());
    assert!(job.has_determinate_progress());
    assert!(job.title(&[], Language::ZhCn).contains("1/2"));
    assert!(job.finish_target(9, WikiJobKind::Pages, "first"));
    assert_eq!(job.done, 1);
    job.update_progress(9, "second".into(), 1, 2, "next".into(), None, true);
    job.update_progress(9, "first".into(), 0, 2, String::new(), Some("late".into()), true);
    assert!(job.title(&[], Language::En).contains("2/2"));
    assert!(job.matches_body(WikiJobKind::Pages, "second", "head"));
    assert_eq!(job.preview(), None);
    assert!(!job.finish_target(9, WikiJobKind::Pages, "first"));
    assert!(job.finish_target(9, WikiJobKind::Pages, "second"));
    assert_eq!(job.done, 2);
    assert_eq!(job.title(&[], Language::En), messages::FINALIZING.en);
}

#[test]
fn assessment_phase_survives_tool_updates_and_restarts_progress_for_the_final_queue() {
    let mut job = ActiveWikiJob::new(11, WikiJobKind::Pages, "a", 3, "head".into());
    let title = khaslana::ui_i18n::encode(review::ASSESSING, &[("current", "2"), ("total", "3"), ("title", "Wiki")]);
    job.update_progress(11, "b".into(), 1, 3, title, None, true);
    job.update_progress(11, "b".into(), 1, 3, "request".into(), None, false);
    assert!(job.title(&[], Language::En).contains("Checking for splits 2/3"));
    assert!(job.title(&[], Language::ZhCn).contains("评估章节拆分 2/3"));
    assert_eq!(job.phase_message, "request");
    job.begin_writing(5);
    job.update_progress(11, "a".into(), 0, 5, String::new(), Some("body".into()), true);
    assert!(job.title(&[], Language::En).contains("1/5"));
    assert_eq!(job.preview(), Some("body"));
}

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

#[test]
fn wiki_page_progress_tracks_thinking_chars_and_recent_queries() {
    let mut job = ActiveWikiJob::new(11, WikiJobKind::Pages, "overview", 1, "head".into());
    apply_agent_event(&mut job, WikiAgentEvent::RequestStarted);
    assert_eq!(job.activity, WikiActivity::Waiting);
    apply_agent_event(&mut job, WikiAgentEvent::ThinkingChars(128));
    assert_eq!(job.activity, WikiActivity::Thinking);
    assert_eq!(job.thinking_chars, 128);
    apply_agent_event(&mut job, WikiAgentEvent::Delta { content: Some("# 总览".into()), reasoning: None });
    assert_eq!(job.activity, WikiActivity::Receiving);
    for idx in 1..=4 {
        apply_agent_event(&mut job, WikiAgentEvent::ToolActivity(format!("read_lines file{idx}.rs")));
    }
    assert_eq!(job.recent_queries.len(), 3);
    assert!(khaslana::ui_i18n::resolve_in(Language::En, &job.recent_queries[0]).contains("file2.rs"));
    assert!(khaslana::ui_i18n::resolve_in(Language::En, &job.recent_queries[2]).contains("file4.rs"));
    assert!(job.finish_target(11, WikiJobKind::Pages, "overview"));
    assert!(job.recent_queries.is_empty());
    assert_eq!(job.thinking_chars, 0);
}

#[test]
fn wiki_plan_progress_keeps_stages_usage_and_safe_tool_summaries_separate() {
    use khaslana::ui_i18n::{encode, resolve_in};
    use khaslana::wiki::agent::WikiPlanActivity::*;
    let mut plan = ActiveWikiJob::new(12, WikiJobKind::Plan, "", 1, "head".into());
    let (tx, rx) = async_channel::unbounded();
    let emit = |job: &mut ActiveWikiJob, event| {
        jobs::emit_plan_activity(&tx, "repo", 12, event);
        let UiEvent::WikiJobProgress { job_id, current_target, done, total, phase_message, delta_content,
            reset_preview, plan_step, stream_chars, .. } = rx.try_recv().unwrap() else { panic!() };
        assert!(delta_content.is_none());
        job.update_progress_ex(job_id, current_target, done, total, phase_message, delta_content, reset_preview, plan_step, stream_chars);
    };
    let stage = |step, done| Stage { step, done, total: 1, message: format!("stage {step}") };
    emit(&mut plan, stage(0, 0));
    emit(&mut plan, stage(1, 0));
    emit(&mut plan, RequestStarted);
    assert_eq!(plan.activity, WikiActivity::Waiting);
    let usage = encode(messages::JOB_WAITING, &[("seconds", "3")]);
    plan.update_progress(12, String::new(), 0, 0, usage.clone(), None, false);
    emit(&mut plan, StreamChars { content_chars: 0, reasoning_chars: 256 });
    assert_eq!(plan.activity, WikiActivity::Thinking);
    emit(&mut plan, StreamChars { content_chars: 512, reasoning_chars: 0 });
    assert_eq!(plan.activity, WikiActivity::Receiving);
    assert_eq!((plan.thinking_chars, plan.received_chars), (256, 512));
    assert!(plan.preview().is_none());
    for i in [1, 2, 3, 4, 4] {
        emit(&mut plan, ToolActivity(format!("read_lines {{name}}{i}.rs")));
    }
    assert_eq!(plan.recent_queries.len(), 3);
    assert_eq!(resolve_in(Language::ZhCn, &plan.recent_queries[0]), "最近的工具查询 · read_lines {name}2.rs");
    assert_eq!(resolve_in(Language::En, &plan.last_query), "Latest tool query · read_lines {name}4.rs");
    assert_eq!((plan.plan_step, plan.done, plan.total), (1, 0, 1));
    assert!(!plan.has_determinate_progress());
    assert_eq!(plan.plan_phase, "stage 1");
    assert_eq!(plan.phase_message, usage);
    emit(&mut plan, stage(2, 0));
    emit(&mut plan, RequestStarted);
    assert_eq!(plan.recent_queries.len(), 3);
    assert_eq!((plan.thinking_chars, plan.received_chars), (0, 0));
    emit(&mut plan, StreamChars { content_chars: 10, reasoning_chars: 0 });
    emit(&mut plan, stage(3, 0));
    assert_eq!(plan.activity, WikiActivity::Working);
    emit(&mut plan, stage(2, 0));
    assert_eq!(plan.plan_step, 2);
    emit(&mut plan, stage(3, 1));
    plan.update_progress(12, String::new(), 0, 0, usage.clone(), None, false);
    assert_eq!((plan.plan_step, plan.done, plan.total), (3, 1, 1));
    assert_eq!(plan.plan_phase, "stage 3");
    assert_eq!(plan.phase_message, usage);
    plan.cancel();
    emit(&mut plan, ToolActivity("late".into()));
    assert!(plan.recent_queries.is_empty() && plan.plan_phase.is_empty());
}

#[test]
fn wiki_query_stage_and_job_badges_map_to_semantic_tokens() {
    assert_eq!(
        classify_query_stage("read_lines src/main.rs:1-80"),
        (messages::STAGE_ACTION_READ, ui_theme::WIKI_STAGE_READ_BG, ui_theme::WIKI_STAGE_READ_FG)
    );
    assert_eq!(
        classify_query_stage("search_code WikiTabState"),
        (messages::STAGE_ACTION_GREP, ui_theme::WIKI_STAGE_GREP_BG, ui_theme::WIKI_STAGE_GREP_FG)
    );
    assert_eq!(
        classify_query_stage("get_symbol_detail GitService::stage"),
        (messages::STAGE_ACTION_SYMBOL, ui_theme::WIKI_STAGE_EDIT_BG, ui_theme::WIKI_STAGE_EDIT_FG)
    );
    assert_eq!(
        classify_query_stage("get_file_tree src/wiki"),
        (messages::STAGE_ACTION_TREE, ui_theme::WIKI_STAGE_THINKING_BG, ui_theme::WIKI_STAGE_THINKING_FG)
    );
    assert_eq!(
        classify_query_stage("custom_probe"),
        (messages::STAGE_ACTION_TOOL, ui_theme::SURFACE_SUNKEN, ui_theme::CONTENT_SECONDARY)
    );

    let mut job = ActiveWikiJob::new(20, WikiJobKind::Pages, "overview", 1, "head".into());
    assert_eq!(
        job.stage_badge(true),
        (messages::JOB_STAGE_QUEUED, ui_theme::SURFACE_SUNKEN, ui_theme::CONTENT_SECONDARY)
    );
    assert_eq!(
        job.stage_badge(false),
        (messages::JOB_STAGE_WORKING, ui_theme::WIKI_STAGE_READ_BG, ui_theme::WIKI_STAGE_READ_FG)
    );
    job.activity = WikiActivity::Thinking;
    assert_eq!(
        job.stage_badge(false),
        (messages::JOB_STAGE_THINKING, ui_theme::WIKI_STAGE_THINKING_BG, ui_theme::WIKI_STAGE_THINKING_FG)
    );
    job.activity = WikiActivity::Receiving;
    assert_eq!(
        job.stage_badge(false),
        (messages::JOB_STAGE_RECEIVING, ui_theme::WIKI_STAGE_GREP_BG, ui_theme::WIKI_STAGE_GREP_FG)
    );
    job.kind = WikiJobKind::Apply;
    job.activity = WikiActivity::Working;
    assert_eq!(
        job.stage_badge(false),
        (messages::JOB_STAGE_WORKING, ui_theme::WIKI_STAGE_EDIT_BG, ui_theme::WIKI_STAGE_EDIT_FG)
    );

    let mut state = WikiTabState {
        trace_expanded: true,
        ..Default::default()
    };
    state.reset_after_clear();
    assert!(!state.trace_expanded);
}
