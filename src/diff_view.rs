//! 共享差异视图：工作区 / 历史 / 恢复 / 贮藏 / 浏览共用同一套差异渲染。
//!
//! 本模块承担两类职责：
//!
//! 1. **全文/紧凑切换**（`full_file_toggle_button` / `toggle_full_file_view`）。
//!    全文视图本质上是把 diff 的上下文行数拉满（`FULL_FILE_CONTEXT_LINES`），
//!    libgit2 会把整份文件作为上下文输出，改动行依旧按 Added/Removed 高亮。
//!    这意味着全文视图能复用现有的差异渲染、编码检测、虚拟列表与横向滚动能力。
//!    当文件体积超过 `FULL_FILE_MAX_BYTES` 时，GitService 层在分配逐行 String 之前
//!    就会返回 `domain.full_file_too_large` 身份的错误，UI 据此自动回退到紧凑差异。
//!
//! 2. **共享差异渲染**（`diff_section_header` / `render_virtual_diff` /
//!    `render_diff_row` / `render_encoding_dropdown`）。M5 按重构计划 §5 从
//!    `repository_ui.rs` 原样搬来：数据模型、虚拟列表、宽度测量、语法高亮槽位、
//!    部分暂存交互全部保持不变，只是把归属收到差异模块，让 `repository_ui.rs`
//!    回到「与具体页面无关的通用 UI」职责。**搬运过程不改 patch 算法。**

#[path = "ui_resources/diff_view_messages.rs"]
mod messages;

use gpui::{
    Context, IntoElement, KeyDownEvent, ListHorizontalSizingBehavior, ListSizingBehavior,
    MouseButton, MouseDownEvent, MouseMoveEvent, div, prelude::*, px, uniform_list,
};

use crate::ui::code_selection::{CodeViewerId, SelectableCodeText};
use crate::ui::theme::rgb;
use crate::{
    DIFF_ROW_HEIGHT, DiffEncodingChoice, DiffHeaderTarget, DiffLineKind, DiffRenderRow, DiffScope,
    ENCODING_MENU_WIDTH, EncodingMenuTarget, FileDiff, MainMode, RepositoryView, ScrollbarMode,
    SharedDiffHighlights, binary_diff_placeholder, cached_widest_diff_row_index,
    diff_encoding_label, diff_header_toggle, diff_hunk_action_button,
    diff_hunk_danger_action_button, diff_line, diff_line_with_element, diff_render_model_for,
    display_diff_line_kind, glass_menu, menu_separator, scrollable_uniform_frame,
    ui::{
        self,
        components::{panel_section_header, tooltip_text},
        theme as ui_theme,
    },
};
use std::sync::Arc;

/// String 事件边界保留可触发 UI 回退的领域身份，不从当前语言的错误正文反推。
pub(crate) fn diff_task_error(error: khaslana::GitError) -> String {
    if error.is_message("domain.full_file_too_large")
        && let khaslana::GitError::Localized(message) = &error
    {
        let args: Vec<_> = message.args.iter()
            .map(|(key, value)| (key.as_str(), value.as_str())).collect();
        return khaslana::ui_i18n::encode(message.message, &args);
    }
    error.to_string()
}

pub(crate) fn full_file_fallback_status() -> String {
    khaslana::ui_i18n::encode(messages::FILE_IS_TOO_LARGE_SWITCHED_BACK_TO_DIFF_VIEW, &[])
}

pub(crate) fn is_full_file_too_large_error(error: &str) -> bool {
    khaslana::ui_i18n::message_key(error).as_deref() == Some("domain.full_file_too_large")
}

/// 远程差异读取期间没有可供重新请求的目标。全文超限后仍允许关闭全文，避免锁住视图。
fn show_diff_view_options(remote: bool, binary: Option<bool>, full_file_error: bool) -> bool {
    match binary {
        Some(is_binary) => !is_binary,
        None => !remote || full_file_error,
    }
}

impl RepositoryView {
    /// 全文/差异切换按钮，放在差异区域标题栏编码按钮旁。
    /// 激活（全文）态使用强调色高亮，非激活态使用弱化样式。
    pub(crate) fn full_file_toggle_button(
        &self,
        target: EncodingMenuTarget,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.full_file_view;
        // 按钮文案表达"点击后切换到的模式"
        let label = if active { khaslana::ui_i18n::text(messages::DIFF) } else { khaslana::ui_i18n::text(messages::FULL_FILE) };
        diff_header_tool_button(
            match target {
                EncodingMenuTarget::Worktree => "worktree-full-file-toggle",
                EncodingMenuTarget::History => "history-full-file-toggle",
                EncodingMenuTarget::Recovery => "recovery-full-file-toggle",
                EncodingMenuTarget::Stash => "stash-full-file-toggle",
                EncodingMenuTarget::Browse => "browse-full-file-toggle",
                // 追溯视图不经 diff_section_header 渲染该按钮（视图本身即整份文件）
                EncodingMenuTarget::Blame => "blame-full-file-toggle",
            },
            label,
            active,
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                this.toggle_full_file_view(cx);
                cx.notify();
            }),
        )
    }

    /// 忽略空白变更开关，放在全文/差异按钮旁。
    pub(crate) fn ignore_whitespace_toggle_button(
        &self,
        target: EncodingMenuTarget,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.ignore_whitespace;
        let tip = if active {
            khaslana::ui_i18n::text(messages::IGNORE_WHITESPACE_ON_TOOLTIP)
        } else {
            khaslana::ui_i18n::text(messages::IGNORE_WHITESPACE_OFF_TOOLTIP)
        };
        diff_header_tool_button(
            match target {
                EncodingMenuTarget::Worktree => "worktree-ignore-whitespace-toggle",
                EncodingMenuTarget::History => "history-ignore-whitespace-toggle",
                EncodingMenuTarget::Recovery => "recovery-ignore-whitespace-toggle",
                EncodingMenuTarget::Stash => "stash-ignore-whitespace-toggle",
                EncodingMenuTarget::Browse => "browse-ignore-whitespace-toggle",
                EncodingMenuTarget::Blame => "blame-ignore-whitespace-toggle",
            },
            khaslana::ui_i18n::text(messages::IGNORE_WHITESPACE),
            active,
        )
        .tooltip(move |_window, cx| tooltip_text(tip, cx))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                this.toggle_ignore_whitespace(cx);
                cx.notify();
            }),
        )
    }

    /// 切换忽略空白变更开关并重新加载当前可见的差异。
    /// 缓存 key 包含 `ignore_whitespace` 字段，两套结果互不污染；同时清空按行选区。
    pub(crate) fn toggle_ignore_whitespace(&mut self, cx: &mut Context<Self>) {
        self.ignore_whitespace = !self.ignore_whitespace;
        self.diff_line_selection.clear();
        self.diff_line_selection_anchor = None;
        self.status = if self.ignore_whitespace {
            khaslana::ui_i18n::encode(messages::IGNORING_WHITESPACE_CHANGES, &[])
        } else {
            khaslana::ui_i18n::encode(messages::SHOWING_WHITESPACE_CHANGES, &[])
        };
        self.reload_visible_diffs_after_options_change();
        cx.notify();
    }

    /// 切换全文视图开关并重新加载当前可见的差异。
    /// 缓存 key 包含 `full_file` 字段，因此紧凑/全文两套缓存互不污染，无需清空。
    pub(crate) fn toggle_full_file_view(&mut self, cx: &mut Context<Self>) {
        self.full_file_view = !self.full_file_view;
        self.status = if self.full_file_view {
            khaslana::ui_i18n::encode(messages::SWITCHED_TO_FULL_FILE_VIEW, &[])
        } else {
            khaslana::ui_i18n::encode(messages::SWITCHED_TO_DIFF_VIEW, &[])
        };
        self.reload_visible_diffs_after_options_change();
        cx.notify();
    }

    /// 差异选项属于当前标签，切换时保留两处选中的文件。
    pub(crate) fn reload_visible_diffs_after_options_change(&mut self) {
        let replace_pending_history = if self.is_remote_workspace() && self.main_mode != MainMode::History {
            // 隐藏的历史正文等回到历史页再读。已有请求则须立即换代，防止旧选项的结果回填。
            self.history_diff = None;
            self.history_diff_syntax = None;
            self.history_diff_headers_expanded = false;
            std::mem::take(&mut self.history_loading.diff)
        } else {
            false
        };
        if let Some((path, scope)) = self.pending_remote_diff() {
            // 远程请求发出时会清空上一份差异，回退到紧凑视图仍需保留本次文件身份。
            self.load_diff(path, scope);
        } else if let Some(diff) = self.diff.clone() {
            self.load_diff(diff.path.clone(), diff.scope.clone());
        }
        if self.main_mode == MainMode::History || replace_pending_history {
            if !self.is_remote_workspace() && self.recovery.show_recovery {
                self.reload_recovery_diff();
            } else if let Some(path) = self.history_selected_file.clone() {
                self.select_history_file_with_reload(path, true);
            }
        }
        if self.main_mode == MainMode::Stash
            && let Some(path) = self.stash_preview.selected_file.clone()
        {
            self.select_stash_file(path, true);
        }
        if self.main_mode == MainMode::Browse
            && self.browse.view_mode == crate::BrowseViewMode::Diff
        {
            self.browse.diff = None;
            self.browse.diff_headers_expanded = false;
            self.load_browse_current();
        }
    }

    fn missing_remote_history_diff(&self) -> Option<String> {
        if self.is_remote_workspace()
            && self.main_mode == MainMode::History
            && !self.busy
            && !self.history_refreshing
            && self.history_loading == crate::HistoryLoading::default()
            && self.history_selected_commit.is_some()
            && self.history_diff.is_none()
        {
            return self.history_selected_file.clone();
        }
        None
    }

    pub(crate) fn resume_remote_history_diff(&mut self) {
        if let Some(path) = self.missing_remote_history_diff()
            && self.workspace_ready()
        {
            self.select_history_file(path);
        }
    }

    /// 全文视图加载因文件过大失败时，自动回退到紧凑差异视图。
    /// 在错误事件处理闭包末尾调用，检测 `last_error` 是否为全文过大错误。
    pub(crate) fn revert_full_file_if_too_large_error(&mut self) {
        let is_too_large = self
            .last_error
            .as_deref()
            .is_some_and(is_full_file_too_large_error);
        if is_too_large && self.full_file_view {
            self.full_file_view = false;
            self.last_error = None;
            self.status = full_file_fallback_status();
            self.reload_visible_diffs_after_options_change();
        }
    }

    // 远程历史的差异栏既窄又靠近窗口底部，交给 Kit 选择弹出方向并处理键盘导航。
    fn remote_diff_options(
        &self,
        diff: &FileDiff,
        target: EncodingMenuTarget,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        use crate::remote_workspace_resources as remote;
        use crate::ui::components::workbench_command_button;
        use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
        use khaslana::ui_i18n::{format, text};

        let (id, title) = match target {
            EncodingMenuTarget::Worktree => ("device-worktree-options", messages::WORKING_TREE_DIFF_ENCODING),
            EncodingMenuTarget::History => ("device-history-options", messages::COMMIT_DIFF_ENCODING),
            _ => return div().into_any_element(),
        };
        let label = format(remote::DIFF_OPTIONS, &[("encoding", diff.encoding.resolved.label())]);
        let current = self.current_diff_encoding_choice();
        let full = self.full_file_view;
        let ignore = self.ignore_whitespace;
        let entity = cx.entity();
        let tab = self.active_tab_id();
        let generation = self.repository_load_id;
        let mode = self.main_mode;
        let valid = move |view: &RepositoryView| {
            view.active_tab_id() == tab && view.repository_load_id == generation && view.main_mode == mode
                && view.active_dialog.is_none() && view.workspace_ready() && !view.busy
        };
        let trigger = workbench_command_button(id, label, full || ignore, !self.busy, cx)
            .h(px(24.0)).min_h(px(24.0)).py_0().px_2()
            .dropdown_caret(true);
        if self.busy {
            return trigger.tooltip(text(remote::BUSY)).into_any_element();
        }
        trigger.tooltip(diff_encoding_label(diff))
            .dropdown_menu(move |menu, window, _| {
                let mut menu = menu
                    .item(PopupMenuItem::new(text(messages::FULL_FILE)).checked(full)
                        .on_click(window.listener_for(&entity, move |this, _, _, cx| {
                            if valid(this) { this.toggle_full_file_view(cx); }
                        })))
                    .item(PopupMenuItem::new(text(messages::IGNORE_WHITESPACE)).checked(ignore)
                        .on_click(window.listener_for(&entity, move |this, _, _, cx| {
                            if valid(this) { this.toggle_ignore_whitespace(cx); }
                        })))
                    .separator().label(text(title));
                for choice in [DiffEncodingChoice::Auto, DiffEncodingChoice::Utf8, DiffEncodingChoice::Gb18030, DiffEncodingChoice::Big5] {
                    menu = menu.item(PopupMenuItem::new(choice.label()).checked(choice == current)
                        .on_click(window.listener_for(&entity, move |this, _, _, cx| {
                            if valid(this) && choice != this.current_diff_encoding_choice() {
                                this.choose_diff_encoding(choice);
                                cx.notify();
                            }
                        })));
                }
                menu
            })
            .into_any_element()
    }

    pub(crate) fn render_encoding_dropdown(
        &self,
        target: EncodingMenuTarget,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        if self.is_remote_workspace() || self.encoding_menu_target != Some(target) {
            return div().into_any_element();
        }
        let current = self.current_diff_encoding_choice();
        let title = match target {
            EncodingMenuTarget::Worktree => khaslana::ui_i18n::text(messages::WORKING_TREE_DIFF_ENCODING),
            EncodingMenuTarget::History => khaslana::ui_i18n::text(messages::COMMIT_DIFF_ENCODING),
            EncodingMenuTarget::Recovery => khaslana::ui_i18n::text(messages::RECOVERY_DIFF_ENCODING),
            EncodingMenuTarget::Stash => khaslana::ui_i18n::text(messages::STASH_DIFF_ENCODING),
            EncodingMenuTarget::Browse => khaslana::ui_i18n::text(messages::BROWSE_ENCODING),
            EncodingMenuTarget::Blame => khaslana::ui_i18n::text(messages::ATTRIBUTION_ENCODING),
        };

        glass_menu()
            .absolute()
            .top(px(38.0))
            .right(px(12.0))
            .w(px(ENCODING_MENU_WIDTH))
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_size(px(11.0))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .child(title),
            )
            .child(menu_separator())
            .child(self.encoding_menu_item(DiffEncodingChoice::Auto, current, cx))
            .child(self.encoding_menu_item(DiffEncodingChoice::Utf8, current, cx))
            .child(self.encoding_menu_item(DiffEncodingChoice::Gb18030, current, cx))
            .child(self.encoding_menu_item(DiffEncodingChoice::Big5, current, cx))
            .into_any_element()
    }

    fn encoding_menu_item(
        &self,
        choice: DiffEncodingChoice,
        current: DiffEncodingChoice,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = choice == current;
        let label = if selected {
            format!("✓ {}", choice.label())
        } else {
            format!("  {}", choice.label())
        };
        div()
            .id(format!("context-menu-encoding-{}", choice.label()))
            .px_3()
            .py_1()
            .text_color(if selected {
                rgb(ui_theme::PRIMARY)
            } else {
                rgb(ui_theme::CONTENT_PRIMARY)
            })
            .bg(if selected {
                rgb(ui_theme::PRIMARY_SUBTLE)
            } else {
                rgb(ui_theme::WB_PANEL)
            })
            .cursor_pointer()
            .hover(|this| this.bg(rgb(ui_theme::PRIMARY_SUBTLE)))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                cx.stop_propagation();
                this.choose_diff_encoding(choice);
                cx.notify();
            }))
            .child(label)
    }

    pub(crate) fn render_virtual_diff(
        &self,
        scroll_id: &'static str,
        diff: Option<Arc<FileDiff>>,
        headers_expanded: bool,
        header_target: DiffHeaderTarget,
        empty_message: String,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // 二进制文件不渲染逐行 diff（也不显示「Binary files ... differ」原始行），
        // 直接显示信息占位卡片，含文件大小/新增删除信息。例外：Office 文档
        // （docx/xlsx/pptx）提取出的文本差异行——is_binary 保持 true（沿用
        // 全部二进制门控）但携带 lines，按普通行渲染文本化预览。
        if let Some(diff) = diff
            .as_deref()
            .filter(|diff| diff.is_binary && diff.lines.is_empty())
        {
            return binary_diff_placeholder(diff).into_any_element();
        }
        let model = diff_render_model_for(diff.as_deref(), headers_expanded);
        let row_count = model.row_count;
        let content_present = diff.is_some() && row_count > 0;
        // 以内容最宽的文本行作为列表水平宽度的测量基准，保证长行也能左右滚动。
        // 结果按 diff 身份缓存：大 diff（上限 2 万行）每帧重算是 O(总字符) 扫描。
        let width_measure_index = cached_widest_diff_row_index(
            diff.as_ref(),
            headers_expanded,
            &model,
            &self.widest_diff_row_cache,
        )
        .or_else(|| row_count.checked_sub(1));
        let handle = self.uniform_scroll_handle(scroll_id);
        let list_handle = handle.clone();
        let model_for_list = model.clone();
        let viewer = CodeViewerId::from_diff_target(header_target);
        let focus_handle = self.code_viewer_focus_handle(viewer);
        let content = div()
            .id(scroll_id)
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .p_2()
            .font_family("Consolas")
            .text_size(px(12.0))
            // 代码内容保持平整底色（WB_DIFF_SURFACE），不跟随面板悬浮感加投影/圆角，
            // 否则每行都会像卡片。但它是差异面板的**最后一行**：gpui 的
            // overflow_hidden 裁不住圆角，方角的代码底色会盖住面板底部两角，
            // 因此底部两角必须显式带上与面板一致的圆角。
            .rounded_b(px(ui_theme::RADIUS_PANEL))
            .bg(rgb(ui_theme::WB_DIFF_SURFACE))
            .when_some(focus_handle, |this, handle| this.track_focus(&handle))
            .key_context("CodeViewer")
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                this.code_viewer_key_down(viewer, event, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.code_viewer_mouse_down(viewer, event, window, cx);
                    // 保留正文文本拖选与复制，取消鼠标松开时自动选中整行的兜底行为。
                    if viewer == CodeViewerId::WorktreeDiff && this.is_remote_workspace() {
                        this.code_selection.pending_worktree_line_toggle = None;
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _window, cx| {
                this.code_viewer_mouse_move(viewer, scroll_id, DIFF_ROW_HEIGHT, event, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.code_viewer_mouse_up(viewer, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |this, _event, _window, cx| {
                    this.code_viewer_mouse_up(viewer, cx);
                }),
            )
            .child(
                uniform_list(
                    scroll_id,
                    row_count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        let diff = diff.as_deref();
                        range
                            .map(|index| {
                                this.render_diff_row(
                                    diff,
                                    model_for_list.row_at(index),
                                    headers_expanded,
                                    header_target,
                                    &empty_message,
                                    cx,
                                )
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&list_handle)
                .with_width_from_item(width_measure_index)
                .with_sizing_behavior(ListSizingBehavior::Auto)
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0)),
            )
            .into_any_element();

        scrollable_uniform_frame(
            scroll_id,
            ScrollbarMode::Both,
            content,
            handle,
            content_present,
            cx,
        )
        .into_any_element()
    }

    /// 按差异视图上下文取对应槽位的高亮结果（包含语法高亮与行内词级差异）。
    fn diff_highlights_for(&self, target: DiffHeaderTarget) -> Option<&SharedDiffHighlights> {
        let highlights = match target {
            DiffHeaderTarget::Worktree => &self.diff_syntax,
            DiffHeaderTarget::History => &self.history_diff_syntax,
            DiffHeaderTarget::Recovery => &self.recovery.preview.diff_syntax,
            DiffHeaderTarget::Stash => &self.stash_preview.diff_syntax,
            DiffHeaderTarget::Browse => &self.browse.diff_syntax,
        };
        highlights.as_deref()
    }

    fn render_diff_row(
        &self,
        diff: Option<&FileDiff>,
        row: DiffRenderRow,
        headers_expanded: bool,
        header_target: DiffHeaderTarget,
        empty_message: &str,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        // 仅工作区差异视图提供部分暂存/丢弃交互（历史/恢复/贮藏/浏览只读）；Office
        // 文档的文本化差异是提取合成的，不能按块/按行回写（部分暂存守卫在
        // 服务层同样拒绝）；开启「忽略空白」时差异行号与原字节可能不精确匹配，
        // 同样禁止按块/按行暂存与丢弃。
        let row_selectable = header_target == DiffHeaderTarget::Worktree
            && !self.is_remote_workspace()
            && !diff.is_some_and(|d| d.is_binary);
        let partial_stage_enabled = row_selectable && !self.ignore_whitespace;
        let partial_discard_enabled = partial_stage_enabled
            && diff.is_some_and(|d| d.scope == DiffScope::Unstaged && !d.untracked);
        match row {
            DiffRenderRow::HeaderToggle => {
                let summary = if headers_expanded {
                    khaslana::ui_i18n::text(messages::DIFF_METADATA_CLICK_TO_COLLAPSE)
                } else {
                    khaslana::ui_i18n::text(messages::DIFF_METADATA_CLICK_TO_EXPAND)
                };
                diff_header_toggle(summary, header_target, cx).into_any_element()
            }
            DiffRenderRow::DiffLine(index) => {
                let Some(line) = diff.and_then(|diff| diff.lines.get(index)) else {
                    return diff_line(
                        DiffLineKind::Context,
                        None,
                        None,
                        String::new(),
                        None,
                        None,
                    )
                    .into_any_element();
                };
                let viewer = CodeViewerId::from_diff_target(header_target);
                let (selection_range, extends_to_eol) =
                    self.code_selection
                        .row_selection(viewer, index, line.content.len());
                let search_ranges = if viewer == CodeViewerId::BrowseDiff {
                    self.browse_search_ranges_for_row(index)
                } else {
                    Vec::new()
                };
                // 语法高亮受当前深浅主题守卫；词级差异与主题无关（渲染时实时查表取色）。
                let highlights = self.diff_highlights_for(header_target);
                let is_dark = ui::theme::active_variant().is_dark();
                let syntax_spans = highlights
                    .and_then(|h| h.syntax.as_ref())
                    .filter(|spans| spans.dark == is_dark)
                    .and_then(|spans| spans.lines.get(index).map(Vec::as_slice));
                let word_changes = highlights
                    .and_then(|h| h.word_changes.as_ref())
                    .and_then(|lines| lines.get(index).map(Vec::as_slice));
                if line.kind == DiffLineKind::Header {
                    let is_hunk_header = line.content.starts_with("@@");
                    let code_el = SelectableCodeText::new(
                        viewer,
                        index,
                        &line.content,
                        None,
                        selection_range,
                        extends_to_eol,
                        search_ranges,
                        self.code_selection.paint_seq,
                        self.code_selection.geometries.clone(),
                    )
                    .into_any_element();
                    let row_element = diff_line_with_element(
                        line.kind.clone(),
                        None,
                        None,
                        is_hunk_header,
                        code_el,
                        None,
                    );
                    if partial_stage_enabled && is_hunk_header {
                        // hunk 分隔行右侧提供整块暂存/取消暂存按钮。
                        let is_stage = diff
                            .map(|diff| diff.scope == DiffScope::Unstaged)
                            .unwrap_or(true);
                        let label: &'static str = if is_stage {
                            khaslana::ui_i18n::text(messages::STAGE_HUNK)
                        } else {
                            khaslana::ui_i18n::text(messages::UNSTAGE_HUNK)
                        };
                        let hunk_index = line.hunk_index;
                        return div()
                            .relative()
                            .child(row_element)
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .right_1()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .when(partial_discard_enabled, |this| {
                                        this.child(diff_hunk_danger_action_button(
                                            hunk_index,
                                            khaslana::ui_i18n::text(messages::DISCARD_HUNK),
                                            move |this| {
                                                this.open_discard_hunk_confirm_dialog(hunk_index);
                                            },
                                            cx,
                                        ))
                                    })
                                    .child(diff_hunk_action_button(
                                        hunk_index,
                                        label,
                                        move |this| {
                                            this.apply_hunk_partial_stage(hunk_index);
                                        },
                                        cx,
                                    )),
                            )
                            .into_any_element();
                    }
                    return row_element.into_any_element();
                }
                let selectable = row_selectable
                    && matches!(line.kind, DiffLineKind::Added | DiffLineKind::Removed);
                let gutter_handler: Option<
                    Box<dyn Fn(&MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static>,
                > = selectable.then(|| {
                    Box::new(cx.listener(
                        move |this, event: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            this.code_selection.clear_for(CodeViewerId::WorktreeDiff);
                            let multi = event.modifiers.control || event.modifiers.platform;
                            let shift = event.modifiers.shift;
                            this.toggle_diff_line_selection(index, multi, shift);
                            cx.notify();
                        },
                    )) as Box<dyn Fn(&MouseDownEvent, &mut gpui::Window, &mut gpui::App) + 'static>
                });
                let display_kind =
                    display_diff_line_kind(line.kind.clone(), diff.is_some_and(|d| d.untracked));
                let word_bg_color = match display_kind {
                    DiffLineKind::Added => Some(rgb(ui_theme::DIFF_ADDED_WORD_BG).into()),
                    DiffLineKind::Removed => Some(rgb(ui_theme::DIFF_REMOVED_WORD_BG).into()),
                    DiffLineKind::Header | DiffLineKind::Context => None,
                };
                let code_el = SelectableCodeText::new(
                    viewer,
                    index,
                    &line.content,
                    syntax_spans,
                    selection_range,
                    extends_to_eol,
                    search_ranges,
                    self.code_selection.paint_seq,
                    self.code_selection.geometries.clone(),
                )
                .with_word_changes(word_changes, word_bg_color)
                .into_any_element();
                let row_element = diff_line_with_element(
                    display_kind,
                    line.old_lineno,
                    line.new_lineno,
                    false,
                    code_el,
                    gutter_handler,
                );
                if !selectable {
                    return row_element.into_any_element();
                }
                // +/- 行：行号区直接点选，代码区拖选文本、无拖拽单击兼顾部分暂存。
                // 高亮层必须放在 row_element 之后：GPUI 按子元素顺序绘制，
                // 放在前面会被行自身的不透明背景完全盖住，视觉上不可见。
                let selected = self.diff_line_selection.contains(&index);
                div()
                    .relative()
                    .child(row_element)
                    .when(selected, |this| {
                        this.child(
                            // 整行半透明主题色打底：复用输入选区 token（自带 alpha，跟随主题色），
                            // 叠加在 +/- 行背景色之上仍能清晰辨认选中范围。
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left_0()
                                .right_0()
                                .bg(ui_theme::rgba(ui_theme::INPUT_SELECTION)),
                        )
                        .child(
                            // 左缘 2px 主题色实线条作为第二重视觉信号。
                            div()
                                .absolute()
                                .top_0()
                                .bottom_0()
                                .left_0()
                                .w(px(2.0))
                                .bg(rgb(ui_theme::PRIMARY)),
                        )
                    })
                    .into_any_element()
            }
            DiffRenderRow::Empty => {
                let message = diff
                    .map(|diff| {
                        if diff.is_binary {
                            khaslana::ui_i18n::text(messages::ONLY_METADATA_IS_SHOWN_FOR_BINARY_FILES)
                        } else {
                            khaslana::ui_i18n::text(messages::NO_TEXT_DIFFERENCES_TO_DISPLAY)
                        }
                    })
                    .unwrap_or(empty_message);
                diff_line(
                    DiffLineKind::Context,
                    None,
                    None,
                    message.to_string(),
                    None,
                    None,
                )
                .into_any_element()
            }
        }
    }

    pub(crate) fn diff_section_header(
        &self,
        title: String,
        target: EncodingMenuTarget,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let diff = match target {
            EncodingMenuTarget::Worktree => self.diff.as_deref(),
            EncodingMenuTarget::History => self.history_diff.as_deref(),
            EncodingMenuTarget::Recovery => self.recovery.preview.diff.as_deref(),
            EncodingMenuTarget::Stash => self.stash_preview.diff.as_deref(),
            EncodingMenuTarget::Browse => self.browse.diff.as_deref(),
            // 追溯视图没有 FileDiff；该 target 不经此头部渲染
            EncodingMenuTarget::Blame => None,
        };
        let remote = self.is_remote_workspace();
        let show_options = show_diff_view_options(
            remote,
            diff.map(|diff| diff.is_binary),
            remote && diff.is_none() && self.full_file_view
                && self.last_error.as_deref().is_some_and(is_full_file_too_large_error),
        );
        let tools = div()
            .flex()
            .items_center()
            .gap_2()
            .when(show_options, |this| {
                if remote && let Some(diff) = diff {
                    return this.child(self.remote_diff_options(diff, target, cx));
                }
                this.child(self.full_file_toggle_button(target, cx))
                    .when(!remote, |this| {
                        this.child(self.ignore_whitespace_toggle_button(target, cx))
                            .child(self.encoding_button(diff, target, cx))
                    })
            })
            // 按行选择非空时的部分暂存 / 丢弃 / 复制入口（仅工作区差异视图）。
            .when(
                target == EncodingMenuTarget::Worktree
                    && !self.is_remote_workspace()
                    && !self.diff_line_selection.is_empty(),
                |this| {
                    let count = self.diff_line_selection.len();
                    let is_stage = self
                        .diff
                        .as_ref()
                        .map(|diff| diff.scope == DiffScope::Unstaged)
                        .unwrap_or(true);
                    let can_partial = !self.ignore_whitespace;
                    let can_discard = can_partial
                        && self
                            .diff
                            .as_ref()
                            .is_some_and(|diff| {
                                diff.scope == DiffScope::Unstaged
                                    && !diff.is_binary
                                    && !diff.untracked
                            });
                    let label = if is_stage {
                        khaslana::ui_i18n::format(messages::STAGE_SELECTED_LINES_COUNT, &[("count", &(count).to_string())])
                    } else {
                        khaslana::ui_i18n::format(messages::UNSTAGE_SELECTED_LINES_COUNT, &[("count", &(count).to_string())])
                    };
                    this.when(can_partial, |this| {
                        this.child(
                            diff_header_tool_button("stage-selected-diff-lines-button", label, true)
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.apply_selected_partial_stage();
                                    cx.notify();
                                })),
                        )
                    })
                    .when(can_discard, |this| {
                        let discard_label = khaslana::ui_i18n::format(
                            messages::DISCARD_SELECTED_LINES_COUNT,
                            &[("count", &(count).to_string())],
                        );
                        this.child(
                            diff_header_danger_tool_button(
                                "discard-selected-diff-lines-button",
                                discard_label,
                            )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.open_discard_selected_lines_confirm_dialog();
                                cx.notify();
                            })),
                        )
                    })
                    .child(
                        diff_header_tool_button(
                            "copy-selected-diff-lines-button",
                            khaslana::ui_i18n::text(messages::COPY_SELECTED_LINES),
                            false,
                        )
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.copy_selected_diff_lines(cx);
                            cx.notify();
                        })),
                    )
                },
            )
            // 工作区差异的「追溯」与「Wiki 解读」入口：打开该文件的追溯视图或在 Code Wiki 中反查模块/符号
            //（规格严格复用「全文/编码」工具按钮；二进制文件不提供）。
            .when(
                target == EncodingMenuTarget::Worktree
                    && !self.is_remote_workspace()
                    && self.diff.as_ref().is_some_and(|diff| !diff.is_binary),
                |this| {
                    let path = self
                        .diff
                        .as_ref()
                        .map(|diff| diff.path.clone())
                        .unwrap_or_default();
                    let wiki_path = path.clone();
                    this.child(
                        diff_header_tool_button("worktree-diff-blame-button", khaslana::ui_i18n::text(messages::ATTRIBUTION), true)
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.open_blame_file(path.clone());
                                cx.notify();
                            })),
                    )
                    .child(
                        diff_header_tool_button(
                            "worktree-diff-wiki-button",
                            khaslana::ui_i18n::text(messages::EXPLAIN_IN_WIKI),
                            false,
                        )
                        .tooltip(|_window, cx| {
                            tooltip_text(khaslana::ui_i18n::text(messages::EXPLAIN_IN_WIKI_TOOLTIP), cx)
                        })
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            // 若用户勾选了工作区差异行，优先取首行对应的新文件（或旧文件）行号直达包围符号。
                            let focus_line = this
                                .diff_line_selection
                                .iter()
                                .next()
                                .and_then(|idx| {
                                    this.diff
                                        .as_ref()
                                        .and_then(|d| d.lines.get(*idx))
                                        .and_then(|l| l.new_lineno.or(l.old_lineno))
                                })
                                .map(|n| n as u32);
                            this.open_wiki_from_file(wiki_path.clone(), focus_line);
                            cx.notify();
                        })),
                    )
                },
            );

        let tools = if target == EncodingMenuTarget::Recovery {
            self.render_recovery_diff_tools(cx)
        } else {
            tools.into_any_element()
        };

        // 工作区差异是独立悬浮面板的第一行：标题行带顶部圆角，避免方角
        // 分组底色盖住面板圆角；其他入口的差异列在面板内部，不加。
        let mut header = panel_section_header(title)
            .accent_title()
            .padding_x(ui_theme::SPACE_4);
        if target == EncodingMenuTarget::Worktree {
            header = header.top_rounded();
        }
        header.action(tools.into_any_element()).build()
    }

    fn encoding_button(
        &self,
        diff: Option<&FileDiff>,
        target: EncodingMenuTarget,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let requested = self.current_diff_encoding_choice();
        let label = diff
            .map(diff_encoding_label)
            .unwrap_or_else(|| khaslana::ui_i18n::format(messages::ENCODING_LABEL, &[("label", &(requested.label()).to_string())]));
        diff_header_tool_button(
            match target {
                EncodingMenuTarget::Worktree => "worktree-diff-encoding",
                EncodingMenuTarget::History => "history-diff-encoding",
                EncodingMenuTarget::Recovery => "recovery-diff-encoding",
                EncodingMenuTarget::Stash => "stash-diff-encoding",
                EncodingMenuTarget::Browse => "browse-encoding",
                EncodingMenuTarget::Blame => "blame-encoding",
            },
            label,
            false,
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                this.toggle_encoding_menu(target);
                cx.notify();
            }),
        )
    }
}

/// 差异区标题栏的紧凑工具按钮（全文 / 编码 / 暂存选中行 / 追溯共用）。
///
/// 尺寸规格 px 8 / py 2 / RADIUS_XS / 11px 必须与差异区标题栏高度相容，
/// 否则会撑高标题行。激活态用强调色文字，非激活态弱化；两者共用同一底色，
/// 状态差异只走文字色，切换时不引起块状明度跳变。
fn diff_header_tool_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    active: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .relative()
        .flex_none()
        .px(px(8.0))
        .py(px(2.0))
        .rounded(px(ui_theme::RADIUS_XS))
        .bg(rgb(ui_theme::STATE_HOVER))
        .text_color(rgb(if active {
            ui_theme::PRIMARY
        } else {
            ui_theme::CONTENT_SECONDARY
        }))
        .text_size(px(11.0))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(ui_theme::WB_ROW_HOVER)))
        .child(label.into())
}

/// 差异区标题栏的危险操作紧凑工具按钮（如「丢弃选中行(N)」）。
fn diff_header_danger_tool_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .relative()
        .flex_none()
        .px(px(8.0))
        .py(px(2.0))
        .rounded(px(ui_theme::RADIUS_XS))
        .bg(rgb(ui_theme::STATE_HOVER))
        .text_color(rgb(ui_theme::FEEDBACK_ERROR_TEXT))
        .text_size(px(11.0))
        .cursor_pointer()
        .hover(|this| this.bg(rgb(ui_theme::FEEDBACK_ERROR_BG)))
        .child(label.into())
}

#[cfg(test)]
#[path = "tests/diff_view.rs"]
mod tests;
