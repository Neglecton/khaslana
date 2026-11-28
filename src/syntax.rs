// 语法高亮与 Diff 行内词级差异纯函数层：
// - 把已解码的文本行映射为「行内字节区间 + RGB」span 序列（syntect）；
// - 对差异块中的增删行配对计算行内词级变更区间（unicode 词边界 LCS）。
//
// 供追溯视图、浏览分支内容视图、冲突工作台和全部差异视图做只读代码着色。
// 全部为纯函数 + OnceLock 全局只读状态，线程安全，可在任意后台线程调用；
// UI 层负责在内容加载后调度后台计算并经事件带回。
//
// 回退语义：语言无法识别、文件过大（超过 SYNTAX_MAX_BYTES / SYNTAX_MAX_LINES）
// 时语法高亮返回 None，渲染侧退回既有的整行单色路径；词级差异独立于语言识别，
// 未识别扩展名文件仍可获得行内变动词高亮。
//
// 主题采用 syntect 内置主题按深浅二选一（浅色 InspiredGitHub / 深色
// base16-ocean.dark），不自建 scope -> 应用色板映射（需低层 API，留作后续）。

use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;

use syntect::easy::HighlightLines;
use syntect::highlighting::{Style, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use unicode_segmentation::UnicodeSegmentation;

use crate::types::{DiffLineKind, FileDiff};

/// 语法高亮的体积守卫：超过则回退纯文本，避免大文件解析卡后台线程。
pub const SYNTAX_MAX_BYTES: usize = 1024 * 1024;
/// 语法高亮的行数守卫：超过则回退纯文本。
pub const SYNTAX_MAX_LINES: usize = 20_000;

/// 浅色主题名（syntect 内置）。
const THEME_NAME_LIGHT: &str = "InspiredGitHub";
/// 深色主题名（syntect 内置）。
const THEME_NAME_DARK: &str = "base16-ocean.dark";

/// 一行内的一个着色片段：`line[start..end]`（utf8 字节区间）用 `color` 前景。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyntaxSpan {
    pub start: usize,
    pub end: usize,
    pub color: u32,
}

/// 一份内容的语法高亮结果：`lines` 与源行数组严格索引对齐；
/// 空 vec 表示该行不高亮（回退整行默认前景色）。
#[derive(Clone, Debug)]
pub struct SyntaxSpans {
    /// 计算时使用的深浅主题；主题切换后旧结果不再渲染。
    pub dark: bool,
    pub lines: Vec<Vec<SyntaxSpan>>,
}

/// 一份差异文件的行级装饰结果：语法高亮（随深浅主题）与行内词级差异（与主题无关）。
///
/// 两者解耦：语言无法识别时 `syntax` 为 `None`，但 `word_changes` 依然有效；
/// 切换深浅主题期间，旧 `syntax` 会被主题守卫屏蔽直至重算完成，而 `word_changes`
/// 实时读取当前主题的词级背景 token，不会闪丢。
#[derive(Clone, Debug)]
pub struct DiffHighlights {
    pub syntax: Option<SyntaxSpans>,
    /// 与 `FileDiff.lines` 严格索引对齐的行内变动词字节区间。
    pub word_changes: Option<Vec<Vec<Range<usize>>>>,
}

impl DiffHighlights {
    /// 为一份差异文件同时计算语法高亮与行内词级差异；二进制文件直接跳过。
    pub fn compute(diff: &FileDiff, dark: bool) -> Option<Self> {
        if diff.is_binary {
            return None;
        }
        let syntax = highlight_diff_lines(diff, dark);
        let word_changes = compute_diff_word_changes(diff);
        if syntax.is_none() && word_changes.is_none() {
            return None;
        }
        Some(Self {
            syntax,
            word_changes,
        })
    }
}

static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();
static THEME_LIGHT: OnceLock<Theme> = OnceLock::new();
static THEME_DARK: OnceLock<Theme> = OnceLock::new();

fn syntax_set() -> &'static SyntaxSet {
    SYNTAX_SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

/// 取指定深浅变体的内置主题；目标主题缺失时退回主题表第一项，保证可用。
fn theme(dark: bool) -> &'static Theme {
    if dark {
        THEME_DARK.get_or_init(|| load_theme(THEME_NAME_DARK))
    } else {
        THEME_LIGHT.get_or_init(|| load_theme(THEME_NAME_LIGHT))
    }
}

fn load_theme(name: &str) -> Theme {
    let themes = ThemeSet::load_defaults();
    themes
        .themes
        .get(name)
        .cloned()
        .or_else(|| themes.themes.values().next().cloned())
        .expect("syntect 默认主题集为空")
}

/// syntect 默认语法集未内置的常见现代语言/配置文件扩展名回退表。
/// 仅在原生扩展名与文件名 token 均未命中时才查询，优先选最接近的语法家族。
fn fallback_syntax_extensions(ext: Option<&str>, file_name: &str) -> &'static [&'static str] {
    if matches!(
        file_name,
        "dockerfile" | "containerfile" | ".bashrc" | ".zshrc" | ".bash_profile" | ".profile"
    ) || file_name.starts_with("dockerfile.")
        || file_name.starts_with(".env")
    {
        return &["sh"];
    }
    if matches!(file_name, "cargo.lock" | "poetry.lock" | "uv.lock") {
        return &["ini", "yaml"];
    }
    match ext {
        Some("ts" | "tsx" | "mts" | "cts" | "jsx" | "mjs" | "cjs") => &["js"],
        Some("json5" | "jsonc" | "jsonl" | "ndjson") => &["json", "js"],
        Some("toml" | "iss" | "ini" | "cfg" | "conf" | "properties" | "env") => &["ini", "yaml"],
        Some("vue" | "svelte" | "astro" | "hbs" | "handlebars") => &["html"],
        Some("scss" | "sass" | "less" | "pcss" | "styl") => &["css"],
        Some("zsh" | "fish" | "ksh" | "ps1" | "psm1" | "psd1") => &["sh"],
        Some("mdx") => &["md"],
        _ => &[],
    }
}

/// 按路径检测语言：扩展名优先，无扩展名或未命中时用文件名整体
/// （Makefile 类按语法名匹配），最后走常见现代语言回退表，仍无则返回 None。
fn detect_syntax<'set>(path: &str, set: &'set SyntaxSet) -> Option<&'set SyntaxReference> {
    let lower = path.to_ascii_lowercase();
    let lower = lower.as_str();
    let ext = Path::new(lower).extension().and_then(|ext| ext.to_str());
    if let Some(ext) = ext {
        if let Some(syntax) = set.find_syntax_by_extension(ext) {
            return Some(syntax);
        }
    }
    let file_name = Path::new(lower)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(lower);
    if let Some(syntax) = set.find_syntax_by_token(file_name) {
        return Some(syntax);
    }
    for candidate in fallback_syntax_extensions(ext, file_name) {
        if let Some(syntax) = set.find_syntax_by_extension(candidate)
            .or_else(|| set.find_syntax_by_token(candidate))
        {
            return Some(syntax);
        }
    }
    None
}

/// 守卫：体积或行数超限时放弃高亮。
fn within_limits(total_bytes: usize, line_count: usize) -> bool {
    total_bytes <= SYNTAX_MAX_BYTES && line_count <= SYNTAX_MAX_LINES
}

/// 对行数组做语法高亮，返回与源行索引对齐的 span 结果。
///
/// `None` 表示不高亮（语言未识别或超出守卫），调用方回退纯文本渲染。
pub fn highlight(path: &str, lines: &[String], dark: bool) -> Option<SyntaxSpans> {
    let total_bytes = lines.iter().map(|line| line.len()).sum::<usize>();
    if !within_limits(total_bytes, lines.len()) {
        return None;
    }
    let set = syntax_set();
    let syntax = detect_syntax(path, set)?;
    let theme = theme(dark);
    let highlighted = highlight_lines_with(syntax, theme, set, lines, dark);
    Some(highlighted)
}

/// 对差异行做语法高亮（紧凑差异与全文差异通用）：与 `FileDiff.lines` 严格索引对齐。
///
/// - 文件头 / `@@` hunk 头 / EOFNL 标记行产空 vec（渲染侧回退 kind 纯色）；
/// - 维护 `old_state` / `new_state` 双轨解析器：`Removed` 仅推进 `old_state`，
///   `Added` 仅推进 `new_state`，`Context` 同步推进两边并取 `new_state` 结果，
///   防止旧侧删行中的未闭合注释或字符串污染新侧代码着色；
/// - 遇到 `@@` hunk 头时重置双轨解析器，避免紧凑模式下相邻不连续 hunk 之间残余状态串扰。
pub fn highlight_diff_lines(diff: &FileDiff, dark: bool) -> Option<SyntaxSpans> {
    let total_bytes = diff
        .lines
        .iter()
        .map(|line| line.content.len())
        .sum::<usize>();
    if !within_limits(total_bytes, diff.lines.len()) {
        return None;
    }
    let set = syntax_set();
    let syntax = detect_syntax(&diff.path, set)?;
    let theme = theme(dark);
    let has_removed = diff
        .lines
        .iter()
        .any(|line| line.kind == DiffLineKind::Removed);

    let mut result = Vec::with_capacity(diff.lines.len());
    let mut old_state = HighlightLines::new(syntax, theme);
    let mut new_state = HighlightLines::new(syntax, theme);
    for line in &diff.lines {
        if line.kind == DiffLineKind::Header {
            if line.content.starts_with("@@") {
                old_state = HighlightLines::new(syntax, theme);
                new_state = HighlightLines::new(syntax, theme);
            }
            result.push(Vec::new());
            continue;
        }
        // EOFNL 标记行被上游折为 Context，按内容前缀识别后跳过。
        if line.content.starts_with("\\ No newline") {
            result.push(Vec::new());
            continue;
        }
        let spans = match line.kind {
            DiffLineKind::Removed => highlight_one_line(&mut old_state, set, &line.content),
            DiffLineKind::Added => highlight_one_line(&mut new_state, set, &line.content),
            DiffLineKind::Context => {
                if has_removed {
                    let _ = highlight_one_line(&mut old_state, set, &line.content);
                }
                highlight_one_line(&mut new_state, set, &line.content)
            }
            DiffLineKind::Header => Vec::new(),
        };
        result.push(spans);
    }
    Some(SyntaxSpans {
        dark,
        lines: result,
    })
}

/// 不等长增删块尝试按序配对的最大单侧行数；超过则视为大块重写，避免错误配对制造视觉噪音。
const WORD_DIFF_MAX_UNBALANCED_BLOCK: usize = 8;
/// 行对启用词级高亮的最低公共字节占比（百分比）：低于 30% 说明几乎整行重写，保持整行纯底色更清爽。
const WORD_DIFF_MIN_SIMILARITY_PERCENT: usize = 30;

/// 公共前后缀回退：在词数乘积超过 LCS 预算时在线性时间内定位大致变更区间。
fn common_affix_replacement<'a>(old: &str, new: &'a str) -> (Range<usize>, &'a str) {
    let prefix = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    let suffix = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    (prefix..old.len() - suffix, &new[prefix..new.len() - suffix])
}

/// 按 Unicode 词边界 LCS 标出 `text` 相对于 `base` 的变更字节区间；
/// 超长行（词数乘积 > 65536）回退公共前后缀，限制二次复杂度。
/// 供冲突工作台候选行高亮与 Diff 行内词级差异共用。
pub fn word_changes(base: &str, text: &str) -> Vec<Range<usize>> {
    let a: Vec<_> = base.split_word_bounds().collect();
    let b: Vec<_> = text.split_word_bound_indices().collect();
    if a.len() * b.len() > 65_536 {
        let (range, replacement) = common_affix_replacement(base, text);
        if replacement.is_empty() {
            return Vec::new();
        }
        return vec![range.start..range.start + replacement.len()];
    }
    let width = b.len() + 1;
    let mut matrix = vec![0usize; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            matrix[i * width + j] = if a[i] == b[j].1 {
                matrix[(i + 1) * width + j + 1] + 1
            } else {
                matrix[(i + 1) * width + j].max(matrix[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut changes = Vec::new();
    while j < b.len() {
        if i < a.len() && a[i] == b[j].1 {
            i += 1;
            j += 1;
        } else if i < a.len() && matrix[(i + 1) * width + j] > matrix[i * width + j + 1] {
            i += 1;
        } else {
            changes.push(b[j].0..b[j].0 + b[j].1.len());
            j += 1;
        }
    }
    changes
}

/// 合并紧邻或重叠的字节区间并剔除空区间。
fn merge_byte_ranges(ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        if range.is_empty() {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

/// 计算差异文件中各相邻「删除块 + 新增块」配对行的行内词级变更字节区间。
///
/// 返回与 `FileDiff.lines` 严格索引对齐的区间表；二进制、未跟踪、超限或无任何
/// 满足相似度阈值的变动行对时返回 `None`。
pub fn compute_diff_word_changes(diff: &FileDiff) -> Option<Vec<Vec<Range<usize>>>> {
    if diff.is_binary || diff.untracked {
        return None;
    }
    let total_bytes = diff
        .lines
        .iter()
        .map(|line| line.content.len())
        .sum::<usize>();
    if !within_limits(total_bytes, diff.lines.len()) {
        return None;
    }

    let mut result = vec![Vec::new(); diff.lines.len()];
    let mut has_any = false;
    let lines = &diff.lines;
    let mut index = 0;

    while index < lines.len() {
        if lines[index].kind != DiffLineKind::Removed
            || lines[index].content.starts_with("\\ No newline")
        {
            index += 1;
            continue;
        }
        let hunk = lines[index].hunk_index;
        let removed_start = index;
        while index < lines.len()
            && lines[index].kind == DiffLineKind::Removed
            && lines[index].hunk_index == hunk
            && !lines[index].content.starts_with("\\ No newline")
        {
            index += 1;
        }
        let removed_end = index;

        let added_start = index;
        while index < lines.len()
            && lines[index].kind == DiffLineKind::Added
            && lines[index].hunk_index == hunk
            && !lines[index].content.starts_with("\\ No newline")
        {
            index += 1;
        }
        let added_end = index;

        let removed_len = removed_end - removed_start;
        let added_len = added_end - added_start;
        if removed_len == 0 || added_len == 0 {
            continue;
        }
        if removed_len != added_len
            && removed_len.max(added_len) > WORD_DIFF_MAX_UNBALANCED_BLOCK
        {
            continue;
        }

        let pair_count = removed_len.min(added_len);
        for offset in 0..pair_count {
            let old_idx = removed_start + offset;
            let new_idx = added_start + offset;
            let old_text = lines[old_idx].content.as_str();
            let new_text = lines[new_idx].content.as_str();
            if old_text == new_text || old_text.is_empty() || new_text.is_empty() {
                continue;
            }
            let old_ranges = merge_byte_ranges(word_changes(new_text, old_text));
            let new_ranges = merge_byte_ranges(word_changes(old_text, new_text));
            let old_changed: usize = old_ranges.iter().map(|r| r.len()).sum();
            let new_changed: usize = new_ranges.iter().map(|r| r.len()).sum();
            let total_len = old_text.len() + new_text.len();
            let unchanged_len = old_text.len().saturating_sub(old_changed)
                + new_text.len().saturating_sub(new_changed);
            if total_len == 0
                || unchanged_len.saturating_mul(100)
                    < total_len.saturating_mul(WORD_DIFF_MIN_SIMILARITY_PERCENT)
            {
                continue;
            }
            if !old_ranges.is_empty() || !new_ranges.is_empty() {
                result[old_idx] = old_ranges;
                result[new_idx] = new_ranges;
                has_any = true;
            }
        }
    }

    has_any.then_some(result)
}

/// 用同一个有状态解析器逐行高亮（多行注释/字符串等跨行结构依赖状态延续）。
fn highlight_lines_with(
    syntax: &SyntaxReference,
    theme: &Theme,
    set: &SyntaxSet,
    lines: &[String],
    dark: bool,
) -> SyntaxSpans {
    let mut state = HighlightLines::new(syntax, theme);
    let result = lines
        .iter()
        .map(|line| highlight_one_line(&mut state, set, line))
        .collect();
    SyntaxSpans {
        dark,
        lines: result,
    }
}

/// 高亮单行：syntect 的 newlines 模式要求行尾带 \n，结果按字节偏移累积成
/// span（末尾换行被裁掉），相邻同色合并、无零长度片段。
fn highlight_one_line(
    state: &mut HighlightLines<'_>,
    set: &SyntaxSet,
    line: &str,
) -> Vec<SyntaxSpan> {
    let mut feed = String::with_capacity(line.len() + 1);
    feed.push_str(line);
    feed.push('\n');
    let ranges = state.highlight_line(&feed, set).unwrap_or_default();

    let mut spans: Vec<SyntaxSpan> = Vec::new();
    let mut offset = 0usize;
    let line_len = line.len();
    for (style, text) in ranges {
        let start = offset.min(line_len);
        let end = (offset + text.len()).min(line_len);
        offset += text.len();
        if end <= start {
            continue;
        }
        let color = style_foreground(style);
        match spans.last_mut() {
            Some(last) if last.color == color && last.end == start => last.end = end,
            _ => spans.push(SyntaxSpan { start, end, color }),
        }
    }
    spans
}

/// Style 前景色 -> 0xRRGGBB。
fn style_foreground(style: Style) -> u32 {
    let color = style.foreground;
    (u32::from(color.r) << 16) | (u32::from(color.g) << 8) | u32::from(color.b)
}

#[cfg(test)]
#[path = "tests/syntax.rs"]
mod tests;
