#[path = "ui_resources/browse_compare_view_messages.rs"]
mod messages;

// 分支比较模式左侧差异文件列表 UI。
//
// 这里把 Git 服务层返回的差异文件扁平列表构造成目录嵌套文件树并渲染；
// 右侧内容/差异视图继续复用 browse_view.rs 中的浏览模式视图，避免重复实现
// diff 与全文渲染逻辑。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use gpui::{
    Context, IntoElement, ListSizingBehavior, MouseButton, MouseDownEvent, Window, div,
    prelude::*, px, uniform_list,
};
use khaslana::{BrowseCompareFile, ChangeState};

use crate::ui::code_selection::path_matches_query;
use crate::ui::icons::ToolbarIcon;
use crate::ui::theme::rgb;
use crate::{
    CHANGE_ROW_HEIGHT, FieldId, RepositoryView,
    ui::{
        components::{
            command_group, empty_state, icon_button, list_row_surface, page_header,
            panel_section_header,
        },
        theme as ui_theme,
    },
    ui_helpers::{ScrollbarMode, change_state_badge, placeholder_row, scrollable_uniform_frame},
};

/// 分支比较文件树中的一个可见行，目录和文件共用。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CompareTreeRow {
    /// 用于点击定位；目录填目录路径，文件填文件 path。
    pub path: String,
    /// 显示用的名字：目录就是目录名，文件就是文件名。
    pub name: String,
    pub depth: usize,
    pub kind: CompareTreeRowKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CompareTreeRowKind {
    /// 目录节点，expanded 表示当前是否展开。
    Directory { expanded: bool },
    /// 文件节点，保留原始差异文件信息以支持重命名展示和点击选中。
    File {
        status: ChangeState,
        old_path: Option<String>,
    },
}

/// 比较树和浏览树共享 Focus Workbench 的紧凑层级节奏。
pub(crate) const fn compare_tree_indent(depth: usize) -> f32 {
    ui_theme::SPACE_3 * depth as f32
}

/// 收集所有差异文件路径涉及的中间目录（git 风格相对路径）。
/// 渲染时默认全部展开；用户首次折叠时再把该集合固化为显式展开状态。
pub(crate) fn all_compare_dirs(files: &[BrowseCompareFile]) -> HashSet<String> {
    let mut dirs = HashSet::new();
    for file in files {
        collect_dirs(&file.path, &mut dirs);
        // 重命名文件可能涉及不同目录，旧路径所在目录也需要能正确嵌套展示，
        // 但显示名仍归属新路径所在目录，这里只按新路径构造目录树。
    }
    dirs
}

fn collect_dirs(path: &str, out: &mut HashSet<String>) {
    let mut acc = String::new();
    for segment in path.split('/') {
        if segment.is_empty() {
            continue;
        }
        if acc.is_empty() {
            acc = segment.to_string();
        } else {
            acc = format!("{acc}/{segment}");
        }
    }
    // acc 现在等于 path 本身；逐步去掉最后一段，得到所有中间目录。
    // 例如 "src/git/browse.rs" -> ["src", "src/git"]。
    while let Some(idx) = acc.rfind('/') {
        acc.truncate(idx);
        if !acc.is_empty() {
            out.insert(acc.clone());
        }
    }
}

/// 把差异文件扁平列表展平成带深度的可见行序列。
///
/// 目录排在文件之前，各自按名字排序；根目录本身不输出行。
/// `expanded` 为空时默认全部展开（首次加载）。
pub(crate) fn flatten_compare_files(
    files: &[BrowseCompareFile],
    expanded: &HashSet<String>,
) -> Vec<CompareTreeRow> {
    let default_all = expanded.is_empty();
    let mut rows = Vec::new();
    // 根 key 使用空字符串，与浏览模式 flatten_browse_tree 一致。
    flatten_dir("", 0, files, expanded, default_all, &mut rows);
    rows
}

/// 差异文件树当前应渲染的可见行数（含目录节点与文件叶子）。
///
/// `uniform_list` 的行数必须用此值，而不能用差异文件数：展平后每个中间目录都会
/// 额外占一行，行数通常大于文件数。若误用文件数，深层目录和文件叶子会因超出
/// 虚拟化列表行数而根本不渲染，表现为文件树“显示不全”。空列表返回 1，供占位行渲染。
fn visible_row_count_from_snapshot(rows: &[CompareTreeRow]) -> usize {
    rows.len().max(1)
}

#[allow(dead_code)]
pub(crate) fn compare_visible_row_count(
    files: &[BrowseCompareFile],
    expanded: &HashSet<String>,
) -> usize {
    visible_row_count_from_snapshot(&flatten_compare_files(files, expanded))
}

fn flatten_dir(
    dir: &str,
    depth: usize,
    files: &[BrowseCompareFile],
    expanded: &HashSet<String>,
    default_all: bool,
    out: &mut Vec<CompareTreeRow>,
) {
    // 收集直接子项：子目录名 + 直接文件。
    let mut subdirs: HashSet<String> = HashSet::new();
    let mut direct_files: Vec<&BrowseCompareFile> = Vec::new();

    for file in files {
        // 只处理位于当前目录直接下层或更深层级的文件；不属于该目录的跳过，
        // 避免 strip_prefix 失败时把根级文件误算进子目录。
        let rest = if dir.is_empty() {
            file.path.as_str()
        } else {
            match file.path.strip_prefix(&format!("{dir}/")) {
                Some(rest) => rest,
                None => continue,
            }
        };
        if let Some(idx) = rest.find('/') {
            // 直接子目录
            let name = &rest[..idx];
            let full = if dir.is_empty() {
                name.to_string()
            } else {
                format!("{dir}/{name}")
            };
            subdirs.insert(full);
        } else {
            direct_files.push(file);
        }
    }

    let mut subdirs: Vec<String> = subdirs.into_iter().collect();
    subdirs.sort();
    // 目录在前，文件在后。
    for subdir in subdirs {
        let name = subdir.rsplit('/').next().unwrap_or(&subdir).to_string();
        let is_expanded = default_all || expanded.contains(&subdir);
        out.push(CompareTreeRow {
            path: subdir.clone(),
            name,
            depth,
            kind: CompareTreeRowKind::Directory {
                expanded: is_expanded,
            },
        });
        if is_expanded {
            flatten_dir(&subdir, depth + 1, files, expanded, default_all, out);
        }
    }

    direct_files.sort_by(|a, b| {
        let an = a.path.rsplit('/').next().unwrap_or(&a.path);
        let bn = b.path.rsplit('/').next().unwrap_or(&b.path);
        an.cmp(bn)
    });
    for file in direct_files {
        let name = file
            .path
            .rsplit('/')
            .next()
            .unwrap_or(&file.path)
            .to_string();
        out.push(CompareTreeRow {
            path: file.path.clone(),
            name,
            depth,
            kind: CompareTreeRowKind::File {
                status: file.status.clone(),
                old_path: file.old_path.clone(),
            },
        });
    }
}

/// 文件名级别的显示文本；重命名展示为 `old_basename → new_basename`。
pub(crate) fn compare_file_leaf_display(name: &str, old_path: Option<&str>) -> String {
    match old_path {
        Some(old) => {
            let old_basename = old.rsplit('/').next().unwrap_or(old);
            if old_basename == name {
                name.to_string()
            } else {
                format!("{old_basename} → {name}")
            }
        }
        None => name.to_string(),
    }
}

impl RepositoryView {
    /// 渲染分支比较模式左侧的差异文件列表（支持按路径/文件名过滤）。
    pub(crate) fn render_browse_compare_files(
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
        let file_count = self.browse.compare_files.len();
        let file_query = self.browse_file_search.value.trim().to_string();
        let filtering = !file_query.is_empty();
        let filtered_files: Vec<BrowseCompareFile> = if filtering {
            self.browse
                .compare_files
                .iter()
                .filter(|file| {
                    path_matches_query(&file.path, &file_query)
                        || file
                            .old_path
                            .as_deref()
                            .is_some_and(|old| path_matches_query(old, &file_query))
                })
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let active_files: &[BrowseCompareFile] = if filtering {
            &filtered_files
        } else {
            &self.browse.compare_files
        };
        let matched_count = active_files.len();
        let has_target = self.browse.target.is_some();
        let content_present = matched_count > 0;
        // 过滤态下默认全展开，保证命中的深层文件立即可见。
        let empty_expanded = HashSet::new();
        let expanded_for_tree = if filtering {
            &empty_expanded
        } else {
            &self.browse.compare_expanded
        };
        // 同一帧的行数和可见项必须共享快照，避免处理器在滚动期间重复构造目录树。
        let rows_snapshot = Arc::new(flatten_compare_files(active_files, expanded_for_tree));
        // 行数用展平后的可见行数（目录节点 + 文件叶子），不能用差异文件数 file_count。
        let compare_row_count = visible_row_count_from_snapshot(&rows_snapshot);
        let files_present = !active_files.is_empty();
        let had_any_compare_files = !self.browse.compare_files.is_empty();
        let handle = self.uniform_scroll_handle("browse-compare-scroll");
        let list_handle = handle.clone();
        let rows_snapshot_for_processor = Arc::clone(&rows_snapshot);

        let content = div()
            .id("browse-compare-list")
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            // 右侧留出与滚动条（8px 厚 + 2px 边距）等宽的内边距，避免行白框右端被滚动条压住。
            .pl(px(ui_theme::SPACE_2))
            .py(px(ui_theme::SPACE_2))
            .pr(px(ui_theme::SPACE_3))
            .bg(rgb(ui_theme::SURFACE_BASE))
            .child(
                uniform_list(
                    "browse-compare-list",
                    compare_row_count,
                    cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                        if !files_present {
                            return range
                                .map(|_| {
                                    empty_state(
                                        khaslana::ui_i18n::text(messages::CHANGED_FILES),
                                        if !has_target {
                                            khaslana::ui_i18n::text(messages::RESOLVING_REFERENCE)
                                        } else if this.browse.compare_loading {
                                            khaslana::ui_i18n::text(messages::LOADING_BRANCH_DIFFERENCES)
                                        } else if filtering && had_any_compare_files {
                                            khaslana::ui_i18n::text(messages::NO_MATCHING_FILES)
                                        } else {
                                            khaslana::ui_i18n::text(messages::THIS_BRANCH_HAS_NO_DIFFERENCES_FROM_THE_CURRENT_BRANCH)
                                        },
                                    )
                                    .into_any_element()
                                })
                                .collect::<Vec<_>>();
                        }
                        range
                            .map(|index| {
                                rows_snapshot_for_processor
                                    .get(index)
                                    .cloned()
                                    .map(|row| {
                                        this.browse_compare_tree_row(row, cx).into_any_element()
                                    })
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

        let section_title = if filtering {
            khaslana::ui_i18n::format(
                messages::MATCHED_CHANGED_FILES_COUNT,
                &[
                    ("matched", &matched_count.to_string()),
                    ("total", &file_count.to_string()),
                ],
            )
        } else {
            khaslana::ui_i18n::format(
                messages::CHANGED_FILES_FILE_COUNT,
                &[("file_count", &file_count.to_string())],
            )
        };

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(self.browse_tree_width))
            .min_w(px(self.browse_tree_width))
            .min_h(px(0.0))
            .h_full()
            // 右侧分隔线由列分割条（BrowseFiles）统一绘制，面板不自画边框
            // （与分支浏览左树同一约定）。
            .bg(rgb(ui_theme::SURFACE_BASE))
            .child(page_header(khaslana::ui_i18n::text(messages::COMPARE_BRANCHES), Some(khaslana::ui_i18n::text(messages::CHANGES_IN_THE_TARGET_BRANCH_AHEAD_OF_THE_CURRENT_BRANCH))))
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
                                    .child(khaslana::ui_i18n::format(messages::COMPARING_TARGET_DISPLAY, &[("target_display", &(target_display).to_string())])),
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
                    .when(filtering, |this| {
                        this.child(
                            icon_button(
                                "browse-compare-file-search-clear".into(),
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
                "browse-compare-scroll",
                ScrollbarMode::Vertical,
                content,
                handle,
                content_present,
                cx,
            ))
    }

    /// 渲染文件树的一行（目录或文件）。
    fn browse_compare_tree_row(
        &self,
        row: CompareTreeRow,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let indent = px(compare_tree_indent(row.depth));
        let path_for_click = row.path.clone();

        match row.kind {
            CompareTreeRowKind::Directory { expanded } => {
                let caret = if expanded { "▼" } else { "▶" };
                let icon = if expanded { "📂" } else { "📁" };
                list_row_surface(format!("browse-compare-dir:{}", row.path), false)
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
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                            this.toggle_compare_dir(path_for_click.clone());
                            cx.notify();
                        }),
                    )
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
                            .text_size(px(ui_theme::TYPE_BODY))
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            // uniform_list 行禁 truncate，硬裁剪替代。
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(row.name),
                    )
            }
            CompareTreeRowKind::File { status, old_path } => {
                let selected = self
                    .browse
                    .selected_file
                    .as_deref()
                    .map(|selected| selected == Path::new(&row.path))
                    .unwrap_or(false);
                let display = compare_file_leaf_display(&row.name, old_path.as_deref());
                // 状态徽章需在 status move 进 file_for_click 之前构建（ChangeState 非 Copy）
                let status_badge = change_state_badge(Some(&status));
                let file_for_click = BrowseCompareFile {
                    path: row.path.clone(),
                    old_path,
                    status,
                };

                list_row_surface(format!("browse-compare-file:{}", row.path), selected)
                    .flex()
                    .flex_none()
                    .w_full()
                    .min_w(px(0.0))
                    .items_center()
                    .gap(px(ui_theme::SPACE_2))
                    .h(px(CHANGE_ROW_HEIGHT))
                    .pl(indent)
                    .pr(px(ui_theme::SPACE_2))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _event: &MouseDownEvent, _window, cx| {
                            this.select_browse_compare_file(file_for_click.clone());
                            cx.notify();
                        }),
                    )
                    .child(status_badge)
                    .child(
                        div()
                            .flex_none()
                            .w(px(18.0))
                            .text_size(px(13.0))
                            .child("📄"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(ui_theme::TYPE_BODY))
                            .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                            // uniform_list 行禁 truncate，硬裁剪替代。
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(display),
                    )
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/browse_compare_view.rs"]
mod tests;
