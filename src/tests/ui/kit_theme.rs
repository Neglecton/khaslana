use super::*;

/// 深浅变体必须映射到对应的 Kit mode：`Theme::from(&ThemeColor)` 恒写
/// Light，桥接若漏了这层映射，深色主题下 Kit 输入组等组件的 is_dark()
/// 分支会走错（审查 R2）。
#[test]
fn kit_theme_mode_follows_variant() {
    assert_eq!(kit_theme_mode(ThemeVariant::Light), ThemeMode::Light);
    assert!(!kit_theme_mode(ThemeVariant::Light).is_dark());
    assert_eq!(kit_theme_mode(ThemeVariant::Dark), ThemeMode::Dark);
    assert!(kit_theme_mode(ThemeVariant::Dark).is_dark());
}

/// 选区底色是 accent 里唯一带透明度（`0xRRGGBBAA`）的字段，桥接必须用
/// `rgba()` 解析：`rgb()` 只认低 24 位，会把 alpha 字节当成蓝色通道，
/// 把 `0x16A34A33` 截成 `0xA34A33` 暗红棕色块（实测在输入框全选文字时复现）。
#[test]
fn accent_selection_alpha_survives_rgba_parsing() {
    for (name, palette) in ui_theme::ACCENT_PRESETS {
        for selection in [palette.selection.0, palette.selection.1] {
            let alpha = selection & 0xFF;
            assert_ne!(alpha, 0, "{name} 的选区色必须带透明度");

            let via_rgba = rgba(selection);
            assert_eq!(
                via_rgba.a,
                alpha as f32 / 255.0,
                "{name} 的选区色经 rgba() 解析后透明度必须保留"
            );

            // rgb() 会把 alpha 字节吃进蓝色通道，同时把红色顶掉——两者都必须错，
            // 否则说明有人把 selection 改回 rgb() 而测试没发现。
            let via_rgb = rgb(selection);
            assert_ne!(via_rgb.r, via_rgba.r, "{name} 的选区色不能经 rgb() 解析");
            assert_ne!(via_rgb.b, via_rgba.b, "{name} 的选区色不能经 rgb() 解析");
        }
    }
}

/// Kit 主题桥接必须把 `accent`/`sidebar_accent` 绑定到当前强调色的 `subtle`，
/// 而非写死的 `STATE_SELECTION`；`list_active` 必须与自绘列表的 `LIST_ROW_SELECTED_BG` 对齐。
#[gpui::test]
fn kit_theme_apply_syncs_accent_subtle_and_list_active(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        for (name, palette) in ui_theme::ACCENT_PRESETS {
            for variant in [ThemeVariant::Light, ThemeVariant::Dark] {
                apply(cx, variant, palette);
                let colors = Theme::global(cx).colors;
                let expected_subtle: Hsla = match variant {
                    ThemeVariant::Light => rgb(palette.subtle.0).into(),
                    ThemeVariant::Dark => rgb(palette.subtle.1).into(),
                };
                let expected_list_active: Hsla = match variant {
                    ThemeVariant::Light => rgb(palette.list_selected.0).into(),
                    ThemeVariant::Dark => rgb(palette.list_selected.1).into(),
                };
                assert_eq!(colors.accent, expected_subtle, "{name} ({variant:?}) accent");
                assert_eq!(
                    colors.sidebar_accent, expected_subtle,
                    "{name} ({variant:?}) sidebar_accent"
                );
                assert_eq!(
                    colors.list_active, expected_list_active,
                    "{name} ({variant:?}) list_active"
                );
            }
        }
    });
}
