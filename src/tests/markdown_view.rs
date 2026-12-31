use super::*;

fn plain(text: &str) -> MdInlineSpan {
    MdInlineSpan {
        text: text.to_string(),
        ..Default::default()
    }
}

// 所有块的行内 span 拼接应还原全部文字内容（渲染不能吞字）。
fn all_block_text(blocks: &[MdBlock]) -> String {
    let mut out = String::new();
    for block in blocks {
        match block {
            MdBlock::Heading { spans, .. } => {
                for span in spans {
                    out.push_str(&span.text);
                }
            }
            MdBlock::Paragraph(lines) => {
                for line in lines {
                    for span in &line.spans {
                        out.push_str(&span.text);
                    }
                    out.push('\n');
                }
            }
            MdBlock::Code { text, .. } => out.push_str(text),
            MdBlock::Quote(inner) => out.push_str(&all_block_text(inner)),
            MdBlock::Table { headers, rows, .. } => {
                for cell in headers {
                    for span in cell {
                        out.push_str(&span.text);
                    }
                    out.push(' ');
                }
                for row in rows {
                    for cell in row {
                        for span in cell {
                            out.push_str(&span.text);
                        }
                        out.push(' ');
                    }
                }
            }
            MdBlock::Rule => {}
        }
    }
    out
}

#[test]
fn empty_input_yields_no_blocks() {
    assert!(parse_markdown_blocks("").is_empty());
}

#[test]
fn heading_levels_parsed() {
    let blocks = parse_markdown_blocks("# 标题一\n\n### 标题三");
    assert_eq!(
        blocks,
        vec![
            MdBlock::Heading {
                level: 1,
                spans: vec![plain("标题一")],
            },
            MdBlock::Heading {
                level: 3,
                spans: vec![plain("标题三")],
            },
        ]
    );
}

#[test]
fn softbreak_splits_lines_within_paragraph() {
    let blocks = parse_markdown_blocks("第一行\n第二行");
    assert_eq!(blocks.len(), 1);
    match &blocks[0] {
        MdBlock::Paragraph(lines) => {
            assert_eq!(lines.len(), 2);
            assert_eq!(lines[0].spans, vec![plain("第一行")]);
            assert_eq!(lines[1].spans, vec![plain("第二行")]);
        }
        _ => panic!("应为段落"),
    }
}

#[test]
fn bold_italic_strike_and_inline_code_styles() {
    let blocks = parse_markdown_blocks("普通 **加粗** *斜体* ~~删除~~ `代码`");
    let MdBlock::Paragraph(lines) = &blocks[0] else {
        panic!("应为段落")
    };
    let spans = &lines[0].spans;
    // 相邻同样式已合并；逐个校验样式标记
    let bold = spans.iter().find(|s| s.text == "加粗").unwrap();
    assert!(bold.bold && !bold.italic && !bold.code);
    let italic = spans.iter().find(|s| s.text == "斜体").unwrap();
    assert!(italic.italic && !italic.bold);
    let strike = spans.iter().find(|s| s.text == "删除").unwrap();
    assert!(strike.strike);
    let code = spans.iter().find(|s| s.text == "代码").unwrap();
    assert!(code.code && !code.bold && !code.italic);
}

#[test]
fn fenced_code_block_keeps_lines() {
    let blocks = parse_markdown_blocks("前文\n\n```rust\nfn a() {\n    1\n}\n```\n\n后文");
    assert_eq!(blocks.len(), 3);
    match &blocks[1] {
        MdBlock::Code { lang, text } => {
            assert_eq!(lang, "rust");
            assert_eq!(text, "fn a() {\n    1\n}\n");
        }
        _ => panic!("第二块应为代码块"),
    }
}

#[test]
fn unordered_list_markers_and_indent() {
    let blocks = parse_markdown_blocks("- 甲\n- 乙\n  - 乙.一\n- 丙");
    assert_eq!(blocks.len(), 1);
    let MdBlock::Paragraph(lines) = &blocks[0] else {
        panic!("列表应扁平化为单段多行")
    };
    assert_eq!(lines.len(), 4);
    // 前缀是行首 muted span
    assert_eq!(lines[0].spans[0].text, "• ");
    assert!(lines[0].spans[0].muted);
    assert_eq!(lines[0].spans[1].text, "甲");
    assert_eq!(lines[0].indent, 1);
    // 嵌套项缩进加深
    assert_eq!(lines[2].indent, 2);
    assert_eq!(lines[2].spans[1].text, "乙.一");
}

#[test]
fn ordered_list_uses_numbered_markers() {
    let blocks = parse_markdown_blocks("3. 第三\n4. 第四");
    let MdBlock::Paragraph(lines) = &blocks[0] else {
        panic!("应为段落")
    };
    assert_eq!(lines[0].spans[0].text, "3. ");
    assert_eq!(lines[1].spans[0].text, "4. ");
}

#[test]
fn block_quote_wraps_inner_blocks() {
    let blocks = parse_markdown_blocks("> 引用文本\n\n正文");
    assert_eq!(blocks.len(), 2);
    match &blocks[0] {
        MdBlock::Quote(inner) => {
            // all_block_text 对段内每行追加换行（行间分隔），引用内单行
            // 文本同样带行尾换行。
            assert_eq!(all_block_text(inner), "引用文本\n");
        }
        _ => panic!("第一块应为引用"),
    }
}

#[test]
fn horizontal_rule_parsed() {
    let blocks = parse_markdown_blocks("上\n\n---\n\n下");
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[1], MdBlock::Rule);
}

#[test]
fn link_text_kept_without_interactive_parts() {
    let blocks = parse_markdown_blocks("见 [文档](https://example.com) 说明");
    let text = all_block_text(&blocks);
    assert!(text.contains("文档"));
    assert!(!text.contains("https://example.com"));
}

// 流式半截输入：未闭合围栏与未闭合加粗不 panic，且产出合理块
//（CommonMark 解析器在 EOF 自动收尾）。
#[test]
fn streaming_partial_document_is_safe() {
    let blocks = parse_markdown_blocks("## 评审中\n\n- 问题一：**重点");
    assert!(!blocks.is_empty());

    let blocks = parse_markdown_blocks("开始\n\n```\nfn unfinished(");
    match blocks.last() {
        Some(MdBlock::Code { lang, text }) => {
            assert!(lang.is_empty());
            assert!(text.contains("fn unfinished("));
        }
        _ => panic!("未闭合围栏应收尾为代码块"),
    }
}

// 行内 span 拼接还原整行文字（合并逻辑不能吞字或重复）。
#[test]
fn spans_concatenate_to_original_text() {
    let source = "混合 **粗** 与 `code` 及 *斜*";
    let blocks = parse_markdown_blocks(source);
    let rebuilt = all_block_text(&blocks);
    // 还原文字（去掉 markdown 标记字符）
    assert!(rebuilt.contains("混合"));
    assert!(rebuilt.contains("粗"));
    assert!(rebuilt.contains("与"));
    assert!(rebuilt.contains("code"));
    assert!(rebuilt.contains("及"));
    assert!(rebuilt.contains("斜"));
    assert!(!rebuilt.contains("**"));
    assert!(!rebuilt.contains('`'));
}

#[test]
fn task_list_marker_keeps_checkbox_text() {
    let blocks = parse_markdown_blocks("- [x] 已完成项\n- [ ] 待办项\n");
    let text = all_block_text(&blocks);
    // 勾选框字符保留在列表前缀之后，不被吞掉。
    assert_eq!(text, "• [x] 已完成项\n• [ ] 待办项\n");
}

// 发版格式护栏：RELEASE_NOTES.md 必须带 Markdown 标记——小节标题退化成
// 裸文本行时，关于页/更新弹窗/更新卡片的渲染会悄悄退化成纯段落。
#[test]
fn release_notes_file_parses_with_headings_and_lists() {
    let blocks = parse_markdown_blocks(include_str!("../../RELEASE_NOTES.md"));

    // 首块为版本标题的一级标题。
    match blocks.first() {
        Some(MdBlock::Heading { level: 1, .. }) => {}
        _ => panic!("首块应为版本标题的一级标题"),
    }
    // 小节标题使用 ## 标记。
    assert!(
        blocks
            .iter()
            .any(|block| matches!(block, MdBlock::Heading { level: 2, .. })),
        "应存在 ## 小节标题"
    );
    // 条目以「• 」前缀扁平化为段落行（真正被识别为列表）。
    let has_list_items = blocks.iter().any(|block| match block {
        MdBlock::Paragraph(lines) => lines.iter().any(|line| {
            line.spans
                .first()
                .is_some_and(|span| span.muted && span.text.starts_with("• "))
        }),
        _ => false,
    });
    assert!(has_list_items, "应存在列表条目");
}

#[test]
fn gfm_table_and_links_and_toc_are_parsed() {
    let md = "# 总览\n\n## 线程池\n\n| Pool | Threads |\n| :--- | ---: |\n| `Wiki` | 1 |\n| [TaskExecutor](klado-sym://TaskExecutor) | 3 |\n";
    let blocks = parse_markdown_blocks(md);
    let toc = extract_markdown_toc(&blocks);
    assert_eq!(toc.len(), 2);
    assert_eq!(toc[0].text, "总览");
    assert_eq!(toc[1].text, "线程池");

    let table = blocks
        .iter()
        .find(|b| matches!(b, MdBlock::Table { .. }))
        .expect("应解析出 GFM 表格块");
    match table {
        MdBlock::Table {
            alignments,
            headers,
            rows,
        } => {
            assert_eq!(alignments, &[MdTableAlign::Left, MdTableAlign::Right]);
            assert_eq!(headers.len(), 2);
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0][0][0].text, "Wiki");
            assert!(rows[0][0][0].code);
            assert_eq!(rows[1][0][0].text, "TaskExecutor");
            assert_eq!(
                rows[1][0][0].link.as_deref(),
                Some("klado-sym://TaskExecutor")
            );
        }
        _ => unreachable!(),
    }
}

#[test]
fn table_widths_scale_with_content_and_search_matches_merge_cleanly() {
    let md = "# 架构总览\n\n| ID | Description |\n| --- | --- |\n| 1 | 这是一段明显更长的详细说明文字 |\n\n```mermaid\ngraph LR\nA --> B\n```\n";
    let blocks = parse_markdown_blocks(md);

    let MdBlock::Table { headers, rows, .. } = &blocks[1] else {
        panic!("第二块应为表格");
    };
    let widths = compute_table_column_widths(headers, rows, 2);
    assert_eq!(widths.len(), 2);
    assert!(
        widths[1] > widths[0],
        "长文本描述列应分得比短 ID 列更宽的比例：widths={widths:?}"
    );

    let MdBlock::Code { lang, .. } = &blocks[2] else {
        panic!("第三块应为代码块");
    };
    assert_eq!(lang, "mermaid");

    assert_eq!(count_markdown_matches(&blocks, "说明", false), 1);
    assert_eq!(count_markdown_matches(&blocks, "graph", false), 1);
    assert_eq!(count_markdown_matches(&blocks, "GRAPH", true), 0);

    let base = vec![
        (0..4, HighlightStyle::default()),
        (
            4..10,
            HighlightStyle {
                font_weight: Some(FontWeight::BOLD),
                ..Default::default()
            },
        ),
    ];
    let merged = merge_search_highlights(&base, &[(2..6, true)]);
    assert_eq!(merged.len(), 4);
    assert!(merged[1].1.background_color.is_some());
    assert!(merged[2].1.background_color.is_some());
    assert_eq!(merged[2].1.font_weight, Some(FontWeight::BOLD));
}

#[test]
fn search_highlights_preserve_styles_across_adjacent_hits_and_gaps() {
    let link = span_highlight(
        &MdInlineSpan {
            code: true,
            link: Some("klado-sym://Client".into()),
            ..Default::default()
        },
        true,
    );
    let bold = HighlightStyle::from(FontWeight::BOLD);
    let base = [(0..6, link), (6..9, bold), (12..15, bold)];
    let merged = merge_search_highlights(&base, &[(3..9, false), (9..12, true)]);
    let normal = Some(rgba(ui_theme::CODE_SEARCH_MATCH_BG).into());
    let current = HighlightStyle {
        background_color: Some(rgba(ui_theme::CODE_SEARCH_CURRENT_BG).into()),
        ..Default::default()
    };
    assert_eq!(
        merged,
        [
            (0..3, link),
            (3..6, HighlightStyle { background_color: normal, ..link }),
            (6..9, HighlightStyle { background_color: normal, ..bold }),
            (9..12, current),
            (12..15, bold),
        ]
    );
    assert!(merge_search_highlights(&[], &[]).is_empty());
    assert_eq!(merge_search_highlights(&[], &[(3..6, true)]), [(3..6, current)]);
}

#[test]
fn dense_search_highlights_keep_every_span_boundary() {
    let count = 10_000;
    let base: Vec<_> = (0..count)
        .map(|i| (2 * i..2 * i + 2, HighlightStyle::default()))
        .collect();
    let hits: Vec<_> = (0..count).map(|i| (2 * i..2 * i + 1, i == count - 1)).collect();
    let merged = merge_search_highlights(&base, &hits);
    assert_eq!(merged.len(), 2 * count);
    for (i, (range, style)) in merged.iter().enumerate() {
        assert_eq!(*range, i..i + 1);
        assert_eq!(style.background_color.is_some(), i % 2 == 0);
    }
}

#[test]
fn long_code_search_tracks_the_active_utf8_hit_in_document_order() {
    let body = format!("命中\n{}命中\n末尾", "空行之后\n\n".repeat(500));
    let mut search = MdSearchHighlight {
        query: "命中".into(),
        case_sensitive: false,
        active_match: 2,
        on_match_paint: Arc::new(|_, _| {}),
    };
    let mut cursor = 0;
    let (_, before) = markdown_search_ranges("前文命中", Some(&search), &mut cursor);
    assert_eq!(before, None);
    let (ranges, offset) = markdown_search_ranges(&body, Some(&search), &mut cursor);
    let last = body.rfind("命中").unwrap();
    assert_eq!(ranges, [(0..6, false), (last..last + 6, true)]);
    assert_eq!(offset, Some(last + '命'.len_utf8()));
    assert_eq!(cursor, 3);

    search.active_match = 1;
    cursor = 1;
    let (_, previous) = markdown_search_ranges(&body, Some(&search), &mut cursor);
    assert_eq!(previous, Some('命'.len_utf8()));
    assert_eq!(cursor, 3);
}

#[test]
fn wiki_rows_count_from_zero_and_only_map_top_level_headings() {
    let empty = MdRows::new(Arc::new(Vec::new()));
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.search_offsets("x", true), [0]);
    assert_eq!(empty.heading_row(0), None);

    let blocks = Arc::new(parse_markdown_blocks(
        "# Wiki\n\nWi**ki** [wiki](klado-wiki://wiki)\n\n---\n\n> ## Wiki\n>\n> wiki\n\n## 结尾",
    ));
    let rows = MdRows::new(blocks.clone());
    assert_eq!(rows.len(), blocks.len());
    assert_eq!(rows.heading_row(0), Some(0));
    assert_eq!(rows.heading_row(3), None);
    assert_eq!(rows.heading_row(4), Some(4));
    assert_eq!(rows.heading_row(5), None);
    assert_eq!(rows.search_offsets("", false), [0; 6]);
    assert_eq!(rows.search_offsets("Wiki", false), [0, 1, 3, 3, 5, 5]);
    assert_eq!(rows.search_offsets("Wiki", true), [0, 1, 2, 2, 3, 3]);
}

#[test]
fn wiki_rows_split_ten_thousand_list_and_table_rows_without_repeating_headers() {
    let source = format!(
        "# 前言\n\n{}\n## 表格\n\n| 列名 | ID |\n| :--- | ---: |\n{}\n## 末尾",
        "- 列表项\n".repeat(10_000), "| 内容 | 1 |\n".repeat(10_000),
    );
    let blocks = Arc::new(parse_markdown_blocks(&source));
    let toc = extract_markdown_toc(&blocks);
    assert_eq!(toc.len(), 3);
    let rows = MdRows::new(blocks.clone());
    let middle = rows.heading_row(toc[1].block_index).unwrap();
    let last = rows.heading_row(toc[2].block_index).unwrap();
    assert_eq!(rows.heading_row(toc[0].block_index), Some(0));
    assert_eq!(rows.heading_row(1), None);
    assert!(middle > 2 && last > middle + 2);
    assert_eq!(last + 1, rows.len());
    for (query, start, end) in [("列表项", 1, middle), ("内容", middle + 1, last)] {
        let offsets = rows.search_offsets(query, false);
        assert_eq!(offsets.len(), rows.len() + 1);
        assert_eq!(offsets[start], 0);
        assert_eq!(offsets[end], 10_000);
        assert_eq!(offsets[rows.len()], count_markdown_matches(&blocks, query, false));
        for pair in offsets[start..=end].windows(2) {
            assert!((1..=32).contains(&(pair[1] - pair[0])));
        }
    }
    let header = rows.search_offsets("列名", true);
    assert_eq!(header[middle + 1], 0);
    assert_eq!(header[middle + 2], 1);
    assert_eq!(header[last], 1);
}

#[test]
fn wiki_code_offsets_preserve_utf8_cross_chunk_matches_and_blank_lines() {
    let text = format!("{}\n", "甲WiKi乙\n".repeat(10_000));
    let blocks = Arc::new(vec![MdBlock::Code { lang: "rust".into(), text }]);
    let rows = MdRows::new(blocks.clone());
    assert!(rows.len() > 1);
    for (query, sensitive, count) in [
        ("wiki", false, 10_000), ("wiki", true, 0), ("乙\n甲", true, 9_999),
        ("\n", false, 10_000), ("甲WiKi乙\n甲WiKi乙", true, 5_000),
    ] {
        let offsets = rows.search_offsets(query, sensitive);
        assert_eq!(offsets[0], 0);
        assert_eq!(offsets[rows.len()], count);
        assert_eq!(count, count_markdown_matches(&blocks, query, sensitive));
        assert!(offsets.windows(2).all(|pair| (pair[0]..=pair[0] + 32).contains(&pair[1])));
    }
    let hits = rows.search_offsets("乙\n甲", true);
    assert_eq!(hits[1], rows.search_offsets("甲", true)[1]);
}

#[gpui::test]
fn wiki_code_renders_distant_hit_and_copies_the_entire_block(cx: &mut gpui::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Preview(MdRows, MdSearchHighlight, Vec<usize>);
    impl gpui::Render for Preview {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            // 故意跳过中间的分段，末段定位不能依赖此前绘制过哪些行。
            div().flex().flex_col().w_full().children([0, self.0.len() - 1].map(|i| {
                self.0.render(i, "preview", None, None, Some(&self.1), self.2[i])
            }))
        }
    }

    let text = "fn main() {}\n".repeat(10_001);
    let rows = MdRows::new(Arc::new(vec![MdBlock::Code { lang: "rust".into(), text: text.clone() }]));
    let offsets = rows.search_offsets("main", true);
    let painted = Arc::new(AtomicUsize::new(usize::MAX));
    let marker = painted.clone();
    let search = MdSearchHighlight {
        query: "main".into(), case_sensitive: true, active_match: 10_000,
        on_match_paint: Arc::new(move |index, _| marker.store(index, Ordering::Relaxed)),
    };
    cx.update(gpui_kit::init);
    let (_, cx) = cx.add_window_view(|_, _| Preview(rows, search, offsets));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(painted.load(Ordering::Relaxed), 10_000);
    let button = cx.debug_bounds("preview-row-0-code-copy-0").unwrap();
    cx.simulate_click(button.center(), Default::default());
    let copied = cx.read(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), text.strip_suffix('\n'));
}
