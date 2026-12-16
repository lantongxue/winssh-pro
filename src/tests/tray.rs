use super::*;
use std::collections::HashSet;
use ui_logo::LogoStyle;

#[test]
fn color_tray_icons_have_distinct_32px_artwork() {
    let mut images = HashSet::new();
    for style in LogoStyle::ALL {
        let rgba = image::load_from_memory(assets::logo(style).tray_png)
            .unwrap()
            .into_rgba8();
        assert_eq!(rgba.dimensions(), (32, 32));
        assert_eq!(rgba.len(), 32 * 32 * 4);
        assert_eq!(rgba.get_pixel(0, 0).0[3], 0);
        assert_eq!(rgba.get_pixel(16, 16).0[3], 255);
        assert!(
            images.insert(rgba.into_raw()),
            "{style:?} 的彩色托盘图标重复"
        );
    }
}

#[test]
fn close_hides_only_when_preference_platform_and_tray_are_all_ready() {
    assert!(should_hide_on_close(true, true, true));

    // 用户关闭了"关窗缩托盘"：直接退出。
    assert!(!should_hide_on_close(false, true, true));
    // 平台不支持隐藏窗口（如 Headless）：直接退出。
    assert!(!should_hide_on_close(true, false, true));
    // 托盘图标安装失败（例如无 D-Bus 会话总线）：绝不能藏起窗口让人无处召回。
    assert!(!should_hide_on_close(true, true, false));
}

#[test]
fn macos_tray_icons_are_distinct_monochrome_templates() {
    let mut masks = HashSet::new();
    for style in LogoStyle::ALL {
        let rgba = image::load_from_memory(assets::logo(style).macos_template)
            .unwrap()
            .into_rgba8();
        assert_eq!(rgba.dimensions(), (44, 44), "22pt @2x");
        assert_eq!(rgba.get_pixel(0, 0).0[3], 0);
        assert!(rgba.pixels().any(|p| p.0[3] == 255));
        // 模板只看 alpha。若把带白底的整枚应用图标传进来，菜单栏上只剩实心方块。
        assert_eq!(rgba.get_pixel(22, 22).0[3], 0);
        assert!(rgba.pixels().all(|p| p.0[3] == 0 || p.0[..3] == [0, 0, 0]));
        assert!(masks.insert(rgba.into_raw()), "{style:?} 的菜单栏轮廓重复");
    }
}
