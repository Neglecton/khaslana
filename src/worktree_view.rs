#[path = "ui_resources/worktree_view_messages.rs"]
mod messages;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use gpui::{
    Context, IntoElement, ListSizingBehavior, MouseButton, MouseDownEvent, Window, div, prelude::*,
    px, uniform_list,
};
use khaslana::{
    DiffScope, RepositorySnapshot,
    ui_i18n::{UiMessage, text},
};

use crate::remote_workspace_resources as remote_messages;

use crate::{
    CHANGE_ROW_HEIGHT, DiffHeaderTarget, EncodingMenuTarget, FieldId, RepositoryView, ResizeTarget,
    ScrollbarMode, change_state_badge, diff_scope_id, diff_scope_label, merge_view,
    placeholder_row, scrollable_frame_when, scrollable_uniform_frame,
    ui::{
        components::{
            EmptyState, PanelBadge, PanelHeaderSurface, PlaceholderAlign, floating_panel,
            list_row_surface, panel_empty_row, panel_empty_row_aligned, panel_section_header,
            segmented_button, tooltip_text,
        },
        icons::{ToolbarIcon, toolbar_icon_with_size},
        theme::{self as ui_theme, rgb},
    },
};

/// 供 `RepoTabState::new` 初始化工作区路径过滤框的本地化占位符消息。
pub(crate) const fn worktree_filter_placeholder_message() -> khaslana::ui_i18n::UiMessage {
    messages::FILTER_CHANGED_FILES_PLACEHOLDER
}

/// 提交信息首行长度软提示色阶（50 建议上限 / 72 软上限，不阻断提交）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CommitSummaryLengthTone {
    Normal,
    Warning,
    OverLimit,
}

/// 计算提交信息首行字符数及软提示色阶；空草稿返回 `None` 不展示噪声。
pub(crate) fn commit_summary_length_indicator(
    text: &str,
) -> Option<(usize, CommitSummaryLengthTone)> {
    if text.trim().is_empty() {
        return None;
    }
    let first_line = text.split('\n').next().unwrap_or("").trim_end_matches('\r');
    let len = first_line.chars().count();
    let tone = if len <= 50 {
        CommitSummaryLengthTone::Normal
    } else if len <= 72 {
        CommitSummaryLengthTone::Warning
    } else {
        CommitSummaryLengthTone::OverLimit
    };
    Some((len, tone))
}

/// 工作区变更虚拟列表中的单条可见行（平铺模式只有 `File`，树形模式含 `Directory` 与 `File`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WorktreeChangeRow {
    Directory {
        /// 目录相对路径（例如 `"src/ui/components"`）。
        path: String,
        /// 压缩单子目录链后的展示名（例如 `"ui/components"`）。
        label: String,
        depth: usize,
        expanded: bool,
        file_count: usize,
        /// 该目录及其子树下当前匹配过滤的全部文件路径，供行尾快捷暂存/取消暂存。
        file_paths: Vec<String>,
    },
    File {
        change_index: usize,
        /// 展示文案：平铺模式为完整相对路径，树形模式为文件名。
        display_name: String,
        depth: usize,
    },
}

/// 过滤并展平后的变更分区视图模型：`rows` 用于 `uniform_list`，`matched_files` 用于标题徽标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorktreeChangeRows {
    pub(crate) rows: Vec<WorktreeChangeRow>,
    pub(crate) matched_files: usize,
}

#[derive(Default)]
struct ChangeDirNode {
    subdirs: BTreeMap<String, ChangeDirNode>,
    files: Vec<(String, usize, String)>,
}

impl ChangeDirNode {
    fn insert(&mut self, path: &str, change_index: usize) {
        let mut segments = path.split('/').filter(|seg| !seg.is_empty()).peekable();
        let mut current = self;
        while let Some(seg) = segments.next() {
            if segments.peek().is_none() {
                current
                    .files
                    .push((seg.to_string(), change_index, path.to_string()));
                return;
            }
            current = current.subdirs.entry(seg.to_string()).or_default();
        }
    }

    fn collect_file_paths(&self, out: &mut Vec<String>) {
        for child in self.subdirs.values() {
            child.collect_file_paths(out);
        }
        for (_, _, path) in &self.files {
            out.push(path.clone());
        }
    }
}

fn flatten_change_dir(
    node: &ChangeDirNode,
    prefix: &str,
    depth: usize,
    scope_prefix: &str,
    collapsed_dirs: &HashSet<String>,
    out: &mut Vec<WorktreeChangeRow>,
) {
    for (segment, child) in &node.subdirs {
        // 单子目录链压缩（如 src -> ui -> components 压成一行 src/ui/components），
        // 避免窄列左栏被空壳父目录拉出过多缩进。
        let mut label = segment.clone();
        let mut full_path = if prefix.is_empty() {
            segment.clone()
        } else {
            format!("{prefix}/{segment}")
        };
        let mut cursor = child;
        while cursor.files.is_empty() && cursor.subdirs.len() == 1 {
            let (next_seg, next_node) = cursor.subdirs.iter().next().unwrap();
            label.push('/');
            label.push_str(next_seg);
            full_path.push('/');
            full_path.push_str(next_seg);
            cursor = next_node;
        }
        let mut file_paths = Vec::new();
        cursor.collect_file_paths(&mut file_paths);
        let collapse_key = format!("{scope_prefix}:{full_path}");
        let expanded = !collapsed_dirs.contains(&collapse_key);
        out.push(WorktreeChangeRow::Directory {
            path: full_path.clone(),
            label,
            depth,
            expanded,
            file_count: file_paths.len(),
            file_paths,
        });
        if expanded {
            flatten_change_dir(
                cursor,
                &full_path,
                depth + 1,
                scope_prefix,
                collapsed_dirs,
                out,
            );
        }
    }

    let mut files = node.files.clone();
    files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    for (file_name, change_index, _) in files {
        out.push(WorktreeChangeRow::File {
            change_index,
            display_name: file_name,
            depth,
        });
    }
}

/// 按路径过滤词与平铺/树形模式构建变更分区可见行列表（纯函数，可直接单测）。
pub(crate) fn build_worktree_change_rows(
    changes: &[khaslana::WorktreeChange],
    indices: &[usize],
    filter: &str,
    tree_mode: bool,
    scope: &DiffScope,
    collapsed_dirs: &HashSet<String>,
) -> WorktreeChangeRows {
    let query = filter.trim().to_ascii_lowercase();
    let matched: Vec<usize> = indices
        .iter()
        .copied()
        .filter(|&index| {
            let Some(change) = changes.get(index) else {
                return false;
            };
            query.is_empty() || change.path.to_ascii_lowercase().contains(&query)
        })
        .collect();
    let matched_files = matched.len();
    if matched.is_empty() {
        return WorktreeChangeRows {
            rows: Vec::new(),
            matched_files: 0,
        };
    }
    if !tree_mode {
        let rows = matched
            .into_iter()
            .filter_map(|change_index| {
                changes.get(change_index).map(|change| WorktreeChangeRow::File {
                    change_index,
                    display_name: change.path.clone(),
                    depth: 0,
                })
            })
            .collect();
        return WorktreeChangeRows {
            rows,
            matched_files,
        };
    }

    let mut root = ChangeDirNode::default();
    for change_index in matched {
        if let Some(change) = changes.get(change_index) {
            root.insert(&change.path, change_index);
        }
    }
    let mut rows = Vec::with_capacity(matched_files * 2);
    flatten_change_dir(&root, "", 0, diff_scope_id(scope), collapsed_dirs, &mut rows);
    WorktreeChangeRows {
        rows,
        matched_files,
    }
}

/// 提交按钮悬停提示（显示完整目标分支名，防止精简为「提交」后丢失目标分支确认）。
fn commit_branch_tooltip(head: Option<&str>) -> String {
    commit_branch_tooltip_in(khaslana::ui_i18n::language(), head)
}

fn commit_branch_tooltip_in(language: khaslana::language::Language, head: Option<&str>) -> String {
    let Some(head) = head.map(str::trim).filter(|head| !head.is_empty()) else {
        return khaslana::ui_i18n::text_in(language, messages::COMMIT_TO_CURRENT_BRANCH).to_string();
    };
    khaslana::ui_i18n::format_in(language, messages::COMMIT_TO_BRANCH, &[("truncated", head)])
}

/// 提交区标题行轻量分支标签文本：返回去除首尾空白后的完整分支名；
/// detached HEAD 或未打开仓库时返回 None。展示截断交给布局层的 `truncate()`，
/// 宽窗下充分利用标题与右侧按钮之间的留白，窄窗下自动省略而不挤压按钮。
fn commit_branch_tag(head: Option<&str>) -> Option<String> {
    head.map(str::trim)
        .filter(|head| !head.is_empty())
        .map(str::to_string)
}

/// 左侧变更分区的高度规则：
/// - `HeaderOnly`：仅渲染一行紧凑标题栏（用于空已暂存区，不占空列表高度）；
/// - `Compact`：标题栏 + 单行空态提示（用于空未暂存区展示「工作区干净」等反馈）；
/// - `Fill`：加载或有内容时占据剩余高度。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChangeSectionHeight {
    HeaderOnly,
    Compact,
    Fill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ChangeSectionsLayout {
    /// 已暂存分区始终渲染：空时仅占一行紧凑标题栏（带 0 徽标），
    /// 避免用户点击 `+` 暂存首个文件时上方凭空冒出新区域造成跳变。
    pub(crate) show_staged: bool,
    pub(crate) staged: ChangeSectionHeight,
    pub(crate) unstaged: ChangeSectionHeight,
}

/// 左列分区的可见性与高度规则。
pub(crate) const fn change_sections_layout(
    staged_count: usize,
    staged_loading: bool,
    unstaged_count: usize,
    unstaged_loading: bool,
) -> ChangeSectionsLayout {
    let staged_expanded = staged_count > 0 || staged_loading;
    ChangeSectionsLayout {
        show_staged: true,
        staged: if staged_expanded {
            ChangeSectionHeight::Fill
        } else {
            ChangeSectionHeight::HeaderOnly
        },
        unstaged: if unstaged_loading || unstaged_count > 0 {
            ChangeSectionHeight::Fill
        } else {
            ChangeSectionHeight::Compact
        },
    }
}

/// 未暂存分区的空态文案：一侧空 ≠ 全部干净（视觉规范 §2：
/// 「干净工作区」与「没有可显示内容」是两种状态，分别设计文案）。
pub(crate) fn unstaged_empty_text(loading: bool, peer_has_content: bool) -> &'static str {
    if loading {
        return khaslana::ui_i18n::text(messages::LOADING_UNSTAGED_CHANGES);
    }
    if peer_has_content {
        // 对侧有暂存内容：工作区没有新的改动，但流程没结束。
        khaslana::ui_i18n::text(messages::ALL_UNSTAGED_CHANGES_HAVE_BEEN_STAGED)
    } else {
        // 两边都空：工作区干净（专属文案，与「暂无…」区分）。
        khaslana::ui_i18n::text(messages::WORKING_TREE_CLEAN_NO_CHANGES_TO_COMMIT)
    }
}

/// 提交条次级动作（「提交到 &lt;分支&gt;」/「修补提交」）的启用守卫。
///
/// 计划 §5：禁用条件以真实业务守卫为准，**不能**把「暂存区非空」套进这里——
/// amend 修补允许空暂存（只改信息）。普通提交从不因「没有暂存文件」被禁用，
/// 否则只想更新提交信息时会失去入口。空暂存的普通提交由点击时守卫拦截：
/// `RepositoryView::commit`/`commit_and_push` 同步预检 + `GitService::commit`
/// 的空提交守卫（比较索引树与 HEAD 树）两层兜底。合并中改用 `merge_can_finish`
/// 的结论（它自己检查 busy/冲突/信息，这里直接透传其布尔结果）。
pub(crate) const fn commit_action_enabled(
    repo_open: bool,
    busy: bool,
    merge_in_progress: bool,
    merge_can_finish: bool,
) -> bool {
    if merge_in_progress {
        merge_can_finish
    } else {
        repo_open && !busy
    }
}

/// 提交条主动作（「提交并推送」）的启用守卫：普通提交的前两个条件之外，
/// 还要求仓库配置了远端（`has_remote`），合并中完全不提供推送入口。
pub(crate) const fn commit_and_push_enabled(
    repo_open: bool,
    busy: bool,
    merge_in_progress: bool,
    has_remote: bool,
) -> bool {
    !merge_in_progress && repo_open && !busy && has_remote
}

/// 远程工作区不接管设备上进行中的合并与变基，避免整文件暂存意外标记冲突已解决。
fn remote_write_blocker(snapshot: &RepositorySnapshot) -> Option<UiMessage> {
    (!snapshot.conflicts.is_empty() || snapshot.merge_in_progress || snapshot.rebase_in_progress)
        .then_some(remote_messages::CONFLICT_HELP)
}

impl RepositoryView {
    pub(crate) fn remote_workspace_write_blocker(&self) -> Option<UiMessage> {
        if !self.is_remote_workspace() {
            return None;
        }
        self.snapshot.as_ref().and_then(remote_write_blocker)
    }

    /// 工作区和历史共用离线、连接中与无仓库三种状态。远程标签没有本机路径。
    pub(crate) fn render_workspace_placeholder(
        &self,
        empty: EmptyState,
        open_label: UiMessage,
        clone_label: UiMessage,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let state = if self.remote_workspace_offline() {
            EmptyState::new(text(remote_messages::OFFLINE)).action(
                self.primary_button_with_icon(
                    text(remote_messages::RECONNECT),
                    ToolbarIcon::Refresh,
                    !self.busy,
                    |this, _, _| this.reconnect_remote_workspace(),
                    cx,
                )
                .into_any_element(),
            )
        } else if self.is_remote_workspace() {
            EmptyState::new(text(remote_messages::CONNECTING))
        } else {
            empty.action(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .gap(px(ui_theme::SPACE_2))
                    .child(self.toolbar_button(
                        text(open_label),
                        ToolbarIcon::Open,
                        true,
                        |this, _, _| this.browse_open(),
                        cx,
                    ))
                    .child(self.toolbar_button(
                        text(clone_label),
                        ToolbarIcon::Clone,
                        true,
                        |this, window, cx| this.open_clone_dialog(window, cx),
                        cx,
                    ))
                    .child(self.toolbar_button(
                        text(remote_messages::CONNECT_DEVICE),
                        ToolbarIcon::Globe,
                        true,
                        |this, _, _| this.open_device_dialog(None, None),
                        cx,
                    ))
                    .into_any_element(),
            )
        };
        floating_panel()
            .flex()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .child(state.fill().build())
            .into_any_element()
    }

    pub(crate) fn render_worktree_view(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // 「没有仓库」是页面级空态：不渲染空列表与禁用的提交条，
        // 给出可执行入口（视觉规范 §2：无仓库与干净工作区分别设计）。
        if !self.workspace_ready() {
            return self.render_workspace_placeholder(
                EmptyState::new(text(messages::NO_REPOSITORY_OPEN))
                    .detail(text(messages::OPEN_A_LOCAL_REPOSITORY_OR_CLONE_A_REMOTE_REPOSITORY_TO)),
                messages::OPEN_REPOSITORY,
                messages::CLONE_REPOSITORY,
                cx,
            );
        }

        let conflict_count = self
            .snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.conflicts.len());

        // 页面根不铺底色：左列变更列表、右列差异与提交条各自是独立的悬浮面板。
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            // 页面不再有静态头行（工作区/已暂存/未暂存）：分支名在 titlebar，
            // 计数由下方各分区标题自带，模式入口在左侧 Context Navigator。
            .when(!self.is_remote_workspace(), |this| {
                this.children(self.render_merge_banner(cx))
                    .children(self.render_rebase_banner(cx))
            })
            .when(conflict_count > 0 || self.remote_workspace_write_blocker().is_some(), |this| {
                this.child(self.render_worktree_conflict_banner(conflict_count))
            })
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    // 左列：变更列表占满可用高度。
                    .child(self.render_changes(window, cx))
                    .child(self.render_column_splitter(ResizeTarget::Changes, cx))
                    // 右列：差异占满剩余高度，提交条固定在 Diff 正下方、与代码区同宽
                    //（最新 Pencil 稿第三版：提交信息移到右侧 Diff 正下方，左侧文件列表
                    // 占满可用高度）。两段共处一列，因此差异区不能再设固定最小高度。
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .child(self.render_diff(cx))
                            .child(self.render_commit_box(window, cx)),
                    ),
            )
            .into_any_element()
    }

    fn render_worktree_conflict_banner(&self, conflict_count: usize) -> impl IntoElement {
        div()
            .flex_none()
            .px(px(ui_theme::SPACE_4))
            .py(px(ui_theme::SPACE_2))
            .mb(px(ui_theme::SPACE_2))
            .rounded(px(ui_theme::RADIUS_MD))
            .bg(rgb(ui_theme::FEEDBACK_WARNING_BG))
            .text_size(px(ui_theme::TYPE_BODY))
            .text_color(rgb(ui_theme::FEEDBACK_WARNING_TEXT))
            .child(if let Some(reason) = self.remote_workspace_write_blocker() {
                text(reason).to_owned()
            } else {
                khaslana::ui_i18n::format(
                    messages::CONFLICT_COUNT_CONFLICT_FILES_REMAIN_RESOLVE_THEM_IN_THE_CONFLICT,
                    &[("conflict_count", &conflict_count.to_string())],
                )
            })
    }

    fn worktree_change_rows(&self, scope: &DiffScope) -> WorktreeChangeRows {
        build_worktree_change_rows(
            self.snapshot.as_ref().map(|s| s.changes.as_slice()).unwrap_or(&[]),
            self.change_indexes.for_scope(scope),
            &self.worktree_change_filter.value,
            self.worktree_tree_view,
            scope,
            &self.worktree_collapsed_dirs,
        )
    }

    pub(crate) fn visible_change_paths(&self, scope: &DiffScope) -> Vec<String> {
        let Some(snapshot) = &self.snapshot else {
            return Vec::new();
        };
        self.worktree_change_rows(scope)
            .rows
            .into_iter()
            .filter_map(|row| match row {
                WorktreeChangeRow::File { change_index, .. } => {
                    snapshot.changes.get(change_index).map(|change| change.path.clone())
                }
                // 目录快捷操作包含折叠的后代，Shift 范围只包含展开的文件行。
                WorktreeChangeRow::Directory { .. } => None,
            })
            .collect()
    }

    fn render_changes(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (_, width) = self.workspace_column_widths(window, self.changes_width);
        let filter_active = !self.worktree_change_filter.value.trim().is_empty();
        let staged_total = self.change_indexes.for_scope(&DiffScope::Staged).len();
        let unstaged_total = self.change_indexes.for_scope(&DiffScope::Unstaged).len();
        let staged_view = self.worktree_change_rows(&DiffScope::Staged);
        let unstaged_view = self.worktree_change_rows(&DiffScope::Unstaged);
        let blocked = self.remote_workspace_write_blocker().is_some();
        let can_stage = !self.busy && !blocked;
        let mut unstaged_actions = vec![
            self.change_icon_button(
                text(messages::STAGE_ALL),
                ToolbarIcon::Plus,
                unstaged_total > 0 && can_stage,
                |this, _, _| this.stage_all(),
                cx,
            )
            .into_any_element(),
        ];
        if !self.is_remote_workspace() {
            unstaged_actions.push(
                self.change_destructive_icon_button(
                    text(messages::DISCARD_ALL),
                    unstaged_total > 0 && !self.busy,
                    |this, _, _| this.confirm_discard_all(),
                    cx,
                )
                .into_any_element(),
            );
        }
        let layout = change_sections_layout(
            staged_view.matched_files,
            self.loading.staged(),
            unstaged_view.matched_files,
            self.loading.unstaged(),
        );

        let filter_bar = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(6.0))
            .px(px(ui_theme::SPACE_3))
            .py(px(ui_theme::SPACE_2))
            .border_b_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(self.input(FieldId::WorktreeChangeFilter, true, window, cx)),
            )
            .when(filter_active, |this| {
                this.child(self.change_icon_button(
                    khaslana::ui_i18n::text(messages::CLEAR_CHANGE_FILTER),
                    ToolbarIcon::Close,
                    true,
                    |this, _, cx| {
                        this.worktree_change_filter.clear();
                        cx.notify();
                    },
                    cx,
                ))
            })
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(
                        segmented_button(
                            "worktree-view-mode-flat".to_string(),
                            !self.worktree_tree_view,
                            true,
                        )
                        .accessibility_label(khaslana::ui_i18n::text(messages::VIEW_MODE_FLAT))
                        .size(px(28.0))
                        .px(px(0.0))
                        .py(px(0.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .tooltip(|_window, cx| {
                            tooltip_text(
                                khaslana::ui_i18n::text(messages::SWITCH_TO_FLAT_VIEW_TOOLTIP),
                                cx,
                            )
                        })
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            if this.worktree_tree_view {
                                this.worktree_tree_view = false;
                                this.save_layout_preferences();
                                cx.notify();
                            }
                        }))
                        .child(toolbar_icon_with_size(
                            ToolbarIcon::ListFlat,
                            if !self.worktree_tree_view {
                                ui_theme::PRIMARY
                            } else {
                                ui_theme::CONTENT_SECONDARY
                            },
                            15.0,
                            16.0,
                        )),
                    )
                    .child(
                        segmented_button(
                            "worktree-view-mode-tree".to_string(),
                            self.worktree_tree_view,
                            true,
                        )
                        .accessibility_label(khaslana::ui_i18n::text(messages::VIEW_MODE_TREE))
                        .size(px(28.0))
                        .px(px(0.0))
                        .py(px(0.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .tooltip(|_window, cx| {
                            tooltip_text(
                                khaslana::ui_i18n::text(messages::SWITCH_TO_TREE_VIEW_TOOLTIP),
                                cx,
                            )
                        })
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            if !this.worktree_tree_view {
                                this.worktree_tree_view = true;
                                this.save_layout_preferences();
                                cx.notify();
                            }
                        }))
                        .child(toolbar_icon_with_size(
                            ToolbarIcon::ListTree,
                            if self.worktree_tree_view {
                                ui_theme::PRIMARY
                            } else {
                                ui_theme::CONTENT_SECONDARY
                            },
                            15.0,
                            16.0,
                        )),
                    ),
            );

        // 左列变更列表是独立悬浮面板：与差异面板之间只隔拖拽区的空隙，
        // 圆角与投影表达「两块分开的实体」，不再共用一张大卡。
        floating_panel()
            .flex()
            .flex_none()
            .flex_col()
            .w(px(width))
            .min_w(px(width))
            .min_h(px(0.0))
            // 右侧分隔线由紧随的列分割条（Changes）统一绘制；
            // 面板不得再自画右边框，否则出现两条平行框线。
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .when(!self.is_remote_workspace(), |this| {
                        this.child(self.render_conflict_section(cx))
                    })
                    .child(filter_bar)
                    .when(layout.show_staged, |this| {
                        this.child(self.render_virtual_change_section(
                            khaslana::ui_i18n::text(messages::STAGED_CHANGES),
                            "staged-change-list",
                            khaslana::ui_i18n::text(messages::LOADING_STAGED_CHANGES),
                            self.loading.staged(),
                            staged_view,
                            staged_total,
                            filter_active,
                            DiffScope::Staged,
                            unstaged_total > 0,
                            vec![
                                self.change_icon_button(
                                    khaslana::ui_i18n::text(messages::UNSTAGE_ALL),
                                    ToolbarIcon::Minus,
                                    staged_total > 0 && can_stage,
                                    |this, _, _| this.unstage_all(),
                                    cx,
                                )
                                .into_any_element(),
                            ],
                            layout.staged,
                            false,
                            cx,
                        ))
                    })
                    .child(self.render_virtual_change_section(
                        khaslana::ui_i18n::text(messages::UNSTAGED_CHANGES),
                        "unstaged-change-list",
                        khaslana::ui_i18n::text(messages::LOADING_UNSTAGED_CHANGES),
                        self.loading.unstaged(),
                        unstaged_view,
                        unstaged_total,
                        filter_active,
                        DiffScope::Unstaged,
                        staged_total > 0,
                        unstaged_actions,
                        if unstaged_total == 0 && blocked {
                            // 只有冲突文件时不能同时提示「工作区干净」。
                            ChangeSectionHeight::HeaderOnly
                        } else {
                            layout.unstaged
                        },
                        false,
                        cx,
                    )),
            )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_virtual_change_section(
        &self,
        title: &'static str,
        id: &'static str,
        loading_text: &'static str,
        loading: bool,
        view_rows: WorktreeChangeRows,
        total_count: usize,
        filter_active: bool,
        scope: DiffScope,
        // 对侧分区是否有内容：未暂存列表为空而对侧有暂存时，空态文案
        // 与「工作区干净」区分（一侧空 ≠ 全部干净）。
        peer_has_content: bool,
        actions: Vec<gpui::AnyElement>,
        height: ChangeSectionHeight,
        // 该分区是否是左列面板的第一行（决定标题行是否带顶部圆角）。
        top: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_staged = scope == DiffScope::Staged;
        let matched_count = view_rows.matched_files;
        let visible_row_count = view_rows.rows.len();

        // 已暂存区常驻计数徽标：有文件用主色标出即将进入提交的内容，为 0 用中性弱徽标；
        // 未暂存区保持仅 count > 0 或过滤激活且总数 > 0 时显示。
        let badge = if is_staged {
            Some(if matched_count > 0 {
                PanelBadge::new(matched_count, ui_theme::PRIMARY, ui_theme::PRIMARY_FOREGROUND)
            } else {
                PanelBadge::new(0, ui_theme::WB_ROW_HOVER, ui_theme::CONTENT_SECONDARY)
            })
        } else {
            (matched_count > 0 || (filter_active && total_count > 0)).then(|| {
                PanelBadge::new(
                    matched_count,
                    ui_theme::WB_ROW_HOVER,
                    ui_theme::CONTENT_PRIMARY,
                )
            })
        };
        let mut header = panel_section_header(title).padding_x(ui_theme::SPACE_4);
        if top {
            header = header.top_rounded();
        }
        if let Some(badge) = badge {
            header = header.badge(badge);
        }
        if filter_active && matched_count != total_count {
            header = header.title_meta(
                div()
                    .flex_none()
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child(format!("/ {total_count}"))
                    .into_any_element(),
            );
        }

        let section = div()
            .flex()
            .flex_col()
            .when(height == ChangeSectionHeight::Fill, |this| {
                this.flex_1().min_h(px(0.0))
            })
            .when(height != ChangeSectionHeight::Fill, |this| {
                this.flex_none()
            })
            // 仅在前面有其他分区时留白；首个分区的标题必须贴合面板顶部。
            .when(!top, |this| this.mt(px(ui_theme::SPACE_2)))
            .child(header.actions(actions).build());

        if height == ChangeSectionHeight::HeaderOnly {
            return section;
        }

        let rows_arc = Arc::new(view_rows.rows);
        section.child({
            let handle = self.uniform_scroll_handle(id);
            let list_handle = handle.clone();
            let scope_for_list = scope.clone();
            let empty_text = if loading {
                loading_text
            } else if filter_active && total_count > 0 {
                khaslana::ui_i18n::text(messages::NO_MATCHING_CHANGES)
            } else if is_staged {
                khaslana::ui_i18n::text(messages::NO_STAGED_CHANGES)
            } else {
                unstaged_empty_text(loading, peer_has_content)
            };
            let content = div()
                .id(id)
                .flex()
                .flex_col()
                .when(height == ChangeSectionHeight::Fill, |this| {
                    this.flex_1().min_h(px(0.0))
                })
                .when(height == ChangeSectionHeight::Compact, |this| {
                    this.flex_none().h(px(CHANGE_ROW_HEIGHT))
                })
                .w_full()
                .min_w(px(0.0))
                .child(
                    // 上万文件时仅为当前可见范围构造行，避免每次重绘创建全部元素。
                    uniform_list(
                        id,
                        visible_row_count.max(1),
                        cx.processor(
                            move |this, range: std::ops::Range<usize>, _window, cx| {
                                if visible_row_count == 0 {
                                    return range
                                        .map(|_| {
                                            panel_empty_row_aligned(
                                                empty_text,
                                                CHANGE_ROW_HEIGHT,
                                                PlaceholderAlign::Center,
                                                ui_theme::SPACE_4,
                                            )
                                            .into_any_element()
                                        })
                                        .collect::<Vec<_>>();
                                }
                                range
                                    .map(|row_index| match rows_arc.get(row_index) {
                                        Some(WorktreeChangeRow::Directory {
                                            path,
                                            label,
                                            depth,
                                            expanded,
                                            file_count,
                                            file_paths,
                                        }) => this
                                            .change_dir_row(
                                                path.clone(),
                                                label.clone(),
                                                *depth,
                                                *expanded,
                                                *file_count,
                                                file_paths.clone(),
                                                scope_for_list.clone(),
                                                cx,
                                            )
                                            .into_any_element(),
                                        Some(WorktreeChangeRow::File {
                                            change_index,
                                            display_name,
                                            depth,
                                        }) => this
                                            .snapshot
                                            .as_ref()
                                            .and_then(|snapshot| {
                                                snapshot.changes.get(*change_index)
                                            })
                                            .cloned()
                                            .map(|change| {
                                                this.change_row(
                                                    change,
                                                    display_name.clone(),
                                                    *depth,
                                                    scope_for_list.clone(),
                                                    cx,
                                                )
                                                .into_any_element()
                                            })
                                            .unwrap_or_else(|| {
                                                placeholder_row("").into_any_element()
                                            }),
                                        None => placeholder_row("").into_any_element(),
                                    })
                                    .collect::<Vec<_>>()
                            },
                        ),
                    )
                    .track_scroll(&list_handle)
                    .with_sizing_behavior(ListSizingBehavior::Auto)
                    .flex_1()
                    .w_full()
                    .min_w(px(0.0))
                    .min_h(px(0.0)),
                )
                .into_any_element();
            scrollable_uniform_frame(
                id,
                ScrollbarMode::Vertical,
                content,
                handle,
                visible_row_count > 0,
                cx,
            )
        })
    }

    pub(crate) fn render_change_section(
        &self,
        title: &'static str,
        id: &'static str,
        loading_text: &'static str,
        loading: bool,
        rows: Vec<gpui::AnyElement>,
        content_present: bool,
        count: usize,
        is_staged: bool,
        actions: Vec<gpui::AnyElement>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let rows = if rows.is_empty() && loading {
            vec![
                panel_empty_row(loading_text, CHANGE_ROW_HEIGHT, PlaceholderAlign::Start)
                    .into_any_element(),
            ]
        } else {
            rows
        };
        let badge = (count > 0).then(|| {
            if is_staged {
                PanelBadge::new(count, ui_theme::PRIMARY, ui_theme::PRIMARY_FOREGROUND)
            } else {
                PanelBadge::new(count, ui_theme::WB_ROW_HOVER, ui_theme::CONTENT_PRIMARY)
            }
        });
        let mut header = panel_section_header(title).padding_x(ui_theme::SPACE_4);
        if let Some(badge) = badge {
            header = header.badge(badge);
        }

        // 冲突工作台仍使用自定义行；保留普通滚动容器，避免改变既有交互。
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .child(header.actions(actions).build())
            .child({
                let handle = self.scroll_handle(id);
                let content = div()
                    .id(id)
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap(px(2.0))
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .overflow_scroll()
                    .track_scroll(&handle)
                    .children(rows)
                    .into_any_element();
                scrollable_frame_when(
                    id,
                    ScrollbarMode::Both,
                    content,
                    handle,
                    content_present,
                    cx,
                )
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn change_dir_row(
        &self,
        dir_path: String,
        label: String,
        depth: usize,
        expanded: bool,
        file_count: usize,
        file_paths: Vec<String>,
        scope: DiffScope,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_staged = scope == DiffScope::Staged;
        let collapse_key = format!("{}:{}", diff_scope_id(&scope), dir_path);
        let action_id = format!("change-dir-action-{}-{}", diff_scope_id(&scope), dir_path);
        let action_icon = if is_staged {
            ToolbarIcon::Minus
        } else {
            ToolbarIcon::Plus
        };
        let action_label = if is_staged {
            khaslana::ui_i18n::text(messages::UNSTAGE_DIRECTORY)
        } else {
            khaslana::ui_i18n::text(messages::STAGE_DIRECTORY)
        };
        let indent = 12.0 + 14.0 * depth as f32;
        let full_path_tip = dir_path.clone();

        div()
            .id(format!("change-dir-{}-{}", diff_scope_id(&scope), dir_path))
            .flex()
            .flex_none()
            .w_full()
            .min_w(px(0.0))
            .h(px(CHANGE_ROW_HEIGHT))
            .items_center()
            .gap(px(6.0))
            .pl(px(indent))
            .pr(px(16.0))
            .overflow_hidden()
            .cursor_pointer()
            .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
            .tooltip(move |_window, cx| tooltip_text(full_path_tip.clone(), cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                    if !this.worktree_collapsed_dirs.remove(&collapse_key) {
                        this.worktree_collapsed_dirs.insert(collapse_key.clone());
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(12.0))
                    .text_size(px(10.0))
                    .text_align(gpui::TextAlign::Center)
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child(if expanded { "▾" } else { "▸" }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.0))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(label),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(10.5))
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child(file_count.to_string()),
            )
            // 阻止左键按下冒泡到目录行外层，避免点击「暂存/取消暂存此目录」时顺带折叠目录。
            .child(
                div()
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .child(self.change_row_icon_button(
                        action_id,
                        action_label,
                        action_icon,
                        ui_theme::CONTENT_SECONDARY,
                        !self.busy && !file_paths.is_empty() && self.remote_workspace_write_blocker().is_none(),
                        move |this, _window, cx| {
                            if is_staged {
                                this.unstage_paths(
                                    file_paths.clone(),
                                    crate::operation_ui_resources::UNSTAGED_FILES,
                                );
                            } else {
                                this.stage_paths(
                                    file_paths.clone(),
                                    crate::operation_ui_resources::STAGED_FILES,
                                );
                            }
                            cx.notify();
                        },
                        cx,
                    )),
            )
    }

    fn change_row(
        &self,
        change: khaslana::WorktreeChange,
        display_name: String,
        depth: usize,
        scope: DiffScope,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let path = change.path.clone();
        let selected = self.is_change_selected(&scope, &change.path);
        let state = match scope {
            DiffScope::Staged => change.staged.as_ref(),
            DiffScope::Unstaged => change.unstaged.as_ref(),
        };
        let is_staged = scope == DiffScope::Staged;
        // 行内图标按钮的 ElementId（页面 + 暂存态 + 路径 + 动作）；在 path 被移入
        // 各闭包与子元素之前先算好。
        let row_action_id = format!("change-row-action-{}-{}", diff_scope_id(&scope), path);

        // 行内图标按钮：plus（暂存）或 minus（取消暂存）
        let row_action_icon = if is_staged {
            ToolbarIcon::Minus
        } else {
            ToolbarIcon::Plus
        };
        let row_action_label = if is_staged {
            khaslana::ui_i18n::text(messages::UNSTAGE_THIS_FILE)
        } else {
            khaslana::ui_i18n::text(messages::STAGE_THIS_FILE)
        };
        let row_action_enabled = !self.busy && self.remote_workspace_write_blocker().is_none();
        let row_action_click: std::sync::Arc<dyn Fn(&mut Self, &mut Window, &mut Context<Self>)> =
            if is_staged {
                std::sync::Arc::new({
                    let path = path.clone();
                    move |this: &mut Self, _window: &mut Window, _cx: &mut Context<Self>| {
                        this.unstage_paths(vec![path.clone()], crate::operation_ui_resources::UNSTAGED);
                    }
                })
            } else {
                std::sync::Arc::new({
                    let path = path.clone();
                    move |this: &mut Self, _window: &mut Window, _cx: &mut Context<Self>| {
                        this.stage_paths(vec![path.clone()], crate::operation_ui_resources::STAGED);
                    }
                })
            };

        let left_padding = if depth > 0 {
            16.0 + 14.0 * depth as f32
        } else {
            16.0
        };
        let full_path_tip = (display_name != change.path).then(|| change.path.clone());

        // 已暂存与未暂存列表统一使用干净面板底色（靠分区标题与主色计数徽标区分区域），
        // 不再给未选中已暂存行铺整片 STATE_HOVER 灰底，避免与选中态 LIST_ROW_SELECTED_BG 融为一体。
        list_row_surface(
            format!("change-{}-{}", diff_scope_id(&scope), change.path),
            selected,
        )
        .flex()
        .flex_none()
        .w_full()
        .min_w(px(0.0))
        .h(px(CHANGE_ROW_HEIGHT))
        .items_center()
        .gap(px(8.0))
        .pl(px(left_padding))
        .pr(px(16.0))
        .py(px(8.0))
        .overflow_hidden()
        .cursor_pointer()
        .when_some(full_path_tip, |this, tip| {
            this.tooltip(move |_window, cx| tooltip_text(tip.clone(), cx))
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener({
                let path = path.clone();
                let scope = scope.clone();
                move |this, event: &MouseDownEvent, _window, cx| {
                    this.select_change_from_mouse(path.clone(), scope.clone(), event);
                    this.change_context_menu = None;
                    cx.notify();
                }
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                if !this.workspace_ready() {
                    return;
                }
                this.open_change_context_menu(path.clone(), scope.clone(), event, _window);
                cx.notify();
            }),
        )
        // 状态徽章：圆角填充底色 + 白色加粗字母（统一 Git 状态色）
        .child(change_state_badge(state))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(px(12.0))
                .when(selected, |this| this.font_weight(gpui::FontWeight::MEDIUM))
                .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                // uniform_list 行禁 truncate（MinContent 测量坍缩后省略号
                // 固化到绘制），硬裁剪替代。
                .overflow_hidden()
                .whitespace_nowrap()
                .child(display_name),
        )
        // 设计图：行内图标按钮 20×20。
        // 按钮在每个变更行里都出现，因此 ElementId 必须带条目键（scope + 路径），
        // 不能让所有行共用同一个键控状态（见 `change_row_icon_button`）。
        .child(self.change_row_icon_button(
            row_action_id,
            row_action_label,
            row_action_icon,
            ui_theme::CONTENT_SECONDARY,
            row_action_enabled,
            {
                let click = row_action_click;
                move |this, _window, cx| {
                    click(this, _window, cx);
                    cx.notify();
                }
            },
            cx,
        ))
    }

    fn render_diff(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // 全文视图模式下标题前缀"全文："，提示当前展示整份文件而非仅改动区域
        let title = self
            .diff
            .as_ref()
            .map(|diff| {
                khaslana::ui_i18n::format(if self.full_file_view { messages::FULL_FILE_TITLE } else { messages::DIFF_TITLE }, &[ ("path", &(diff.path).to_string()), ("scope", &(diff_scope_label(&diff.scope)).to_string())])
            })
            .unwrap_or_else(|| khaslana::ui_i18n::text(messages::DIFF).to_string());

        // 差异区是与变更列表并列的独立悬浮面板；提交条浮在它下方，
        // 三段各自带圆角与投影，中间以留白分隔。
        floating_panel()
            .flex()
            .flex_col()
            .flex_1()
            .relative()
            .min_w(px(0.0))
            // 右列被「差异 + 提交条」两段共享：这里只负责吃满剩余高度，
            // 不设固定最小高度，否则最小窗（860 × 520）下提交条会被挤出视口。
            .min_h(px(0.0))
            .child(self.diff_section_header(title, EncodingMenuTarget::Worktree, cx))
            .child(self.render_virtual_diff(
                "diff-scroll",
                self.diff.clone(),
                self.diff_headers_expanded,
                DiffHeaderTarget::Worktree,
                khaslana::ui_i18n::text(messages::SELECT_A_CHANGED_FILE_TO_VIEW_ITS_DIFFERENCES).to_string(),
                cx,
            ))
            .child(self.render_encoding_dropdown(EncodingMenuTarget::Worktree, cx))
    }

    /// 提交条：位于差异区正下方、与代码区同宽（最新 Pencil 稿第三版）。
    ///
    /// 结构与设计稿一致：标题行「提交信息 + AI 生成」、提交信息输入框、
    /// 底部一行「修补上次提交」与提交动作。动作按设计稿分主次：
    /// 「提交到 &lt;分支&gt;」是浅色次级按钮，「提交并推送」是蓝色主按钮；
    /// 合并进行中用「完成合并」+「中止合并」，不出现推送入口。
    fn render_commit_box(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let remote = self.is_remote_workspace();
        let merge_in_progress = !remote && self.merge_in_progress();
        let amend_mode = !remote && self.amend_mode;
        let can_write = self.workspace_ready() && self.remote_workspace_write_blocker().is_none();
        let conflict_count = self
            .snapshot
            .as_ref()
            .map_or(0, |snapshot| snapshot.conflicts.len());
        let can_primary_commit = commit_action_enabled(
            can_write,
            self.busy,
            merge_in_progress,
            merge_view::merge_can_finish(
                merge_in_progress,
                conflict_count,
                self.busy,
                &self.commit_message.value,
            ),
        );
        let can_commit_and_push = commit_and_push_enabled(
            can_write,
            self.busy,
            merge_in_progress,
            self.current_remote().is_some()
                && self.remote_sync_blocker(crate::RemoteBranchOperationKind::Push).is_none(),
        );
        let head_branch = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.head.as_deref());
        // 次级动作文案精简为「提交」（修补态为「修补提交」），避免长分支名截断；
        // 悬停 tooltip 展示完整目标分支，标题行同时附轻量分支标签便于提交前核对。
        let secondary_label: &'static str = if amend_mode {
            khaslana::ui_i18n::text(messages::AMEND_COMMIT)
        } else {
            khaslana::ui_i18n::text(messages::COMMIT)
        };
        let secondary_tooltip = (!amend_mode)
            .then(|| gpui::SharedString::from(commit_branch_tooltip(head_branch)));
        // 主动作文案同样预计算：修补模式下变为「修补提交并推送」。
        let primary_label: &'static str = if amend_mode {
            khaslana::ui_i18n::text(messages::AMEND_AND_PUSH)
        } else {
            khaslana::ui_i18n::text(messages::COMMIT_AND_PUSH)
        };
        let branch_tag = commit_branch_tag(head_branch).map(|full| {
            let tip = khaslana::ui_i18n::format(
                messages::CURRENT_BRANCH_TOOLTIP,
                &[("branch", &full)],
            );
            // 不设 flex_none / 固定字符上限：宽窗下自动按内容展开利用空白，
            // 窄窗下由父级 flex_1 + min_w(0) + truncate() 优雅省略，不挤压标题与右侧「AI 生成」。
            div()
                .id("commit-box-branch-tag")
                .min_w(px(0.0))
                .max_w_full()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(ui_theme::RADIUS_XS))
                .border_1()
                .border_color(rgb(ui_theme::BORDER_MUTED))
                .bg(rgb(ui_theme::STATE_HOVER))
                .text_size(px(11.0))
                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                .truncate()
                .tooltip(move |_window, cx| tooltip_text(tip.clone(), cx))
                .child(full)
                .into_any_element()
        });

        let commit_actions = div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(ui_theme::SPACE_2))
            // 窄窗时不裁切按钮：动作组整体换行，主操作始终可达。
            .flex_wrap()
            .when(merge_in_progress, |this| {
                this.child(self.primary_button(
                    merge_view::merge_commit_button_label(true),
                    can_primary_commit,
                    |this, _, _| this.commit(),
                    cx,
                ))
                .child(self.danger_button(
                    khaslana::ui_i18n::text(messages::ABORT_MERGE),
                    !self.busy,
                    |this, _, _| this.open_abort_merge_confirm_dialog(),
                    cx,
                ))
            })
            .when(!merge_in_progress, |this| {
                this.child(self.secondary_button_with_icon_and_tooltip(
                    secondary_label.into(),
                    ToolbarIcon::Check,
                    secondary_tooltip,
                    can_primary_commit,
                    |this, _, _| {
                        if !this.is_remote_workspace() && this.amend_mode {
                            this.amend();
                        } else {
                            this.commit();
                        }
                    },
                    cx,
                ))
                .child(self.primary_button_with_icon(
                    primary_label,
                    ToolbarIcon::ArrowUp,
                    can_commit_and_push,
                    |this, _, _| {
                        if !this.is_remote_workspace() && this.amend_mode {
                            this.amend_and_push();
                        } else {
                            this.commit_and_push();
                        }
                    },
                    cx,
                ))
            });

        let mut commit_header = panel_section_header(khaslana::ui_i18n::text(messages::COMMIT_MESSAGE))
            .surface(PanelHeaderSurface::Parent);
        if let Some(tag) = branch_tag {
            commit_header = commit_header.title_meta(tag);
        }
        // 首行字数软提示归属「提交信息」本身，放在标题行右侧（AI 生成按钮前并用细分隔线隔开），
        // 避免与底部「修补上次提交」复选框视觉粘连，也不遮挡输入框正文或滚动条。
        if let Some((count, tone)) = commit_summary_length_indicator(&self.commit_message.value) {
            let color = match tone {
                CommitSummaryLengthTone::Normal => ui_theme::CONTENT_TERTIARY,
                CommitSummaryLengthTone::Warning => ui_theme::FEEDBACK_WARNING_TEXT,
                CommitSummaryLengthTone::OverLimit => ui_theme::FEEDBACK_ERROR_TEXT,
            };
            let tip = khaslana::ui_i18n::format(
                messages::COMMIT_SUMMARY_LENGTH_TOOLTIP,
                &[("count", &count.to_string())],
            );
            commit_header = commit_header.action(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(ui_theme::SPACE_2))
                    .child(
                        div()
                            .id("commit-summary-length-hint")
                            .flex_none()
                            .font_family("Consolas")
                            .text_size(px(11.0))
                            .text_color(rgb(color))
                            .tooltip(move |_window, cx| tooltip_text(tip.clone(), cx))
                            .child(format!("{count} / 50")),
                    )
                    .when(!remote, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .w(px(1.0))
                                .h(px(12.0))
                                .bg(rgb(ui_theme::BORDER_MUTED)),
                        )
                    })
                    .into_any_element(),
            );
        }
        if !remote {
            commit_header = commit_header.action(self.render_ai_commit_button(cx).into_any_element());
        }

        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            // 提交条与差异面板等宽同列：只留与上方差异区的间距，不设左右外边距
            // （设计稿：提交信息框与差异框左右对齐、宽度一致）。
            .mt(px(ui_theme::SPACE_2))
            .p(px(ui_theme::SPACE_3))
            .rounded(px(ui_theme::RADIUS_MD))
            // 提交区是独立抬起的一条工作条：用底色 + 圆角 + 内边距与上方内容分层，
            // 不再用贯穿的顶部边框把两区硬切开。
            .bg(rgb(ui_theme::WB_COMMIT_BAR))
            .shadow(crate::ui::components::control_shadow())
            // 标题行的底色随卡片本身：这里已经是一条抬起的实体，不再叠分组带。
            .child(commit_header.build())
            .child(self.input(FieldId::CommitMessage, false, window, cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(ui_theme::SPACE_2))
                    // 极窄列下动作组整体换行，而不是与开关互相挤压或把主操作
                    // 挤出提交条（验收矩阵：长分支名不覆盖主操作）。
                    .flex_wrap()
                    // 修补上次提交复选框：位于提交信息下方左侧；
                    // 合并进行中不提供（合并提交用“完成合并”路径）。
                    // 设计稿是复选框（方框 + 勾）而不是开关。
                    .when(!remote && !merge_in_progress && self.workspace_ready(), |this| {
                        this.child(self.checkbox_row(
                            "commit-amend-toggle",
                            khaslana::ui_i18n::text(messages::AMEND_LAST_COMMIT),
                            self.amend_mode,
                            |this, _cx| {
                                this.amend_mode = !this.amend_mode;
                                if this.amend_mode {
                                    // 开启时输入框为空则预填 HEAD 的完整提交信息，
                                    // 方便只改信息或补文件。
                                    if this.commit_message.value.trim().is_empty() {
                                        this.prefill_amend_message();
                                    }
                                } else if let Some(prefill) = this.amend_prefill.take() {
                                    // 关闭时清除由复选框预填且未被用户修改的内容；
                                    // 用户已编辑则保留，避免误删输入。
                                    if this.commit_message.value == prefill {
                                        this.commit_message.clear();
                                    }
                                }
                            },
                            cx,
                        ))
                    })
                    .child(commit_actions.ml_auto()),
            )
    }
}

#[cfg(test)]
#[path = "tests/worktree_view.rs"]
mod tests;
