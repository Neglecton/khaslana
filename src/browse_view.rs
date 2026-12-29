#[path = "ui_resources/browse_view_messages.rs"]
mod messages;

// 分支浏览模式 UI 模块：左侧文件树浏览器 + 右侧只读内容/差异视图。
// 实现 RepositoryView 的 render_browse_view 及相关渲染与展平逻辑。

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::ui::code_selection::{
    CodeSearchMatch, CodeViewerId, SelectableCodeText, find_line_matches, path_matches_query,
};
use crate::ui::icons::{ToolbarIcon, toolbar_icon_rotated, toolbar_icon_with_size};
use crate::ui::theme::rgb;
use gpui::{
    ClickEvent, Context, IntoElement, KeyDownEvent, ListHorizontalSizingBehavior,
    ListSizingBehavior, MouseButton, MouseDownEvent, MouseMoveEvent, ScrollStrategy, Window, div,
    prelude::*, px, uniform_list,
};
use khaslana::{BrowseEntry, BrowseEntryKind, BrowseListMode};

/// 内容视图每行高度（px），与 `browse_content_line` 中的 `h(px(18.0))` 一致。
pub(crate) const BROWSE_ROW_HEIGHT: f32 = 18.0;

/// 供 `wiki_view` 构造方案 A 源码快照标题使用。
pub(crate) fn browse_wiki_snapshot_display_message() -> khaslana::ui_i18n::UiMessage {
    messages::WIKI_SNAPSHOT_DISPLAY
}

/// Focus Workbench 内容画布的模式标签，保持分支比较的全文语义明确可见。
pub(crate) fn browse_canvas_mode_label(
    is_compare: bool,
    view_mode: BrowseViewMode,
) -> &'static str {
    match view_mode {
        BrowseViewMode::Content if is_compare => khaslana::ui_i18n::text(messages::FULL_TARGET_BRANCH_CONTENT),
        BrowseViewMode::Content => khaslana::ui_i18n::text(messages::FILE_CONTENT),
        BrowseViewMode::Diff => khaslana::ui_i18n::text(messages::DIFFERENCES_FROM_CURRENT_BRANCH),
    }
}

/// 文件树层级使用统一的紧凑缩进尺度，避免页面布局散落魔法数。
pub(crate) const fn browse_tree_indent(depth: usize) -> f32 {
    ui_theme::SPACE_3 * depth as f32
}

use crate::{
    BrowseViewMode, CHANGE_ROW_HEIGHT, EncodingMenuTarget, FieldId, MainMode, RepositoryView,
    ResizeTarget, diff_encoding_label, encoding_info_label,
    ui::{
        components::{
            command_group, empty_state, floating_panel, icon_button, list_row_surface, page_header,
            panel_section_header, segmented_button, tooltip_text,
        },
        theme as ui_theme,
    },
    ui_helpers::{ScrollbarMode, placeholder_row, scrollable_uniform_frame},
};

/// 展平后的可见文件树行，用于虚拟列表渲染。
#[derive(Clone, Debug)]
pub(crate) struct VisibleBrowseRow {
    pub entry: BrowseEntry,
    pub depth: usize,
}

/// 纯函数：把已加载的目录条目 + 展开集合展平为可见行序列。
///
/// 从根目录开始递归：对每个目录条目，如果已展开且其子树已加载，则递归展开其子项。
/// depth 从 0 开始，每深入一层 +1。
pub(crate) fn flatten_browse_tree(
    entries_by_dir: &HashMap<PathBuf, Vec<BrowseEntry>>,
    expanded: &HashSet<PathBuf>,
) -> Vec<VisibleBrowseRow> {
    fn recurse(
        dir: &Path,
        depth: usize,
        entries_by_dir: &HashMap<PathBuf, Vec<BrowseEntry>>,
        expanded: &HashSet<PathBuf>,
        out: &mut Vec<VisibleBrowseRow>,
    ) {
        let key = if dir.as_os_str().is_empty() {
            PathBuf::new()
        } else {
            dir.to_path_buf()
        };
        let Some(entries) = entries_by_dir.get(&key) else {
            return;
        };
        for entry in entries {
            out.push(VisibleBrowseRow {
                entry: entry.clone(),
                depth,
            });
            // 目录已展开且子树已加载时递归
            if entry.kind == BrowseEntryKind::Directory && expanded.contains(Path::new(&entry.path))
            {
                recurse(
                    Path::new(&entry.path),
                    depth + 1,
                    entries_by_dir,
                    expanded,
                    out,
                );
            }
        }
    }
    let mut rows = Vec::new();
    recurse(Path::new(""), 0, entries_by_dir, expanded, &mut rows);
    rows
}

/// 在内容行中找出显示宽度最大的一行索引，用作 `uniform_list` 的
/// `with_width_from_item` 测量基准，确保长行也能驱动水平滚动条。
pub(crate) fn widest_browse_line_index(lines: &[String]) -> Option<usize> {
    (0..lines.len())
        .map(|index| (index, crate::display_columns(&lines[index])))
        .max_by_key(|&(_, columns)| columns)
        .map(|(index, _)| index)
}

/// 按内容身份缓存的最宽行扫描（见 `BrowseState::widest_line_cache`）。
/// 大文件打开期间每帧重算是 O(总字符)，拖动行选区等高频重绘会明显卡顿。
fn cached_widest_browse_line_index(
    content: &Option<std::sync::Arc<khaslana::BrowseFileContent>>,
    cache: &std::cell::RefCell<Option<((usize, usize), Option<usize>)>>,
) -> Option<usize> {
    let key = content.as_ref().map(|content| {
        (
            std::sync::Arc::as_ptr(content) as usize,
            content.lines.len(),
        )
    });
    let mut cache = cache.borrow_mut();
    if cache.as_ref().map(|(cached, _)| *cached) != key {
        let value = content
            .as_ref()
            .map(|content| widest_browse_line_index(&content.lines))
            .flatten();
        *cache = key.map(|key| (key, value));
    }
    cache.as_ref().and_then(|(_, value)| *value)
}

/// 纯函数：在多行代码切片中收集所有搜索命中（支持从指定行起始，供 Diff 跳过折叠头部）。
pub(crate) fn compute_browse_search_matches<'a>(
    lines: impl Iterator<Item = (usize, &'a str)>,
    query: &str,
    case_sensitive: bool,
) -> Vec<CodeSearchMatch> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (row, line) in lines {
        for range in find_line_matches(line, query, case_sensitive) {
            out.push(CodeSearchMatch { row, range });
        }
    }
    out
}

/// 纯函数：过滤分支浏览全量文件列表（按路径多词不区分大小写匹配）。
pub(crate) fn filter_browse_all_files(files: &[BrowseEntry], query: &str) -> Vec<BrowseEntry> {
    if query.trim().is_empty() {
        return Vec::new();
    }
    files
        .iter()
        .filter(|entry| path_matches_query(&entry.path, query))
        .cloned()
        .collect()
}

impl RepositoryView {
    /// 打开并聚焦分支浏览页内代码搜索栏（若当前有单行代码选区则自动预填）。
    pub(crate) fn open_browse_code_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browse.code_search.open = true;
        if let Some(selected) = self.browse_selected_single_line_text() {
            self.browse_code_search.set_value(selected);
        }
        self.refresh_browse_code_search(true);
        window.focus(&self.browse_code_search.focus, cx);
        cx.notify();
    }

    /// 切换分支浏览页内代码搜索栏开关。
    pub(crate) fn toggle_browse_code_search(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.browse.code_search.open {
            self.close_browse_code_search();
            let viewer = match self.browse.view_mode {
                BrowseViewMode::Content => CodeViewerId::BrowseContent,
                BrowseViewMode::Diff => CodeViewerId::BrowseDiff,
            };
            if let Some(handle) = self.code_viewer_focus_handle(viewer) {
                window.focus(&handle, cx);
            }
            cx.notify();
        } else {
            self.open_browse_code_search(window, cx);
        }
    }

    /// 关闭页内搜索栏并清理命中高亮。
    pub(crate) fn close_browse_code_search(&mut self) {
        self.browse.code_search.open = false;
        self.browse.code_search.matches.clear();
        self.browse.code_search.current = 0;
    }

    /// 切换页内搜索的大小写敏感选项并立即重算命中。
    pub(crate) fn toggle_browse_code_search_case(&mut self) {
        self.browse.code_search.case_sensitive = !self.browse.code_search.case_sensitive;
        self.refresh_browse_code_search(true);
    }

    /// 左侧文件搜索框内容变化时，在 Tree 模式下按需触发后台全分支文件列表加载。
    pub(crate) fn on_browse_file_search_changed(&mut self) {
        if self.browse.list_mode == BrowseListMode::Tree
            && !self.browse_file_search.value.trim().is_empty()
        {
            self.load_browse_all_files();
        }
    }

    /// 重新计算当前浏览文件/差异的所有搜索命中；`jump_to_match` 为真时自动滚动到命中处。
    pub(crate) fn refresh_browse_code_search(&mut self, jump_to_match: bool) {
        if !self.browse.code_search.open {
            self.browse.code_search.matches.clear();
            self.browse.code_search.current = 0;
            return;
        }
        let query = self.browse_code_search.value.clone();
        let case_sensitive = self.browse.code_search.case_sensitive;
        let matches = match self.browse.view_mode {
            BrowseViewMode::Content => self
                .browse
                .content
                .as_deref()
                .filter(|c| !(c.is_binary && c.lines.is_empty()))
                .map(|c| {
                    compute_browse_search_matches(
                        c.lines.iter().enumerate().map(|(i, l)| (i, l.as_str())),
                        &query,
                        case_sensitive,
                    )
                })
                .unwrap_or_default(),
            BrowseViewMode::Diff => self
                .browse
                .diff
                .as_deref()
                .filter(|d| !(d.is_binary && d.lines.is_empty()))
                .map(|d| {
                    let model =
                        crate::diff_render_model_for(Some(d), self.browse.diff_headers_expanded);
                    let first = if self.browse.diff_headers_expanded {
                        0
                    } else {
                        model.header_count
                    };
                    compute_browse_search_matches(
                        d.lines
                            .iter()
                            .enumerate()
                            .skip(first)
                            .map(|(i, l)| (i, l.content.as_str())),
                        &query,
                        case_sensitive,
                    )
                })
                .unwrap_or_default(),
        };
        self.browse.code_search.matches = matches;
        if self.browse.code_search.matches.is_empty() {
            self.browse.code_search.current = 0;
        } else if jump_to_match {
            self.browse.code_search.current = 0;
            self.scroll_to_browse_search_match();
        } else if self.browse.code_search.current >= self.browse.code_search.matches.len() {
            self.browse.code_search.current = 0;
        }
    }

    /// 跳转到下一个/上一个搜索命中（循环回绕）。
    pub(crate) fn navigate_browse_code_search(&mut self, forward: bool) {
        let len = self.browse.code_search.matches.len();
        if len == 0 {
            return;
        }
        self.browse.code_search.current = if forward {
            (self.browse.code_search.current + 1) % len
        } else {
            (self.browse.code_search.current + len - 1) % len
        };
        self.scroll_to_browse_search_match();
    }

    /// 将当前浏览内容/差异的虚拟列表滚动到活动搜索命中行居中位置。
    fn scroll_to_browse_search_match(&self) {
        let Some(hit) = self
            .browse
            .code_search
            .matches
            .get(self.browse.code_search.current)
        else {
            return;
        };
        match self.browse.view_mode {
            BrowseViewMode::Content => {
                self.uniform_scroll_handle("browse-content-scroll")
                    .scroll_to_item(hit.row, ScrollStrategy::Center);
            }
            BrowseViewMode::Diff => {
                let model = crate::diff_render_model_for(
                    self.browse.diff.as_deref(),
                    self.browse.diff_headers_expanded,
                );
                let visual_row = if model.header_count > 0 {
                    if self.browse.diff_headers_expanded {
                        hit.row + 1
                    } else {
                        1 + hit.row.saturating_sub(model.header_count)
                    }
                } else {
                    hit.row
                };
                self.uniform_scroll_handle("browse-diff-scroll")
                    .scroll_to_item(visual_row, ScrollStrategy::Center);
            }
        }
    }

    /// 二分查找某数据行的全部搜索命中区间及是否为当前聚焦命中（O(log N)）。
    pub(crate) fn browse_search_ranges_for_row(&self, row: usize) -> Vec<(Range<usize>, bool)> {
        if !self.browse.code_search.open || self.browse.code_search.matches.is_empty() {
            return Vec::new();
        }
        let matches = &self.browse.code_search.matches;
        let start = matches.partition_point(|m| m.row < row);
        let current = self.browse.code_search.current;
        let mut out = Vec::new();
        for (offset, m) in matches[start..].iter().enumerate() {
            if m.row != row {
                break;
            }
            out.push((m.range.clone(), start + offset == current));
        }
        out
    }

    pub(crate) fn render_browse_view(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        floating_panel()
            .flex()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .child(match self.browse.list_mode {
                BrowseListMode::Tree => self.render_browse_file_tree(window, cx).into_any_element(),
                BrowseListMode::Compare => {
                    self.render_browse_compare_files(window, cx).into_any_element()
                }
            })
            .child(self.render_column_splitter(ResizeTarget::BrowseFiles, cx))
            .child(self.render_browse_content_area(window, cx))
    }

    /// 渲染左侧文件树浏览器（含全分支文件名/路径搜索）。
    fn render_browse_file_tree(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let target_display = self
            .browse
            .target
            .as_ref()
            .map(|target| target.display_name.clone())
            .unwrap_or_else(|| khaslana::ui_i18n::text(messages::LOADING).to_string());
        let short_oid = self
            .browse
            .target
            .as_ref()
            .map(|target| {
                target
                    .commit_oid
                    .get(..7)
                    .unwrap_or(&target.commit_oid)
                    .to_string()
            })
            .unwrap_or_default();

        let file_query = self.browse_file_search.value.trim().to_string();
        let searching_files = !file_query.is_empty();
        let target_oid = self.browse.target.as_ref().map(|t| t.commit_oid.as_str());
        let search_results: Arc<Vec<BrowseEntry>> = if searching_files {
            let matching = self
                .browse
                .all_files
                .as_ref()
                .filter(|(oid, _)| target_oid == Some(oid.as_str()))
                .map(|(_, files)| filter_browse_all_files(files, &file_query))
                .unwrap_or_default();
            Arc::new(matching)
        } else {
            Arc::new(Vec::new())
        };

        // 同一帧的行数和可见项必须共享快照，避免处理器在滚动期间重建整棵树。
        let rows = if searching_files {
            Arc::new(Vec::new())
        } else {
            Arc::new(flatten_browse_tree(
                &self.browse.entries_by_dir,
                &self.browse.expanded,
            ))
        };
        let row_count = if searching_files {
            search_results.len().max(1)
        } else {
            rows.len().max(1)
        };
        let has_target = self.browse.target.is_some();
        let content_present = if searching_files {
            !search_results.is_empty()
        } else {
            !rows.is_empty()
        };
        let handle = self.uniform_scroll_handle("browse-tree-scroll");
        let list_handle = handle.clone();
        let rows_snapshot = Arc::clone(&rows);
        let search_snapshot = Arc::clone(&search_results);

        let content = div()
            .id("browse-tree-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .px(px(ui_theme::SPACE_2))
            .pb(px(ui_theme::SPACE_2))
            .bg(rgb(ui_theme::SURFACE_BASE))
            .child(
                uniform_list(
                    "browse-tree-list",
                    row_count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        if searching_files {
                            return range
                                .map(|index| {
                                    if search_snapshot.is_empty() {
                                        let detail = if !has_target {
                                            khaslana::ui_i18n::text(messages::RESOLVING_REFERENCE)
                                        } else if this.browse.loading_all_files
                                            || this.browse.all_files.is_none()
                                        {
                                            khaslana::ui_i18n::text(messages::SEARCHING_FILES)
                                        } else {
                                            khaslana::ui_i18n::text(messages::NO_MATCHING_FILES)
                                        };
                                        return empty_state(
                                            khaslana::ui_i18n::text(messages::FILE_TREE),
                                            detail,
                                        )
                                        .into_any_element();
                                    }
                                    search_snapshot
                                        .get(index)
                                        .cloned()
                                        .map(|entry| {
                                            this.browse_search_file_row(entry, cx).into_any_element()
                                        })
                                        .unwrap_or_else(|| placeholder_row("").into_any_element())
                                })
                                .collect::<Vec<_>>();
                        }
                        range
                            .map(|index| {
                                if rows_snapshot.is_empty() {
                                    return empty_state(
                                        khaslana::ui_i18n::text(messages::FILE_TREE),
                                        if !has_target {
                                            khaslana::ui_i18n::text(messages::RESOLVING_REFERENCE)
                                        } else if this.browse.loading_tree {
                                            khaslana::ui_i18n::text(messages::LOADING_FILE_TREE)
                                        } else {
                                            khaslana::ui_i18n::text(messages::THE_REPOSITORY_IS_EMPTY)
                                        },
                                    )
                                    .into_any_element();
                                }
                                rows_snapshot
                                    .get(index)
                                    .cloned()
                                    .map(|row| this.browse_tree_row(row, cx).into_any_element())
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

        let section_title = if searching_files {
            khaslana::ui_i18n::format(
                messages::MATCHING_FILES_COUNT,
                &[("count", &search_results.len().to_string())],
            )
        } else {
            khaslana::ui_i18n::text(messages::FILE_TREE).to_string()
        };

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(self.browse_tree_width))
            .min_w(px(self.browse_tree_width))
            .min_h(px(0.0))
            .h_full()
            // 右侧分隔线由紧随的列分割条（BrowseFiles）统一绘制，
            // 面板不自画右边框，避免出现两条平行框线。
            .bg(rgb(ui_theme::SURFACE_BASE))
            .child(page_header(khaslana::ui_i18n::text(messages::BROWSE_BRANCH), Some(khaslana::ui_i18n::text(messages::READ_ONLY_FILE_TREE_OF_THE_TARGET_REFERENCE))))
            // 目标引用与退出操作保持在平面命令行，不额外堆叠卡片。
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(ui_theme::SPACE_2))
                    .px(px(ui_theme::SPACE_4))
                    .py(px(ui_theme::SPACE_2))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(ui_theme::SPACE_1))
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_size(px(ui_theme::TYPE_BODY))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                                    .truncate()
                                    .child(target_display),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(ui_theme::TYPE_META))
                                    .font_family("Consolas")
                                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                                    .child(short_oid),
                            ),
                    )
                    .child(command_group().child(self.button(
                        khaslana::ui_i18n::text(messages::CLOSE),
                        !self.busy,
                        |this, _, _| this.close_browse(),
                        cx,
                    ))),
            )
            .child(
                panel_section_header(section_title)
                    .padding_x(ui_theme::SPACE_4)
                    .build(),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(ui_theme::SPACE_1))
                    .px(px(ui_theme::SPACE_3))
                    .py(px(ui_theme::SPACE_2))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.input(FieldId::BrowseFileSearch, true, window, cx)),
                    )
                    .when(searching_files, |this| {
                        this.child(
                            icon_button(
                                "browse-tree-file-search-clear".into(),
                                ToolbarIcon::Close,
                                khaslana::ui_i18n::text(messages::CLEAR_FILE_SEARCH),
                                true,
                            )
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.browse_file_search.clear();
                                cx.notify();
                            })),
                        )
                    }),
            )
            .child(scrollable_uniform_frame(
                "browse-tree-scroll",
                ScrollbarMode::Vertical,
                content,
                handle,
                content_present,
                cx,
            ))
    }

    /// 渲染全分支文件搜索命中的平铺行（文件名 + 弱化相对父目录）。
    fn browse_search_file_row(
        &self,
        entry: BrowseEntry,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_selected = self
            .browse
            .selected_file
            .as_deref()
            .is_some_and(|selected| selected == Path::new(&entry.path));
        let is_submodule = entry.kind == BrowseEntryKind::Submodule;
        let path_for_click = PathBuf::from(&entry.path);
        let tooltip_path = entry.path.clone();
        let parent_dir = entry
            .path
            .rsplit_once('/')
            .map(|(dir, _)| dir.to_string())
            .unwrap_or_default();
        let icon = if is_submodule { "📦" } else { "📄" };
        let name_color = if is_submodule {
            ui_theme::CONTENT_TERTIARY
        } else {
            ui_theme::CONTENT_PRIMARY
        };

        list_row_surface(format!("browse-search-row-{}", entry.path), is_selected)
            .flex()
            .flex_none()
            .w_full()
            .min_w(px(0.0))
            .items_center()
            .gap(px(ui_theme::SPACE_1))
            .h(px(CHANGE_ROW_HEIGHT))
            .px(px(ui_theme::SPACE_2))
            .cursor_pointer()
            .overflow_hidden()
            .tooltip(move |_window, cx| tooltip_text(tooltip_path.clone(), cx))
            .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                this.select_browse_file(path_for_click.clone());
                cx.notify();
            }))
            .child(
                div()
                    .flex_none()
                    .w(px(18.0))
                    .text_size(px(13.0))
                    .child(icon),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(px(12.0))
                    .text_color(rgb(name_color))
                    .whitespace_nowrap()
                    .child(entry.name),
            )
            .when(!parent_dir.is_empty(), |this| {
                this.child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(px(ui_theme::TYPE_META))
                        .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(parent_dir),
                )
            })
    }

    /// 渲染文件树的一行。
    fn browse_tree_row(&self, row: VisibleBrowseRow, cx: &mut Context<Self>) -> impl IntoElement {
        let entry = row.entry;
        let depth = row.depth;
        let indent = px(browse_tree_indent(depth));
        let is_dir = entry.kind == BrowseEntryKind::Directory;
        let is_expanded = self.browse.expanded.contains(Path::new(&entry.path));
        let is_selected = self
            .browse
            .selected_file
            .as_deref()
            .map(|selected| selected == Path::new(&entry.path))
            .unwrap_or(false);
        let is_submodule = entry.kind == BrowseEntryKind::Submodule;

        // 目录可点击展开/折叠；文件可点击选中
        let path_for_click = PathBuf::from(&entry.path);

        let caret = if is_dir {
            if is_expanded { "▼" } else { "▶" }
        } else {
            ""
        };

        let icon = match entry.kind {
            BrowseEntryKind::Directory => {
                if is_expanded {
                    "📂"
                } else {
                    "📁"
                }
            }
            BrowseEntryKind::File => "📄",
            BrowseEntryKind::Submodule => "📦",
        };

        let name_color = if is_submodule {
            ui_theme::CONTENT_TERTIARY
        } else {
            ui_theme::CONTENT_PRIMARY
        };

        list_row_surface(format!("browse-row-{}", entry.path), is_selected)
            .flex()
            .flex_none()
            .w_full()
            .min_w(px(0.0))
            .items_center()
            .gap(px(ui_theme::SPACE_1))
            .h(px(CHANGE_ROW_HEIGHT))
            .pl(indent)
            .pr(px(ui_theme::SPACE_2))
            .cursor_pointer()
            .overflow_hidden()
            .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                if is_dir {
                    this.toggle_browse_dir(path_for_click.clone());
                } else {
                    this.select_browse_file(path_for_click.clone());
                }
                cx.notify();
            }))
            .child(
                div()
                    .flex_none()
                    .w(px(14.0))
                    .text_size(px(ui_theme::TYPE_META))
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .child(caret),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(18.0))
                    .text_size(px(13.0))
                    .child(icon),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(12.0))
                    .text_color(rgb(name_color))
                    // uniform_list 行禁 truncate（MinContent 测量坍缩后省略号
                    // 固化到绘制），硬裁剪替代。
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(entry.name),
            )
    }

    /// 渲染右侧内容区域（内容/差异切换 + 页内搜索栏 + 视图）。
    fn render_browse_content_area(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let show_ai_review = self.browse.list_mode == BrowseListMode::Compare;
        // AI 评审展开时占满右侧区域（替换内容/差异视图），收起时回底部
        // 单行条；生成中也可收起（进度显示在底部条）。
        let ai_review_full = show_ai_review && self.ai_review_expanded;
        div()
            .flex()
            .flex_col()
            .flex_1()
            .relative()
            .min_w(px(0.0))
            .h_full()
            .bg(rgb(ui_theme::SURFACE_CANVAS))
            .child(self.render_browse_content_header(cx))
            .when(!ai_review_full && self.browse.code_search.open, |this| {
                this.child(self.render_browse_code_search_bar(window, cx))
            })
            .child(if ai_review_full {
                self.render_ai_review_panel(cx).into_any_element()
            } else {
                match self.browse.view_mode {
                    BrowseViewMode::Content => {
                        self.render_browse_content_view(cx).into_any_element()
                    }
                    BrowseViewMode::Diff => self.render_browse_diff_view(cx).into_any_element(),
                }
            })
            .when(show_ai_review && !ai_review_full, |this| {
                this.child(self.render_ai_review_panel(cx))
            })
            // 评审历史弹窗（覆盖层）
            .when(self.ai_review_history.is_some(), |this| {
                this.child(self.render_ai_review_history(cx))
            })
            // 编码选择下拉菜单
            .child(self.render_encoding_dropdown(EncodingMenuTarget::Browse, cx))
    }

    /// 右侧顶部栏：模式切换 + 搜索按钮 + 编码按钮。
    fn render_browse_content_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selected_file_path = self
            .browse
            .selected_file
            .as_ref()
            .map(|path| path.to_string_lossy().to_string());
        let selected_path = selected_file_path
            .clone()
            .unwrap_or_else(|| khaslana::ui_i18n::text(messages::NO_FILE_SELECTED).to_string());

        let mode_label = browse_canvas_mode_label(
            self.browse.list_mode == BrowseListMode::Compare,
            self.browse.view_mode,
        );

        let description = selected_file_path.is_none().then(|| {
            khaslana::ui_i18n::text(messages::READ_ONLY_CONTENT_OR_DIFFERENCES_FOR_THE_SELECTED_FILE)
        });
        let path_label = format!("{mode_label}: {selected_path}");
        page_header(khaslana::ui_i18n::text(messages::CONTENT_CANVAS), description)
            .flex_wrap()
            .gap(px(ui_theme::SPACE_2))
            .py(px(ui_theme::SPACE_1))
            .child(
                div()
                    .id("browse-content-path")
                    .flex_grow(1.0)
                    .min_w(px(0.0))
                    .max_w_full()
                    .text_size(px(ui_theme::TYPE_BODY))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .truncate()
                    .child(path_label.clone())
                    .tooltip(move |_, cx| tooltip_text(path_label.clone(), cx)),
            )
            .child(
                command_group()
                    .max_w_full()
                    .flex_wrap()
                    // 方案 A：从 Code Wiki 跳入源码快照时常驻「返回 Wiki」入口。
                    .when(self.browse.return_mode == Some(MainMode::Wiki), |this| {
                        this.child(self.button(
                            khaslana::ui_i18n::text(messages::RETURN_TO_WIKI),
                            true,
                            |this, _, _| this.return_from_browse_to_wiki(),
                            cx,
                        ))
                    })
                    // 代码 → Wiki 反查入口：携带当前光标行号（若有）直达对应符号或所属模块解读。
                    .when_some(selected_file_path, |this, path_str| {
                        this.child(self.button(
                            khaslana::ui_i18n::text(messages::EXPLAIN_IN_WIKI),
                            true,
                            move |this, _, _| {
                                let focus_line = (this.code_selection.active_viewer
                                    == Some(CodeViewerId::BrowseContent))
                                .then_some(this.code_selection.cursor)
                                .flatten()
                                .map(|pos| (pos.row + 1) as u32);
                                this.open_wiki_from_browse(path_str.clone(), focus_line);
                            },
                            cx,
                        ))
                    })
                    // 内容/差异切换
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(ui_theme::SPACE_1))
                            .child(self.browse_mode_segment(BrowseViewMode::Content, khaslana::ui_i18n::text(messages::CONTENT), cx))
                            .child(self.browse_mode_segment(BrowseViewMode::Diff, khaslana::ui_i18n::text(messages::DIFF), cx)),
                    )
                    // 页内代码搜索按钮（Ctrl+F）
                    .child(self.browse_code_search_toggle_button(cx))
                    // 编码按钮：两种模式都显示
                    .child(self.browse_encoding_button(cx)),
            )
    }

    /// 页内搜索开关按钮（位于内容画布工具栏）。
    fn browse_code_search_toggle_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.browse.code_search.open;
        let icon_color = if active {
            ui_theme::PRIMARY
        } else {
            ui_theme::CONTENT_SECONDARY
        };
        div()
            .id("browse-code-search-toggle")
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.0))
            .px(px(ui_theme::SPACE_2))
            .py(px(ui_theme::SPACE_1))
            .rounded(px(ui_theme::RADIUS_XS))
            .border_1()
            .border_color(rgb(if active {
                ui_theme::PRIMARY
            } else {
                ui_theme::BORDER_MUTED
            }))
            .bg(rgb(if active {
                ui_theme::PRIMARY_SUBTLE
            } else {
                ui_theme::SURFACE_BASE
            }))
            .text_color(rgb(icon_color))
            .text_size(px(ui_theme::TYPE_META))
            .cursor_pointer()
            .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
            .tooltip(|_window, cx| {
                tooltip_text(khaslana::ui_i18n::text(messages::SEARCH_IN_FILE_TOOLTIP), cx)
            })
            .on_click(cx.listener(|this, _event, window, cx| {
                this.toggle_browse_code_search(window, cx);
            }))
            .child(toolbar_icon_with_size(ToolbarIcon::Search, icon_color, 13.0, 14.0))
            .child(khaslana::ui_i18n::text(messages::SEARCH))
    }

    /// 页内代码/差异搜索条（支持 Enter/Shift+Enter、F3/Shift+F3、大小写切换与 Esc 关闭）。
    fn render_browse_code_search_bar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let query_empty = self.browse_code_search.value.is_empty();
        let total = self.browse.code_search.matches.len();
        let has_matches = total > 0;
        let case_sensitive = self.browse.code_search.case_sensitive;
        let counter_text = if query_empty {
            String::new()
        } else if has_matches {
            khaslana::ui_i18n::format(
                messages::MATCH_COUNTER,
                &[
                    ("current", &(self.browse.code_search.current + 1).to_string()),
                    ("total", &total.to_string()),
                ],
            )
        } else {
            khaslana::ui_i18n::text(messages::NO_MATCHES).to_string()
        };
        let nav_icon_color = if has_matches {
            ui_theme::CONTENT_PRIMARY
        } else {
            ui_theme::CONTENT_TERTIARY
        };

        div()
            .id("browse-code-search-bar")
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(ui_theme::SPACE_2))
            .px(px(ui_theme::SPACE_3))
            .py(px(ui_theme::SPACE_2))
            .border_b_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::SURFACE_RAISED))
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = event.keystroke.key.as_str();
                let control =
                    event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
                let alt = event.keystroke.modifiers.alt;
                let shift = event.keystroke.modifiers.shift;
                if key == "escape" && !control && !alt {
                    this.close_browse_code_search();
                    let viewer = match this.browse.view_mode {
                        BrowseViewMode::Content => CodeViewerId::BrowseContent,
                        BrowseViewMode::Diff => CodeViewerId::BrowseDiff,
                    };
                    if let Some(handle) = this.code_viewer_focus_handle(viewer) {
                        window.focus(&handle, cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if key == "enter"
                    && shift
                    && !control
                    && !alt
                    && !this.kit_field_has_ime_composition(FieldId::BrowseCodeSearch, window, cx)
                {
                    this.navigate_browse_code_search(false);
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if key == "f3" && !control && !alt {
                    this.navigate_browse_code_search(!shift);
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(140.0))
                    .max_w(px(340.0))
                    .child(self.input(FieldId::BrowseCodeSearch, true, window, cx)),
            )
            .when(!counter_text.is_empty(), |this| {
                this.child(
                    div()
                        .flex_none()
                        .min_w(px(48.0))
                        .text_size(px(ui_theme::TYPE_META))
                        .font_family("Consolas")
                        .text_color(rgb(if has_matches {
                            ui_theme::CONTENT_SECONDARY
                        } else {
                            ui_theme::DESTRUCTIVE
                        }))
                        .child(counter_text),
                )
            })
            .child(
                div()
                    .id("browse-code-search-case")
                    .flex_none()
                    .h(px(26.0))
                    .px(px(7.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(ui_theme::RADIUS_XS))
                    .border_1()
                    .border_color(rgb(if case_sensitive {
                        ui_theme::PRIMARY
                    } else {
                        ui_theme::BORDER_MUTED
                    }))
                    .bg(rgb(if case_sensitive {
                        ui_theme::PRIMARY_SUBTLE
                    } else {
                        ui_theme::SURFACE_BASE
                    }))
                    .text_size(px(ui_theme::TYPE_META))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgb(if case_sensitive {
                        ui_theme::PRIMARY
                    } else {
                        ui_theme::CONTENT_SECONDARY
                    }))
                    .cursor_pointer()
                    .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
                    .tooltip(|_window, cx| {
                        tooltip_text(khaslana::ui_i18n::text(messages::CASE_SENSITIVE), cx)
                    })
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.toggle_browse_code_search_case();
                        cx.notify();
                    }))
                    .child("Aa"),
            )
            .child(
                div()
                    .id("browse-code-search-prev")
                    .flex_none()
                    .size(px(26.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(ui_theme::RADIUS_XS))
                    .when(has_matches, |this| {
                        this.cursor_pointer()
                            .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
                    })
                    .tooltip(|_window, cx| {
                        tooltip_text(khaslana::ui_i18n::text(messages::PREVIOUS_MATCH), cx)
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if has_matches {
                            this.navigate_browse_code_search(false);
                            cx.notify();
                        }
                    }))
                    .child(toolbar_icon_with_size(
                        ToolbarIcon::ArrowUp,
                        nav_icon_color,
                        14.0,
                        16.0,
                    )),
            )
            .child(
                div()
                    .id("browse-code-search-next")
                    .flex_none()
                    .size(px(26.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(ui_theme::RADIUS_XS))
                    .when(has_matches, |this| {
                        this.cursor_pointer()
                            .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
                    })
                    .tooltip(|_window, cx| {
                        tooltip_text(khaslana::ui_i18n::text(messages::NEXT_MATCH), cx)
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        if has_matches {
                            this.navigate_browse_code_search(true);
                            cx.notify();
                        }
                    }))
                    .child(toolbar_icon_rotated(
                        ToolbarIcon::ArrowUp,
                        nav_icon_color,
                        180.0,
                    )),
            )
            .child(
                icon_button(
                    "browse-code-search-close".into(),
                    ToolbarIcon::Close,
                    khaslana::ui_i18n::text(messages::CLOSE_SEARCH),
                    true,
                )
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.close_browse_code_search();
                    let viewer = match this.browse.view_mode {
                        BrowseViewMode::Content => CodeViewerId::BrowseContent,
                        BrowseViewMode::Diff => CodeViewerId::BrowseDiff,
                    };
                    if let Some(handle) = this.code_viewer_focus_handle(viewer) {
                        window.focus(&handle, cx);
                    }
                    cx.notify();
                })),
            )
    }

    /// 模式切换的分段按钮。
    fn browse_mode_segment(
        &self,
        mode: BrowseViewMode,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.browse.view_mode == mode;
        segmented_button(format!("browse-mode-{mode:?}"), selected, !self.busy)
            .child(label.to_string())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                    this.set_browse_view_mode(mode);
                    cx.notify();
                }),
            )
    }

    /// 浏览模式的编码按钮：内容模式取 BrowseFileContent.encoding，差异模式取 FileDiff.encoding。
    /// 点击后弹出编码选择下拉菜单（复用 EncodingMenuTarget::Browse），选择后重新加载当前文件。
    fn browse_encoding_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let label = self.browse_encoding_label();
        div()
            .id("browse-encoding")
            .relative()
            .flex_none()
            .px(px(ui_theme::SPACE_2))
            .py(px(ui_theme::SPACE_1))
            .rounded(px(ui_theme::RADIUS_XS))
            .border_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::SURFACE_BASE))
            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
            .text_size(px(ui_theme::TYPE_META))
            .cursor_pointer()
            .hover(|this| this.bg(rgb(ui_theme::STATE_HOVER)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                    cx.stop_propagation();
                    this.toggle_encoding_menu(EncodingMenuTarget::Browse);
                    cx.notify();
                }),
            )
            .child(label)
    }

    /// 根据当前模式生成编码标签文本。
    fn browse_encoding_label(&self) -> String {
        match self.browse.view_mode {
            BrowseViewMode::Content => {
                if let Some(content) = self.browse.content.as_ref() {
                    encoding_info_label(&content.encoding)
                } else {
                    khaslana::ui_i18n::format(messages::ENCODING_LABEL, &[("label", &(self.current_diff_encoding_choice().label()).to_string())])
                }
            }
            BrowseViewMode::Diff => {
                if let Some(diff) = self.browse.diff.as_ref() {
                    diff_encoding_label(diff)
                } else {
                    khaslana::ui_i18n::format(messages::ENCODING_LABEL, &[("label", &(self.current_diff_encoding_choice().label()).to_string())])
                }
            }
        }
    }

    /// 只读内容视图：虚拟列表渲染文件行。
    fn render_browse_content_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self.browse.content.clone();
        let loading = self.browse.loading_content;

        let row_count = if let Some(content) = content.as_ref() {
            // Office 文档提取的文本行按普通内容渲染（is_binary 仅用于语义门控）
            if content.is_binary && content.lines.is_empty() {
                1
            } else {
                content.lines.len().max(1)
            }
        } else {
            1
        };
        let content_present = content.is_some();
        let handle = self.uniform_scroll_handle("browse-content-scroll");
        let list_handle = handle.clone();
        let focus_handle = self.code_viewer_focus_handle(CodeViewerId::BrowseContent);

        let inner_content = div()
            .id("browse-content-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .p(px(ui_theme::SPACE_3))
            .font_family("Consolas")
            .text_size(px(ui_theme::TYPE_BODY))
            .bg(rgb(ui_theme::SURFACE_BASE))
            .when_some(focus_handle, |this, handle| this.track_focus(&handle))
            .key_context("CodeViewer")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.code_viewer_key_down(CodeViewerId::BrowseContent, event, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.code_viewer_mouse_down(CodeViewerId::BrowseContent, event, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                this.code_viewer_mouse_move(
                    CodeViewerId::BrowseContent,
                    "browse-content-scroll",
                    BROWSE_ROW_HEIGHT,
                    event,
                    cx,
                );
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.code_viewer_mouse_up(CodeViewerId::BrowseContent, cx);
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.code_viewer_mouse_up(CodeViewerId::BrowseContent, cx);
                }),
            )
            .child(
                uniform_list(
                    "browse-content-list",
                    row_count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, _cx| {
                        let content = this.browse.content.clone();
                        range
                            .map(|index| {
                                let Some(content) = content.as_ref() else {
                                    let detail = if this.browse.loading_content {
                                        khaslana::ui_i18n::text(messages::LOADING_FILE_CONTENT)
                                    } else if this
                                        .browse
                                        .selected_compare_file
                                        .as_ref()
                                        .is_some_and(|file| {
                                            file.status == khaslana::ChangeState::Deleted
                                        })
                                    {
                                        khaslana::ui_i18n::text(messages::THIS_FILE_DOES_NOT_EXIST_IN_THE_TARGET_BRANCH_SWITCH)
                                    } else {
                                        khaslana::ui_i18n::text(messages::SELECT_A_FILE_TO_VIEW_ITS_CONTENT)
                                    };
                                    return empty_state(khaslana::ui_i18n::text(messages::CONTENT_CANVAS), detail).into_any_element();
                                };
                                if content.is_binary && content.lines.is_empty() {
                                    return empty_state(
                                        khaslana::ui_i18n::text(messages::CANNOT_PREVIEW_BINARY_FILES),
                                        khaslana::ui_i18n::text(messages::SWITCH_TO_THE_DIFF_VIEW_TO_SEE_FILE_CHANGE_INFORMATION),
                                    )
                                    .into_any_element();
                                }
                                let line = content.lines.get(index).cloned().unwrap_or_default();
                                this.browse_content_line(index, line).into_any_element()
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&list_handle)
                .with_width_from_item(cached_widest_browse_line_index(
                    &content,
                    &self.browse.widest_line_cache,
                ))
                .with_sizing_behavior(ListSizingBehavior::Auto)
                .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
                .flex_1()
                .min_w(px(0.0))
                .min_h(px(0.0)),
            )
            .into_any_element();

        let _ = loading;
        scrollable_uniform_frame(
            "browse-content-scroll",
            ScrollbarMode::Both,
            inner_content,
            handle,
            content_present,
            cx,
        )
    }

    /// 渲染一行只读文件内容（带行号 + 语法高亮 + 搜索高亮 + Wiki 跳转目标行高亮 + 字符级光标选区）。
    fn browse_content_line(&self, index: usize, text: String) -> impl IntoElement {
        let (selection_range, extends_to_eol) = self.code_selection.row_selection(
            CodeViewerId::BrowseContent,
            index,
            text.len(),
        );
        let search_ranges = self.browse_search_ranges_for_row(index);
        let line_no = index + 1;
        let wiki_highlighted = self
            .browse
            .highlight_lines
            .as_ref()
            .is_some_and(|range| range.contains(&line_no));
        div()
            .flex()
            .flex_none()
            .w_full()
            .min_w(px(0.0))
            .items_start()
            .gap_2()
            .h(px(BROWSE_ROW_HEIGHT))
            .cursor_text()
            .when(wiki_highlighted, |this| {
                this.bg(rgb(ui_theme::PRIMARY_SUBTLE))
                    .border_l_2()
                    .border_color(rgb(ui_theme::PRIMARY))
            })
            .child(
                div()
                    .flex_none()
                    .w(px(40.0))
                    .cursor_default()
                    .text_size(px(ui_theme::TYPE_META))
                    .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                    .text_align(gpui::TextAlign::Right)
                    .child((index + 1).to_string()),
            )
            .child(
                div()
                    .flex_none()
                    .h(px(BROWSE_ROW_HEIGHT))
                    .line_height(px(BROWSE_ROW_HEIGHT))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .cursor_text()
                    .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                    .child(SelectableCodeText::new(
                        CodeViewerId::BrowseContent,
                        index,
                        &text,
                        crate::ui_helpers::syntax_spans_for_line(
                            &self.browse.content_syntax,
                            index,
                        ),
                        selection_range,
                        extends_to_eol,
                        search_ranges,
                        self.code_selection.paint_seq,
                        self.code_selection.geometries.clone(),
                    )),
            )
    }

    /// 差异视图：复用现有 diff 渲染。
    fn render_browse_diff_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let empty_message = if self.browse.loading_diff {
            khaslana::ui_i18n::text(messages::LOADING_FILE_DIFFERENCES)
        } else {
            khaslana::ui_i18n::text(messages::SELECT_A_FILE_TO_COMPARE_WITH_THE_CURRENT_BRANCH)
        };

        self.render_virtual_diff(
            "browse-diff-scroll",
            self.browse.diff.clone(),
            self.browse.diff_headers_expanded,
            crate::DiffHeaderTarget::Browse,
            empty_message.to_string(),
            cx,
        )
    }
}

#[cfg(test)]
#[path = "tests/browse_view.rs"]
mod tests;
