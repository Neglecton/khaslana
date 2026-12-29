use super::*;

#[test]
fn remote_writes_require_a_clean_merge_and_rebase_state() {
    let mut snapshot = RepositorySnapshot::default();
    // 远程快照的 path 本来就为空，不能据此禁用操作。
    assert_eq!(remote_write_blocker(&snapshot), None);
    snapshot.conflicts.push("src/conflict.rs".into());
    assert_eq!(remote_write_blocker(&snapshot), Some(remote_messages::CONFLICT_HELP));
    snapshot.conflicts.clear();
    snapshot.merge_in_progress = true;
    assert_eq!(remote_write_blocker(&snapshot), Some(remote_messages::CONFLICT_HELP));
    snapshot.merge_in_progress = false;
    snapshot.rebase_in_progress = true;
    assert_eq!(remote_write_blocker(&snapshot), Some(remote_messages::CONFLICT_HELP));
}

#[test]
fn change_sections_keep_staged_header_only_when_both_sides_are_empty() {
    assert_eq!(
        change_sections_layout(0, false, 0, false),
        ChangeSectionsLayout {
            show_staged: true,
            staged: ChangeSectionHeight::HeaderOnly,
            unstaged: ChangeSectionHeight::Compact,
        }
    );
}

#[test]
fn change_sections_share_remaining_height_when_both_sides_have_content() {
    assert_eq!(
        change_sections_layout(1, false, 20_000, false),
        ChangeSectionsLayout {
            show_staged: true,
            staged: ChangeSectionHeight::Fill,
            unstaged: ChangeSectionHeight::Fill,
        }
    );
}

#[test]
fn loading_section_keeps_space_while_empty_peer_stays_compact() {
    assert_eq!(
        change_sections_layout(0, true, 0, false),
        ChangeSectionsLayout {
            show_staged: true,
            staged: ChangeSectionHeight::Fill,
            unstaged: ChangeSectionHeight::Compact,
        }
    );
}

/// 无暂存内容时已暂存区常驻一行紧凑标题栏（HeaderOnly），不占空列表空间，未暂存列表仍占剩余高度。
#[test]
fn staged_section_stays_header_only_when_index_is_clean() {
    let layout = change_sections_layout(0, false, 12, false);
    assert!(layout.show_staged);
    assert_eq!(layout.staged, ChangeSectionHeight::HeaderOnly);
    assert_eq!(layout.unstaged, ChangeSectionHeight::Fill);
}

/// 暂存区加载期间展开占位，加载完成仍为空则回落为单行标题栏。
#[test]
fn staged_section_expands_while_loading_then_collapses_to_header_only_when_empty() {
    assert_eq!(
        change_sections_layout(0, true, 3, false).staged,
        ChangeSectionHeight::Fill
    );
    assert_eq!(
        change_sections_layout(0, false, 3, false).staged,
        ChangeSectionHeight::HeaderOnly
    );
}

/// 提交按钮悬停提示保留完整分支名（支持中英文），HEAD 脱离分支时退化为通用提示。
#[test]
fn commit_branch_tooltip_keeps_full_name_in_both_languages() {
    use khaslana::language::Language;

    let long_branch = "feature/cnb_gitc_very_long_branch_name";
    assert_eq!(
        commit_branch_tooltip_in(Language::ZhCn, Some(long_branch)),
        format!("提交到 {long_branch}")
    );
    assert_eq!(
        commit_branch_tooltip_in(Language::En, Some(long_branch)),
        format!("Commit to {long_branch}")
    );
    assert_eq!(
        commit_branch_tooltip_in(Language::ZhCn, None),
        "提交到当前分支"
    );
    assert_eq!(
        commit_branch_tooltip_in(Language::En, Some("   ")),
        "Commit to current branch"
    );
}

/// 提交区标题行分支标签保留完整分支名，由布局层按实际可用宽度省略，不手工截断。
#[test]
fn commit_branch_tag_preserves_full_branch_name_for_layout_truncation() {
    assert_eq!(commit_branch_tag(None), None);
    assert_eq!(commit_branch_tag(Some("  ")), None);
    assert_eq!(
        commit_branch_tag(Some("  master  ")),
        Some("master".to_string())
    );

    let long_branch = "feat/ui-polish-and-diff-highlights-with-very-long-suffix";
    assert_eq!(
        commit_branch_tag(Some(long_branch)),
        Some(long_branch.to_string())
    );
}

struct CommitHeaderBranchTagFixture {
    container_width: f32,
    branch: String,
    tag_width: std::rc::Rc<std::cell::Cell<f32>>,
    action_width: std::rc::Rc<std::cell::Cell<f32>>,
}

impl gpui::Render for CommitHeaderBranchTagFixture {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let tag_width = self.tag_width.clone();
        let action_width = self.action_width.clone();
        let tag = div()
            .id("test-commit-branch-tag")
            .relative()
            .min_w(px(0.0))
            .max_w_full()
            .px(px(6.0))
            .py(px(1.0))
            .text_size(px(11.0))
            .truncate()
            .child(self.branch.clone())
            .child(
                div().absolute().inset_0().child(gpui::canvas(
                    move |bounds, _, _| tag_width.set(f32::from(bounds.size.width)),
                    |_, _, _, _| {},
                )),
            )
            .into_any_element();
        let action = div()
            .flex_none()
            .w(px(76.0))
            .h(px(24.0))
            .child(gpui::canvas(
                move |bounds, _, _| action_width.set(f32::from(bounds.size.width)),
                |_, _, _, _| {},
            ))
            .into_any_element();
        div().w(px(self.container_width)).child(
            panel_section_header("提交信息")
                .surface(PanelHeaderSurface::Parent)
                .title_meta(tag)
                .action(action)
                .build(),
        )
    }
}

/// 宽窗下分支标签可充分利用标题与右侧按钮之间的空白（不再被 28 字符提前截断），
/// 短分支名保持紧贴文本不拉满空白，窄窗下自动收缩在剩余空间内且不挤压右侧动作按钮。
#[gpui::test]
fn commit_header_branch_tag_expands_in_wide_container_and_shrinks_in_narrow(
    cx: &mut gpui::TestAppContext,
) {
    let branch = "feat/ui-polish-and-diff-highlights-extra-long-branch-name".to_string();
    let tag_width = std::rc::Rc::new(std::cell::Cell::new(0.0));
    let action_width = std::rc::Rc::new(std::cell::Cell::new(0.0));
    let (view, cx) = cx.add_window_view(|_, _| CommitHeaderBranchTagFixture {
        container_width: 720.0,
        branch: branch.clone(),
        tag_width: tag_width.clone(),
        action_width: action_width.clone(),
    });
    let draw = |cx: &mut gpui::VisualTestContext| {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
    };

    draw(cx);
    let w_wide = tag_width.get();
    assert!(
        w_wide > 260.0 && w_wide < 560.0,
        "宽容器下长分支标签应贴合完整文本展开而非被提前截断，实测宽度: {w_wide}"
    );
    assert!((action_width.get() - 76.0).abs() < 0.5, "右侧操作按钮不得被压缩");

    view.update(cx, |this, cx| {
        this.container_width = 260.0;
        cx.notify();
    });
    draw(cx);
    let w_narrow = tag_width.get();
    assert!(
        w_narrow > 0.0 && w_narrow < w_wide && w_narrow < 140.0,
        "窄容器下分支标签应按剩余宽度自动收缩，实测宽度: {w_narrow} (宽窗: {w_wide})"
    );
    assert!((action_width.get() - 76.0).abs() < 0.5, "窄窗下右侧操作按钮仍不得被压缩");

    view.update(cx, |this, cx| {
        this.container_width = 720.0;
        this.branch = "master".to_string();
        cx.notify();
    });
    draw(cx);
    let w_short = tag_width.get();
    assert!(
        w_short > 20.0 && w_short < 90.0,
        "短分支名应紧贴内容宽度，不得撑满空白，实测宽度: {w_short}"
    );
}

/// 干净工作区与「一侧空」是两种空态（视觉规范 §2：分别设计文案）。
/// 未暂存列表空但暂存区有内容时，不能显示「工作区干净」——提交还没做完。
#[test]
fn unstaged_empty_text_separates_clean_worktree_from_one_side_empty() {
    // 两边都空：干净工作区的专属文案。
    assert_eq!(
        unstaged_empty_text(false, false),
        "工作区干净，没有待提交的改动"
    );
    // 暂存区有内容、未暂存空：流程没结束，走「已全部暂存」文案。
    assert_eq!(unstaged_empty_text(false, true), "未暂存变更已全部暂存");
    // 加载中优先于一切空态判断。
    assert_eq!(unstaged_empty_text(true, true), "修改区加载中...");
    assert_eq!(unstaged_empty_text(true, false), "修改区加载中...");
}

/// 计划 §5：禁用条件以真实业务守卫为准——普通提交从不因「暂存区非空」
/// 被禁用（amend 允许空暂存只改信息），只有「没有仓库 / 忙」才禁用。
#[test]
fn commit_action_enabled_ignores_staging_state() {
    // 空暂存的仓库也允许提交/修补（守卫里没有 staged_count 入参）。
    assert!(commit_action_enabled(true, false, false, false));
    assert!(!commit_action_enabled(false, false, false, false));
    assert!(!commit_action_enabled(true, true, false, false));
    // 合并中直接透传 merge_can_finish 的结论：忙/有冲突/信息为空时调用方
    // 会算出 false，这里必须跟着禁用。
    assert!(commit_action_enabled(true, false, true, true));
    assert!(!commit_action_enabled(true, false, true, false));
    // 合并中 busy → 调用方传入的 merge_can_finish 为 false（其内部查 busy）。
    assert!(!commit_action_enabled(true, true, true, false));
    // 合并中即便仓库空闲也不能绕过 merge 守卫（false 恒禁用）。
    assert!(!commit_action_enabled(true, true, true, false));
}

/// 推送入口还要求远端存在；合并中完全不提供推送（`merge_in_progress`
/// 时 `can_commit_and_push` 恒假，动作组换成「完成合并/中止合并」）。
#[test]
fn commit_and_push_requires_remote_and_hides_during_merge() {
    assert!(commit_and_push_enabled(true, false, false, true));
    assert!(!commit_and_push_enabled(true, false, false, false));
    assert!(!commit_and_push_enabled(false, false, false, true));
    assert!(!commit_and_push_enabled(true, true, false, true));
    assert!(!commit_and_push_enabled(true, false, true, true));
}

#[test]
fn commit_summary_length_indicator_tracks_first_line_thresholds() {
    assert_eq!(commit_summary_length_indicator(""), None);
    assert_eq!(commit_summary_length_indicator("   \n  "), None);
    assert_eq!(
        commit_summary_length_indicator(&format!("{}\n{}", "a".repeat(50), "b".repeat(120))),
        Some((50, CommitSummaryLengthTone::Normal))
    );
    assert_eq!(
        commit_summary_length_indicator(&"中".repeat(51)),
        Some((51, CommitSummaryLengthTone::Warning))
    );
    assert_eq!(
        commit_summary_length_indicator(&"a".repeat(72)),
        Some((72, CommitSummaryLengthTone::Warning))
    );
    assert_eq!(
        commit_summary_length_indicator(&"a".repeat(73)),
        Some((73, CommitSummaryLengthTone::OverLimit))
    );
}

#[gpui::test]
fn remote_shift_selection_uses_visible_files_and_resets_hidden_anchor(cx: &mut gpui::TestAppContext) {
    use gpui::AppContext;
    use khaslana::{ChangeState, WorktreeChange, remote_workspace::RemoteLocation};

    cx.update(|cx| {
        let entity = cx.new(RepositoryView::in_memory_for_test);
        entity.update(cx, |view, _| {
            view.ensure_remote_tab(RemoteLocation { device_id: "nas".into(), root: "/work".into() });
            let mut snapshot = RepositorySnapshot::default();
            snapshot.changes = ["a.rs", "b.txt", "c.rs", "src/d.rs", "vendor/e.rs"]
                .into_iter()
                .map(|path| WorktreeChange {
                    path: path.into(),
                    staged: Some(ChangeState::Modified),
                    unstaged: Some(ChangeState::Modified),
                })
                .collect();
            view.change_indexes = crate::ChangeListIndexes::rebuild(&snapshot.changes);
            view.snapshot = Some(snapshot);
            let mut shift = MouseDownEvent::default();
            shift.modifiers.shift = true;

            let scope = DiffScope::Unstaged;
            view.worktree_tree_view = false;
            view.worktree_change_filter.set_value(" .RS ");
            view.select_only_change("a.rs".into(), scope.clone(), false);
            view.select_change_from_mouse("c.rs".into(), scope.clone(), &shift);
            assert_eq!(view.selected_change_paths(scope.clone()), ["a.rs", "c.rs"]);
            assert_eq!(view.change_paths(scope).len(), 5);

            // 树形顺序为 src/d.rs、a.rs、c.rs。反向选择须跨过目录，保留完整路径。
            let scope = DiffScope::Staged;
            view.worktree_tree_view = true;
            view.worktree_collapsed_dirs.insert("staged:vendor".into());
            view.select_only_change("a.rs".into(), scope.clone(), false);
            view.select_change_from_mouse("src/d.rs".into(), scope.clone(), &shift);
            assert_eq!(view.selected_change_paths(scope.clone()), ["a.rs", "src/d.rs"]);
            view.select_only_change("vendor/e.rs".into(), scope.clone(), false);
            view.select_change_from_mouse("c.rs".into(), scope.clone(), &shift);
            assert_eq!(view.selected_change_paths(scope.clone()), ["c.rs"]);
            assert_eq!(view.change_selection.anchor(&scope).unwrap(), "c.rs");
        });
    });
}

#[test]
fn build_worktree_change_rows_supports_filtering_tree_compaction_and_collapse() {
    use khaslana::{ChangeState, WorktreeChange};

    let changes = vec![
        WorktreeChange {
            path: "README.md".into(),
            staged: None,
            unstaged: Some(ChangeState::Modified),
        },
        WorktreeChange {
            path: "src/ui/components/button.rs".into(),
            staged: None,
            unstaged: Some(ChangeState::Modified),
        },
        WorktreeChange {
            path: "src/ui/components/modal.rs".into(),
            staged: None,
            unstaged: Some(ChangeState::Added),
        },
    ];
    let indices = vec![0, 1, 2];

    // 平铺 + 路径过滤（大小写不敏感）
    let flat_filtered = build_worktree_change_rows(
        &changes,
        &indices,
        "COMPONENTS",
        false,
        &DiffScope::Unstaged,
        &HashSet::new(),
    );
    assert_eq!(flat_filtered.matched_files, 2);
    assert_eq!(flat_filtered.rows.len(), 2);

    // 树形模式：单子目录链 src/ui/components 自动压缩为一行目录节点
    let tree_expanded = build_worktree_change_rows(
        &changes,
        &indices,
        "",
        true,
        &DiffScope::Unstaged,
        &HashSet::new(),
    );
    assert_eq!(tree_expanded.matched_files, 3);
    assert_eq!(
        tree_expanded.rows,
        vec![
            WorktreeChangeRow::Directory {
                path: "src/ui/components".into(),
                label: "src/ui/components".into(),
                depth: 0,
                expanded: true,
                file_count: 2,
                file_paths: vec![
                    "src/ui/components/button.rs".into(),
                    "src/ui/components/modal.rs".into(),
                ],
            },
            WorktreeChangeRow::File {
                change_index: 1,
                display_name: "button.rs".into(),
                depth: 1,
            },
            WorktreeChangeRow::File {
                change_index: 2,
                display_name: "modal.rs".into(),
                depth: 1,
            },
            WorktreeChangeRow::File {
                change_index: 0,
                display_name: "README.md".into(),
                depth: 0,
            },
        ]
    );

    // 折叠该压缩目录后，隐藏叶子节点但保留目录文件数与快捷暂存路径列表
    let mut collapsed = HashSet::new();
    collapsed.insert("unstaged:src/ui/components".to_string());
    let tree_collapsed = build_worktree_change_rows(
        &changes,
        &indices,
        "",
        true,
        &DiffScope::Unstaged,
        &collapsed,
    );
    assert_eq!(tree_collapsed.matched_files, 3);
    assert_eq!(tree_collapsed.rows.len(), 2);
    assert!(matches!(
        &tree_collapsed.rows[0],
        WorktreeChangeRow::Directory {
            expanded: false,
            file_count: 2,
            ..
        }
    ));
}
