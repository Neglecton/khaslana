use super::{
    CodeSelectionState, CodeTextPos, CodeViewerId, code_word_range, extract_selected_text,
    find_line_matches, path_matches_query,
};

#[test]
fn extract_selected_text_handles_single_and_multiline_with_indent_and_unicode() {
    let lines = [
        "    fn hello() {",
        "        println!(\"你好世界\");",
        "",
        "    }",
    ];
    let get = |row: usize| lines.get(row).copied();

    // 单行选区（含反向）
    let single = extract_selected_text(CodeTextPos::new(0, 7), CodeTextPos::new(0, 12), get);
    assert_eq!(single, "hello");
    let reversed = extract_selected_text(CodeTextPos::new(0, 12), CodeTextPos::new(0, 7), get);
    assert_eq!(reversed, "hello");

    // 多行选区保留前导缩进与中间空行
    let multi = extract_selected_text(CodeTextPos::new(0, 0), CodeTextPos::new(3, 5), get);
    assert_eq!(multi, "    fn hello() {\n        println!(\"你好世界\");\n\n    }");

    // 中文 UTF-8 字符边界
    let zh_start = lines[1].find("你好").unwrap();
    let zh_end = zh_start + "你好".len();
    let zh = extract_selected_text(
        CodeTextPos::new(1, zh_start),
        CodeTextPos::new(1, zh_end),
        get,
    );
    assert_eq!(zh, "你好");
}

#[test]
fn row_selection_marks_middle_and_first_lines_extending_to_eol() {
    let mut state = CodeSelectionState::default();
    state.active_viewer = Some(CodeViewerId::HistoryDiff);
    state.anchor = Some(CodeTextPos::new(3, 2));
    state.cursor = Some(CodeTextPos::new(1, 4));

    assert_eq!(state.row_selection(CodeViewerId::HistoryDiff, 0, 10), (None, false));
    assert_eq!(
        state.row_selection(CodeViewerId::HistoryDiff, 1, 10),
        (Some(4..10), true)
    );
    assert_eq!(
        state.row_selection(CodeViewerId::HistoryDiff, 2, 0),
        (Some(0..0), true)
    );
    assert_eq!(
        state.row_selection(CodeViewerId::HistoryDiff, 3, 10),
        (Some(0..2), false)
    );
    assert_eq!(state.row_selection(CodeViewerId::BrowseContent, 2, 10), (None, false));
}

#[test]
fn code_word_range_selects_identifiers_whitespace_and_unicode() {
    let line = "  let foo_bar_1 = \"你好世界\";";
    let ident_pos = line.find("bar").unwrap();
    assert_eq!(&line[code_word_range(line, ident_pos)], "foo_bar_1");
    assert_eq!(&line[code_word_range(line, 0)], "  ");
    let zh_pos = line.find("你好").unwrap();
    let zh_range = code_word_range(line, zh_pos);
    assert!(!zh_range.is_empty());
    assert!(line.is_char_boundary(zh_range.start) && line.is_char_boundary(zh_range.end));
}

#[test]
fn find_line_matches_supports_case_sensitivity_and_unicode() {
    let line = "Foo foo FOO";
    assert_eq!(find_line_matches(line, "foo", false), vec![0..3, 4..7, 8..11]);
    assert_eq!(find_line_matches(line, "foo", true), vec![4..7]);

    let zh = "分支搜索与分支比较";
    let ranges = find_line_matches(zh, "分支", false);
    assert_eq!(ranges.len(), 2);
    assert_eq!(&zh[ranges[0].clone()], "分支");
    assert_eq!(&zh[ranges[1].clone()], "分支");

    // 非重叠匹配
    assert_eq!(find_line_matches("aaaa", "aa", false), vec![0..2, 2..4]);
}

#[test]
fn path_matches_query_supports_multi_token_case_insensitive_filter() {
    assert!(path_matches_query("src/ui/code_selection.rs", ""));
    assert!(path_matches_query("src/ui/code_selection.rs", "ui code"));
    assert!(path_matches_query("src/ui/code_selection.rs", "UI SELECTION.RS"));
    assert!(!path_matches_query("src/ui/code_selection.rs", "ui diff"));
}
