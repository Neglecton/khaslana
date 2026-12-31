//! Wiki 列表只缓存原文和分段索引。滚动时 GPUI 可以按任意顺序请求行，不能依赖上一行已渲染。

use super::*;
use std::cell::RefCell;
use std::rc::Rc;

// 限制每次测量创建的元素数。表格每行有多个单元格，分组比纯文本更小。
const TEXT_LINES: usize = 16;
const TABLE_ROWS: usize = 8;

#[derive(Clone, Debug)]
pub(crate) struct MdRows {
    blocks: Arc<Vec<MdBlock>>,
    rows: Rc<Vec<Row>>,
}

#[derive(Debug)]
struct Row {
    block: usize,
    part: Part,
}

#[derive(Debug)]
enum Part {
    Whole,
    Paragraph(Range<usize>),
    Table(Range<usize>, Rc<TableLayout>),
    Code(CodeChunk),
}

impl MdRows {
    pub(crate) fn new(blocks: Arc<Vec<MdBlock>>) -> Self {
        let mut rows = Vec::with_capacity(blocks.len());
        for (block, source) in blocks.iter().enumerate() {
            let mut push = |part| rows.push(Row { block, part });
            match source {
                MdBlock::Paragraph(lines) if lines.len() > TEXT_LINES => {
                    for start in (0..lines.len()).step_by(TEXT_LINES) {
                        push(Part::Paragraph(start..(start + TEXT_LINES).min(lines.len())));
                    }
                }
                MdBlock::Table { headers, rows, .. } => {
                    let layout = Rc::new(TableLayout::new(headers, rows, rows.len() > TABLE_ROWS));
                    // 仅有表头的表格也占一项。
                    for start in (0..rows.len().max(1)).step_by(TABLE_ROWS) {
                        let range = start..(start + TABLE_ROWS).min(rows.len());
                        push(Part::Table(range, Rc::clone(&layout)));
                    }
                }
                MdBlock::Code { text, .. } => {
                    let body = code_body(text);
                    let mut ends = body.match_indices('\n').skip(TEXT_LINES - 1)
                        .step_by(TEXT_LINES).map(|(i, _)| i).peekable();
                    if ends.peek().is_none() {
                        push(Part::Whole);
                        continue;
                    }
                    let mut start = 0;
                    let multiline = Rc::new(RefCell::new(None));
                    for (group, end) in ends.chain([body.len()]).enumerate() {
                        push(Part::Code(CodeChunk {
                            bytes: start..end,
                            first_line: group * TEXT_LINES + 1,
                            multiline: Rc::clone(&multiline),
                        }));
                        start = end + 1;
                    }
                }
                _ => push(Part::Whole),
            }
        }
        Self { blocks, rows: Rc::new(rows) }
    }

    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    pub(crate) fn heading_row(&self, block_index: usize) -> Option<usize> {
        if !matches!(self.blocks.get(block_index), Some(MdBlock::Heading { .. })) {
            return None;
        }
        self.rows.binary_search_by_key(&block_index, |row| row.block).ok()
    }

    /// 第 i 项是第 i 行之前的命中数，末项是全文命中数。页头不参与编号。
    pub(crate) fn search_offsets(&self, query: &str, case_sensitive: bool) -> Vec<usize> {
        if query.is_empty() {
            return vec![0; self.len() + 1];
        }
        let mut offsets = Vec::with_capacity(self.len() + 1);
        let mut total = 0;
        offsets.push(total);
        for row in self.rows.iter() {
            total += match (&row.part, &self.blocks[row.block]) {
                (Part::Whole, block) => {
                    count_markdown_matches(std::slice::from_ref(block), query, case_sensitive)
                }
                (Part::Paragraph(range), MdBlock::Paragraph(lines)) => {
                    count_paragraph_matches(&lines[range.clone()], query, case_sensitive)
                }
                (Part::Table(range, _), MdBlock::Table { headers, rows, .. }) => {
                    let header = if range.start == 0 { headers.as_slice() } else { &[] };
                    count_table_matches(header, &rows[range.clone()], query, case_sensitive)
                }
                (Part::Code(chunk), MdBlock::Code { text, .. }) => {
                    let body = code_body(text);
                    if query.contains('\n') {
                        let hits = chunk.multiline_hits(body, query, case_sensitive);
                        hits.partition_point(|hit| hit.start <= chunk.bytes.end)
                            - hits.partition_point(|hit| hit.start < chunk.bytes.start)
                    } else {
                        find_line_matches(&body[chunk.bytes.clone()], query, case_sensitive).len()
                    }
                }
                _ => unreachable!("分段与原始块类型不一致"),
            };
            offsets.push(total);
        }
        offsets
    }

    pub(crate) fn render(
        &self,
        index: usize,
        id_prefix: &str,
        on_link: Option<&MdLinkHandler>,
        on_copy: Option<&MdCopyHandler>,
        search: Option<&MdSearchHighlight>,
        match_offset: usize,
    ) -> gpui::AnyElement {
        let Some(row) = self.rows.get(index) else {
            return div().into_any_element();
        };
        let prefix = format!("{id_prefix}-row-{index}");
        let mut seq = 0;
        let mut cursor = match_offset;
        let content = match (&row.part, &self.blocks[row.block]) {
            (Part::Whole, block) => render_block(
                &prefix, Some(row.block), block, &mut seq, &mut cursor, on_link, on_copy, None, search, true,
            ),
            (Part::Paragraph(range), MdBlock::Paragraph(lines)) => render_paragraph(
                &prefix, &lines[range.clone()], &mut seq, &mut cursor, on_link, search, true,
            ),
            (Part::Table(range, layout), MdBlock::Table { alignments, headers, rows }) => render_table(
                &prefix, alignments, headers, rows, range.clone(), layout, &mut seq, &mut cursor,
                on_link, search, true,
            ),
            (Part::Code(chunk), MdBlock::Code { lang, text }) => {
                let body = code_body(text);
                let (content, anchor) = chunk.render_lines(&prefix, body, search, &mut cursor);
                // 闭包只持有共享原文。点击时才拷贝整块，避免重绘首段就复制几万行。
                let blocks = Arc::clone(&self.blocks);
                let block = row.block;
                let copy = move || {
                    let MdBlock::Code { text, .. } = &blocks[block] else { unreachable!() };
                    code_body(text).to_owned()
                };
                render_code_frame(
                    lang, next_id(&prefix, "code-copy", &mut seq), copy, on_copy, content, anchor,
                    true, chunk.bytes.start == 0, chunk.bytes.end == body.len(),
                )
            }
            _ => unreachable!("分段与原始块类型不一致"),
        };
        // 用内边距计入列表测量。续段只恢复原段落行间距，代码和表格的边框连续。
        let gap = match self.rows.get(index + 1) {
            None => 0.0,
            Some(next) if next.block != row.block => ui_theme::SPACE_4,
            Some(_) if matches!(row.part, Part::Paragraph(_)) => READING_LINE_GAP,
            _ => 0.0,
        };
        div().flex().flex_col().w_full().min_w(px(0.0)).pb(px(gap))
            .child(content).into_any_element()
    }
}

#[derive(Debug)]
struct CodeChunk {
    // 不包含段末分隔换行，保留空白行及原文 UTF-8 字节位置。
    bytes: Range<usize>,
    first_line: usize,
    multiline: Rc<RefCell<Option<MultilineHits>>>,
}

#[derive(Debug)]
struct MultilineHits {
    query: String,
    case_sensitive: bool,
    ranges: Rc<Vec<Range<usize>>>,
}

impl CodeChunk {
    // 仅含换行的查询需要跨段匹配。整块一次查找，重复前缀等重叠情形也遵守原来的非重叠规则。
    fn multiline_hits(&self, body: &str, query: &str, case_sensitive: bool) -> Rc<Vec<Range<usize>>> {
        let mut cache = self.multiline.borrow_mut();
        if let Some(hits) = cache.as_ref()
            && hits.query == query && hits.case_sensitive == case_sensitive
        {
            return Rc::clone(&hits.ranges);
        }
        let ranges = Rc::new(find_line_matches(body, query, case_sensitive));
        *cache = Some(MultilineHits {
            query: query.to_owned(), case_sensitive, ranges: Rc::clone(&ranges),
        });
        ranges
    }

    fn render_lines(
        &self,
        prefix: &str,
        body: &str,
        search: Option<&MdSearchHighlight>,
        cursor: &mut usize,
    ) -> (gpui::AnyElement, Option<gpui::AnyElement>) {
        let multiline = search.filter(|s| s.query.contains('\n'))
            .map(|s| self.multiline_hits(body, &s.query, s.case_sensitive));
        let mut content = div().flex().flex_col().min_w(px(0.0));
        let mut anchor = None;
        let mut start = self.bytes.start;
        for (i, line) in body[self.bytes.clone()].split('\n').enumerate() {
            let (ranges, offset) = if let (Some(hits), Some(search)) = (&multiline, search) {
                multiline_ranges(hits, start, line, search.active_match, cursor)
            } else {
                markdown_search_ranges(line, search, cursor)
            };
            let number = self.first_line + i;
            let id = format!("{prefix}-code-{number}");
            let (text, marker) = code_text_element(id, line, ranges, offset, search);
            if marker.is_some() {
                anchor = marker;
            }
            content = content.child(
                div().flex().min_w(px(0.0)).min_h(px(18.0)).gap(px(12.0))
                    .child(div().flex_none().w(px(42.0)).text_right()
                        .text_color(rgb(ui_theme::CONTENT_TERTIARY)).child(number.to_string()))
                    .child(div().flex_1().min_w(px(0.0)).child(text)),
            );
            start += line.len() + 1;
        }
        (content.into_any_element(), anchor)
    }
}

/// 跨行命中只在起始行编号和定位，后续行延续同一次命中的背景色。
fn multiline_ranges(
    hits: &[Range<usize>],
    start: usize,
    line: &str,
    active_match: usize,
    cursor: &mut usize,
) -> (Vec<(Range<usize>, bool)>, Option<usize>) {
    let mut ranges = Vec::new();
    let mut offset = None;
    let first = hits.partition_point(|hit| hit.end <= start);
    for hit in &hits[first..] {
        if hit.start > start + line.len() {
            break;
        }
        let from = hit.start.saturating_sub(start);
        let to = (hit.end - start).min(line.len());
        let active = if hit.start < start {
            cursor.checked_sub(1) == Some(active_match)
        } else {
            let active = *cursor == active_match;
            *cursor += 1;
            if active {
                offset = Some(from + line[from..].chars().next().map_or(0, char::len_utf8));
            }
            active
        };
        if from < to {
            ranges.push((from..to, active));
        }
    }
    (ranges, offset)
}
