// Markdown 渲染模块：把 Markdown 文本解析为「块 / 行 / 行内 span」的纯数据
// 结构，再映射为 gpui 元素。用于 AI 评审结果、发版说明与 Code Wiki 文档展示。
//
// 解析层（`parse_markdown_blocks`）与渲染层分离：解析层是纯函数、可单测；
// 渲染层复用 `StyledText::with_highlights`（无交互时）与 `InteractiveText::on_click`
//（带链接回调时）。支持标题、段落、加粗/斜体/删除线、行内代码、链接、围栏代码块、
// 有序/无序列表、引用块（Callout 观感）、GFM 表格与分隔线。流式半截输入由
// CommonMark 解析器在 EOF 自动收尾，天然安全。

#[path = "ui_resources/markdown_view_messages.rs"]
mod messages;
mod rows;

pub(crate) use rows::MdRows;

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    App, ClipboardItem, FontStyle, FontWeight, HighlightStyle, InteractiveText, IntoElement,
    StrikethroughStyle, StyledText, UnderlineStyle, Window, div, prelude::*, px,
};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use crate::ui::code_selection::find_line_matches;
use crate::ui::components::tooltip_text;
use crate::ui::theme::{rgb, rgba};
use crate::ui_theme;

/// 链接点击回调（由 Wiki 等交互场景传入；为 `None` 时链接按纯文本只读展示）。
pub(crate) type MdLinkHandler = Arc<dyn Fn(&str, &mut Window, &mut App) + Send + Sync>;

/// 代码块复制成功后的可选回调（供 Wiki 等页面写入底部状态栏提示）。
pub(crate) type MdCopyHandler = Arc<dyn Fn(&mut App) + Send + Sync>;

/// 顶层标题块绘制边界追踪器（供 Wiki 右侧 TOC 点击滚动定位标题在文档中的真实坐标）。
pub(crate) type MdHeadingBoundsTracker =
    Arc<dyn Fn(usize, gpui::Bounds<gpui::Pixels>) + Send + Sync>;

/// 页内搜索命中高亮配置（供 Wiki 阅读区 `Ctrl+F` 高亮与滚动定位当前匹配项）。
#[derive(Clone)]
pub(crate) struct MdSearchHighlight {
    pub query: String,
    pub case_sensitive: bool,
    pub active_match: usize,
    pub on_match_paint: Arc<dyn Fn(usize, gpui::Bounds<gpui::Pixels>) + Send + Sync>,
}

/// GFM 表格列对齐方式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum MdTableAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// 页内标题大纲项（供 Wiki 右侧 TOC 栏渲染）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MdHeadingToc {
    pub block_index: usize,
    pub level: u8,
    pub text: String,
}

/// 行内 span：一段文本 + 样式标记 + 可选链接目标。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MdInlineSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    /// 行内代码：SURFACE_SUNKEN 底 + PRIMARY 字（chip 观感）。
    pub code: bool,
    /// 弱化文字（列表符号等辅助标记）。
    pub muted: bool,
    /// 可选链接目标 URI（`klado-src://`、`klado-sym://`、`klado-wiki://` 等）。
    pub link: Option<String>,
}

impl MdInlineSpan {
    fn style_key(&self) -> (bool, bool, bool, bool, bool, Option<&str>) {
        (
            self.bold,
            self.italic,
            self.strike,
            self.code,
            self.muted,
            self.link.as_deref(),
        )
    }
}

/// 一行：列表嵌套缩进（渲染每级 14px）+ 行内 span 序列。
/// 列表前缀（「• 」/「3. 」）在解析层作为首个 muted span 插入。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MdLine {
    pub indent: usize,
    pub spans: Vec<MdInlineSpan>,
}

/// 块级结构。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MdBlock {
    Heading {
        level: u8,
        spans: Vec<MdInlineSpan>,
    },
    /// 一段（或一个列表扁平化后）的行序列。
    Paragraph(Vec<MdLine>),
    /// 围栏代码块（保留围栏语言名，供语言标签、复制按钮与 Mermaid 降级展示）。
    Code {
        lang: String,
        text: String,
    },
    /// 引用块（内部为完整块序列；在舒适阅读模式下呈现 Callout 视觉层次）。
    Quote(Vec<MdBlock>),
    /// GFM 表格（表头单元格 + 数据行）。
    Table {
        alignments: Vec<MdTableAlign>,
        headers: Vec<Vec<MdInlineSpan>>,
        rows: Vec<Vec<Vec<MdInlineSpan>>>,
    },
    /// 水平分隔线。
    Rule,
}

/// 解析 Markdown 文本为块序列（纯函数，支持外部按 `(target_id, hash)` 缓存）。
pub(crate) fn parse_markdown_blocks(source: &str) -> Vec<MdBlock> {
    let mut parser = MdParser::default();
    let mut options = Options::empty();
    options.insert(Options::ENABLE_STRIKETHROUGH);
    options.insert(Options::ENABLE_TABLES);
    for event in Parser::new_ext(source, options) {
        parser.on_event(event);
    }
    parser.finish_unclosed_table();
    parser.seal_paragraph();
    parser.blocks
}

/// 从已解析的块序列中提取页内标题大纲（H1~H3，供右侧 TOC 使用）。
pub(crate) fn extract_markdown_toc(blocks: &[MdBlock]) -> Vec<MdHeadingToc> {
    let mut out = Vec::new();
    for (block_index, block) in blocks.iter().enumerate() {
        if let MdBlock::Heading { level, spans } = block
            && *level <= 3
        {
            let text: String = spans.iter().map(|s| s.text.as_str()).collect();
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                out.push(MdHeadingToc {
                    block_index,
                    level: *level,
                    text: trimmed.to_string(),
                });
            }
        }
    }
    out
}

#[derive(Default)]
struct ActiveTable {
    alignments: Vec<MdTableAlign>,
    headers: Vec<Vec<MdInlineSpan>>,
    rows: Vec<Vec<Vec<MdInlineSpan>>>,
    in_head: bool,
    current_row: Vec<Vec<MdInlineSpan>>,
    current_cell: Option<Vec<MdInlineSpan>>,
}

#[derive(Default)]
struct MdParser {
    /// 当前容器内的块（顶层，或最深的引用块）。
    blocks: Vec<MdBlock>,
    /// 引用块嵌套时暂存的外层容器。
    saved: Vec<Vec<MdBlock>>,
    /// 行内样式嵌套计数（Start/End 配对递增递减）。
    bold: u32,
    italic: u32,
    strike: u32,
    /// 链接目标栈（支持嵌套格式与安全恢复）。
    links: Vec<String>,
    /// 正在累积的行内 span。
    line: Vec<MdInlineSpan>,
    /// 当前段落已完成的行（列表扁平化：一个列表通常汇成一段）。
    para: Vec<MdLine>,
    /// 当前行缩进（列表深度），行 flush 后按当前列表深度重置。
    line_indent: usize,
    /// 当前列表项前缀（挂在项内首行行首）。
    item_marker: Option<MdInlineSpan>,
    /// 列表栈：(是否有序, 下一个序号)。
    lists: Vec<(bool, u64)>,
    /// 标题级别（Heading 期间有效）。
    heading: Option<u8>,
    /// 代码块收集：(语言名, 正文文本)，期间 Text 事件原样追加。
    code: Option<(String, String)>,
    /// 当前正在收集的 GFM 表格。
    table: Option<ActiveTable>,
}

impl MdParser {
    fn on_event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.on_start(tag),
            Event::End(tag_end) => self.on_end(tag_end),
            Event::Text(text) => {
                if let Some((_, code)) = self.code.as_mut() {
                    code.push_str(&text);
                } else {
                    self.push_span(&text, false);
                }
            }
            Event::Code(text) => self.push_span(&text, true),
            Event::Html(html) | Event::InlineHtml(html) => {
                if let Some((_, code)) = self.code.as_mut() {
                    code.push_str(&html);
                } else {
                    self.push_span(&html, false);
                }
            }
            Event::SoftBreak | Event::HardBreak => {
                if self.table.as_ref().is_some_and(|t| t.current_cell.is_some()) {
                    self.push_span(" ", false);
                } else {
                    self.flush_line();
                }
            }
            Event::TaskListMarker(checked) => {
                let checkbox = if checked { "[x] " } else { "[ ] " };
                self.push_span(checkbox, false);
            }
            Event::Rule => {
                self.seal_paragraph();
                self.blocks.push(MdBlock::Rule);
            }
            _ => {}
        }
    }

    fn on_start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {}
            Tag::Heading { level, .. } => {
                self.seal_paragraph();
                self.heading = Some(level as u8);
            }
            Tag::CodeBlock(kind) => {
                self.seal_paragraph();
                let lang = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((lang, String::new()));
            }
            Tag::List(start) => {
                self.flush_line();
                let ordered = start.is_some();
                self.lists.push((ordered, start.unwrap_or(1)));
            }
            Tag::Item => {
                self.flush_line();
                let (indent, marker) = self.list_marker();
                self.line_indent = indent;
                self.item_marker = Some(MdInlineSpan {
                    text: marker,
                    muted: true,
                    ..Default::default()
                });
            }
            Tag::BlockQuote(_) => {
                self.seal_paragraph();
                self.saved.push(std::mem::take(&mut self.blocks));
            }
            Tag::Table(alignments) => {
                self.seal_paragraph();
                self.table = Some(ActiveTable {
                    alignments: alignments
                        .into_iter()
                        .map(|a| match a {
                            Alignment::Center => MdTableAlign::Center,
                            Alignment::Right => MdTableAlign::Right,
                            Alignment::Left | Alignment::None => MdTableAlign::Left,
                        })
                        .collect(),
                    ..Default::default()
                });
            }
            Tag::TableHead => {
                if let Some(table) = self.table.as_mut() {
                    table.in_head = true;
                    table.current_row.clear();
                }
            }
            Tag::TableRow => {
                if let Some(table) = self.table.as_mut() {
                    table.current_row.clear();
                }
            }
            Tag::TableCell => {
                if let Some(table) = self.table.as_mut() {
                    table.current_cell = Some(Vec::new());
                }
            }
            Tag::Strong => self.bold += 1,
            Tag::Emphasis => self.italic += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } => {
                self.links.push(dest_url.into_string());
            }
            Tag::Image { .. } => {}
            _ => {}
        }
    }

    fn on_end(&mut self, tag_end: TagEnd) {
        match tag_end {
            TagEnd::Paragraph => {
                self.flush_line();
                self.seal_paragraph();
            }
            TagEnd::Heading(_) => {
                self.flush_line();
                let spans = self
                    .para
                    .drain(..)
                    .flat_map(|line| line.spans)
                    .collect::<Vec<_>>();
                if !spans.is_empty() {
                    let level = self.heading.take().unwrap_or(3);
                    self.blocks.push(MdBlock::Heading { level, spans });
                }
            }
            TagEnd::CodeBlock => {
                let (lang, text) = self.code.take().unwrap_or_default();
                self.blocks.push(MdBlock::Code { lang, text });
            }
            TagEnd::List(_) => {
                self.flush_line();
                self.lists.pop();
            }
            TagEnd::Item => self.flush_line(),
            TagEnd::BlockQuote(_) => {
                self.finish_unclosed_table();
                self.seal_paragraph();
                let inner = std::mem::take(&mut self.blocks);
                self.blocks = self.saved.pop().unwrap_or_default();
                self.blocks.push(MdBlock::Quote(inner));
            }
            TagEnd::TableCell => {
                if let Some(table) = self.table.as_mut() {
                    let cell = table.current_cell.take().unwrap_or_default();
                    table.current_row.push(cell);
                }
            }
            TagEnd::TableHead => {
                if let Some(table) = self.table.as_mut() {
                    table.in_head = false;
                    if !table.current_row.is_empty() {
                        table.headers = std::mem::take(&mut table.current_row);
                    }
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = self.table.as_mut() {
                    let row = std::mem::take(&mut table.current_row);
                    if !row.is_empty() {
                        if table.in_head {
                            table.headers = row;
                        } else {
                            table.rows.push(row);
                        }
                    }
                }
            }
            TagEnd::Table => {
                self.finish_unclosed_table();
            }
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link => {
                self.links.pop();
            }
            _ => {}
        }
    }

    fn finish_unclosed_table(&mut self) {
        let Some(mut table) = self.table.take() else {
            return;
        };
        if let Some(cell) = table.current_cell.take()
            && !cell.is_empty()
        {
            table.current_row.push(cell);
        }
        if !table.current_row.is_empty() {
            if table.headers.is_empty() {
                table.headers = std::mem::take(&mut table.current_row);
            } else {
                table.rows.push(std::mem::take(&mut table.current_row));
            }
        }
        if !table.headers.is_empty() || !table.rows.is_empty() {
            self.blocks.push(MdBlock::Table {
                alignments: table.alignments,
                headers: table.headers,
                rows: table.rows,
            });
        }
    }

    fn list_marker(&mut self) -> (usize, String) {
        let depth = self.lists.len();
        match self.lists.last_mut() {
            Some((true, next)) => {
                let marker = format!("{next}. ");
                *next += 1;
                (depth, marker)
            }
            _ => (depth, "• ".to_string()),
        }
    }

    fn push_span(&mut self, text: &str, code: bool) {
        if text.is_empty() {
            return;
        }
        let link = self.links.last().cloned();
        let span = if code {
            MdInlineSpan {
                text: text.to_string(),
                code: true,
                link,
                ..Default::default()
            }
        } else {
            MdInlineSpan {
                text: text.to_string(),
                bold: self.bold > 0,
                italic: self.italic > 0,
                strike: self.strike > 0,
                link,
                ..Default::default()
            }
        };
        let target_vec = if let Some(cell) = self
            .table
            .as_mut()
            .and_then(|table| table.current_cell.as_mut())
        {
            cell
        } else {
            &mut self.line
        };
        match target_vec.last_mut() {
            Some(last) if last.style_key() == span.style_key() => {
                last.text.push_str(&span.text);
            }
            _ => target_vec.push(span),
        }
    }

    fn flush_line(&mut self) {
        if self.line.is_empty() && self.item_marker.is_none() {
            return;
        }
        let mut spans = Vec::new();
        if let Some(marker) = self.item_marker.take() {
            spans.push(marker);
        }
        spans.append(&mut self.line);
        self.para.push(MdLine {
            indent: self.line_indent,
            spans,
        });
        self.line_indent = self.lists.len();
    }

    fn seal_paragraph(&mut self) {
        self.flush_line();
        if !self.para.is_empty() {
            let lines = std::mem::take(&mut self.para);
            self.blocks.push(MdBlock::Paragraph(lines));
        }
    }
}

// ── 渲染层 ────────────────────────────────────────────────────────────────

/// 渲染 Markdown 文本为只读元素（AI 评审、发版说明等既有调用方保持零改动兼容）。
pub(crate) fn render_markdown(source: &str) -> gpui::Div {
    let blocks = parse_markdown_blocks(source);
    render_markdown_blocks("md", &blocks, None, false)
}

/// 渲染预解析并缓存的 Markdown 块序列，支持可选链接回调与舒适阅读排版模式（Code Wiki 专用）。
///
/// - `on_link == None` 时（如流式预览中），所有链接均以普通非交互文字呈现，防止点到未校验链接；
/// - `comfortable_reading == true` 时启用更宽裕的字号、行高与 Callout / 表格留白。
pub(crate) fn render_markdown_blocks(
    id_prefix: &str,
    blocks: &[MdBlock],
    on_link: Option<MdLinkHandler>,
    comfortable_reading: bool,
) -> gpui::Div {
    render_markdown_blocks_with_anchors(id_prefix, blocks, on_link, None, comfortable_reading)
}

/// 统计已解析 Markdown 块序列中的页内查找总命中数（顺序与渲染高亮严格一致）。
pub(crate) fn count_markdown_matches(blocks: &[MdBlock], query: &str, case_sensitive: bool) -> usize {
    if query.is_empty() {
        return 0;
    }
    let mut count = 0usize;
    for block in blocks {
        match block {
            MdBlock::Heading { spans, .. } => {
                let joined = join_spans_text(spans);
                count += find_line_matches(&joined, query, case_sensitive).len();
            }
            MdBlock::Paragraph(lines) => {
                count += count_paragraph_matches(lines, query, case_sensitive);
            }
            MdBlock::Code { text, .. } => {
                count += find_line_matches(code_body(text), query, case_sensitive).len();
            }
            MdBlock::Quote(inner) => {
                count += count_markdown_matches(inner, query, case_sensitive);
            }
            MdBlock::Table { headers, rows, .. } => {
                count += count_table_matches(headers, rows, query, case_sensitive);
            }
            MdBlock::Rule => {}
        }
    }
    count
}

fn count_paragraph_matches(lines: &[MdLine], query: &str, case_sensitive: bool) -> usize {
    lines.iter().map(|line| {
        find_line_matches(&join_spans_text(&line.spans), query, case_sensitive).len()
    }).sum()
}

fn count_table_matches(
    headers: &[Vec<MdInlineSpan>],
    rows: &[Vec<Vec<MdInlineSpan>>],
    query: &str,
    case_sensitive: bool,
) -> usize {
    headers.iter().chain(rows.iter().flatten()).map(|cell| {
        find_line_matches(&join_spans_text(cell), query, case_sensitive).len()
    }).sum()
}

fn code_body(text: &str) -> &str {
    text.strip_suffix('\n').unwrap_or(text)
}

fn join_spans_text(spans: &[MdInlineSpan]) -> String {
    let mut text = String::new();
    for span in spans {
        text.push_str(&span.text);
    }
    text
}

/// 计算 GFM 表格各列的最小推荐宽度（px），按列内容显示宽度比例分配权重，避免窄列被挤碎。
pub(crate) fn compute_table_column_widths(
    headers: &[Vec<MdInlineSpan>],
    rows: &[Vec<Vec<MdInlineSpan>>],
    col_count: usize,
) -> Vec<f32> {
    let col_count = col_count.max(1);
    let mut col_px = Vec::with_capacity(col_count);
    for col in 0..col_count {
        let header_w = headers
            .get(col)
            .map(|spans| spans_display_width(spans))
            .unwrap_or(0.0);
        let mut cell_widths: Vec<f32> = Vec::with_capacity(rows.len() + 1);
        if header_w > 0.0 {
            cell_widths.push(header_w);
        }
        for row in rows {
            if let Some(spans) = row.get(col) {
                let w = spans_display_width(spans);
                if w > 0.0 {
                    cell_widths.push(w);
                }
            }
        }
        let score = if cell_widths.is_empty() {
            10.0
        } else {
            cell_widths.sort_by(|a, b| a.total_cmp(b));
            let max_w = *cell_widths.last().unwrap_or(&10.0);
            let p75_idx = ((cell_widths.len() - 1) * 3) / 4;
            let p75_w = cell_widths[p75_idx];
            (p75_w.max(header_w) * 0.7 + max_w * 0.3).clamp(8.0, 44.0)
        };
        let min_px = (score * 7.4 + 24.0).clamp(84.0, 320.0);
        col_px.push(min_px);
    }
    col_px
}

fn spans_display_width(spans: &[MdInlineSpan]) -> f32 {
    let mut width = 0.0f32;
    for span in spans {
        for ch in span.text.chars() {
            width += if ch.is_ascii() { 1.0 } else { 1.8 };
        }
    }
    width
}

/// 渲染 Markdown 块序列（完整可配置入口：支持链接回调、代码块复制回调、标题锚点追踪与页内搜索高亮）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn render_markdown_blocks_ex(
    id_prefix: &str,
    blocks: &[MdBlock],
    on_link: Option<MdLinkHandler>,
    on_copy: Option<MdCopyHandler>,
    on_heading_paint: Option<MdHeadingBoundsTracker>,
    search: Option<MdSearchHighlight>,
    comfortable_reading: bool,
) -> gpui::Div {
    let mut seq = 0usize;
    let mut match_cursor = 0usize;
    let gap = if comfortable_reading {
        px(ui_theme::SPACE_4)
    } else {
        px(ui_theme::SPACE_1)
    };
    div()
        .flex()
        .flex_col()
        .gap(gap)
        .min_w(px(0.0))
        .children(blocks.iter().enumerate().map(|(block_idx, block)| {
            render_block(
                id_prefix,
                Some(block_idx),
                block,
                &mut seq,
                &mut match_cursor,
                on_link.as_ref(),
                on_copy.as_ref(),
                on_heading_paint.as_ref(),
                search.as_ref(),
                comfortable_reading,
            )
        }))
}

/// 渲染 Markdown 块序列并可选回传每个顶层 `Heading` 块的实际绘制边界（支撑 TOC 点击跳转）。
pub(crate) fn render_markdown_blocks_with_anchors(
    id_prefix: &str,
    blocks: &[MdBlock],
    on_link: Option<MdLinkHandler>,
    on_heading_paint: Option<MdHeadingBoundsTracker>,
    comfortable_reading: bool,
) -> gpui::Div {
    render_markdown_blocks_ex(
        id_prefix,
        blocks,
        on_link,
        None,
        on_heading_paint,
        None,
        comfortable_reading,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_block(
    id_prefix: &str,
    top_block_index: Option<usize>,
    block: &MdBlock,
    seq: &mut usize,
    match_cursor: &mut usize,
    on_link: Option<&MdLinkHandler>,
    on_copy: Option<&MdCopyHandler>,
    on_heading_paint: Option<&MdHeadingBoundsTracker>,
    search: Option<&MdSearchHighlight>,
    comfortable: bool,
) -> gpui::AnyElement {
    match block {
        MdBlock::Heading { level, spans } => {
            // 舒适阅读模式（Code Wiki）拉开标题字号阶梯，并为非首块 H2 增加顶部细分隔线作为章节换气点。
            let (size, top_margin, h2_divider, weight) = if comfortable {
                match level {
                    1 => (20.0, 12.0, false, FontWeight::BOLD),
                    2 => (16.5, 16.0, top_block_index != Some(0), FontWeight::BOLD),
                    3 => (14.5, 10.0, false, FontWeight::SEMIBOLD),
                    _ => (13.5, 6.0, false, FontWeight::SEMIBOLD),
                }
            } else {
                let s = match level {
                    1 => 15.0,
                    2 => 13.0,
                    _ => 12.0,
                };
                (s, 4.0, false, FontWeight::BOLD)
            };
            let id = next_id(id_prefix, "h", seq);
            let mut heading_div = div()
                .relative()
                .flex_none()
                .mt(px(top_margin))
                .when(h2_divider, |this| {
                    this.pt(px(12.0))
                        .border_t_1()
                        .border_color(rgb(ui_theme::BORDER_MUTED))
                })
                .text_size(px(size))
                .font_weight(weight)
                .text_color(rgb(ui_theme::CONTENT_PRIMARY))
                .child(md_styled_text(id, spans, on_link, search, match_cursor));
            if let (Some(block_idx), Some(tracker)) = (top_block_index, on_heading_paint) {
                let tracker = Arc::clone(tracker);
                heading_div = heading_div.child(
                    gpui::canvas(
                        |bounds, _, _| bounds,
                        move |bounds, _, _, _| {
                            tracker(block_idx, bounds);
                        },
                    )
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .size(px(0.0)),
                );
            }
            heading_div.into_any_element()
        }
        MdBlock::Paragraph(lines) => render_paragraph(
            id_prefix, lines, seq, match_cursor, on_link, search, comfortable,
        ),
        MdBlock::Code { lang, text } => render_code_block(
            id_prefix,
            lang,
            text,
            seq,
            match_cursor,
            on_copy,
            search,
            comfortable,
        ),
        MdBlock::Quote(blocks) => {
            let children = blocks.iter().map(|inner| {
                render_block(
                    id_prefix,
                    None,
                    inner,
                    seq,
                    match_cursor,
                    on_link,
                    on_copy,
                    None,
                    search,
                    comfortable,
                )
            });
            if comfortable {
                // 舒适阅读模式采用 Nuxt/Mintlify 风格 Callout：1px 细外环 + 独立左缘 3px 主色强调条。
                div()
                    .flex_none()
                    .flex()
                    .w_full()
                    .min_w(px(0.0))
                    .rounded(px(ui_theme::RADIUS_MD))
                    .border_1()
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .bg(rgb(ui_theme::WB_SECTION_HEADER))
                    .overflow_hidden()
                    .child(div().flex_none().w(px(3.0)).bg(rgb(ui_theme::PRIMARY)))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex_col()
                            .gap(px(6.0))
                            .px(px(14.0))
                            .py(px(10.0))
                            .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                            .children(children),
                    )
                    .into_any_element()
            } else {
                div()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pl_2()
                    .py_1()
                    .border_l(px(2.0))
                    .border_color(rgb(ui_theme::BORDER_MUTED))
                    .text_color(rgb(ui_theme::CONTENT_SECONDARY))
                    .children(children)
                    .into_any_element()
            }
        }
        MdBlock::Table {
            alignments,
            headers,
            rows,
        } => render_table(
            id_prefix,
            alignments,
            headers,
            rows,
            0..rows.len(),
            &TableLayout::new(headers, rows, false),
            seq,
            match_cursor,
            on_link,
            search,
            comfortable,
        ),
        MdBlock::Rule => div()
            .flex_none()
            .my_1()
            .h(px(1.0))
            .bg(rgb(ui_theme::BORDER_MUTED))
            .into_any_element(),
    }
}

const READING_LINE_GAP: f32 = 4.0;

fn render_paragraph(
    id_prefix: &str,
    lines: &[MdLine],
    seq: &mut usize,
    match_cursor: &mut usize,
    on_link: Option<&MdLinkHandler>,
    search: Option<&MdSearchHighlight>,
    comfortable: bool,
) -> gpui::AnyElement {
    let line_h = if comfortable { 23.0 } else { 18.0 };
    let text_sz = if comfortable { 14.0 } else { 12.0 };
    div()
        .flex()
        .flex_col()
        .gap(px(if comfortable { READING_LINE_GAP } else { 0.0 }))
        .min_w(px(0.0))
        .text_size(px(text_sz))
        .children(lines.iter().map(|line| {
            let id = next_id(id_prefix, "p", seq);
            render_line(id, line, line_h, on_link, search, match_cursor)
        }))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_code_block(
    id_prefix: &str,
    lang: &str,
    text: &str,
    seq: &mut usize,
    match_cursor: &mut usize,
    on_copy: Option<&MdCopyHandler>,
    search: Option<&MdSearchHighlight>,
    comfortable: bool,
) -> gpui::AnyElement {
    let id = next_id(id_prefix, "code", seq);
    let copy_id = next_id(id_prefix, "code-copy", seq);
    let body = code_body(text);
    let (ranges, offset) = markdown_search_ranges(body, search, match_cursor);
    let (content, anchor) = code_text_element(id, body, ranges, offset, search);
    let copy_text = body.to_string();
    render_code_frame(
        lang, copy_id, move || copy_text.clone(), on_copy, content, anchor, comfortable, true, true,
    )
}

fn code_text_element(
    id: String,
    body: &str,
    ranges: Vec<(Range<usize>, bool)>,
    offset: Option<usize>,
    search: Option<&MdSearchHighlight>,
) -> (gpui::AnyElement, Option<gpui::AnyElement>) {
    if ranges.is_empty() && offset.is_none() {
        return (gpui_kit::base::SelectableText::new(id, body.to_string()).into_any_element(), None);
    }
    let highlights = ranges.into_iter().map(|(range, active)| {
        (range, search_style(HighlightStyle::default(), active))
    });
    let styled = StyledText::new(body.to_string()).with_highlights(highlights);
    let anchor = active_match_anchor(&styled, search, offset);
    (styled.into_any_element(), anchor)
}

#[allow(clippy::too_many_arguments)]
fn render_code_frame(
    lang: &str,
    copy_id: String,
    copy_text: impl Fn() -> String + 'static,
    on_copy: Option<&MdCopyHandler>,
    code_body_el: gpui::AnyElement,
    match_anchor: Option<gpui::AnyElement>,
    comfortable: bool,
    first: bool,
    last: bool,
) -> gpui::AnyElement {
    let is_mermaid = comfortable && lang.eq_ignore_ascii_case("mermaid");
    let radius = if comfortable {
        ui_theme::RADIUS_MD
    } else {
        ui_theme::RADIUS_SM
    };
    let mut container = div()
        .relative()
        .flex_none()
        .flex()
        .flex_col()
        .border_l_1()
        .border_r_1()
        .when(first, |this| this.mt_1().rounded_t(px(radius)).border_t_1())
        .when(last, |this| this.mb_1().rounded_b(px(radius)).border_b_1())
        .border_color(rgb(if is_mermaid {
            ui_theme::BORDER_STRONG
        } else {
            ui_theme::BORDER_MUTED
        }))
        .bg(rgb(ui_theme::SURFACE_SUNKEN))
        .overflow_hidden();

    if first && (comfortable || !lang.is_empty()) {
        container = container.child(code_header(lang, copy_id, copy_text, on_copy, comfortable, is_mermaid));
    }
    let padding_y = px(if comfortable { 10.0 } else { 4.0 });
    container = container.child(
        div()
            .px(px(if comfortable { 14.0 } else { 8.0 }))
            .when(first, |this| this.pt(padding_y))
            .when(last, |this| this.pb(padding_y))
            .font_family("Consolas")
            .text_size(px(if comfortable { 12.5 } else { 11.0 }))
            .line_height(px(if comfortable { 19.5 } else { 16.0 }))
            .cursor_text()
            .child(code_body_el),
    );

    container.children(match_anchor).into_any_element()
}

fn code_header(
    lang: &str,
    copy_id: String,
    copy_text: impl Fn() -> String + 'static,
    on_copy: Option<&MdCopyHandler>,
    comfortable: bool,
    is_mermaid: bool,
) -> gpui::Div {
    let copy_handler = on_copy.cloned();
    let copy_btn = div()
        .debug_selector(|| copy_id.clone())
        .id(gpui::SharedString::from(copy_id))
        .flex_none()
        .px(px(7.0))
        .py(px(1.5))
        .rounded(px(ui_theme::RADIUS_XS))
        .border_1()
        .border_color(rgb(ui_theme::BORDER_MUTED))
        .bg(rgb(ui_theme::SURFACE_RAISED))
        .text_size(px(10.5))
        .text_color(rgb(ui_theme::CONTENT_SECONDARY))
        .cursor_pointer()
        .hover(|this| {
            this.bg(rgb(ui_theme::STATE_HOVER))
                .text_color(rgb(ui_theme::CONTENT_PRIMARY))
        })
        .tooltip(|_w, cx| tooltip_text(khaslana::ui_i18n::text(messages::COPY_CODE_TOOLTIP), cx))
        .on_click(move |_ev, _win, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copy_text()));
            if let Some(cb) = &copy_handler {
                cb(cx);
            }
        })
        .child(khaslana::ui_i18n::text(messages::COPY_CODE));

    let header_title = if is_mermaid {
        khaslana::ui_i18n::text(messages::MERMAID_FALLBACK_TITLE).to_string()
    } else if !lang.is_empty() {
        lang.to_lowercase()
    } else {
        "text".to_string()
    };

    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .px(px(if comfortable { 12.0 } else { 8.0 }))
        .py(px(5.0))
        .bg(rgb(ui_theme::WB_SECTION_HEADER))
        .border_b_1()
        .border_color(rgb(ui_theme::BORDER_MUTED))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .min_w(px(0.0))
                .child(
                    div()
                        .flex_none()
                        .font_family("Consolas")
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(if is_mermaid {
                            ui_theme::PRIMARY
                        } else {
                            ui_theme::CONTENT_SECONDARY
                        }))
                        .child(header_title),
                )
                .when(is_mermaid, |this| {
                    this.child(
                        div()
                            .min_w(px(0.0))
                            .text_size(px(10.5))
                            .text_color(rgb(ui_theme::CONTENT_TERTIARY))
                            .truncate()
                            .child(khaslana::ui_i18n::text(messages::MERMAID_FALLBACK_HINT)),
                    )
                }),
        )
        .child(copy_btn)
}

#[derive(Debug)]
struct TableLayout {
    widths: Vec<f32>,
    scroll: Option<gpui::ScrollHandle>,
}

impl TableLayout {
    fn new(headers: &[Vec<MdInlineSpan>], rows: &[Vec<Vec<MdInlineSpan>>], split: bool) -> Self {
        let cols = headers.len().max(rows.iter().map(Vec::len).max().unwrap_or(0));
        Self {
            widths: compute_table_column_widths(headers, rows, cols),
            // 所有分段共用横向偏移，避免滚动某一段时与相邻段错列。
            scroll: split.then(gpui::ScrollHandle::new),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_table(
    id_prefix: &str,
    alignments: &[MdTableAlign],
    headers: &[Vec<MdInlineSpan>],
    rows: &[Vec<Vec<MdInlineSpan>>],
    range: Range<usize>,
    layout: &TableLayout,
    seq: &mut usize,
    match_cursor: &mut usize,
    on_link: Option<&MdLinkHandler>,
    search: Option<&MdSearchHighlight>,
    comfortable: bool,
) -> gpui::AnyElement {
    let first = range.start == 0;
    let last = range.end == rows.len();
    let col_widths = &layout.widths;
    let col_count = col_widths.len();
    let cell_px = if comfortable { 12.0 } else { 8.0 };
    let cell_py = if comfortable { 8.0 } else { 5.0 };
    let font_sz = if comfortable { 12.5 } else { 11.5 };

    let total_min_px: f32 = col_widths.iter().sum();
    let horizontal_scroll = total_min_px > 680.0 || col_count >= 5;
    let total_weight = total_min_px.max(1.0);

    let mut table = div()
        .flex_none()
        .flex()
        .flex_col()
        .w_full()
        .border_l_1()
        .border_r_1()
        .when(first, |this| this.rounded_t(px(ui_theme::RADIUS_MD)).border_t_1())
        .when(last, |this| this.rounded_b(px(ui_theme::RADIUS_MD)).border_b_1())
        .border_color(rgb(ui_theme::BORDER_MUTED))
        .overflow_hidden()
        .text_size(px(font_sz));
    if horizontal_scroll {
        table = table.min_w(px(total_min_px));
    } else {
        table = table.min_w(px(0.0));
    }

    if first && !headers.is_empty() {
        let mut head_row = div()
            .flex()
            .w_full()
            .bg(rgb(ui_theme::WB_SECTION_HEADER))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(ui_theme::CONTENT_PRIMARY));
        for col in 0..col_count {
            let cell_spans = headers.get(col).map(Vec::as_slice).unwrap_or(&[]);
            let id = next_id(id_prefix, "th", seq);
            let align = alignments.get(col).copied().unwrap_or_default();
            let col_px = col_widths.get(col).copied().unwrap_or(100.0);
            head_row = head_row.child(table_cell(
                id,
                cell_spans,
                align,
                col > 0,
                cell_px,
                cell_py,
                col_px,
                col_px / total_weight,
                horizontal_scroll,
                on_link,
                search,
                match_cursor,
            ));
        }
        table = table.child(head_row);
    }

    for row in &rows[range] {
        let mut row_div = div()
            .flex()
            .w_full()
            .border_t_1()
            .border_color(rgb(ui_theme::BORDER_MUTED))
            .bg(rgb(ui_theme::WB_PANEL))
            .text_color(rgb(ui_theme::CONTENT_PRIMARY));
        for col in 0..col_count {
            let cell_spans = row.get(col).map(Vec::as_slice).unwrap_or(&[]);
            let id = next_id(id_prefix, "td", seq);
            let align = alignments.get(col).copied().unwrap_or_default();
            let col_px = col_widths.get(col).copied().unwrap_or(100.0);
            row_div = row_div.child(table_cell(
                id,
                cell_spans,
                align,
                col > 0,
                cell_px,
                cell_py,
                col_px,
                col_px / total_weight,
                horizontal_scroll,
                on_link,
                search,
                match_cursor,
            ));
        }
        table = table.child(row_div);
    }

    if horizontal_scroll {
        let scroll_id = next_id(id_prefix, "tbl-x", seq);
        div()
            .id(gpui::SharedString::from(scroll_id))
            .flex_none()
            .w_full()
            .min_w(px(0.0))
            .overflow_x_scroll()
            .when_some(layout.scroll.as_ref(), |this, handle| this.track_scroll(handle))
            .child(table)
            .into_any_element()
    } else {
        table.into_any_element()
    }
}

#[allow(clippy::too_many_arguments)]
fn table_cell(
    id: String,
    spans: &[MdInlineSpan],
    align: MdTableAlign,
    left_border: bool,
    pad_x: f32,
    pad_y: f32,
    min_px: f32,
    width_fraction: f32,
    fixed_scroll: bool,
    on_link: Option<&MdLinkHandler>,
    search: Option<&MdSearchHighlight>,
    match_cursor: &mut usize,
) -> gpui::Div {
    let mut cell = div()
        .px(px(pad_x))
        .py(px(pad_y))
        .line_height(px(18.0));
    if fixed_scroll {
        cell = cell.flex_none().w(px(min_px));
    } else {
        cell = cell.w(gpui::relative(width_fraction)).min_w(px(0.0));
    }
    if left_border {
        cell = cell.border_l_1().border_color(rgb(ui_theme::BORDER_MUTED));
    }
    cell = match align {
        MdTableAlign::Center => cell.text_center(),
        MdTableAlign::Right => cell.text_right(),
        MdTableAlign::Left => cell.text_left(),
    };
    cell.child(md_styled_text(id, spans, on_link, search, match_cursor))
}

fn render_line(
    id: String,
    line: &MdLine,
    line_h: f32,
    on_link: Option<&MdLinkHandler>,
    search: Option<&MdSearchHighlight>,
    match_cursor: &mut usize,
) -> gpui::Div {
    div()
        .flex_none()
        .min_w(px(0.0))
        .pl(px(line.indent as f32 * 14.0))
        .line_height(px(line_h))
        .child(md_styled_text(id, &line.spans, on_link, search, match_cursor))
}

/// 行内 span 序列 → 整行一个 `StyledText`（无链接或禁用交互）或 `InteractiveText`（有链接且启用交互）。
fn md_styled_text(
    id: String,
    spans: &[MdInlineSpan],
    on_link: Option<&MdLinkHandler>,
    search: Option<&MdSearchHighlight>,
    match_cursor: &mut usize,
) -> gpui::AnyElement {
    if spans.is_empty() {
        return div().into_any_element();
    }
    let interactive_enabled = on_link.is_some();
    let mut text = String::new();
    let mut base_highlights = Vec::new();
    let mut clickable_ranges: Vec<Range<usize>> = Vec::new();
    let mut clickable_urls: Vec<String> = Vec::new();

    for span in spans {
        let start = text.len();
        text.push_str(&span.text);
        let end = text.len();
        if end <= start {
            continue;
        }
        base_highlights.push((start..end, span_highlight(span, interactive_enabled)));
        if interactive_enabled
            && let Some(url) = span.link.as_ref()
            && !url.is_empty()
        {
            clickable_ranges.push(start..end);
            clickable_urls.push(url.clone());
        }
    }

    let (match_ranges, active_offset) = markdown_search_ranges(&text, search, match_cursor);
    let highlights = if match_ranges.is_empty() {
        base_highlights
    } else {
        merge_search_highlights(&base_highlights, &match_ranges)
    };

    let styled = StyledText::new(text).with_highlights(highlights);
    let match_anchor = active_match_anchor(&styled, search, active_offset);
    let text_el: gpui::AnyElement = if let Some(handler) = on_link
        && !clickable_ranges.is_empty()
    {
        let handler = Arc::clone(handler);
        InteractiveText::new(gpui::SharedString::from(id), styled)
            .on_click(clickable_ranges, move |range_ix, window, cx| {
                if let Some(url) = clickable_urls.get(range_ix) {
                    handler(url, window, cx);
                }
            })
            .into_any_element()
    } else {
        styled.into_any_element()
    };

    if let Some(anchor) = match_anchor {
        return div()
            .relative()
            .min_w(px(0.0))
            .child(text_el)
            .child(anchor)
            .into_any_element();
    }

    text_el
}

/// 按文档顺序编号，定位偏移与高亮都使用渲染原文的 UTF-8 字节坐标。
fn markdown_search_ranges(
    text: &str,
    search: Option<&MdSearchHighlight>,
    match_cursor: &mut usize,
) -> (Vec<(Range<usize>, bool)>, Option<usize>) {
    let Some(search) = search else {
        return (Vec::new(), None);
    };
    let mut active_offset = None;
    let ranges = find_line_matches(text, &search.query, search.case_sensitive)
        .into_iter()
        .map(|range| {
            let active = *match_cursor == search.active_match;
            *match_cursor += 1;
            if active {
                // GPUI 将软换行边界归到上一行，取首字符之后的插入点才能落在命中行。
                active_offset = text[range.clone()].chars().next().map(|ch| {
                    if ch == '\n' { range.start } else { range.start + ch.len_utf8() }
                });
            }
            (range, active)
        })
        .collect();
    (ranges, active_offset)
}

fn active_match_anchor(
    styled: &StyledText,
    search: Option<&MdSearchHighlight>,
    offset: Option<usize>,
) -> Option<gpui::AnyElement> {
    let offset = offset?;
    let search = search?;
    let active_idx = search.active_match;
    let tracker = Arc::clone(&search.on_match_paint);
    let layout = styled.layout().clone();
    Some(
        gpui::canvas(
            |_, _, _| (),
            move |mut bounds, _, _, _| {
                // 到绘制阶段才有实际换行、内边距和滚动偏移，不能用代码块顶边估算。
                if let Some(position) = layout.position_for_index(offset) {
                    bounds.origin = position;
                    tracker(active_idx, bounds);
                }
            },
        )
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size(px(0.0))
        .into_any_element(),
    )
}

fn search_style(mut style: HighlightStyle, active: bool) -> HighlightStyle {
    let bg = if active {
        ui_theme::CODE_SEARCH_CURRENT_BG
    } else {
        ui_theme::CODE_SEARCH_MATCH_BG
    };
    style.background_color = Some(rgba(bg).into());
    style
}

/// 两组区间各自有序且互不重叠。每个端点只经过一次，跨 span 命中只覆盖背景。
pub(crate) fn merge_search_highlights(
    mut base: &[(Range<usize>, HighlightStyle)],
    mut matches: &[(Range<usize>, bool)],
) -> Vec<(Range<usize>, HighlightStyle)> {
    fn at<T: Copy>(ranges: &mut &[(Range<usize>, T)], pos: usize) -> (Option<T>, Option<usize>) {
        while let Some(((range, value), rest)) = ranges.split_first() {
            if pos < range.start {
                return (None, Some(range.start));
            }
            if pos < range.end {
                return (Some(*value), Some(range.end));
            }
            *ranges = rest;
        }
        (None, None)
    }

    let mut out = Vec::with_capacity(base.len() + matches.len());
    let mut start = base.first().map(|(r, _)| r.start)
        .into_iter()
        .chain(matches.first().map(|(r, _)| r.start))
        .min();
    while let Some(pos) = start {
        let (style, base_edge) = at(&mut base, pos);
        let (active, match_edge) = at(&mut matches, pos);
        start = base_edge.into_iter().chain(match_edge).min();
        if let Some(end) = start {
            let mut style = style.unwrap_or_default();
            if let Some(active) = active {
                style = search_style(style, active);
            }
            out.push((pos..end, style));
        }
    }
    out
}

fn span_highlight(span: &MdInlineSpan, interactive_links: bool) -> HighlightStyle {
    let mut style = HighlightStyle::default();
    if span.bold {
        style.font_weight = Some(FontWeight::BOLD);
    }
    if span.italic {
        style.font_style = Some(FontStyle::Italic);
    }
    if span.strike {
        style.strikethrough = Some(StrikethroughStyle::default());
    }
    if interactive_links && span.link.is_some() {
        style.color = Some(rgb(ui_theme::PRIMARY).into());
        style.underline = Some(UnderlineStyle {
            thickness: px(1.0),
            color: Some(rgb(ui_theme::PRIMARY).into()),
            wavy: false,
        });
        if span.code {
            style.background_color = Some(rgb(ui_theme::PRIMARY_SUBTLE).into());
        }
    } else if span.code {
        style.background_color = Some(rgb(ui_theme::SURFACE_SUNKEN).into());
        style.color = Some(rgb(ui_theme::PRIMARY).into());
    } else if span.muted {
        style.color = Some(rgb(ui_theme::CONTENT_SECONDARY).into());
    }
    style
}

fn next_id(prefix: &str, tag: &str, seq: &mut usize) -> String {
    let id = *seq;
    *seq += 1;
    format!("{prefix}-{tag}-{id}")
}

#[cfg(test)]
#[path = "tests/markdown_view.rs"]
mod tests;
