#[path = "ui_resources/history_view_messages.rs"]
mod messages;

use crate::ui::theme::rgb;
use gpui::{
    Context, IntoElement, ListSizingBehavior, MouseButton, MouseDownEvent, Window, div, prelude::*,
    px, uniform_list,
};
use khaslana::{CommitFileChange, CommitInfo, CommitRefInfo, CommitRefKind};

use crate::{
    CHANGE_ROW_HEIGHT, DEFAULT_HISTORY_DETAILS_HEIGHT, DiffHeaderTarget, EncodingMenuTarget,
    RepositoryView, ResizeTarget, ScrollbarMode, author_avatar, change_state_badge,
    commit_time_label, history_scope_button, placeholder_row, scrollable_frame_when,
    scrollable_uniform_frame,
    ui::{
        components::{
            EmptyState, floating_panel, icon_button, list_row_surface, metric_badge, page_header,
            panel_section_header, tooltip_text,
        },
        icons::ToolbarIcon,
        theme as ui_theme,
    },
};

// 折叠态高度与 panel_section_header 实际高度对齐，避免裁切操作按钮下边框。
const HISTORY_INSPECTOR_COLLAPSED_DETAILS_HEIGHT: f32 = 40.0;

/// 提取多行提交的正文（剥离与摘要相同的首行及紧随空行），避免与顶部标题重复。
fn commit_message_body(summary: &str, message: &str) -> Option<String> {
    let trimmed = message.trim();
    let summary_trimmed = summary.trim();
    if trimmed.is_empty() || trimmed == summary_trimmed {
        return None;
    }
    let mut lines = trimmed.lines();
    let first = lines.next().map(str::trim).unwrap_or("");
    let rest = if first == summary_trimmed {
        lines.collect::<Vec<_>>().join("\n").trim().to_string()
    } else {
        trimmed.to_string()
    };
    (!rest.is_empty()).then_some(rest)
}

/// 上下卡片高度按窗口可用空间收紧；检查器内文件分栏沿用可拖拽宽度。
#[derive(Clone, Copy, Debug, PartialEq)]
struct HistoryInspectorLayout {
    inspector_height: f32,
    details_height: f32,
    file_list_width: f32,
}

fn history_inspector_layout(
    available_height: f32,
    requested_inspector_height: f32,
    inspector_files_width: f32,
    details_height: Option<f32>,
    details_collapsed: bool,
) -> HistoryInspectorLayout {
    let inspector_height = requested_inspector_height
        .clamp(crate::MIN_HISTORY_INSPECTOR_HEIGHT, crate::MAX_HISTORY_INSPECTOR_HEIGHT)
        .min((available_height - 172.0).max(0.0));
    HistoryInspectorLayout {
        inspector_height,
        details_height: (if details_collapsed {
            HISTORY_INSPECTOR_COLLAPSED_DETAILS_HEIGHT
        } else {
            details_height.unwrap_or(DEFAULT_HISTORY_DETAILS_HEIGHT)
        })
        .min((inspector_height - 100.0).max(0.0)),
        file_list_width: inspector_files_width.clamp(
            crate::MIN_HISTORY_INSPECTOR_FILES_WIDTH,
            crate::MAX_HISTORY_INSPECTOR_FILES_WIDTH,
        ),
    }
}

impl RepositoryView {
    pub(crate) fn render_history_view(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // 「没有仓库」是页面级空态：与工作区共用同一套文案与入口，
        // 避免无仓库时渲染空导航列 + 「请先打开一个仓库」的孤立占位行。
        if self.repo_path.is_none() {
            return floating_panel()
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0))
                .child(
                    EmptyState::new(khaslana::ui_i18n::text(messages::NO_REPOSITORY_OPEN))
                        .detail(khaslana::ui_i18n::text(messages::OPEN_A_LOCAL_REPOSITORY_OR_CLONE_A_REMOTE_REPOSITORY_TO))
                        .fill()
                        .action(
                            self.button(
                                khaslana::ui_i18n::text(messages::OPEN_REPOSITORY),
                                true,
                                |this, _window, _cx| {
                                    this.browse_open();
                                },
                                cx,
                            )
                            .into_any_element(),
                        )
                        .action(
                            self.button(
                                khaslana::ui_i18n::text(messages::CLONE_REPOSITORY),
                                true,
                                |this, window, cx| {
                                    this.open_clone_dialog(window, cx);
                                },
                                cx,
                            )
                            .into_any_element(),
                        )
                        .build(),
                )
                .into_any_element();
        }

        if self.recovery.show_recovery {
            return self.render_recovery_view(window, cx).into_any_element();
        }

        let available_height =
            crate::chrome_view::shell_content_height(window.viewport_size().height.into())
                - crate::chrome_view::SHELL_PADDING * 2.0;
        let layout = history_inspector_layout(
            available_height,
            self.history_inspector_height,
            self.history_inspector_files_width,
            self.history_details_height,
            self.history_details_collapsed,
        );

        let search_query = self.commit_graph_search.value.trim().to_string();
        let graph_visible = search_query.is_empty() && self.history_file_filter.is_none();

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .child(self.render_history_section_tabs(cx))
            .child(
                floating_panel()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .child(page_header(khaslana::ui_i18n::text(messages::COMMIT_GRAPH), Some(khaslana::ui_i18n::text(messages::BRANCH_TOPOLOGY_AND_LINEAGE_TRACKING))).child(
                        icon_button(
                            "history-graph-fullscreen".into(),
                            ToolbarIcon::Fullscreen,
                            khaslana::ui_i18n::text(messages::VIEW_COMMIT_GRAPH_FULL_SCREEN),
                            true,
                        )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.open_commit_graph();
                                cx.notify();
                            })),
                    ))
                    .child(self.render_commit_graph_toolbar(window, cx))
                    .child(self.render_commit_graph_list(search_query, cx))
                    .when(self.commit_graph.branch_menu_open, |this| {
                        this.child(self.render_commit_graph_branch_menu(window, cx))
                    })
                    .when(
                        self.resize_state(ResizeTarget::HistoryGraph).is_some() && graph_visible,
                        |this| this.child(self.history_graph_resize_overlay(cx)),
                    ),
            )
            .child(self.render_column_splitter(ResizeTarget::HistoryInspectorHeight, cx))
            .child(
                floating_panel()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .h(px(layout.inspector_height))
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    // 透明标记记录检查器顶端；保留 HistoryDetails 的默认对半分
                    // 推导和现有拖拽状态模型，不改异步或选择状态。
                    .child({
                        let top_hint = self.history_details_top_hint.clone();
                        gpui::canvas(
                            |_, _, _| (),
                            move |bounds, _, _, _| {
                                top_hint.set(f32::from(bounds.origin.y));
                            },
                        )
                        .w_full()
                        .h(px(1.0))
                    })
                    .child(self.render_commit_details(layout.details_height, cx))
                    .when(!self.history_details_collapsed, |this| {
                        this.child(self.render_column_splitter(ResizeTarget::HistoryDetails, cx))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            .child(self.render_commit_files(layout.file_list_width, cx))
                            // 检查器内「提交文件 | 差异」分栏同样可拖拽（双击复位默认窄栏）。
                            .child(
                                self.render_column_splitter(
                                    ResizeTarget::HistoryInspectorFiles,
                                    cx,
                                ),
                            )
                            .child(self.render_history_diff(cx)),
                    ),
            )
            .into_any_element()
    }

    /// 检查器顶部的提交概览与详情。完整信息留在可滚动区域，保证文件和差异始终可见。
    fn render_commit_details(
        &self,
        details_height: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(commit) = self
            .history_selected_commit
            .as_deref()
            .and_then(|oid| self.history_commits.iter().find(|info| info.oid == oid))
            .cloned()
        else {
            return div()
                .flex()
                .flex_col()
                .flex_none()
                .h(px(details_height))
                .min_h(px(HISTORY_INSPECTOR_COLLAPSED_DETAILS_HEIGHT))
                .child(panel_section_header(khaslana::ui_i18n::text(messages::COMMIT_DETAILS)).top_rounded().build())
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .child(khaslana::ui_i18n::text(messages::SELECT_A_COMMIT_TO_INSPECT_ITS_DETAILS_FILES_AND_DIFFERENCES)),
                )
                .into_any_element();
        };

        let collapsed = self.history_details_collapsed;
        let toggle_label: &'static str = if collapsed { khaslana::ui_i18n::text(messages::EXPAND) } else { khaslana::ui_i18n::text(messages::COLLAPSE) };
        let header_title = if collapsed {
            khaslana::ui_i18n::format(messages::COMMIT_DETAILS_SUMMARY, &[("summary", &(commit.summary).to_string())])
        } else {
            khaslana::ui_i18n::text(messages::COMMIT_DETAILS).to_string()
        };

        let message_body = commit.message.trim();
        let body_text = commit_message_body(&commit.summary, message_body);
        let oid_for_header_copy = commit.oid.clone();
        let oid_for_pill_copy = commit.oid.clone();
        let full_sha_tooltip = khaslana::ui_i18n::format(
            messages::CLICK_TO_COPY_FULL_SHA,
            &[("oid", &commit.oid)],
        );
        let message_for_copy = message_body.to_string();

        let mut header_builder = panel_section_header(header_title).top_rounded();
        if !collapsed {
            header_builder = header_builder
                .action(
                    div()
                        .id("history-details-copy-sha")
                        .flex_none()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(ui_theme::BORDER_MUTED))
                        .bg(rgb(ui_theme::WB_PANEL))
                        .text_size(px(11.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .cursor_pointer()
                        .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
                        .child(khaslana::ui_i18n::text(messages::COPY_SHA))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.copy_commit_sha(oid_for_header_copy.clone(), cx);
                        }))
                        .into_any_element(),
                )
                .action(
                    div()
                        .id("history-details-copy-message")
                        .flex_none()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(ui_theme::BORDER_MUTED))
                        .bg(rgb(ui_theme::WB_PANEL))
                        .text_size(px(11.0))
                        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                        .cursor_pointer()
                        .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
                        .child(khaslana::ui_i18n::text(messages::COPY_MESSAGE))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                message_for_copy.clone(),
                            ));
                            this.status = khaslana::ui_i18n::encode(messages::COMMIT_MESSAGE_COPIED, &[]);
                            this.last_error = None;
                            this.notify_success(this.status.clone(), cx);
                        }))
                        .into_any_element(),
                );
        }
        let header = header_builder
            .action(
                history_scope_button(
                    toggle_label,
                    false,
                    |this| {
                        this.history_details_collapsed = !this.history_details_collapsed;
                        // 折叠状态是持久偏好，切换后立即落库（重启恢复）。
                        this.save_layout_preferences();
                    },
                    cx,
                )
                .into_any_element(),
            )
            .build();

        if collapsed {
            return div()
                .flex()
                .flex_col()
                .flex_none()
                .h(px(details_height))
                .child(header)
                .into_any_element();
        }

        // 第 2 行紧凑元数据：短 SHA 浅色等宽 pill（悬停看全码、点击即复制）+ 作者 + 时间 + 父提交。
        let mut meta_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(10.0))
            .gap_y(px(2.0))
            .text_size(px(11.0))
            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
            .child(
                div()
                    .id("history-details-sha-pill")
                    .flex_none()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(ui_theme::RADIUS_XS))
                    .border_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .bg(rgb(ui_theme::STATE_HOVER))
                    .font_family("Consolas")
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .cursor_pointer()
                    .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
                    .tooltip(move |_window, cx| tooltip_text(full_sha_tooltip.clone(), cx))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.copy_commit_sha(oid_for_pill_copy.clone(), cx);
                    }))
                    .child(commit.short_oid.clone()),
            )
            .child(div().child(khaslana::ui_i18n::format(messages::AUTHOR_COMMIT, &[("commit", &(author_label(&commit)).to_string())])))
            .child(div().child(khaslana::ui_i18n::format(messages::COMMITTED_TIME, &[("time", &(commit_time_label(commit.time)).to_string())])))
            .child(div().child(parents_note(&commit.parents)));
        if let Some(committer) = committer_note(&commit) {
            meta_row = meta_row.child(div().child(khaslana::ui_i18n::format(messages::COMMITTER_COMMITTER, &[("committer", &(committer).to_string())])));
        }

        let handle = self.scroll_handle("history-details-scroll");
        let scroll_content = div()
            .id("history-details-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .track_scroll(&handle)
            .px_3()
            .py(px(6.0))
            .gap(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(12.0))
                            .font_weight(gpui::FontWeight::BOLD)
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            .child(commit.summary.clone()),
                    )
                    .children(commit_ref_labels(
                        &commit.refs,
                        &commit.short_oid,
                        crate::commit_graph_view::GRAPH_REF_LABEL_CAP,
                    )),
            )
            .child(meta_row)
            .children(body_text.map(|text| {
                div()
                    .min_w(px(0.0))
                    .pt(px(2.0))
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .cursor_text()
                    .child(gpui_kit::base::SelectableText::new(
                        format!("history-commit-body-{}", commit.oid),
                        text,
                    ))
            }));

        // 内容区套用统一的自绘滚动条容器（与其他滚动区域一致的视觉与拖拽交互）。
        let content = scrollable_frame_when(
            "history-details-scroll",
            ScrollbarMode::Vertical,
            scroll_content.into_any_element(),
            handle,
            true,
            cx,
        );

        // 保留 HistoryDetails 的既有绝对高度/双击复位语义；默认高度由 Inspector
        // 策略提供，避免右侧详情区随窗口无限扩张。
        div()
            .flex()
            .flex_col()
            .flex_none()
            .h(px(details_height))
            .min_h(px(HISTORY_INSPECTOR_COLLAPSED_DETAILS_HEIGHT))
            .child(header)
            .child(content)
            .into_any_element()
    }

    fn render_commit_files(
        &self,
        file_list_width: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row_count = self.history_files.len().max(1);
        let content_present = !self.history_files.is_empty();
        let handle = self.uniform_scroll_handle("commit-file-list");
        let list_handle = handle.clone();
        let content = div()
            .id("commit-file-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            // 与提交导航列同构：水平留白交给列表行（`commit_file_row` 的
            // `px_2` 8px 与标题行一致），wrapper 只留垂直节奏。
            .py_2()
            // 与提交导航列同构：列表回到面板底色，分组感由标题行承担。
            .child(
                uniform_list(
                    "commit-file-list",
                    row_count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        range
                            .map(|index| {
                                if this.history_files.is_empty() {
                                    return placeholder_row(if this.history_loading.files {
                                        khaslana::ui_i18n::text(messages::LOADING_COMMIT_FILES)
                                    } else if this.history_selected_commit.is_some() {
                                        khaslana::ui_i18n::text(messages::THIS_COMMIT_HAS_NO_FILE_CHANGES)
                                    } else {
                                        khaslana::ui_i18n::text(messages::SELECT_A_COMMIT)
                                    })
                                    .into_any_element();
                                }
                                this.history_files
                                    .get(index)
                                    .cloned()
                                    .map(|file| this.commit_file_row(file, cx).into_any_element())
                                    .unwrap_or_else(|| placeholder_row("").into_any_element())
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&list_handle)
                .with_sizing_behavior(ListSizingBehavior::Auto)
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0)),
            )
            .into_any_element();

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(file_list_width))
            .min_w(px(file_list_width))
            .min_h(px(0.0))
            // 右侧分隔线由紧随的列分割条（HistoryInspectorFiles）统一绘制，
            // 面板不自画右边框，避免出现两条平行框线。
            .child(panel_section_header(khaslana::ui_i18n::text(messages::COMMIT_FILES)).build())
            .child(scrollable_uniform_frame(
                "commit-file-list",
                ScrollbarMode::Vertical,
                content,
                handle,
                content_present,
                cx,
            ))
    }

    fn commit_file_row(&self, file: CommitFileChange, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.history_selected_file.as_deref() == Some(file.path.as_str());
        let path = file.path.clone();
        let right_click_path = file.path.clone();
        let path_label = file
            .old_path
            .as_ref()
            .filter(|old_path| old_path.as_str() != file.path.as_str())
            .map(|old_path| format!("{old_path} -> {}", file.path))
            .unwrap_or_else(|| file.path.clone());

        // 提交文件导航与提交导航共用同一套平面列表行：默认无边框无卡片底，
        // 选中态由淡主色底 + 左缘 2px 指示条表达，hover 走行悬停底色。
        // 行文本左内边距与标题行（`panel_section_header` 默认 `SPACE_3`）对齐。
        list_row_surface(format!("commit-file-{}", file.path), selected)
            .flex()
            .flex_none()
            .w_full()
            .min_w(px(0.0))
            .items_center()
            .gap_1()
            .h(px(CHANGE_ROW_HEIGHT))
            .pl(px(ui_theme::SPACE_3))
            .pr_2()
            .py_1()
            .cursor_pointer()
            .overflow_hidden()
            .on_click(cx.listener(move |this, _event, _window, cx| {
                this.select_history_file(path.clone());
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.select_history_file(right_click_path.clone());
                    this.open_file_path_context_menu(right_click_path.clone(), event, window);
                    cx.notify();
                }),
            )
            .child(change_state_badge(Some(&file.status)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.0))
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    // uniform_list 行禁 truncate（MinContent 测量坍缩后省略号
                    // 固化），硬裁剪替代。
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(path_label),
            )
    }

    fn render_history_diff(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // 全文视图模式下标题前缀"全文："，提示当前展示整份文件
        let title = self
            .history_selected_file
            .as_ref()
            .map(|path| khaslana::ui_i18n::format(if self.full_file_view { messages::FULL_FILE_TITLE } else { messages::DIFF_TITLE }, &[ ("path", &(path).to_string())]))
            .unwrap_or_else(|| khaslana::ui_i18n::text(messages::COMMIT_DIFF).to_string());
        let empty_message = if self.history_loading.diff {
            khaslana::ui_i18n::text(messages::LOADING_COMMIT_DIFFERENCES)
        } else {
            khaslana::ui_i18n::text(messages::SELECT_A_COMMIT_FILE_TO_VIEW_ITS_DIFFERENCES)
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .relative()
            .min_w(px(0.0))
            .h_full()
            .child(self.diff_section_header(title, EncodingMenuTarget::History, cx))
            .child(self.render_virtual_diff(
                "history-diff-scroll",
                self.history_diff.clone(),
                self.history_diff_headers_expanded,
                DiffHeaderTarget::History,
                empty_message.to_string(),
                cx,
            ))
            .child(self.render_encoding_dropdown(EncodingMenuTarget::History, cx))
    }
}

/// 提交行两行内容（摘要 + 引用标签 / 作者 + 时间 + 短 SHA + 未推送徽标）。
/// 主历史页与图谱页共用；差异由调用方决定：行内引用标签数量上限
/// （主页面 1 个、图谱页 3 个）与淡化透明度（图谱页高亮谱系外的行）。
pub(crate) fn commit_row_content(
    commit: &CommitInfo,
    badge_cap: usize,
    unpushed: bool,
    dimmed: bool,
) -> impl IntoElement {
    let row_short_oid = commit.short_oid.clone();
    let ref_labels = commit_ref_labels(&commit.refs, &row_short_oid, badge_cap);
    let hidden_refs = commit
        .refs
        .iter()
        .skip(badge_cap)
        .cloned()
        .collect::<Vec<_>>();
    let hidden_ref_count = hidden_refs.len();
    let author = commit.author.clone();
    let time = commit_time_label(commit.time);

    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.0))
        .gap(px(1.0))
        .when(dimmed, |this| this.opacity(0.55))
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .min_w(px(0.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(12.0))
                        .font_weight(gpui::FontWeight::BOLD)
                        .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                        // uniform_list 行禁 truncate，硬裁剪替代（见上）。
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(commit.summary.clone()),
                )
                .children(ref_labels)
                .when(hidden_ref_count > 0, |this| {
                    this.child(commit_ref_overflow_label(&row_short_oid, hidden_refs))
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .min_w(px(0.0))
                .text_size(px(10.0))
                .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                .child(author_avatar(&author))
                // uniform_list 行禁 truncate：max_w 定宽 + overflow_hidden 硬裁剪。
                .child(
                    div()
                        .max_w(px(76.0))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(author),
                )
                .child(div().flex_none().child(time))
                .child(
                    div()
                        .flex_none()
                        .font_family("Consolas")
                        .text_color(rgb(ui_theme::PRIMARY))
                        .child(row_short_oid.clone()),
                )
                .when(unpushed, |this| {
                    this.child(
                        div()
                            .flex_none()
                            .px_1()
                            .rounded_sm()
                            .bg(rgb(ui_theme::FEEDBACK_WARNING_BG))
                            .text_color(rgb(ui_theme::FEEDBACK_WARNING_TEXT))
                            .child(khaslana::ui_i18n::text(messages::UNPUSHED)),
                    )
                }),
        )
}

/// 历史页文件路径过滤 chip：显示「文件：<basename>」+ ×，点击清除过滤；
/// 样式复用 history_scope_button（选中态配色），悬浮提示完整路径。
pub(crate) fn history_file_filter_chip(
    path: &str,
    cx: &mut Context<RepositoryView>,
) -> impl IntoElement {
    let label = khaslana::ui_i18n::format(messages::FILES_PATH, &[("path", &(file_filter_label(path)).to_string())]);
    let tooltip = path.to_string();
    div()
        .id("history-file-filter-chip")
        .flex_none()
        .flex()
        .items_center()
        .gap_1()
        .max_w(px(220.0))
        .px_2()
        .py_1()
        .rounded_sm()
        .border_1()
        .border_color(rgb(ui_theme::STATE_HOVER))
        .bg(rgb(ui_theme::STATE_HOVER))
        .text_size(px(11.0))
        .text_color(rgb(ui_theme::PRIMARY))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
        .on_click(cx.listener(move |this, _event, _window, cx| {
            this.set_history_file_filter(None);
            cx.notify();
        }))
        .tooltip(move |_window, cx| tooltip_text(tooltip.clone(), cx))
        .child(div().min_w(px(0.0)).truncate().child(label))
        .child(div().flex_none().child("×"))
}

/// 过滤 chip 的短标签：保留完整 basename，由外层 `max_w + truncate()` 按可用宽度省略。
fn file_filter_label(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_string()
}

/// 作者展示文本：`名 <邮箱>`，无邮箱时仅名称。主历史页详情区与图谱页详情卡共用。
pub(crate) fn author_label(commit: &CommitInfo) -> String {
    match &commit.author_email {
        Some(email) => format!("{} <{}>", commit.author, email),
        None => commit.author.clone(),
    }
}

/// 提交者展示文本：仅当提交者与作者不同（rebase/cherry-pick 等）才有展示价值。
pub(crate) fn committer_note(commit: &CommitInfo) -> Option<String> {
    (commit.committer != commit.author).then(|| match &commit.committer_email {
        Some(email) => format!("{} <{}>", commit.committer, email),
        None => commit.committer.clone(),
    })
}

/// 父提交展示文本：根提交、普通提交、合并提交（双父）、章鱼合并（>2 父）。
pub(crate) fn parents_note(parents: &[String]) -> String {
    let short = |oid: &str| oid.chars().take(8).collect::<String>();
    match parents.len() {
        0 => khaslana::ui_i18n::text(messages::ROOT_COMMIT_NO_PARENTS).to_string(),
        1 => khaslana::ui_i18n::format(messages::PARENT_COMMIT_PARENTS, &[("parents", &(short(&parents[0])).to_string())]),
        2 => khaslana::ui_i18n::format(messages::PARENT_COMMITS_PARENTS_PARENTS_VALUE_MERGE_COMMIT, &[("parents", &(short(&parents[0])).to_string()), ("parents_value", &(short(&parents[1])).to_string())]),
        count => khaslana::ui_i18n::format(messages::COUNT_PARENT_COMMITS_OCTOPUS_MERGE, &[("count", &(count).to_string())]),
    }
}

pub(crate) fn commit_ref_labels(
    refs: &[CommitRefInfo],
    row_short_oid: &str,
    cap: usize,
) -> Vec<gpui::AnyElement> {
    refs.iter()
        .take(cap)
        .cloned()
        .enumerate()
        .map(|(index, reference)| {
            commit_ref_label(row_short_oid, index, reference).into_any_element()
        })
        .collect()
}

/// 单个引用标签徽标（图谱页详情卡全量展示时也复用）。
pub(crate) fn commit_ref_label(
    row_short_oid: &str,
    index: usize,
    reference: CommitRefInfo,
) -> impl IntoElement {
    let tooltip = commit_ref_tooltip(&reference);
    let (bg, border, fg, label) = match reference.kind {
        CommitRefKind::LocalBranch => (
            ui_theme::REF_LOCAL_BG,
            ui_theme::REF_LOCAL_BORDER,
            ui_theme::REF_LOCAL_TEXT,
            reference.name,
        ),
        CommitRefKind::RemoteBranch => (
            ui_theme::REF_REMOTE_BG,
            ui_theme::REF_REMOTE_BORDER,
            ui_theme::REF_REMOTE_TEXT,
            reference.name,
        ),
        CommitRefKind::Tag => (
            ui_theme::REF_TAG_BG,
            ui_theme::REF_TAG_BORDER,
            ui_theme::REF_TAG_TEXT,
            reference.name,
        ),
        CommitRefKind::Head => (
            ui_theme::REF_HEAD_BG,
            ui_theme::REF_HEAD_BG,
            ui_theme::REF_HEAD_TEXT,
            reference.name,
        ),
    };

    div()
        .id(format!("commit-ref-{row_short_oid}-{index}"))
        .flex_none()
        .max_w(px(120.0))
        .px_1()
        .py(px(1.0))
        .rounded_sm()
        .border_1()
        .border_color(rgb(border))
        .bg(rgb(bg))
        .text_size(px(10.0))
        .text_color(rgb(fg))
        .truncate()
        .tooltip(move |_window, cx| tooltip_text(tooltip.clone(), cx))
        .child(label)
}

fn commit_ref_overflow_label(
    row_short_oid: &str,
    hidden_refs: Vec<CommitRefInfo>,
) -> impl IntoElement {
    let count = hidden_refs.len();
    let tooltip = hidden_commit_refs_tooltip(&hidden_refs);
    metric_badge(format!("+{count}"), ui_theme::PRIMARY)
        .id(format!("commit-ref-overflow-{row_short_oid}"))
        .tooltip(move |_window, cx| tooltip_text(tooltip.clone(), cx))
}

fn commit_ref_tooltip(reference: &CommitRefInfo) -> String {
    format!(
        "{}：{}",
        commit_ref_kind_label(&reference.kind),
        reference.name
    )
}

fn hidden_commit_refs_tooltip(refs: &[CommitRefInfo]) -> String {
    let mut heads = Vec::new();
    let mut local_branches = Vec::new();
    let mut remote_branches = Vec::new();
    let mut tags = Vec::new();

    for reference in refs {
        match reference.kind {
            CommitRefKind::Head => heads.push(reference.name.clone()),
            CommitRefKind::LocalBranch => local_branches.push(reference.name.clone()),
            CommitRefKind::RemoteBranch => remote_branches.push(reference.name.clone()),
            CommitRefKind::Tag => tags.push(reference.name.clone()),
        }
    }

    let mut parts = Vec::new();
    push_commit_ref_group(&mut parts, "HEAD", heads);
    push_commit_ref_group(&mut parts, khaslana::ui_i18n::text(messages::LOCAL_BRANCHES), local_branches);
    push_commit_ref_group(&mut parts, khaslana::ui_i18n::text(messages::REMOTE_BRANCHES), remote_branches);
    push_commit_ref_group(&mut parts, khaslana::ui_i18n::text(messages::TAGS), tags);

    khaslana::ui_i18n::format(messages::HIDDEN_REFERENCES_REFS_N_N, &[("refs", &(refs.len()).to_string()), ("n", &(parts.join("\n")).to_string())])
}

fn push_commit_ref_group(parts: &mut Vec<String>, label: &'static str, names: Vec<String>) {
    if !names.is_empty() {
        parts.push(format!("{label}：{}", names.join("、")));
    }
}

fn commit_ref_kind_label(kind: &CommitRefKind) -> &'static str {
    match kind {
        CommitRefKind::LocalBranch => khaslana::ui_i18n::text(messages::LOCAL_BRANCHES),
        CommitRefKind::RemoteBranch => khaslana::ui_i18n::text(messages::REMOTE_BRANCHES),
        CommitRefKind::Tag => khaslana::ui_i18n::text(messages::TAGS),
        CommitRefKind::Head => "HEAD",
    }
}

#[cfg(test)]
#[path = "tests/history_view.rs"]
mod tests;
