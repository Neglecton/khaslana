//! 本视图独立的语义消息资源；用户数据仅通过具名参数传入。
use khaslana::ui_i18n::UiMessage;

pub const STAGE_SELECTED_LINES_COUNT: UiMessage = UiMessage::new("views.diff_view.stage_selected_lines_count", "暂存选中行({count})", "Stage selected lines ({count})");
pub const UNSTAGE_SELECTED_LINES_COUNT: UiMessage = UiMessage::new("views.diff_view.unstage_selected_lines_count", "取消暂存选中行({count})", "Unstage selected lines ({count})");
pub const DISCARD_SELECTED_LINES_COUNT: UiMessage = UiMessage::new("views.diff_view.discard_selected_lines_count", "丢弃选中行({count})", "Discard selected lines ({count})");
pub const COPY_SELECTED_LINES: UiMessage = UiMessage::new("views.diff_view.copy_selected_lines", "复制", "Copy");
pub const ENCODING_LABEL: UiMessage = UiMessage::new("views.diff_view.encoding_label", "编码：{label}", "Encoding: {label}");
pub const DIFF: UiMessage = UiMessage::new("views.diff_view.diff", "差异", "Diff");
pub const FULL_FILE: UiMessage = UiMessage::new("views.diff_view.full_file", "全文", "Full file");
pub const IGNORE_WHITESPACE: UiMessage = UiMessage::new("views.diff_view.ignore_whitespace", "忽略空白", "Ignore whitespace");
pub const IGNORE_WHITESPACE_ON_TOOLTIP: UiMessage = UiMessage::new("views.diff_view.ignore_whitespace_on_tooltip", "已忽略空白变更（点击恢复精确对比；开启时不可按块或按行暂存/丢弃）", "Ignoring whitespace changes (click to show exact whitespace; partial stage/discard disabled while active)");
pub const IGNORE_WHITESPACE_OFF_TOOLTIP: UiMessage = UiMessage::new("views.diff_view.ignore_whitespace_off_tooltip", "忽略缩进与空白字符差异（开启时不可按块或按行暂存/丢弃）", "Ignore whitespace and indentation changes (disables partial stage/discard while active)");
pub const IGNORING_WHITESPACE_CHANGES: UiMessage = UiMessage::new("views.diff_view.ignoring_whitespace_changes", "已开启忽略空白变更", "Ignoring whitespace changes");
pub const SHOWING_WHITESPACE_CHANGES: UiMessage = UiMessage::new("views.diff_view.showing_whitespace_changes", "已恢复显示空白变更", "Showing whitespace changes");
pub const SWITCHED_TO_FULL_FILE_VIEW: UiMessage = UiMessage::new("views.diff_view.switched_to_full_file_view", "已切换为全文视图", "Switched to full-file view");
pub const SWITCHED_TO_DIFF_VIEW: UiMessage = UiMessage::new("views.diff_view.switched_to_diff_view", "已切换为差异视图", "Switched to diff view");
pub const FILE_IS_TOO_LARGE_SWITCHED_BACK_TO_DIFF_VIEW: UiMessage = UiMessage::new("views.diff_view.file_is_too_large_switched_back_to_diff_view", "文件过大，已回退到差异视图", "File is too large; switched back to diff view");
pub const WORKING_TREE_DIFF_ENCODING: UiMessage = UiMessage::new("views.diff_view.working_tree_diff_encoding", "工作区差异编码", "Working tree diff encoding");
pub const COMMIT_DIFF_ENCODING: UiMessage = UiMessage::new("views.diff_view.commit_diff_encoding", "提交差异编码", "Commit diff encoding");
pub const RECOVERY_DIFF_ENCODING: UiMessage = UiMessage::new("views.diff_view.recovery_diff_encoding", "恢复差异编码", "Recovery diff encoding");
pub const STASH_DIFF_ENCODING: UiMessage = UiMessage::new("views.diff_view.stash_diff_encoding", "贮藏差异编码", "Stash diff encoding");
pub const BROWSE_ENCODING: UiMessage = UiMessage::new("views.diff_view.browse_encoding", "浏览编码", "Browse encoding");
pub const ATTRIBUTION_ENCODING: UiMessage = UiMessage::new("views.diff_view.attribution_encoding", "追溯编码", "Attribution encoding");
pub const DIFF_METADATA_CLICK_TO_COLLAPSE: UiMessage = UiMessage::new("views.diff_view.diff_metadata_click_to_collapse", "Diff 元信息（点击折叠）", "Diff metadata (click to collapse)");
pub const DIFF_METADATA_CLICK_TO_EXPAND: UiMessage = UiMessage::new("views.diff_view.diff_metadata_click_to_expand", "Diff 元信息（点击展开）", "Diff metadata (click to expand)");
pub const STAGE_HUNK: UiMessage = UiMessage::new("views.diff_view.stage_hunk", "暂存此块", "Stage hunk");
pub const UNSTAGE_HUNK: UiMessage = UiMessage::new("views.diff_view.unstage_hunk", "取消暂存此块", "Unstage hunk");
pub const DISCARD_HUNK: UiMessage = UiMessage::new("views.diff_view.discard_hunk", "丢弃此块", "Discard hunk");
pub const ONLY_METADATA_IS_SHOWN_FOR_BINARY_FILES: UiMessage = UiMessage::new("views.diff_view.only_metadata_is_shown_for_binary_files", "二进制文件仅显示元信息", "Only metadata is shown for binary files");
pub const NO_TEXT_DIFFERENCES_TO_DISPLAY: UiMessage = UiMessage::new("views.diff_view.no_text_differences_to_display", "没有可显示的文本差异", "No text differences to display");
pub const ATTRIBUTION: UiMessage = UiMessage::new("views.diff_view.attribution", "追溯", "Attribution");
pub const EXPLAIN_IN_WIKI: UiMessage = UiMessage::new("views.diff_view.explain_in_wiki", "Wiki 解读", "Wiki");
pub const EXPLAIN_IN_WIKI_TOOLTIP: UiMessage = UiMessage::new("views.diff_view.explain_in_wiki_tooltip", "在 Code Wiki 中查看当前文件所属模块或光标所在符号", "Inspect module or symbol documentation in Code Wiki");

#[cfg(test)]
const ALL_MESSAGES: &[UiMessage] = &[
    STAGE_SELECTED_LINES_COUNT,
    UNSTAGE_SELECTED_LINES_COUNT,
    DISCARD_SELECTED_LINES_COUNT,
    COPY_SELECTED_LINES,
    ENCODING_LABEL,
    DIFF,
    FULL_FILE,
    IGNORE_WHITESPACE,
    IGNORE_WHITESPACE_ON_TOOLTIP,
    IGNORE_WHITESPACE_OFF_TOOLTIP,
    IGNORING_WHITESPACE_CHANGES,
    SHOWING_WHITESPACE_CHANGES,
    SWITCHED_TO_FULL_FILE_VIEW,
    SWITCHED_TO_DIFF_VIEW,
    FILE_IS_TOO_LARGE_SWITCHED_BACK_TO_DIFF_VIEW,
    WORKING_TREE_DIFF_ENCODING,
    COMMIT_DIFF_ENCODING,
    RECOVERY_DIFF_ENCODING,
    STASH_DIFF_ENCODING,
    BROWSE_ENCODING,
    ATTRIBUTION_ENCODING,
    DIFF_METADATA_CLICK_TO_COLLAPSE,
    DIFF_METADATA_CLICK_TO_EXPAND,
    STAGE_HUNK,
    UNSTAGE_HUNK,
    DISCARD_HUNK,
    ONLY_METADATA_IS_SHOWN_FOR_BINARY_FILES,
    NO_TEXT_DIFFERENCES_TO_DISPLAY,
    ATTRIBUTION,
    EXPLAIN_IN_WIKI,
    EXPLAIN_IN_WIKI_TOOLTIP,
];

#[cfg(test)]
#[path = "../tests/view_resources.rs"]
mod tests;
