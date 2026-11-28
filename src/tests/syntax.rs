use super::*;
use crate::types::{DiffEncodingChoice, DiffEncodingInfo, DiffScope};

fn rs_lines() -> Vec<String> {
    vec![
        "// 注释".to_string(),
        "pub fn main() {".to_string(),
        "    let x = 42;".to_string(),
        "}".to_string(),
    ]
}

fn diff_line(kind: DiffLineKind, content: &str) -> crate::types::DiffLine {
    crate::types::DiffLine {
        kind,
        old_lineno: None,
        new_lineno: None,
        content: content.to_string(),
        hunk_index: 0,
    }
}

// span 拼接与原行字节恒等：渲染侧按区间上色不能吞字或重叠。
#[test]
fn spans_concatenate_to_original_line() {
    let spans = highlight("a.rs", &rs_lines(), false).unwrap();
    assert_eq!(spans.lines.len(), rs_lines().len());
    for (spans, line) in spans.lines.iter().zip(rs_lines()) {
        let mut rebuilt = String::new();
        for span in spans {
            assert!(span.end > span.start, "不允许零长度 span");
            assert!(
                span.start <= line.len() && span.end <= line.len(),
                "span 越界"
            );
            rebuilt.push_str(&line[span.start..span.end]);
        }
        assert_eq!(rebuilt, line, "span 拼接必须还原整行（含中文）");
    }
}

// 相邻同色 span 必须合并。
#[test]
fn adjacent_same_color_spans_merged() {
    let spans = highlight("a.rs", &rs_lines(), false).unwrap();
    for line in &spans.lines {
        for pair in line.windows(2) {
            assert!(
                pair[0].color != pair[1].color || pair[0].end < pair[1].start,
                "相邻同色未合并"
            );
        }
    }
}

// 扩展名检测：命中返回 Some，未知扩展/无扩展返回 None。
#[test]
fn detects_language_by_extension() {
    let lines = vec!["hello".to_string()];
    assert!(highlight("src/main.rs", &lines, false).is_some());
    assert!(highlight("script.py", &lines, false).is_some());
    assert!(highlight("README.md", &lines, false).is_some());
    assert!(highlight("data.xyz", &lines, false).is_none());
    assert!(highlight("noext", &lines, false).is_none());
}

// 无扩展名的常见文件名按语法名兜底命中（默认语法集含 Makefile），
// 以及现代前端/配置文件扩展名经回退表命中对应语法家族。
#[test]
fn detects_makefile_and_modern_fallback_languages() {
    let lines = vec!["const x = 1;".to_string()];
    assert!(highlight("Makefile", &["all:".to_string()], false).is_some());
    assert!(highlight("build/GNUmakefile", &["all:".to_string()], false).is_some());
    for path in [
        "src/app.ts",
        "src/App.tsx",
        "Cargo.toml",
        "Cargo.lock",
        "installer/khaslana.iss",
        "workflow.json5",
        "src/Page.vue",
        "src/Widget.svelte",
        "styles/main.scss",
        "Dockerfile",
        "docker/Dockerfile.prod",
        ".env.local",
    ] {
        assert!(
            highlight(path, &lines, false).is_some(),
            "应通过原生或回退表命中语法高亮：{path}"
        );
    }
    assert!(highlight("data.xyz", &lines, false).is_none());
    assert!(highlight("noext", &lines, false).is_none());
}

// 深浅主题产出不同颜色。
#[test]
fn dark_and_light_themes_differ() {
    let light = highlight("a.rs", &rs_lines(), false).unwrap();
    let dark = highlight("a.rs", &rs_lines(), true).unwrap();
    assert!(!light.dark);
    assert!(dark.dark);
    let light_colors: Vec<_> = light.lines.iter().flatten().map(|s| s.color).collect();
    let dark_colors: Vec<_> = dark.lines.iter().flatten().map(|s| s.color).collect();
    assert_ne!(light_colors, dark_colors);
}

// 体积/行数守卫：超限回退 None。
#[test]
fn oversized_input_skips_highlight() {
    let too_many_lines: Vec<String> = (0..=SYNTAX_MAX_LINES)
        .map(|index| format!("let v{index} = {index};"))
        .collect();
    assert!(highlight("a.rs", &too_many_lines, false).is_none());

    let too_many_bytes = vec!["x".repeat(SYNTAX_MAX_BYTES + 1)];
    assert!(highlight("a.rs", &too_many_bytes, false).is_none());
}

// 空文件与空行安全。
#[test]
fn empty_input_is_safe() {
    let empty = highlight("a.rs", &[], false);
    assert!(empty.is_some());
    assert!(empty.unwrap().lines.is_empty());

    let with_blank = highlight("a.rs", &["".to_string(), "fn f() {}".to_string()], false).unwrap();
    assert!(with_blank.lines[0].is_empty());
}

// diff 全文：索引与 FileDiff.lines 对齐，Header/hunk/EOFNL 行产空 vec。
#[test]
fn diff_highlight_index_aligned_and_headers_skipped() {
    let diff = FileDiff {
        path: "a.rs".to_string(),
        scope: DiffScope::Unstaged,
        is_binary: false,
        untracked: false,
        old_size: None,
        new_size: None,
        encoding: DiffEncodingInfo {
            requested: DiffEncodingChoice::Auto,
            resolved: DiffEncodingChoice::Utf8,
            lossy: false,
        },
        lines: vec![
            diff_line(DiffLineKind::Header, "diff --git a/a.rs b/a.rs"),
            diff_line(DiffLineKind::Header, "@@ -1,3 +1,3 @@"),
            diff_line(DiffLineKind::Context, "fn a() {"),
            diff_line(DiffLineKind::Removed, "    let x = 1;"),
            diff_line(DiffLineKind::Added, "    let x = 2;"),
            diff_line(DiffLineKind::Context, "\\ No newline at end of file"),
        ],
    };
    let spans = highlight_diff_lines(&diff, false).unwrap();
    assert_eq!(spans.lines.len(), diff.lines.len());
    assert!(spans.lines[0].is_empty(), "文件头不高亮");
    assert!(spans.lines[1].is_empty(), "hunk 头不高亮");
    assert!(!spans.lines[2].is_empty(), "上下文行应高亮");
    assert!(!spans.lines[3].is_empty(), "删除行应高亮");
    assert!(!spans.lines[4].is_empty(), "新增行应高亮");
    assert!(spans.lines[5].is_empty(), "EOFNL 标记行不高亮");

    // 代码行拼接还原（区间必须落在行内容内）
    for (index, line) in diff.lines.iter().enumerate() {
        let mut rebuilt = String::new();
        for span in &spans.lines[index] {
            rebuilt.push_str(&line.content[span.start..span.end]);
        }
        if !spans.lines[index].is_empty() {
            assert_eq!(rebuilt, line.content);
        }
    }
}

fn diff_line_hunk(kind: DiffLineKind, content: &str, hunk_index: usize) -> crate::types::DiffLine {
    crate::types::DiffLine {
        kind,
        old_lineno: None,
        new_lineno: None,
        content: content.to_string(),
        hunk_index,
    }
}

fn sample_diff(path: &str, lines: Vec<crate::types::DiffLine>) -> FileDiff {
    FileDiff {
        path: path.to_string(),
        scope: DiffScope::Unstaged,
        is_binary: false,
        untracked: false,
        old_size: None,
        new_size: None,
        encoding: DiffEncodingInfo {
            requested: DiffEncodingChoice::Auto,
            resolved: DiffEncodingChoice::Utf8,
            lossy: false,
        },
        lines,
    }
}

/// 删除行里出现未闭合多行注释时，双轨状态机确保新增行和后续上下文行不被染成注释色；
/// 跨 `@@` hunk 头时解析器重置，上一 hunk 的未闭合多行注释不会污染下一个 hunk。
#[test]
fn diff_highlight_isolates_removed_state_and_resets_across_hunks() {
    let diff = sample_diff(
        "a.rs",
        vec![
            diff_line_hunk(DiffLineKind::Header, "@@ -1,3 +1,3 @@", 1),
            diff_line_hunk(DiffLineKind::Removed, "/* 未闭合旧注释", 1),
            diff_line_hunk(DiffLineKind::Added, "pub fn alpha() {}", 1),
            diff_line_hunk(DiffLineKind::Context, "let x = 1;", 1),
            diff_line_hunk(DiffLineKind::Context, "/* 第一块未闭合注释", 1),
            diff_line_hunk(DiffLineKind::Header, "@@ -50,2 +50,2 @@", 2),
            diff_line_hunk(DiffLineKind::Context, "pub fn beta() {}", 2),
        ],
    );
    let spans = highlight_diff_lines(&diff, false).unwrap();
    let baseline = highlight("a.rs", &["pub fn alpha() {}".to_string()], false).unwrap();
    assert_eq!(
        spans.lines[2], baseline.lines[0],
        "删除行里的未闭合注释不得污染紧随的新增行"
    );
    let beta_baseline = highlight("a.rs", &["pub fn beta() {}".to_string()], false).unwrap();
    assert_eq!(
        spans.lines[6], beta_baseline.lines[0],
        "跨越 @@ hunk 头后应重置词法状态"
    );
}

/// Diff 行内词级差异：精确标出局部变更词（含中文 UTF-8 边界与英文标识符），
/// 低相似度整行重写不涂块，未识别扩展名也能经 DiffHighlights::compute 获得词级差异。
#[test]
fn diff_word_changes_marks_local_edits_and_skips_rewrites() {
    let diff = sample_diff(
        "notes.unknownext",
        vec![
            diff_line_hunk(DiffLineKind::Header, "@@ -1,6 +1,6 @@", 1),
            diff_line_hunk(DiffLineKind::Removed, "let 标题 = 旧字段 + old_count;", 1),
            diff_line_hunk(DiffLineKind::Added, "let 标题 = 新字段 + new_count;", 1),
            diff_line_hunk(DiffLineKind::Context, "unchanged", 1),
            diff_line_hunk(DiffLineKind::Removed, "completely_old_symbol_alpha()", 1),
            diff_line_hunk(DiffLineKind::Added, "1234567890 !@#$%^&*()", 1),
        ],
    );

    let highlights = DiffHighlights::compute(&diff, false).expect("未知语言也应保留词级差异");
    assert!(highlights.syntax.is_none());
    let words = highlights.word_changes.expect("局部修改应产出词级区间");
    assert_eq!(words.len(), diff.lines.len());

    // 第 1/2 行：中文按 UAX #29 逐字精确定位「旧」/「新」，英文标识符整词定位 old_count/new_count，
    // 未改动的「标题」「字段」不涂底。
    let removed_line = &diff.lines[1].content;
    let added_line = &diff.lines[2].content;
    assert!(!words[1].is_empty());
    assert!(!words[2].is_empty());
    assert!(
        words[1]
            .iter()
            .all(|r| removed_line.is_char_boundary(r.start) && removed_line.is_char_boundary(r.end))
    );
    assert!(
        words[2]
            .iter()
            .all(|r| added_line.is_char_boundary(r.start) && added_line.is_char_boundary(r.end))
    );
    let removed_tokens: Vec<&str> = words[1].iter().map(|r| &removed_line[r.clone()]).collect();
    let added_tokens: Vec<&str> = words[2].iter().map(|r| &added_line[r.clone()]).collect();
    assert_eq!(removed_tokens, vec!["旧", "old_count"]);
    assert_eq!(added_tokens, vec!["新", "new_count"]);

    // 第 4/5 行：几乎整行重写（相似度 < 30%），跳过词级高亮保持整行清爽
    assert!(words[4].is_empty());
    assert!(words[5].is_empty());
}

/// 未跟踪文件与二进制文件不产出词级差异。
#[test]
fn diff_word_changes_skips_untracked_and_binary() {
    let mut untracked = sample_diff(
        "a.rs",
        vec![
            diff_line_hunk(DiffLineKind::Removed, "let a = 1;", 1),
            diff_line_hunk(DiffLineKind::Added, "let a = 2;", 1),
        ],
    );
    untracked.untracked = true;
    assert!(compute_diff_word_changes(&untracked).is_none());

    let mut binary = sample_diff(
        "a.bin",
        vec![
            diff_line_hunk(DiffLineKind::Removed, "let a = 1;", 1),
            diff_line_hunk(DiffLineKind::Added, "let a = 2;", 1),
        ],
    );
    binary.is_binary = true;
    assert!(DiffHighlights::compute(&binary, false).is_none());
}
