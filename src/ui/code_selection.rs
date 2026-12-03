//! 共享只读代码查看区的字符级光标选区、复制与搜索高亮原语。
//!
//! 覆盖所有虚拟化代码查看区（Worktree/History/Recovery/Stash/Browse 差异、
//! Browse 全文内容、Blame 追溯）：
//! - 模型层用 `(row, col)`（行索引 + UTF-8 字节偏移）表达选区，因此跨屏拖拽滚动时
//!   不依赖“行元素仍挂载在视口内”，Ctrl+C 永远从底层行数据精确提取全部选中文本。
//! - 渲染层复用 `StyledText`（保留 syntect 语法高亮与 `with_width_from_item` 宽度测量），
//!   在 `paint` 阶段按 `TextLayout` 精确绘制搜索命中底色与选区高亮，并记录当前帧可见行
//!   几何信息供鼠标命中测试。

use std::{
    cell::RefCell,
    collections::HashMap,
    ops::Range,
    rc::Rc,
};

use gpui::{
    App, BorderStyle, Bounds, ClipboardItem, Context, Corners, Edges, Element, ElementId,
    FocusHandle, GlobalElementId, HighlightStyle, Hsla, InspectorElementId, IntoElement,
    KeyDownEvent, LayoutId, Modifiers, MouseDownEvent, MouseMoveEvent, PaintQuad, Pixels, Point,
    SharedString, StyledText, TextLayout, Window, point, px, size, transparent_black,
};
use khaslana::{DiffLineKind, syntax::SyntaxSpan};
use unicode_segmentation::UnicodeSegmentation;

use super::theme as ui_theme;
use crate::{BrowseViewMode, DiffHeaderTarget, MainMode, RepositoryView};

/// 标识一个只读代码查看区，用于隔离选区、焦点与当帧几何缓存。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum CodeViewerId {
    WorktreeDiff,
    HistoryDiff,
    RecoveryDiff,
    StashDiff,
    BrowseDiff,
    BrowseContent,
    Blame,
}

impl CodeViewerId {
    pub(crate) const ALL: [Self; 7] = [
        Self::WorktreeDiff,
        Self::HistoryDiff,
        Self::RecoveryDiff,
        Self::StashDiff,
        Self::BrowseDiff,
        Self::BrowseContent,
        Self::Blame,
    ];

    pub(crate) const fn from_diff_target(target: DiffHeaderTarget) -> Self {
        match target {
            DiffHeaderTarget::Worktree => Self::WorktreeDiff,
            DiffHeaderTarget::History => Self::HistoryDiff,
            DiffHeaderTarget::Recovery => Self::RecoveryDiff,
            DiffHeaderTarget::Stash => Self::StashDiff,
            DiffHeaderTarget::Browse => Self::BrowseDiff,
        }
    }
}

/// 代码查看区内的逻辑光标位置：行索引 + 行内 UTF-8 字节偏移。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CodeTextPos {
    pub row: usize,
    pub col: usize,
}

impl CodeTextPos {
    pub(crate) const fn new(row: usize, col: usize) -> Self {
        Self { row, col }
    }
}

/// 某一行在最近一帧中的渲染几何，用于鼠标坐标到 `(row, col)` 的精确命中。
#[derive(Clone)]
pub(crate) struct CodeRowGeometry {
    pub bounds: Bounds<Pixels>,
    pub line_height: Pixels,
    pub layout: TextLayout,
    pub text_len: usize,
    pub paint_seq: u64,
}

/// 每个代码查看区最近一次绘制的可见行几何表。
#[derive(Default)]
pub(crate) struct ViewerGeometryEntry {
    pub latest_paint_seq: u64,
    pub rows: HashMap<usize, CodeRowGeometry>,
}

pub(crate) type SharedViewerGeometries = Rc<RefCell<HashMap<CodeViewerId, ViewerGeometryEntry>>>;

/// 一条搜索命中记录。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodeSearchMatch {
    /// 数据行索引（Browse Content 为行号索引，Browse Diff 为 `FileDiff.lines` 索引）。
    pub row: usize,
    /// 行内 UTF-8 字节区间（闭开区间）。
    pub range: Range<usize>,
}

/// 窗口级代码查看区选区状态（同一时刻仅一个代码查看区持有活动选区）。
pub(crate) struct CodeSelectionState {
    pub active_viewer: Option<CodeViewerId>,
    pub anchor: Option<CodeTextPos>,
    pub cursor: Option<CodeTextPos>,
    pub dragging: bool,
    /// 按下前该查看区是否已有非空文本选区（用于工作区 diff 区分「清空选区」与「单击选中 +/- 行」）。
    pub had_non_empty_before_press: bool,
    /// 按下时是否点在工作区 diff 的可部分暂存行上，以及按下时的修饰键。
    pub pending_worktree_line_toggle: Option<(usize, Modifiers)>,
    /// 本帧递增的绘制序号，避免 `with_width_from_item` 探针行或上一帧滚出行污染命中表。
    pub paint_seq: u64,
    pub geometries: SharedViewerGeometries,
    pub focus_handles: HashMap<CodeViewerId, FocusHandle>,
}

impl Default for CodeSelectionState {
    fn default() -> Self {
        Self {
            active_viewer: None,
            anchor: None,
            cursor: None,
            dragging: false,
            had_non_empty_before_press: false,
            pending_worktree_line_toggle: None,
            paint_seq: 0,
            geometries: Rc::new(RefCell::new(HashMap::new())),
            focus_handles: HashMap::new(),
        }
    }
}

impl CodeSelectionState {
    /// 获取或创建指定查看区的稳定焦点句柄。
    pub(crate) fn focus_handle(&mut self, viewer: CodeViewerId, cx: &mut App) -> FocusHandle {
        self.focus_handles
            .entry(viewer)
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    /// 只读获取已创建的焦点句柄（渲染前已由 `ensure_viewer_focus_handles` 备好）。
    pub(crate) fn get_focus_handle(&self, viewer: CodeViewerId) -> Option<FocusHandle> {
        self.focus_handles.get(&viewer).cloned()
    }

    /// 每帧渲染前递增序号；只在 `paint` 时写入几何，天然排除仅做测量的探针行。
    pub(crate) fn begin_frame(&mut self) {
        self.paint_seq = self.paint_seq.wrapping_add(1);
        if self.paint_seq == 0 {
            self.paint_seq = 1;
        }
    }

    /// 清空全部选区。
    pub(crate) fn clear(&mut self) {
        self.active_viewer = None;
        self.anchor = None;
        self.cursor = None;
        self.dragging = false;
        self.had_non_empty_before_press = false;
        self.pending_worktree_line_toggle = None;
    }

    /// 若当前选区属于指定查看区则清空。
    pub(crate) fn clear_for(&mut self, viewer: CodeViewerId) {
        if self.active_viewer == Some(viewer) {
            self.clear();
        }
    }

    /// 返回指定查看区的有序非空选区 `(start, end)`。
    pub(crate) fn ordered_range(&self, viewer: CodeViewerId) -> Option<(CodeTextPos, CodeTextPos)> {
        if self.active_viewer != Some(viewer) {
            return None;
        }
        let (Some(a), Some(b)) = (self.anchor, self.cursor) else {
            return None;
        };
        if a == b {
            return None;
        }
        if a <= b {
            Some((a, b))
        } else {
            Some((b, a))
        }
    }

    /// 指定查看区当前是否有非空选区。
    pub(crate) fn has_non_empty_selection(&self, viewer: CodeViewerId) -> bool {
        self.ordered_range(viewer).is_some()
    }

    /// 计算某一行的选区字节区间及是否跨行延伸到行尾。
    pub(crate) fn row_selection(
        &self,
        viewer: CodeViewerId,
        row: usize,
        text_len: usize,
    ) -> (Option<Range<usize>>, bool) {
        let Some((start, end)) = self.ordered_range(viewer) else {
            return (None, false);
        };
        if row < start.row || row > end.row {
            return (None, false);
        }
        if start.row == end.row {
            let lo = start.col.min(text_len);
            let hi = end.col.min(text_len);
            if lo < hi {
                (Some(lo..hi), false)
            } else {
                (None, false)
            }
        } else if row == start.row {
            let lo = start.col.min(text_len);
            (Some(lo..text_len), true)
        } else if row == end.row {
            let hi = end.col.min(text_len);
            (Some(0..hi), false)
        } else {
            (Some(0..text_len), true)
        }
    }

    /// 将屏幕坐标命中到指定查看区可见行中的 `(row, col)`。
    pub(crate) fn hit_test(
        &self,
        viewer: CodeViewerId,
        position: Point<Pixels>,
        allow_outside: bool,
    ) -> Option<CodeTextPos> {
        let geometries = self.geometries.borrow();
        let entry = geometries.get(&viewer)?;
        let latest = entry.latest_paint_seq;
        if latest == 0 {
            return None;
        }

        let mut visible: Vec<(usize, &CodeRowGeometry)> = entry
            .rows
            .iter()
            .filter(|(_, geom)| geom.paint_seq == latest)
            .map(|(&row, geom)| (row, geom))
            .collect();
        if visible.is_empty() {
            return None;
        }
        visible.sort_by(|a, b| a.1.bounds.top().partial_cmp(&b.1.bounds.top()).unwrap_or(std::cmp::Ordering::Equal));

        // 优先匹配纵向精确落入的行区间。
        if let Some((row, geom)) = visible.iter().find(|(_, geom)| {
            position.y >= geom.bounds.top() && position.y < geom.bounds.top() + geom.line_height
        }) {
            let col = col_for_x(geom, position.x);
            return Some(CodeTextPos::new(*row, col));
        }

        if !allow_outside {
            // 鼠标落在行间微小缝隙或底部空白时：若在可视顶部以上不命中，
            // 若在最末行下方但仍在容器内则吸附到最末行末尾（符合编辑器习惯）。
            let first = visible.first()?;
            let last = visible.last()?;
            if position.y < first.1.bounds.top() {
                return None;
            }
            if position.y >= last.1.bounds.top() + last.1.line_height {
                return Some(CodeTextPos::new(last.0, last.1.text_len));
            }
        }

        let first = visible.first()?;
        let last = visible.last()?;
        if position.y < first.1.bounds.top() {
            return Some(CodeTextPos::new(first.0, 0));
        }
        if position.y >= last.1.bounds.top() + last.1.line_height {
            return Some(CodeTextPos::new(last.0, last.1.text_len));
        }

        // 落在两行之间（如 hunk 头分隔线），取纵中心最近的行。
        let (row, geom) = visible.iter().min_by(|(_, a), (_, b)| {
            let da = (f32::from(position.y - a.bounds.top()) - f32::from(a.line_height) * 0.5).abs();
            let db = (f32::from(position.y - b.bounds.top()) - f32::from(b.line_height) * 0.5).abs();
            da.total_cmp(&db)
        })?;
        Some(CodeTextPos::new(*row, col_for_x(geom, position.x)))
    }
}

fn col_for_x(geom: &CodeRowGeometry, x: Pixels) -> usize {
    if geom.text_len == 0 || x <= geom.bounds.left() {
        return 0;
    }
    if x >= geom.bounds.right() {
        return geom.text_len;
    }
    let local_x = x - geom.bounds.left();
    if let Some(wrapped) = geom.layout.line_layouts().first() {
        wrapped
            .unwrapped_layout
            .closest_index_for_x(local_x)
            .min(geom.text_len)
    } else {
        match geom.layout.index_for_position(point(x, geom.bounds.top())) {
            Ok(ix) | Err(ix) => ix.min(geom.text_len),
        }
    }
}

/// 将任意字节索引向下对齐到合法 UTF-8 字符边界。
pub(crate) fn clamp_char_boundary(text: &str, index: usize) -> usize {
    let mut ix = index.min(text.len());
    while ix > 0 && !text.is_char_boundary(ix) {
        ix -= 1;
    }
    ix
}

/// 代码双选词边界：ASCII 标识符 `[A-Za-z0-9_]` 视为整词，连续空白视为整段空白，
/// 其余字符回退 Unicode 词切分（兼顾中文、标点等）。
pub(crate) fn code_word_range(line: &str, byte_offset: usize) -> Range<usize> {
    if line.is_empty() {
        return 0..0;
    }
    let len = line.len();
    let mut offset = clamp_char_boundary(line, byte_offset);
    if offset == len {
        // 点在行尾时回退到最后一个字符，便于双击行尾选中最后一个词。
        offset = line.char_indices().last().map_or(0, |(i, _)| i);
    }
    let Some(ch) = line[offset..].chars().next() else {
        return offset..offset;
    };
    let is_ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if is_ident(ch) {
        let start = line[..offset]
            .char_indices()
            .rev()
            .take_while(|&(_, c)| is_ident(c))
            .last()
            .map_or(offset, |(i, _)| i);
        let end = line[offset..]
            .char_indices()
            .find(|&(_, c)| !is_ident(c))
            .map_or(len, |(i, _)| offset + i);
        return start..end;
    }
    if ch.is_whitespace() {
        let start = line[..offset]
            .char_indices()
            .rev()
            .take_while(|&(_, c)| c.is_whitespace())
            .last()
            .map_or(offset, |(i, _)| i);
        let end = line[offset..]
            .char_indices()
            .find(|&(_, c)| !c.is_whitespace())
            .map_or(len, |(i, _)| offset + i);
        return start..end;
    }
    line.split_word_bound_indices()
        .find(|&(start, seg)| start <= offset && offset < start + seg.len())
        .map(|(start, seg)| start..start + seg.len())
        .unwrap_or(offset..offset + ch.len_utf8())
}

/// 按 `(start, end)` 从行序列精确提取选中的多行文本（保留原始缩进与空行，不 trim）。
pub(crate) fn extract_selected_text<'a, F>(
    start: CodeTextPos,
    end: CodeTextPos,
    mut line_at: F,
) -> String
where
    F: FnMut(usize) -> Option<&'a str>,
{
    let (lo, hi) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    if lo == hi {
        return String::new();
    }
    if lo.row == hi.row {
        let Some(line) = line_at(lo.row) else {
            return String::new();
        };
        let a = clamp_char_boundary(line, lo.col);
        let b = clamp_char_boundary(line, hi.col);
        return if a <= b {
            line[a..b].to_string()
        } else {
            String::new()
        };
    }

    let mut out = String::new();
    for row in lo.row..=hi.row {
        if row > lo.row {
            out.push('\n');
        }
        let Some(line) = line_at(row) else {
            continue;
        };
        if row == lo.row {
            let a = clamp_char_boundary(line, lo.col);
            out.push_str(&line[a..]);
        } else if row == hi.row {
            let b = clamp_char_boundary(line, hi.col);
            out.push_str(&line[..b]);
        } else {
            out.push_str(line);
        }
    }
    out
}

/// 在单行中查找所有不重叠的子串命中区间（返回原文中的 UTF-8 字节区间）。
///
/// 不区分大小写时使用逐字符小写映射并保留原文字节偏移，避免 `to_lowercase()`
/// 在个别 Unicode 字符（如 `İ` / `ß`）上字节长度变化导致切片越界。
pub(crate) fn find_line_matches(line: &str, query: &str, case_sensitive: bool) -> Vec<Range<usize>> {
    if query.is_empty() || line.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    if case_sensitive {
        let mut offset = 0;
        while let Some(pos) = line[offset..].find(query) {
            let start = offset + pos;
            let end = start + query.len();
            matches.push(start..end);
            offset = end;
        }
        return matches;
    }

    // 快速路径：纯 ASCII 查询与纯 ASCII 行直接按字节小写比较，零额外分配。
    if query.is_ascii() && line.is_ascii() {
        let q = query.as_bytes();
        let bytes = line.as_bytes();
        let qlen = q.len();
        if qlen > bytes.len() {
            return matches;
        }
        let mut i = 0;
        while i + qlen <= bytes.len() {
            if bytes[i..i + qlen].eq_ignore_ascii_case(q) {
                matches.push(i..i + qlen);
                i += qlen;
            } else {
                i += 1;
            }
        }
        return matches;
    }

    // 通用 Unicode 路径：把每字符小写展开到 folded 缓冲，同时维护每个 folded 字节
    // 对应的原文字符起始/结束字节偏移，保证映射回原文时永远落在字符边界上。
    let folded_query: String = query.chars().flat_map(|c| c.to_lowercase()).collect();
    if folded_query.is_empty() {
        return matches;
    }
    let mut folded_line = String::with_capacity(line.len());
    let mut byte_to_orig_start: Vec<usize> = Vec::with_capacity(line.len());
    let mut byte_to_orig_end: Vec<usize> = Vec::with_capacity(line.len());
    for (orig_start, ch) in line.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        for lower in ch.to_lowercase() {
            let mut buf = [0u8; 4];
            let encoded = lower.encode_utf8(&mut buf);
            folded_line.push_str(encoded);
            for _ in 0..encoded.len() {
                byte_to_orig_start.push(orig_start);
                byte_to_orig_end.push(orig_end);
            }
        }
    }

    let mut offset = 0;
    while let Some(pos) = folded_line[offset..].find(&folded_query) {
        let f_start = offset + pos;
        let f_end = f_start + folded_query.len();
        if let (Some(&orig_start), Some(&orig_end)) = (
            byte_to_orig_start.get(f_start),
            byte_to_orig_end.get(f_end.saturating_sub(1)),
        ) && orig_start < orig_end
            && line.is_char_boundary(orig_start)
            && line.is_char_boundary(orig_end)
        {
            matches.push(orig_start..orig_end);
        }
        offset = f_end;
    }
    matches
}

/// 路径多词模糊匹配（空格分词，全部 token 不区分大小写命中路径即通过）。
pub(crate) fn path_matches_query(path: &str, query: &str) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower_path = path.to_lowercase();
    trimmed
        .split_whitespace()
        .all(|token| lower_path.contains(&token.to_lowercase()))
}

/// 支持语法高亮、词级差异底色、搜索命中底色与字符级选区的只读代码行元素。
pub(crate) struct SelectableCodeText {
    viewer: CodeViewerId,
    row_index: usize,
    text: SharedString,
    styled_text: StyledText,
    word_change_ranges: Vec<Range<usize>>,
    word_change_color: Option<Hsla>,
    selection_range: Option<Range<usize>>,
    extends_to_eol: bool,
    selection_color: Hsla,
    search_ranges: Vec<(Range<usize>, bool)>,
    search_match_color: Hsla,
    search_current_color: Hsla,
    search_current_border: Hsla,
    paint_seq: u64,
    geometries: SharedViewerGeometries,
}

impl SelectableCodeText {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        viewer: CodeViewerId,
        row_index: usize,
        line: &str,
        syntax: Option<&[SyntaxSpan]>,
        selection_range: Option<Range<usize>>,
        extends_to_eol: bool,
        search_ranges: Vec<(Range<usize>, bool)>,
        paint_seq: u64,
        geometries: SharedViewerGeometries,
    ) -> Self {
        let text: SharedString = line.to_string().into();
        let mut styled_text = StyledText::new(text.clone());
        if let Some(spans) = syntax.filter(|spans| !spans.is_empty()) {
            styled_text = styled_text.with_highlights(spans.iter().filter_map(|span| {
                if span.start < span.end
                    && span.end <= line.len()
                    && line.is_char_boundary(span.start)
                    && line.is_char_boundary(span.end)
                {
                    Some((
                        span.start..span.end,
                        HighlightStyle {
                            color: Some(gpui::rgb(span.color).into()),
                            ..Default::default()
                        },
                    ))
                } else {
                    None
                }
            }));
        }
        Self {
            viewer,
            row_index,
            text,
            styled_text,
            word_change_ranges: Vec::new(),
            word_change_color: None,
            selection_range,
            extends_to_eol,
            selection_color: ui_theme::rgba(ui_theme::INPUT_SELECTION).into(),
            search_ranges,
            search_match_color: ui_theme::rgba(ui_theme::CODE_SEARCH_MATCH_BG).into(),
            search_current_color: ui_theme::rgba(ui_theme::CODE_SEARCH_CURRENT_BG).into(),
            search_current_border: ui_theme::rgb(ui_theme::CODE_SEARCH_CURRENT_BORDER).into(),
            paint_seq,
            geometries,
        }
    }

    /// 附加差异行的行内词级改动区间与底色（位于搜索命中与选区之下）。
    pub(crate) fn with_word_changes(
        mut self,
        ranges: Option<&[Range<usize>]>,
        color: Option<Hsla>,
    ) -> Self {
        if let (Some(ranges), Some(color)) = (ranges.filter(|r| !r.is_empty()), color) {
            self.word_change_ranges = ranges.to_vec();
            self.word_change_color = Some(color);
        }
        self
    }

    fn x_for_index(layout: &TextLayout, text: &str, bounds: Bounds<Pixels>, index: usize) -> Pixels {
        let ix = clamp_char_boundary(text, index);
        layout
            .position_for_index(ix)
            .map(|pos| pos.x)
            .unwrap_or_else(|| if ix == 0 { bounds.left() } else { bounds.right() })
    }
}

impl IntoElement for SelectableCodeText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SelectableCodeText {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.styled_text
            .request_layout(global_id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.styled_text
            .prepaint(global_id, inspector_id, bounds, state, window, cx);
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let layout = self.styled_text.layout().clone();
        let line_height = layout.line_height().max(bounds.size.height);

        // 记录本帧可见行几何（仅在 paint 阶段写入，自动排除 with_width_from_item 的测量探针）。
        {
            let mut map = self.geometries.borrow_mut();
            let entry = map.entry(self.viewer).or_default();
            if entry.latest_paint_seq != self.paint_seq {
                entry.rows.clear();
                entry.latest_paint_seq = self.paint_seq;
            }
            entry.rows.insert(
                self.row_index,
                CodeRowGeometry {
                    bounds,
                    line_height,
                    layout: layout.clone(),
                    text_len: self.text.len(),
                    paint_seq: self.paint_seq,
                },
            );
        }

        // 0. 先绘制词级差异底色（位于搜索命中与选区之下）。
        if let Some(word_color) = self.word_change_color {
            for range in &self.word_change_ranges {
                let start_x = Self::x_for_index(&layout, &self.text, bounds, range.start);
                let end_x = Self::x_for_index(&layout, &self.text, bounds, range.end);
                if end_x > start_x {
                    window.paint_quad(PaintQuad {
                        bounds: Bounds::new(
                            point(start_x, bounds.top()),
                            size(end_x - start_x, line_height),
                        ),
                        background: word_color.into(),
                        corner_radii: Corners::all(px(2.0)),
                        border_widths: Edges::default(),
                        border_color: transparent_black(),
                        border_style: BorderStyle::default(),
                    });
                }
            }
        }

        // 1. 再绘制搜索命中底色（位于文字下方，保留语法高亮前景色清晰可读）。
        for (range, is_current) in &self.search_ranges {
            let start_x = Self::x_for_index(&layout, &self.text, bounds, range.start);
            let end_x = Self::x_for_index(&layout, &self.text, bounds, range.end);
            if end_x > start_x {
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(
                        point(start_x, bounds.top()),
                        size(end_x - start_x, line_height),
                    ),
                    background: if *is_current {
                        self.search_current_color
                    } else {
                        self.search_match_color
                    }
                    .into(),
                    corner_radii: Corners::all(px(2.0)),
                    border_widths: if *is_current {
                        Edges::all(px(1.0))
                    } else {
                        Edges::default()
                    },
                    border_color: if *is_current {
                        self.search_current_border
                    } else {
                        transparent_black()
                    },
                    border_style: BorderStyle::default(),
                });
            }
        }

        // 2. 再绘制选区高亮（在搜索底色之上、文字之下）。
        if let Some(range) = &self.selection_range {
            let start_x = Self::x_for_index(&layout, &self.text, bounds, range.start);
            let raw_end_x = Self::x_for_index(&layout, &self.text, bounds, range.end);
            let end_x = if self.extends_to_eol {
                (raw_end_x + px(8.0)).max(start_x + px(8.0))
            } else {
                raw_end_x
            };
            if end_x > start_x {
                window.paint_quad(PaintQuad {
                    bounds: Bounds::new(
                        point(start_x, bounds.top()),
                        size(end_x - start_x, line_height),
                    ),
                    background: self.selection_color.into(),
                    corner_radii: Corners::default(),
                    border_widths: Edges::default(),
                    border_color: transparent_black(),
                    border_style: BorderStyle::default(),
                });
            }
        }

        // 3. 最后绘制带语法高亮的代码正文。
        self.styled_text
            .paint(global_id, inspector_id, bounds, state, prepaint, window, cx);
    }
}

impl RepositoryView {
    /// 每帧渲染前预热全部只读代码查看区的焦点句柄并递增绘制序号。
    pub(crate) fn prepare_code_selection_frame(&mut self, cx: &mut Context<Self>) {
        self.code_selection.begin_frame();
        for viewer in CodeViewerId::ALL {
            self.code_selection.focus_handle(viewer, cx);
        }
    }

    /// 取得已预热的查看区焦点句柄。
    pub(crate) fn code_viewer_focus_handle(&self, viewer: CodeViewerId) -> Option<FocusHandle> {
        self.code_selection.get_focus_handle(viewer)
    }

    /// 某个代码查看区当前是否处于可见页面中（防止隐藏页面的旧选区响应 Ctrl+C）。
    pub(crate) fn is_code_viewer_visible(&self, viewer: CodeViewerId) -> bool {
        match viewer {
            CodeViewerId::WorktreeDiff => self.main_mode == MainMode::Worktree,
            CodeViewerId::HistoryDiff => {
                self.main_mode == MainMode::History && !self.recovery.show_recovery
            }
            CodeViewerId::RecoveryDiff => {
                self.main_mode == MainMode::History && self.recovery.show_recovery
            }
            CodeViewerId::StashDiff => self.main_mode == MainMode::Stash,
            CodeViewerId::BrowseDiff => {
                self.main_mode == MainMode::Browse
                    && self.browse.view_mode == BrowseViewMode::Diff
                    && !(self.browse.list_mode == khaslana::BrowseListMode::Compare
                        && self.ai_review_expanded)
            }
            CodeViewerId::BrowseContent => {
                self.main_mode == MainMode::Browse
                    && self.browse.view_mode == BrowseViewMode::Content
                    && !(self.browse.list_mode == khaslana::BrowseListMode::Compare
                        && self.ai_review_expanded)
            }
            CodeViewerId::Blame => self.main_mode == MainMode::Blame,
        }
    }

    /// 按查看区与逻辑行索引读取底层纯文本行（供复制、双击选词、三击选行、全选共用）。
    pub(crate) fn code_viewer_line(&self, viewer: CodeViewerId, row: usize) -> Option<&str> {
        match viewer {
            CodeViewerId::WorktreeDiff => self.diff.as_deref()?.lines.get(row).map(|l| l.content.as_str()),
            CodeViewerId::HistoryDiff => self.history_diff.as_deref()?.lines.get(row).map(|l| l.content.as_str()),
            CodeViewerId::RecoveryDiff => self.recovery.preview.diff.as_deref()?.lines.get(row).map(|l| l.content.as_str()),
            CodeViewerId::StashDiff => self.stash_preview.diff.as_deref()?.lines.get(row).map(|l| l.content.as_str()),
            CodeViewerId::BrowseDiff => self.browse.diff.as_deref()?.lines.get(row).map(|l| l.content.as_str()),
            CodeViewerId::BrowseContent => {
                let content = self.browse.content.as_deref()?;
                if content.is_binary && content.lines.is_empty() {
                    return None;
                }
                content.lines.get(row).map(String::as_str)
            }
            CodeViewerId::Blame => self.blame.view.as_deref()?.lines.get(row).map(String::as_str),
        }
    }

    /// 返回指定查看区当前可见的可选行范围 `(first_row, last_row)`（闭区间），供 Ctrl+A 使用。
    fn code_viewer_selectable_row_range(&self, viewer: CodeViewerId) -> Option<(usize, usize)> {
        let diff_range = |diff: Option<&khaslana::FileDiff>, headers_expanded: bool| {
            let diff = diff?;
            if (diff.is_binary && diff.lines.is_empty()) || diff.lines.is_empty() {
                return None;
            }
            let model = crate::diff_render_model_for(Some(diff), headers_expanded);
            let first = if headers_expanded { 0 } else { model.header_count };
            let last = diff.lines.len().checked_sub(1)?;
            (first <= last).then_some((first, last))
        };
        match viewer {
            CodeViewerId::WorktreeDiff => diff_range(self.diff.as_deref(), self.diff_headers_expanded),
            CodeViewerId::HistoryDiff => {
                diff_range(self.history_diff.as_deref(), self.history_diff_headers_expanded)
            }
            CodeViewerId::RecoveryDiff => diff_range(
                self.recovery.preview.diff.as_deref(),
                self.recovery.preview.headers_expanded,
            ),
            CodeViewerId::StashDiff => diff_range(
                self.stash_preview.diff.as_deref(),
                self.stash_preview.diff_headers_expanded,
            ),
            CodeViewerId::BrowseDiff => {
                diff_range(self.browse.diff.as_deref(), self.browse.diff_headers_expanded)
            }
            CodeViewerId::BrowseContent => {
                let content = self.browse.content.as_deref()?;
                if (content.is_binary && content.lines.is_empty()) || content.lines.is_empty() {
                    return None;
                }
                Some((0, content.lines.len() - 1))
            }
            CodeViewerId::Blame => {
                let view = self.blame.view.as_deref()?;
                if view.lines.is_empty() {
                    return None;
                }
                Some((0, view.lines.len() - 1))
            }
        }
    }

    /// 鼠标左键按下：聚焦查看区、定位光标、支持单击 / Shift 扩展 / 双击选词 / 三击选行。
    ///
    /// 工作区 diff 兼顾部分暂存：单击 +/- 行若最终未拖拽出字符选区（且按下前没有文本选区），
    /// 在松开鼠标时沿用既有按行选择逻辑；一旦拖拽选中文本或双/三击，绝不误触发部分暂存。
    pub(crate) fn code_viewer_mouse_down(
        &mut self,
        viewer: CodeViewerId,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(handle) = self.code_viewer_focus_handle(viewer) {
            window.focus(&handle, cx);
        }
        // 进入代码查看区选区时清理窗口级 SelectableText 选区，确保 Ctrl+C 语义唯一。
        gpui_kit::base::TextSelection::clear(window, cx);
        let Some(pos) = self.code_selection.hit_test(viewer, event.position, false) else {
            self.code_selection.clear();
            cx.notify();
            return;
        };

        let had_non_empty = self.code_selection.has_non_empty_selection(viewer);
        let worktree_partial_row = if viewer == CodeViewerId::WorktreeDiff {
            self.diff.as_deref().and_then(|diff| {
                if diff.is_binary {
                    return None;
                }
                let line = diff.lines.get(pos.row)?;
                matches!(line.kind, DiffLineKind::Added | DiffLineKind::Removed).then_some(pos.row)
            })
        } else {
            None
        };

        self.code_selection.active_viewer = Some(viewer);
        self.code_selection.had_non_empty_before_press = had_non_empty;
        self.code_selection.pending_worktree_line_toggle = None;

        if event.click_count >= 3 {
            let line_len = self.code_viewer_line(viewer, pos.row).map_or(0, str::len);
            self.code_selection.anchor = Some(CodeTextPos::new(pos.row, 0));
            self.code_selection.cursor = Some(CodeTextPos::new(pos.row, line_len));
            self.code_selection.dragging = false;
        } else if event.click_count == 2 {
            let range = self
                .code_viewer_line(viewer, pos.row)
                .map(|line| code_word_range(line, pos.col))
                .unwrap_or(pos.col..pos.col);
            self.code_selection.anchor = Some(CodeTextPos::new(pos.row, range.start));
            self.code_selection.cursor = Some(CodeTextPos::new(pos.row, range.end));
            self.code_selection.dragging = false;
        } else {
            // 工作区 diff 无活动文本选区时的 Shift/Ctrl 单击优先保留部分暂存多选/范围选择。
            let is_worktree_shift_line_select = worktree_partial_row.is_some()
                && !had_non_empty
                && (event.modifiers.shift || event.modifiers.control || event.modifiers.platform);
            if event.modifiers.shift
                && !is_worktree_shift_line_select
                && self.code_selection.anchor.is_some()
            {
                self.code_selection.cursor = Some(pos);
            } else {
                self.code_selection.anchor = Some(pos);
                self.code_selection.cursor = Some(pos);
                if let Some(row) = worktree_partial_row {
                    self.code_selection.pending_worktree_line_toggle = Some((row, event.modifiers));
                }
            }
            self.code_selection.dragging = true;
        }
        cx.notify();
    }

    /// 鼠标拖动：实时更新光标选区；拖出上下视口边界时自动滚动虚拟列表。
    pub(crate) fn code_viewer_mouse_move(
        &mut self,
        viewer: CodeViewerId,
        scroll_id: &'static str,
        row_height: f32,
        event: &MouseMoveEvent,
        cx: &mut Context<Self>,
    ) {
        if !self.code_selection.dragging || self.code_selection.active_viewer != Some(viewer) {
            return;
        }
        // 拖出窗口后松开左键不会再收到 mouse_up，按事件自带按钮状态自动复位。
        if !event.dragging() {
            self.code_viewer_mouse_up(viewer, cx);
            return;
        }

        // 拖出可视区域上下沿时驱动滚动条跟随滚动，支持跨屏长选区。
        let scroll = self.uniform_scroll_handle(scroll_id);
        {
            let state = scroll.0.borrow();
            let viewport = state.base_handle.bounds();
            if viewport.size.height > px(0.0) {
                let offset = state.base_handle.offset();
                let max_offset = state.base_handle.max_offset();
                if event.position.y < viewport.top() {
                    let next_y = (offset.y + px(row_height * 1.5)).min(px(0.0));
                    state.base_handle.set_offset(point(offset.x, next_y));
                } else if event.position.y > viewport.bottom() {
                    let next_y = (offset.y - px(row_height * 1.5)).max(-max_offset.y);
                    state.base_handle.set_offset(point(offset.x, next_y));
                }
            }
        }

        if let Some(pos) = self.code_selection.hit_test(viewer, event.position, true)
            && self.code_selection.cursor != Some(pos)
        {
            self.code_selection.cursor = Some(pos);
            // 一旦形成非空字符选区，取消本次点击的部分暂存兜底。
            if self.code_selection.anchor != self.code_selection.cursor {
                self.code_selection.pending_worktree_line_toggle = None;
            }
            cx.notify();
        }
    }

    /// 鼠标左键抬起：结束拖拽；工作区 diff 无拖拽的纯单击按既有规则切换 +/- 行部分暂存选中态。
    pub(crate) fn code_viewer_mouse_up(&mut self, viewer: CodeViewerId, cx: &mut Context<Self>) {
        if self.code_selection.active_viewer != Some(viewer) {
            return;
        }
        let was_dragging = self.code_selection.dragging;
        self.code_selection.dragging = false;
        let pending_toggle = self.code_selection.pending_worktree_line_toggle.take();
        let had_non_empty_before = self.code_selection.had_non_empty_before_press;
        self.code_selection.had_non_empty_before_press = false;

        if was_dragging
            && !had_non_empty_before
            && !self.code_selection.has_non_empty_selection(viewer)
            && let Some((row, modifiers)) = pending_toggle
        {
            let multi = modifiers.control || modifiers.platform;
            let shift = modifiers.shift;
            self.toggle_diff_line_selection(row, multi, shift);
            cx.notify();
        } else if was_dragging {
            cx.notify();
        }
    }

    /// 提取并复制指定查看区的当前文本选区到系统剪贴板；有内容被复制时返回 true。
    pub(crate) fn copy_code_selection_for(
        &self,
        viewer: CodeViewerId,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((start, end)) = self.code_selection.ordered_range(viewer) else {
            return false;
        };
        let text = extract_selected_text(start, end, |row| self.code_viewer_line(viewer, row));
        if text.is_empty() {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    /// 复制当前活动且可见的代码查看区选区（用于根层 Ctrl+C 兜底，不抢占输入框焦点）。
    pub(crate) fn copy_active_code_selection(&self, cx: &mut Context<Self>) -> bool {
        let Some(viewer) = self.code_selection.active_viewer else {
            return false;
        };
        if !self.is_code_viewer_visible(viewer) {
            return false;
        }
        self.copy_code_selection_for(viewer, cx)
    }

    /// 全选指定查看区的全部可见代码行（Ctrl+A）。
    pub(crate) fn select_all_code_viewer(&mut self, viewer: CodeViewerId, cx: &mut Context<Self>) -> bool {
        let Some((first_row, last_row)) = self.code_viewer_selectable_row_range(viewer) else {
            return false;
        };
        let last_len = self.code_viewer_line(viewer, last_row).map_or(0, str::len);
        self.code_selection.active_viewer = Some(viewer);
        self.code_selection.anchor = Some(CodeTextPos::new(first_row, 0));
        self.code_selection.cursor = Some(CodeTextPos::new(last_row, last_len));
        self.code_selection.dragging = false;
        self.code_selection.pending_worktree_line_toggle = None;
        cx.notify();
        true
    }

    /// 若分支浏览右侧代码/差异区当前存在单行文本选区，返回该文本供 Ctrl+F 预填搜索框。
    pub(crate) fn browse_selected_single_line_text(&self) -> Option<String> {
        let viewer = match self.browse.view_mode {
            BrowseViewMode::Content => CodeViewerId::BrowseContent,
            BrowseViewMode::Diff => CodeViewerId::BrowseDiff,
        };
        let (start, end) = self.code_selection.ordered_range(viewer)?;
        if start.row != end.row {
            return None;
        }
        let text = extract_selected_text(start, end, |row| self.code_viewer_line(viewer, row));
        (!text.is_empty() && text.len() <= 200).then_some(text)
    }

    /// 代码查看区聚焦时的键盘处理：Ctrl/Cmd+C 复制、Ctrl/Cmd+A 全选、
    /// 分支浏览模式 Ctrl/Cmd+F 搜索 / F3 跳转、Esc 清除选区。
    pub(crate) fn code_viewer_key_down(
        &mut self,
        viewer: CodeViewerId,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.recording_shortcut.is_some() {
            return;
        }
        let key = event.keystroke.key.as_str();
        let control = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        let alt = event.keystroke.modifiers.alt;
        let shift = event.keystroke.modifiers.shift;

        if control && !alt && !shift && key == "c" {
            if self.copy_code_selection_for(viewer, cx) {
                cx.stop_propagation();
            }
            return;
        }
        if control && !alt && !shift && key == "a" {
            if self.select_all_code_viewer(viewer, cx) {
                cx.stop_propagation();
            }
            return;
        }
        if control
            && !alt
            && !shift
            && key == "f"
            && matches!(viewer, CodeViewerId::BrowseContent | CodeViewerId::BrowseDiff)
            && self.top_overlay_kind() == crate::TopOverlayKind::None
        {
            self.open_browse_code_search(window, cx);
            cx.stop_propagation();
            return;
        }
        if key == "f3"
            && !control
            && !alt
            && matches!(viewer, CodeViewerId::BrowseContent | CodeViewerId::BrowseDiff)
            && self.browse.code_search.open
        {
            self.navigate_browse_code_search(!shift);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if key == "escape"
            && !control
            && !alt
            && self.top_overlay_kind() == crate::TopOverlayKind::None
            && !(self.main_mode == MainMode::Browse && self.browse.code_search.open)
            && self.code_selection.has_non_empty_selection(viewer)
        {
            self.code_selection.clear_for(viewer);
            cx.stop_propagation();
            cx.notify();
        }
    }
}

#[cfg(test)]
#[path = "../tests/ui/code_selection.rs"]
mod tests;
