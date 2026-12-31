use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use gpui::{Rgba, WindowAppearance, rgb as gpui_rgb, rgba as gpui_rgba};
use khaslana::ThemeMode;

// Khaslana 运行时主题色。业务视图继续传递 u32 语义 token，最终在 rgb/rgba 入口解析，
// 这样主题切换不会把色板状态散落到每个 view 和自绘组件中。
const THEME_TOKEN_PREFIX: u32 = 0xCAFE_0000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ThemeVariant {
    #[default]
    Light,
    Dark,
}

impl ThemeVariant {
    /// 是否深色变体；语法高亮等按深浅二选一的能力用它分流。
    pub(crate) const fn is_dark(self) -> bool {
        matches!(self, Self::Dark)
    }
}

static ACTIVE_THEME_VARIANT: AtomicU8 = AtomicU8::new(ThemeVariant::Light as u8);

pub(crate) fn set_active_variant(variant: ThemeVariant) {
    ACTIVE_THEME_VARIANT.store(variant as u8, Ordering::Relaxed);
}

pub(crate) fn active_variant() -> ThemeVariant {
    match ACTIVE_THEME_VARIANT.load(Ordering::Relaxed) {
        value if value == ThemeVariant::Dark as u8 => ThemeVariant::Dark,
        _ => ThemeVariant::Light,
    }
}

pub(crate) fn variant_for_mode(
    mode: ThemeMode,
    window_appearance: WindowAppearance,
) -> ThemeVariant {
    match mode {
        ThemeMode::Light => ThemeVariant::Light,
        ThemeMode::Dark => ThemeVariant::Dark,
        ThemeMode::System => match window_appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeVariant::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeVariant::Light,
        },
    }
}

macro_rules! theme_tokens {
    ($( $id:literal: $name:ident => $light:expr, $dark:expr; )+) => {
        $(
            pub(crate) const $name: u32 = THEME_TOKEN_PREFIX | $id;
        )+

        /// 解析静态色板 token（主色族 token 不在此处处理，由 accent 预设动态解析）。
        fn resolve_static_token(color: u32, variant: ThemeVariant) -> u32 {
            match color {
                $(
                    $name => match variant {
                        ThemeVariant::Light => $light,
                        ThemeVariant::Dark => $dark,
                    },
                )+
                _ => color,
            }
        }
    };
}

theme_tokens! {
    // 冲突来源色与“是否已解决”状态色独立，三栏不会把传入版本当作错误。
    130: CONFLICT_OURS_BG => 0xE5F3F1, 0x213D3D;
    131: CONFLICT_THEIRS_BG => 0xEFEBFA, 0x373048;
    132: CONFLICT_PENDING_BG => 0xFFF4DF, 0x3D321F;
    133: CONFLICT_RESOLVED_BG => 0xE9F5EC, 0x20372A;
    134: CONFLICT_EDITOR_BG => 0xFBFCFF, 0x191D25;
    135: CONFLICT_GUTTER_BG => 0xF1F4FB, 0x202530;
    136: CONFLICT_OURS_ACCENT => 0x0D9488, 0x6AC7BC;
    137: CONFLICT_THEIRS_ACCENT => 0x7553A3, 0xBBA0E5;
    // ── 基础色板 ──────────────────────────────────────────
    1: BACKGROUND => 0xffffff, 0x111318;
    2: FOREGROUND => 0x2A2933, 0xE8E8EC;
    3: CARD => 0xffffff, 0x181A20;
    4: CARD_FOREGROUND => 0x2A2933, 0xE8E8EC;
    8: SECONDARY => 0xD9D9DB, 0x343740;
    9: SECONDARY_FOREGROUND => 0x2A2933, 0xE8E8EC;
    10: MUTED_FOREGROUND => 0x616167, 0xA8A8B0;
    11: ACCENT => 0xF5F5F5, 0x24262D;
    12: ACCENT_FOREGROUND => 0x2A2933, 0xE8E8EC;
    13: DESTRUCTIVE => 0xCC3314, 0xFF7863;
    14: DESTRUCTIVE_FOREGROUND => 0xffffff, 0x1D0905;
    15: BORDER => 0xC5C5CB, 0x3E414B;
    16: INPUT => 0xC5C5CB, 0x3E414B;
    17: WHITE => 0xffffff, 0xffffff;
    18: POPOVER => 0xffffff, 0x1C1E25;
    19: POPOVER_FOREGROUND => 0x2A2933, 0xE8E8EC;
    20: TILE => 0xF5F5F5, 0x24262D;

    // ── 侧边栏 ────────────────────────────────────────────
    21: SIDEBAR => 0xffffff, 0x14161B;
    22: SIDEBAR_FOREGROUND => 0x939399, 0xA8A8B0;
    23: SIDEBAR_ACCENT => 0xF5F5F5, 0x24262D;
    24: SIDEBAR_ACCENT_FOREGROUND => 0x2A2933, 0xE8E8EC;
    25: SIDEBAR_PRIMARY_FOREGROUND => 0x2A2933, 0xE8E8EC;
    26: SIDEBAR_BORDER => 0xD9D9DB, 0x343740;

    // ── Git 状态色 ─────────────────────────────────────────
    27: GIT_ADDED => 0x2DA44E, 0x56D364;
    28: GIT_MODIFIED => 0x0066FF, 0x58A6FF;
    29: GIT_REMOVED => 0xCF222E, 0xFF7B72;
    30: GIT_UNTRACKED => 0x8B949E, 0xA8A8B0;
    // 重命名 / 类型变更：橙（浅色深橙、深色橙，白字可读）
    91: GIT_RENAMED => 0xBC4C00, 0xDB6D28;

    // ── Diff 配色 ──────────────────────────────────────────
    31: DIFF_ADDED_BG => 0xE6F4EA, 0x183A27;
    32: DIFF_ADDED_TEXT => 0x1A7F37, 0x7EE787;
    33: DIFF_REMOVED_BG => 0xFFEBE9, 0x3D1F22;
    34: DIFF_REMOVED_TEXT => 0xCF222E, 0xFFA198;
    35: DIFF_HEADER_BG => 0xF5F5F5, 0x24262D;
    36: DIFF_HEADER_TEXT => 0x616167, 0xA8A8B0;

    // ── 语义状态色 ────────────────────────────────────────
    37: COLOR_ERROR => 0xFFBFB2, 0x4A211B;
    38: COLOR_ERROR_FOREGROUND => 0x590F00, 0xFFB4A8;
    39: COLOR_SUCCESS => 0xA1E5A1, 0x173D25;
    40: COLOR_SUCCESS_FOREGROUND => 0x003300, 0x7EE787;
    41: COLOR_WARNING => 0xFFD9B2, 0x4B3516;
    42: COLOR_WARNING_FOREGROUND => 0x4D2700, 0xF2CC60;
    43: COLOR_INFO => 0xC9D6F0, 0x1D3350;
    44: COLOR_INFO_FOREGROUND => 0x001133, 0x79C0FF;

    // ── 输入框 ────────────────────────────────────────────
    45: INPUT_BG => 0xffffff, 0x181A20;
    46: INPUT_BG_FOCUSED => 0xffffff, 0x1C1E25;
    47: INPUT_BORDER => 0xC5C5CB, 0x3E414B;
    // 主色族 token（48 INPUT_BORDER_FOCUSED、50 INPUT_SELECTION）见下方 accent 声明。
    49: INPUT_PLACEHOLDER => 0x61616799, 0xA8A8B099;
    51: INPUT_CARET => 0x2A2933, 0xE8E8EC;
    // hunk 分隔行底色：需与 CARD（0xffffff/0x181A20）拉开明显层次
    //（DIFF_HEADER_BG 与 ACCENT/TILE 同值太接近底色）。
    92: DIFF_HUNK_BG => 0xE9E9EE, 0x2A2D36;

    // ── 弹窗和对话 ────────────────────────────────────────
    52: DIALOG_OVERLAY => 0x0f172a55, 0x00000088;
    53: TOOLTIP_BG => 0x2A2933, 0x2A2933;
    54: TOOLTIP_BORDER => 0x3A3955, 0x555768;

    // ── 提交历史图 ────────────────────────────────────────
    55: HISTORY_GRAPH_0 => 0xf97316, 0xfb923c;
    56: HISTORY_GRAPH_1 => 0x14b8a6, 0x2dd4bf;
    57: HISTORY_GRAPH_2 => 0x3b82f6, 0x60a5fa;
    58: HISTORY_GRAPH_3 => 0xeab308, 0xfacc15;
    59: HISTORY_GRAPH_4 => 0xef4444, 0xf87171;
    60: HISTORY_GRAPH_5 => 0x8b5cf6, 0xa78bfa;
    61: HISTORY_GRAPH_6 => 0x22c55e, 0x4ade80;
    62: HISTORY_GRAPH_7 => 0xec4899, 0xf472b6;

    // ── 引用标签色 ────────────────────────────────────────
    63: REF_LOCAL_BG => 0xE6F4EA, 0x183A27;
    64: REF_LOCAL_BORDER => 0x2DA44E, 0x56D364;
    65: REF_LOCAL_TEXT => 0x1A7F37, 0x7EE787;
    66: REF_REMOTE_BG => 0xC9D6F0, 0x1D3350;
    67: REF_REMOTE_BORDER => 0x0066FF, 0x58A6FF;
    68: REF_REMOTE_TEXT => 0x003399, 0x79C0FF;
    69: REF_TAG_BG => 0xFFF2D9, 0x483816;
    70: REF_TAG_BORDER => 0xD4A72C, 0xDDBB4D;
    71: REF_TAG_TEXT => 0x7C5800, 0xF2CC60;
    // 主色族 token（72 REF_HEAD_BG）见下方 accent 声明。
    73: REF_HEAD_TEXT => 0xffffff, 0x111318;

    // ── 反馈/Toast ────────────────────────────────────────
    74: FEEDBACK_INFO_BG => 0xC9D6F0, 0x1D3350;
    75: FEEDBACK_INFO_BORDER => 0x0066FF, 0x58A6FF;
    76: FEEDBACK_INFO_TEXT => 0x001133, 0xB6DBFF;
    77: FEEDBACK_SUCCESS_BG => 0xA1E5A1, 0x173D25;
    78: FEEDBACK_SUCCESS_BORDER => 0x2DA44E, 0x56D364;
    79: FEEDBACK_SUCCESS_TEXT => 0x003300, 0xA7F3B5;
    80: FEEDBACK_WARNING_BG => 0xFFD9B2, 0x4B3516;
    81: FEEDBACK_WARNING_BORDER => 0xD4A72C, 0xDDBB4D;
    82: FEEDBACK_WARNING_TEXT => 0x4D2700, 0xFFE08A;
    83: FEEDBACK_ERROR_BG => 0xFFBFB2, 0x4A211B;
    84: FEEDBACK_ERROR_BORDER => 0xCF222E, 0xFF7B72;
    85: FEEDBACK_ERROR_TEXT => 0x590F00, 0xFFC1B8;

    // ── 进度条 ────────────────────────────────────────────
    86: PROGRESS_TRACK => 0xE0E0E3, 0x343740;
    // 主色族 token（87 PROGRESS_FILL）见下方 accent 声明。

    // ── 滚动条 ────────────────────────────────────────────
    88: SCROLLBAR_TRACK => 0xF5F5F5CC, 0x24262DCC;
    89: SCROLLBAR_THUMB => 0xC5C5CBDD, 0x555863DD;
    90: SCROLLBAR_THUMB_ACTIVE => 0x939399EE, 0x777A86EE;

    // ── Focus Workbench 设计基础 ───────────────────────────
    // 旧 token 保持不变；以下语义 token 供新壳层和后续 view 逐步迁移。
    93: SURFACE_CANVAS => 0xF8F9FB, 0x101216;
    94: SURFACE_BASE => 0xFFFFFF, 0x181A20;
    95: SURFACE_RAISED => 0xFFFFFF, 0x20232B;
    96: SURFACE_SUNKEN => 0xF1F3F6, 0x16181D;
    97: SURFACE_OVERLAY => 0xFFFFFF, 0x242730;
    98: CONTENT_PRIMARY => 0x20232B, 0xF0F1F4;
    99: CONTENT_SECONDARY => 0x5E6470, 0xB3B8C3;
    // 深色值兼作 Kit Input/Textarea 占位符（叠在混合底色 #2C323D 上），
    // 保持对比度 >= 4.5:1 且仍弱于 CONTENT_SECONDARY。
    100: CONTENT_TERTIARY => 0x7E8491, 0x99A0AC;
    101: STATE_HOVER => 0xECEFF4, 0x2B2F39;
    102: STATE_SELECTION => 0xE8E6FB, 0x302D55;
    // 主色族 token（138 LIST_ROW_SELECTED_BG）见下方 accent 声明，随当前主题色动态切换。
    // Diff 行内词级变更底色：比整行 DIFF_*_BG 深一档，叠在增删行之上标出局部变动词。
    139: DIFF_ADDED_WORD_BG => 0xB7E4C7, 0x285E3D;
    140: DIFF_REMOVED_WORD_BG => 0xFFC9C4, 0x6E2D33;
    // 主色族 token（103 STATE_FOCUS_RING）见下方 accent 声明。
    104: BORDER_MUTED => 0xE4E7EC, 0x2D313A;
    105: BORDER_STRONG => 0xB8BEC9, 0x505663;
    106: RAIL_SURFACE => 0xF4F6F9, 0x15171C;
    107: TITLEBAR_SURFACE => 0xFFFFFF, 0x181A20;
    108: SHADOW_ELEVATION_1 => 0x1820331F, 0x00000052;
    109: SHADOW_ELEVATION_2 => 0x18203333, 0x00000080;

    // ── 悬浮工作台（M3 壳层视觉层）──────────────────────────
    // 与上面的 Focus Workbench token 并存：壳层与本轮迁移的页面用这一组，
    // 未迁移页面不受影响；M7 清理阶段再合并重复项（见重构计划 §4.2）。
    //
    // 这一组表面色**必须是不带 alpha 的 6 位值**：`rgb()` 会把 8 位值按
    // (G, B, A) 解析（gpui `color.rs`：`[_, r, g, b] = hex.to_be_bytes()`），
    // 带 alpha 的 token 只能经 `rgba()` 消费。画板里的半透明面板按
    // 「面板色与下层环境底预合成后的实色」给出，单测守住这一点。
    110: WB_ENV => 0xF1F5FD, 0x0E1117;
    111: WB_TOOLBAR => 0xF9FBFF, 0x141922;
    // 导航面板：画板为 75% 浅面叠在环境底上的合成结果。
    112: WB_NAV => 0xF7FAFE, 0x151922;
    113: WB_PANEL => 0xFFFFFF, 0x1A1F29;
    115: WB_INPUT_SURFACE => 0xF5F8FD, 0x1B212B;
    116: WB_ROW_HOVER => 0xEFF4FD, 0x252B36;
    117: WB_SHADOW_PANEL => 0x3A5D9814, 0x00000052;
    118: WB_SHADOW_CONTROL => 0x3151830F, 0x00000040;
    // 分区标题行：面板内比面板底略沉一档的浅凹陷色（不是分割线，是分组底色）。
    119: WB_SECTION_HEADER => 0xF7F9FD, 0x1D222C;
    // 代码内容区（diff 正文）：保持平整底色，不随面板悬浮感加投影。
    120: WB_DIFF_SURFACE => 0xFFFFFF, 0x16191F;
    // 提交区：面板内独立抬起的一条工作条（与上方变更/差异区拉开层次）。
    121: WB_COMMIT_BAR => 0xFFFFFF, 0x1D222C;
    // 工作流文档：浅蓝轮廓、轻表面与展开态轮廓对应 V2 Pencil 稿。
    122: WORKFLOW_OUTLINE => 0xDEE7F7, 0x334158;
    123: WORKFLOW_OUTLINE_ACTIVE => 0xABCDFC, 0x345B88;
    124: WORKFLOW_SURFACE => 0xF9FBFF, 0x1B2230;
    125: WORKFLOW_META => 0x7888A6, 0xA0ADC5;
    126: WORKFLOW_SUCCESS_BG => 0xE5F8EC, 0x173D25;
    127: WORKFLOW_SUCCESS_TEXT => 0x2F9471, 0xA7F3B5;
    // 代码搜索命中高亮（普通命中与当前聚焦命中，带透明度的 RGBA token 经 rgba() 解析）。
    141: CODE_SEARCH_MATCH_BG => 0xF59E0B44, 0xF59E0B55;
    142: CODE_SEARCH_CURRENT_BG => 0xF59E0B99, 0xF59E0BA8;
    143: CODE_SEARCH_CURRENT_BORDER => 0xD97706, 0xFBBF24;

    // ── Code Wiki 组合方案语义色（Nuxt 导轨/键帽 + Cursor AI 阶段胶囊）──
    // 全为 6 位无 alpha 值，由 rgb() 解析；浅/深配对保证文字对比度 >= 4.5:1。
    150: WIKI_KBD_BG => 0xF1F3F6, 0x222630;
    151: WIKI_KBD_BORDER => 0xD5DAE2, 0x393E4B;
    152: WIKI_TOC_RAIL => 0xE2E6EE, 0x2C313C;
    153: WIKI_STAGE_THINKING_BG => 0xFDEEE6, 0x3A271E;
    154: WIKI_STAGE_THINKING_FG => 0x9A3E15, 0xF4B598;
    155: WIKI_STAGE_READ_BG => 0xE9F2FD, 0x1D2E42;
    156: WIKI_STAGE_READ_FG => 0x1D4ED8, 0x93C5FD;
    157: WIKI_STAGE_GREP_BG => 0xE6F6EE, 0x183427;
    158: WIKI_STAGE_GREP_FG => 0x116B4A, 0x7CE3B4;
    159: WIKI_STAGE_EDIT_BG => 0xF1ECFD, 0x2C2343;
    160: WIKI_STAGE_EDIT_FG => 0x6D28D9, 0xC4B5FD;
}

// ── 主色族 token（受 accent 预设动态控制）─────────────────
// 这些 token 的真实色值由当前激活的 accent 预设决定，运行时可切换。
// const 仅声明 token ID，解析在 resolve_accent_token 中完成。
pub(crate) const PRIMARY: u32 = THEME_TOKEN_PREFIX | 5;
pub(crate) const PRIMARY_FOREGROUND: u32 = THEME_TOKEN_PREFIX | 6;
pub(crate) const PRIMARY_SUBTLE: u32 = THEME_TOKEN_PREFIX | 7;
pub(crate) const INPUT_BORDER_FOCUSED: u32 = THEME_TOKEN_PREFIX | 48;
pub(crate) const INPUT_SELECTION: u32 = THEME_TOKEN_PREFIX | 50;
pub(crate) const REF_HEAD_BG: u32 = THEME_TOKEN_PREFIX | 72;
pub(crate) const PROGRESS_FILL: u32 = THEME_TOKEN_PREFIX | 87;
pub(crate) const STATE_FOCUS_RING: u32 = THEME_TOKEN_PREFIX | 103;
/// 实心主操作按钮专用背景/前景：深色下收敛大面积填充的明度与饱和度，
/// 避免高饱和亮色按钮在沉稳暗底上过「跳」，同时不影响细线条/文字使用的 PRIMARY。
pub(crate) const PRIMARY_BUTTON_BG: u32 = THEME_TOKEN_PREFIX | 141;
pub(crate) const PRIMARY_BUTTON_FOREGROUND: u32 = THEME_TOKEN_PREFIX | 142;
/// 列表次级选中行底色：跟随当前主题色的低饱和柔底色，配合左缘 2px PRIMARY 竖条，
/// 避免在暖色/绿色主题下与静态冷蓝撞色，同时比主导航的 PRIMARY_SUBTLE 更克制沉稳。
pub(crate) const LIST_ROW_SELECTED_BG: u32 = THEME_TOKEN_PREFIX | 138;

/// 一个主题色预设的浅色/深色色对。元组按 (浅色, 深色) 顺序。
#[derive(Clone, Copy, Debug)]
pub(crate) struct AccentPalette {
    /// 主色（文字、图标、指示条、链接）
    pub primary: (u32, u32),
    /// 主色上的文字
    pub foreground: (u32, u32),
    /// 实心主按钮底色（浅色同 primary；深色收敛饱和度与明度以协调暗色面板）
    pub button_bg: (u32, u32),
    /// 实心主按钮上的文字（保证深色下对比度 >= 4.5:1）
    pub button_fg: (u32, u32),
    /// 主色淡背景（主导航 / 当前分支选中底色）
    pub subtle: (u32, u32),
    /// 列表行选中底色（比 subtle 更低饱和克制的同色系柔底，避免同屏大面积高彩块）
    pub list_selected: (u32, u32),
    /// 输入框聚焦边框
    pub focused_border: (u32, u32),
    /// 输入选区（带透明度）
    pub selection: (u32, u32),
    /// HEAD 引用标签底色
    pub head_bg: (u32, u32),
    /// 进度条填充色
    pub progress_fill: (u32, u32),
}

/// 预置主题色。索引 0「靛蓝」为默认，其值与历史硬编码完全一致（回归保护）。
/// 其余 8 种按色相环选取，每种均手工调配浅/深与派生色，保证深色下可读性。
pub(crate) const ACCENT_PRESETS: &[(&str, AccentPalette)] = &[
    // 0 靛蓝（默认，沿用原值）
    (
        "靛蓝",
        AccentPalette {
            primary: (0x5749F4, 0x9A92FF),
            foreground: (0xFFFFFF, 0x111318),
            button_bg: (0x5749F4, 0x5B50E8),
            button_fg: (0xFFFFFF, 0xFFFFFF),
            subtle: (0xE8E6FB, 0x302D55),
            list_selected: (0xE6E4F8, 0x2C2A4C),
            focused_border: (0x5749F4, 0x9A92FF),
            selection: (0x5749F433, 0x9A92FF55),
            head_bg: (0x5749F4, 0x9A92FF),
            progress_fill: (0x5749F4, 0x9A92FF),
        },
    ),
    // 1 紫罗兰
    (
        "紫罗兰",
        AccentPalette {
            primary: (0x7C3AED, 0xA78BFA),
            foreground: (0xFFFFFF, 0x14101F),
            button_bg: (0x7C3AED, 0x7842DC),
            button_fg: (0xFFFFFF, 0xFFFFFF),
            subtle: (0xEDE5FE, 0x2A1F4A),
            list_selected: (0xEAE3F7, 0x31264D),
            focused_border: (0x7C3AED, 0xA78BFA),
            selection: (0x7C3AED33, 0xA78BFA55),
            head_bg: (0x7C3AED, 0xA78BFA),
            progress_fill: (0x7C3AED, 0xA78BFA),
        },
    ),
    // 2 玫红
    (
        "玫红",
        AccentPalette {
            primary: (0xDB2777, 0xF472B6),
            foreground: (0xFFFFFF, 0x1D0A14),
            button_bg: (0xDB2777, 0xC42B6E),
            button_fg: (0xFFFFFF, 0xFFFFFF),
            subtle: (0xFCE7F3, 0x3D1428),
            list_selected: (0xF7E3EE, 0x402235),
            focused_border: (0xDB2777, 0xF472B6),
            selection: (0xDB277733, 0xF472B655),
            head_bg: (0xDB2777, 0xF472B6),
            progress_fill: (0xDB2777, 0xF472B6),
        },
    ),
    // 3 橙
    (
        "橙",
        AccentPalette {
            primary: (0xEA580C, 0xFB923C),
            foreground: (0xFFFFFF, 0x1D0E03),
            button_bg: (0xEA580C, 0xBE4D0E),
            button_fg: (0xFFFFFF, 0xFFFFFF),
            subtle: (0xFFEAD2, 0x3A1E08),
            list_selected: (0xF9E6D4, 0x3D291C),
            focused_border: (0xEA580C, 0xFB923C),
            selection: (0xEA580C33, 0xFB923C55),
            head_bg: (0xEA580C, 0xFB923C),
            progress_fill: (0xEA580C, 0xFB923C),
        },
    ),
    // 4 青
    (
        "青",
        AccentPalette {
            primary: (0x0891B2, 0x22D3EE),
            foreground: (0xFFFFFF, 0x04212B),
            button_bg: (0x0891B2, 0x0E7E98),
            button_fg: (0xFFFFFF, 0xFFFFFF),
            subtle: (0xCFFAFE, 0x0A333D),
            list_selected: (0xDAF0F5, 0x183740),
            focused_border: (0x0891B2, 0x22D3EE),
            selection: (0x0891B233, 0x22D3EE55),
            head_bg: (0x0891B2, 0x22D3EE),
            progress_fill: (0x0891B2, 0x22D3EE),
        },
    ),
    // 5 翠绿
    (
        "翠绿",
        AccentPalette {
            primary: (0x16A34A, 0x4ADE80),
            foreground: (0xFFFFFF, 0x052114),
            button_bg: (0x16A34A, 0x188243),
            button_fg: (0xFFFFFF, 0xFFFFFF),
            subtle: (0xDCFCE7, 0x0D3320),
            list_selected: (0xDCF2E4, 0x1C392A),
            focused_border: (0x16A34A, 0x4ADE80),
            selection: (0x16A34A33, 0x4ADE8055),
            head_bg: (0x16A34A, 0x4ADE80),
            progress_fill: (0x16A34A, 0x4ADE80),
        },
    ),
    // 6 石墨
    (
        "石墨",
        AccentPalette {
            primary: (0x374151, 0x9CA3AF),
            foreground: (0xFFFFFF, 0x111318),
            button_bg: (0x374151, 0x8A93A2),
            button_fg: (0xFFFFFF, 0x111318),
            subtle: (0xE5E7EB, 0x262A33),
            list_selected: (0xE2E6EC, 0x313641),
            focused_border: (0x374151, 0x9CA3AF),
            selection: (0x37415133, 0x9CA3AF55),
            head_bg: (0x374151, 0x9CA3AF),
            progress_fill: (0x374151, 0x9CA3AF),
        },
    ),
    // 7 金棕
    (
        "金棕",
        AccentPalette {
            primary: (0xA16207, 0xFACC15),
            foreground: (0xFFFFFF, 0x1F1804),
            button_bg: (0xA16207, 0xD4A21B),
            button_fg: (0xFFFFFF, 0x1C1504),
            subtle: (0xFEF3C7, 0x332A0E),
            list_selected: (0xF5EBC9, 0x3B311B),
            focused_border: (0xA16207, 0xFACC15),
            selection: (0xA1620733, 0xFACC1555),
            head_bg: (0xA16207, 0xFACC15),
            progress_fill: (0xA16207, 0xFACC15),
        },
    ),
    // 8 天蓝
    (
        "天蓝",
        AccentPalette {
            primary: (0x2563EB, 0x60A5FA),
            foreground: (0xFFFFFF, 0x0A1430),
            button_bg: (0x2563EB, 0x2968DF),
            button_fg: (0xFFFFFF, 0xFFFFFF),
            subtle: (0xDBEAFE, 0x122140),
            list_selected: (0xDCE9FA, 0x1F3252),
            focused_border: (0x2563EB, 0x60A5FA),
            selection: (0x2563EB33, 0x60A5FA55),
            head_bg: (0x2563EB, 0x60A5FA),
            progress_fill: (0x2563EB, 0x60A5FA),
        },
    ),
];

/// 当前激活的主题色索引（运行时可切换）。
static ACTIVE_ACCENT: AtomicU8 = AtomicU8::new(0);

/// 设置当前主题色预设索引。越界时回退到默认（靛蓝）。
pub(crate) fn set_active_accent(index: usize) {
    let clamped = if index < ACCENT_PRESETS.len() {
        index as u8
    } else {
        0
    };
    ACTIVE_ACCENT.store(clamped, Ordering::Relaxed);
}

/// 当前激活的主题色预设。
pub(crate) fn active_accent() -> &'static AccentPalette {
    let index = ACTIVE_ACCENT.load(Ordering::Relaxed) as usize;
    ACCENT_PRESETS
        .get(index)
        .map(|(_, palette)| palette)
        .unwrap_or(&ACCENT_PRESETS[0].1)
}

/// 主题色聚焦环沿用原有浅/深主题的透明度，只把 RGB 换成当前 accent 的聚焦边框色。
/// 透明度用十进制表达，避免在业务 view 中散落 RGBA 字面颜色。
const FOCUS_RING_LIGHT_ALPHA: u32 = 85;
const FOCUS_RING_DARK_ALPHA: u32 = 102;

const fn with_alpha(color: u32, alpha: u32) -> u32 {
    (color << 8) | alpha
}

/// 解析主色族 token：按当前激活的 accent 预设取浅/深值。
/// 非主色族 token 返回 None，交由静态色板处理。
fn resolve_accent_token(color: u32, variant: ThemeVariant) -> Option<u32> {
    let accent = active_accent();
    let pick = |pair: (u32, u32)| match variant {
        ThemeVariant::Light => pair.0,
        ThemeVariant::Dark => pair.1,
    };
    match color {
        PRIMARY => Some(pick(accent.primary)),
        PRIMARY_FOREGROUND => Some(pick(accent.foreground)),
        PRIMARY_BUTTON_BG => Some(pick(accent.button_bg)),
        PRIMARY_BUTTON_FOREGROUND => Some(pick(accent.button_fg)),
        PRIMARY_SUBTLE => Some(pick(accent.subtle)),
        LIST_ROW_SELECTED_BG => Some(pick(accent.list_selected)),
        INPUT_BORDER_FOCUSED => Some(pick(accent.focused_border)),
        INPUT_SELECTION => Some(pick(accent.selection)),
        REF_HEAD_BG => Some(pick(accent.head_bg)),
        PROGRESS_FILL => Some(pick(accent.progress_fill)),
        STATE_FOCUS_RING => Some(with_alpha(
            pick(accent.focused_border),
            match variant {
                ThemeVariant::Light => FOCUS_RING_LIGHT_ALPHA,
                ThemeVariant::Dark => FOCUS_RING_DARK_ALPHA,
            },
        )),
        _ => None,
    }
}

pub(crate) const HISTORY_GRAPH_COLORS: [u32; 8] = [
    HISTORY_GRAPH_0,
    HISTORY_GRAPH_1,
    HISTORY_GRAPH_2,
    HISTORY_GRAPH_3,
    HISTORY_GRAPH_4,
    HISTORY_GRAPH_5,
    HISTORY_GRAPH_6,
    HISTORY_GRAPH_7,
];

/// 按 variant 解析颜色：主色族 token 走 accent 预设，其余走静态色板，字面颜色原样透传。
pub(crate) fn resolve_color_for_variant(color: u32, variant: ThemeVariant) -> u32 {
    if let Some(resolved) = resolve_accent_token(color, variant) {
        return resolved;
    }
    resolve_static_token(color, variant)
}

pub(crate) fn resolve_color(color: u32) -> u32 {
    resolve_color_for_variant(color, active_variant())
}

/// 主题感知的 RGB 转换入口；普通字面颜色会原样透传。
pub(crate) fn rgb(color: u32) -> Rgba {
    gpui_rgb(resolve_color(color))
}

/// 主题感知的 RGBA 转换入口；用于选区、遮罩和滚动条等含透明度颜色。
pub(crate) fn rgba(color: u32) -> Rgba {
    gpui_rgba(resolve_color(color))
}

// ── Focus Workbench 尺度 token ─────────────────────────────
// 采用 4px 间距基线；名称表达密度角色，避免业务 view 散落魔法数。
// 部分 token 为后续页面 owner 预留，仍由设计系统文档和单测约束。
#[allow(dead_code)]
pub(crate) const SPACE_1: f32 = 4.0;
pub(crate) const SPACE_2: f32 = 8.0;
pub(crate) const SPACE_3: f32 = 12.0;
pub(crate) const SPACE_4: f32 = 16.0;
#[allow(dead_code)]
pub(crate) const SPACE_5: f32 = 20.0;
pub(crate) const SPACE_6: f32 = 24.0;

pub(crate) const TYPE_META: f32 = 11.0;
pub(crate) const TYPE_BODY: f32 = 12.0;
pub(crate) const TYPE_TITLE: f32 = 14.0;
pub(crate) const TYPE_PAGE_TITLE: f32 = 16.0;
/// 顶栏品牌字（最新 Pencil 稿的 "Khaslana" 字号）。
pub(crate) const TYPE_BRAND: f32 = 21.0;

/// GPUI Kit 组件的 rem 尺度基准（**不是**应用正文字号）。
///
/// Kit 的 `Root::render` 会执行 `window.set_rem_size(cx.theme().font_size)`，
/// 而 `gpui-pre` 的间距与字号工具方法全部是 `rems()`（`gpui-pre-macros`
/// 的 `box_style_suffixes`：`2 => 0.5rem`、`4 => 1rem`、`7 => 1.75rem`）。
/// 因此 `theme.font_size` 决定的是**整套 Kit 组件几何的缩放基准**，
/// 而不是「Kit 文字多大」这一件事。
///
/// Kit 的 doc 与自带 demo 都按 16px 基准设计；若跟着 `TYPE_BODY`（12）走，
/// 整套 Kit 会缩到 75%：`SidebarMenuItem` 行高只剩 21px，`SettingItem` 的
/// 标签列 `max_w_3_5`（0.875rem）被压到 10.5px 直接把标签挤碎。
/// 所以这里与 `TYPE_BODY` 解耦，固定 16。
pub(crate) const KIT_REM_BASE: f32 = 16.0;

#[allow(dead_code)]
pub(crate) const CONTROL_HEIGHT_COMPACT: f32 = 28.0;
pub(crate) const CONTROL_HEIGHT_REGULAR: f32 = 32.0;
/// 顶栏命令与输入控件的统一高度（最新 Pencil 稿 60px 顶栏内的 36px 控件）。
pub(crate) const CONTROL_HEIGHT_TOOLBAR: f32 = 36.0;
pub(crate) const ROW_HEIGHT_COMPACT: f32 = 28.0;
pub(crate) const TITLEBAR_HEIGHT: f32 = 60.0;
/// 自绘窗口控制按钮：32 × 32、间距 2px、距右缘 12px（最新 Pencil 稿第五版）。
pub(crate) const WINDOW_CONTROL_SIZE: f32 = 32.0;
pub(crate) const WINDOW_CONTROL_GAP: f32 = 2.0;
pub(crate) const WINDOW_CONTROLS_RIGHT_INSET: f32 = 12.0;
/// Context Navigator 收起态窄条宽度（只剩展开箭头 + 模式图标）。
pub(crate) const NAVIGATOR_COLLAPSED_WIDTH: f32 = 48.0;

// 圆角阶梯（2026-11-12 用户反馈区域圆角过大后整体收紧）：旧 6/8/10/16/18
// 偏消费级软圆角，与密集原生 IDE 的利落感不符；现 6/6/8/10/12，面板与导航
// 明显更挺括。窗口外壳 24 为已确认决策，不随此次收紧。
pub(crate) const RADIUS_XS: f32 = 6.0;
pub(crate) const RADIUS_SM: f32 = 6.0;
#[allow(dead_code)]
pub(crate) const RADIUS_MD: f32 = 8.0;
/// 工作面板圆角（文件列表、差异外壳、提交区）。
pub(crate) const RADIUS_PANEL: f32 = 10.0;
/// 导航外壳圆角（画板比工作面板大一档）。
pub(crate) const RADIUS_NAV: f32 = 12.0;
/// 窗口圆角：外壳本身就是那张圆角卡片（画板把外围桌面装饰去掉，以圆角内容为边界）。
pub(crate) const RADIUS_WINDOW: f32 = 24.0;
pub(crate) const RADIUS_PILL: f32 = 999.0;

/// 当前窗口圆角（逻辑像素）。
///
/// 「透明窗口 + 根元素圆角」方案里，gpui 的 `overflow_hidden` 只裁**矩形**，
/// 圆角必须由每一层真正铺到底的色块自己画（根背景、顶栏、全屏遮罩）。窗口最大化时
/// 圆角要归零，否则四角会露出桌面；这个值由 `RepositoryView::render` 按窗口状态写入，
/// 供上面那些铺色层读取。
static WINDOW_RADIUS: AtomicU32 = AtomicU32::new(RADIUS_WINDOW as u32);

pub(crate) fn set_window_radius(radius: f32) {
    WINDOW_RADIUS.store(radius.max(0.0).round() as u32, Ordering::Relaxed);
}

pub(crate) fn window_radius() -> f32 {
    WINDOW_RADIUS.load(Ordering::Relaxed) as f32
}

/// 动效只用于 hover / active 的瞬态反馈；不引入会干扰桌面操作的装饰性动画。
#[allow(dead_code)]
pub(crate) const MOTION_FAST_MS: u32 = 120;
#[allow(dead_code)]
pub(crate) const MOTION_STANDARD_MS: u32 = 180;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard, OnceLock};

    /// 强调色是进程级全局状态：改动它的测试必须串行，否则并行执行时
    /// 一个测试的 `set_active_accent` 会让另一个测试读到别的预设（实测偶发失败）。
    fn accent_lock() -> MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn theme_tokens_resolve_to_distinct_light_and_dark_colors() {
        assert_eq!(
            resolve_color_for_variant(BACKGROUND, ThemeVariant::Light),
            0xffffff
        );
        assert_eq!(
            resolve_color_for_variant(BACKGROUND, ThemeVariant::Dark),
            0x111318
        );
        assert_ne!(
            resolve_color_for_variant(DIFF_ADDED_BG, ThemeVariant::Light),
            resolve_color_for_variant(DIFF_ADDED_BG, ThemeVariant::Dark)
        );
    }

    #[test]
    fn literal_colors_are_not_treated_as_theme_tokens() {
        assert_eq!(
            resolve_color_for_variant(0x123456, ThemeVariant::Dark),
            0x123456
        );
    }

    #[test]
    fn system_mode_follows_window_appearance() {
        assert_eq!(
            variant_for_mode(ThemeMode::System, WindowAppearance::Light),
            ThemeVariant::Light
        );
        assert_eq!(
            variant_for_mode(ThemeMode::System, WindowAppearance::Dark),
            ThemeVariant::Dark
        );
        assert_eq!(
            variant_for_mode(ThemeMode::Light, WindowAppearance::Dark),
            ThemeVariant::Light
        );
    }

    #[test]
    fn accent_presets_have_expected_count_and_default_indigo() {
        // 预置 9 种主题色
        assert_eq!(ACCENT_PRESETS.len(), 9);
        // 默认预设 0 是「靛蓝」，且其主色与历史硬编码值完全一致（回归保护）
        let (name, palette) = &ACCENT_PRESETS[0];
        assert_eq!(*name, "靛蓝");
        assert_eq!(palette.primary, (0x5749F4, 0x9A92FF));
        assert_eq!(palette.focused_border, (0x5749F4, 0x9A92FF));
        assert_eq!(palette.selection, (0x5749F433, 0x9A92FF55));
        assert_eq!(palette.head_bg, (0x5749F4, 0x9A92FF));
        assert_eq!(palette.progress_fill, (0x5749F4, 0x9A92FF));
    }

    #[test]
    fn accent_switching_changes_primary_resolution() {
        let _guard = accent_lock();
        // 重置为默认，避免其他测试干扰
        set_active_accent(0);
        assert_eq!(
            resolve_color_for_variant(PRIMARY, ThemeVariant::Light),
            0x5749F4
        );
        // 切换到紫罗兰（索引 1）
        set_active_accent(1);
        assert_eq!(
            resolve_color_for_variant(PRIMARY, ThemeVariant::Light),
            0x7C3AED
        );
        assert_eq!(
            resolve_color_for_variant(PRIMARY, ThemeVariant::Dark),
            0xA78BFA
        );
        // 派生 token 也跟随
        assert_eq!(
            resolve_color_for_variant(INPUT_BORDER_FOCUSED, ThemeVariant::Light),
            0x7C3AED
        );
        assert_eq!(
            resolve_color_for_variant(PROGRESS_FILL, ThemeVariant::Dark),
            0xA78BFA
        );
        // 聚焦环复用当前 accent 主色，同时保留浅/深主题透明度。
        assert_eq!(
            resolve_color_for_variant(STATE_FOCUS_RING, ThemeVariant::Light),
            with_alpha(ACCENT_PRESETS[1].1.focused_border.0, FOCUS_RING_LIGHT_ALPHA)
        );
        assert_eq!(
            resolve_color_for_variant(STATE_FOCUS_RING, ThemeVariant::Dark),
            with_alpha(ACCENT_PRESETS[1].1.focused_border.1, FOCUS_RING_DARK_ALPHA)
        );
        // 还原默认，避免污染后续测试
        set_active_accent(0);
    }

    #[test]
    fn accent_out_of_range_falls_back_to_default() {
        let _guard = accent_lock();
        set_active_accent(999);
        assert_eq!(
            resolve_color_for_variant(PRIMARY, ThemeVariant::Light),
            0x5749F4
        );
        set_active_accent(0);
    }

    #[test]
    fn non_accent_tokens_unaffected_by_accent_switch() {
        let _guard = accent_lock();
        set_active_accent(0);
        let bg_light = resolve_color_for_variant(BACKGROUND, ThemeVariant::Light);
        let selection_light = resolve_color_for_variant(STATE_SELECTION, ThemeVariant::Light);
        set_active_accent(2);
        // 非主色族 token 不应受 accent 切换影响
        assert_eq!(
            resolve_color_for_variant(BACKGROUND, ThemeVariant::Light),
            bg_light
        );
        assert_eq!(
            resolve_color_for_variant(STATE_SELECTION, ThemeVariant::Light),
            selection_light
        );
        set_active_accent(0);
    }

    #[test]
    fn focus_ring_follows_accent_without_changing_static_state_tokens() {
        let _guard = accent_lock();
        set_active_accent(0);
        let indigo_ring_light = resolve_color_for_variant(STATE_FOCUS_RING, ThemeVariant::Light);
        let indigo_ring_dark = resolve_color_for_variant(STATE_FOCUS_RING, ThemeVariant::Dark);
        let indigo_hover = resolve_color_for_variant(STATE_HOVER, ThemeVariant::Light);
        let indigo_selection = resolve_color_for_variant(STATE_SELECTION, ThemeVariant::Dark);

        set_active_accent(4);
        assert_eq!(
            resolve_color_for_variant(STATE_FOCUS_RING, ThemeVariant::Light),
            with_alpha(ACCENT_PRESETS[4].1.focused_border.0, FOCUS_RING_LIGHT_ALPHA)
        );
        assert_eq!(
            resolve_color_for_variant(STATE_FOCUS_RING, ThemeVariant::Dark),
            with_alpha(ACCENT_PRESETS[4].1.focused_border.1, FOCUS_RING_DARK_ALPHA)
        );
        assert_ne!(
            resolve_color_for_variant(STATE_FOCUS_RING, ThemeVariant::Light),
            indigo_ring_light
        );
        assert_ne!(
            resolve_color_for_variant(STATE_FOCUS_RING, ThemeVariant::Dark),
            indigo_ring_dark
        );
        // hover/selection 等非 accent 状态 token 保持原语义色。
        assert_eq!(
            resolve_color_for_variant(STATE_HOVER, ThemeVariant::Light),
            indigo_hover
        );
        assert_eq!(
            resolve_color_for_variant(STATE_SELECTION, ThemeVariant::Dark),
            indigo_selection
        );
        set_active_accent(0);
    }

    #[test]
    fn focus_workbench_tokens_keep_density_and_theme_layers() {
        assert_eq!(SPACE_1, 4.0);
        assert_eq!(SPACE_6, 24.0);
        // 最新 Pencil 稿：顶栏 60px，窗口按钮 32 × 32、间距 2、距右 12。
        assert_eq!(TITLEBAR_HEIGHT, 60.0);
        assert_eq!(WINDOW_CONTROL_SIZE, 32.0);
        assert_eq!(WINDOW_CONTROL_GAP, 2.0);
        assert_eq!(WINDOW_CONTROLS_RIGHT_INSET, 12.0);
        assert!(CONTROL_HEIGHT_TOOLBAR < TITLEBAR_HEIGHT);
        assert_eq!(NAVIGATOR_COLLAPSED_WIDTH, 48.0);
        // 外壳就是那张圆角卡片：圆角比工作面板大一档。
        assert_eq!(RADIUS_WINDOW, 24.0);
        assert!(RADIUS_WINDOW > RADIUS_PANEL);
        assert!(CONTROL_HEIGHT_COMPACT < CONTROL_HEIGHT_REGULAR);
        assert_eq!(ROW_HEIGHT_COMPACT, 28.0);
        assert_ne!(
            resolve_color_for_variant(SURFACE_CANVAS, ThemeVariant::Light),
            resolve_color_for_variant(SURFACE_CANVAS, ThemeVariant::Dark)
        );
        assert_ne!(
            resolve_color_for_variant(STATE_HOVER, ThemeVariant::Light),
            resolve_color_for_variant(STATE_SELECTION, ThemeVariant::Light)
        );
    }

    /// 悬浮工作台 token：深浅两套必须不同（避免写成固定色），
    /// 且环境底与面板底要能拉开层次。
    #[test]
    fn workbench_tokens_separate_env_from_panel_in_both_variants() {
        for variant in [ThemeVariant::Light, ThemeVariant::Dark] {
            assert_ne!(
                resolve_color_for_variant(WB_ENV, variant),
                resolve_color_for_variant(WB_PANEL, variant)
            );
            assert_ne!(
                resolve_color_for_variant(WB_TOOLBAR, variant),
                resolve_color_for_variant(WB_PANEL, variant)
            );
            assert_ne!(
                resolve_color_for_variant(WB_ROW_HOVER, variant),
                resolve_color_for_variant(WB_PANEL, variant)
            );
        }
    }

    /// 悬浮工作台的表面色必须是无 alpha 的 6 位色：它们都经 `rgb()` 消费，
    /// 而 `rgb()` 会把 8 位值当成 (G, B, A) 解析——8 位白 `0xFFFFFFF7`
    /// 会渲染成奶油色 `#FFFFF7`（实测踩过），透明也只能用 `rgba(0x00000000)`。
    /// 阴影色是例外：它们只经 `rgba()` 消费，必须保留 alpha。
    #[test]
    fn workbench_surface_tokens_stay_opaque_for_rgb_consumption() {
        let surfaces = [
            WB_ENV,
            WB_TOOLBAR,
            WB_NAV,
            WB_PANEL,
            WB_INPUT_SURFACE,
            WB_ROW_HOVER,
            WB_SECTION_HEADER,
            WB_DIFF_SURFACE,
            WB_COMMIT_BAR,
        ];
        for token in surfaces {
            for variant in [ThemeVariant::Light, ThemeVariant::Dark] {
                assert!(
                    resolve_color_for_variant(token, variant) <= 0xFFFFFF,
                    "悬浮工作台表面 token 不能带 alpha：{token:#x}"
                );
            }
        }
        for token in [WB_SHADOW_PANEL, WB_SHADOW_CONTROL] {
            assert!(
                resolve_color_for_variant(token, ThemeVariant::Light) > 0xFFFFFF,
                "阴影 token 必须带 alpha：{token:#x}"
            );
        }
    }

    /// 窗口圆角：默认取设计值，最大化时归零（否则四角露出桌面），负数夹到 0。
    /// 只有渲染路径会写它，所以这个测试独占该全局状态是安全的。
    #[test]
    fn window_radius_defaults_to_design_value_and_clamps_negative() {
        assert_eq!(window_radius(), RADIUS_WINDOW);
        set_window_radius(-4.0);
        assert_eq!(window_radius(), 0.0);
        set_window_radius(RADIUS_WINDOW);
        assert_eq!(window_radius(), RADIUS_WINDOW);
    }

    fn relative_luminance(hex: u32) -> f64 {
        let channel = |shift: u32| {
            let v = ((hex >> shift) & 0xFF) as f64 / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    fn contrast_ratio(a: u32, b: u32) -> f64 {
        let (l1, l2) = {
            let la = relative_luminance(a);
            let lb = relative_luminance(b);
            if la >= lb { (la, lb) } else { (lb, la) }
        };
        (l1 + 0.05) / (l2 + 0.05)
    }

    /// 深色实心主按钮收敛饱和度后，9 套主题色均须保持 WCAG AA（>= 4.5:1）可读性，
    /// 且深色三级文字（输入框占位符）在提交条输入框合成底色（#2C323D）上也达标。
    #[test]
    fn dark_primary_buttons_and_tertiary_text_meet_contrast_thresholds() {
        let _guard = accent_lock();
        for (index, (name, palette)) in ACCENT_PRESETS.iter().enumerate() {
            set_active_accent(index);
            let dark_bg = resolve_color_for_variant(PRIMARY_BUTTON_BG, ThemeVariant::Dark);
            let dark_fg = resolve_color_for_variant(PRIMARY_BUTTON_FOREGROUND, ThemeVariant::Dark);
            assert_eq!(dark_bg, palette.button_bg.1);
            assert_eq!(dark_fg, palette.button_fg.1);
            let ratio = contrast_ratio(dark_bg, dark_fg);
            assert!(
                ratio >= 4.5,
                "{name} 深色主按钮对比度不足：{ratio:.2}:1 (bg={dark_bg:#06x}, fg={dark_fg:#06x})"
            );
            let light_bg = resolve_color_for_variant(PRIMARY_BUTTON_BG, ThemeVariant::Light);
            let light_fg = resolve_color_for_variant(PRIMARY_BUTTON_FOREGROUND, ThemeVariant::Light);
            assert!(
                contrast_ratio(light_bg, light_fg) >= 3.0,
                "{name} 浅色主按钮对比度不足"
            );
        }
        set_active_accent(0);

        let dark_tertiary = resolve_color_for_variant(CONTENT_TERTIARY, ThemeVariant::Dark);
        let commit_input_dark_bg = 0x2C323D;
        let placeholder_ratio = contrast_ratio(dark_tertiary, commit_input_dark_bg);
        assert!(
            placeholder_ratio >= 4.5,
            "深色占位符对比度不足：{placeholder_ratio:.2}:1"
        );

        for token in [LIST_ROW_SELECTED_BG, DIFF_ADDED_WORD_BG, DIFF_REMOVED_WORD_BG] {
            let light = resolve_color_for_variant(token, ThemeVariant::Light);
            let dark = resolve_color_for_variant(token, ThemeVariant::Dark);
            assert_ne!(light, dark);
            assert!(light <= 0xFFFFFF && dark <= 0xFFFFFF);
        }

        // 列表选中态底色必须随当前主题色切换，同时在全部预设的浅/深主题下保持正文高可读性，
        // 并与悬停底色拉开可辨色差。
        for (idx, (name, palette)) in ACCENT_PRESETS.iter().enumerate() {
            set_active_accent(idx);
            for variant in [ThemeVariant::Light, ThemeVariant::Dark] {
                let selected_bg = resolve_color_for_variant(LIST_ROW_SELECTED_BG, variant);
                let expected = match variant {
                    ThemeVariant::Light => palette.list_selected.0,
                    ThemeVariant::Dark => palette.list_selected.1,
                };
                assert_eq!(selected_bg, expected, "{name} ({variant:?}) list_selected 未跟随主题色");
                let hover_bg = resolve_color_for_variant(WB_ROW_HOVER, variant);
                let fg = resolve_color_for_variant(CONTENT_PRIMARY, variant);
                assert!(
                    contrast_ratio(selected_bg, fg) >= 7.0,
                    "{name} ({variant:?}) 列表选中态正文对比度不足"
                );
                assert_ne!(selected_bg, hover_bg);
                let dr = ((selected_bg >> 16) & 0xFF).abs_diff((hover_bg >> 16) & 0xFF);
                let dg = ((selected_bg >> 8) & 0xFF).abs_diff((hover_bg >> 8) & 0xFF);
                let db = (selected_bg & 0xFF).abs_diff(hover_bg & 0xFF);
                assert!(
                    dr + dg + db >= 24,
                    "{name} ({variant:?}) 列表选中态与悬停底色过于接近 (selected={selected_bg:#06x}, hover={hover_bg:#06x})"
                );
            }
        }
        set_active_accent(0);
    }

    /// Code Wiki 组合方案新增的键帽、导轨与 4 组 AI 阶段胶囊色必须为 6 位无 alpha 值，
    /// 且每组阶段胶囊在浅/深主题下均满足 WCAG AA (>= 4.5:1) 可读性对比度。
    #[test]
    fn wiki_design_tokens_meet_contrast_and_rgb_bounds() {
        for token in [WIKI_KBD_BG, WIKI_KBD_BORDER, WIKI_TOC_RAIL] {
            let light = resolve_color_for_variant(token, ThemeVariant::Light);
            let dark = resolve_color_for_variant(token, ThemeVariant::Dark);
            assert_ne!(light, dark);
            assert!(light <= 0xFFFFFF && dark <= 0xFFFFFF);
        }
        let stage_pairs = [
            ("thinking", WIKI_STAGE_THINKING_BG, WIKI_STAGE_THINKING_FG),
            ("read", WIKI_STAGE_READ_BG, WIKI_STAGE_READ_FG),
            ("grep", WIKI_STAGE_GREP_BG, WIKI_STAGE_GREP_FG),
            ("edit", WIKI_STAGE_EDIT_BG, WIKI_STAGE_EDIT_FG),
        ];
        for (name, bg_token, fg_token) in stage_pairs {
            for variant in [ThemeVariant::Light, ThemeVariant::Dark] {
                let bg = resolve_color_for_variant(bg_token, variant);
                let fg = resolve_color_for_variant(fg_token, variant);
                assert!(bg <= 0xFFFFFF && fg <= 0xFFFFFF);
                let ratio = contrast_ratio(bg, fg);
                assert!(
                    ratio >= 4.5,
                    "Wiki stage {name} ({variant:?}) 对比度不足：{ratio:.2}:1 (bg={bg:#06x}, fg={fg:#06x})"
                );
            }
        }
    }
}
