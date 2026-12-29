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
fn close_behavior_respects_preference_platform_and_tray() {
    assert_eq!(
        resolve_close_behavior(CloseAction::Ask, true, true),
        CloseBehavior::Prompt
    );
    assert_eq!(
        resolve_close_behavior(CloseAction::MinimizeToTray, true, true),
        CloseBehavior::HideToTray
    );
    assert_eq!(
        resolve_close_behavior(CloseAction::Quit, true, true),
        CloseBehavior::Quit
    );

    // 平台不支持隐藏窗口（如 Headless）：无论偏好如何均直接退出。
    for action in [
        CloseAction::Ask,
        CloseAction::MinimizeToTray,
        CloseAction::Quit,
    ] {
        assert_eq!(
            resolve_close_behavior(action, false, true),
            CloseBehavior::Quit
        );
    }

    // 托盘图标安装失败（例如无 D-Bus 会话总线）：绝不能藏起窗口或弹出无处召回的最小化提示。
    for action in [
        CloseAction::Ask,
        CloseAction::MinimizeToTray,
        CloseAction::Quit,
    ] {
        assert_eq!(
            resolve_close_behavior(action, true, false),
            CloseBehavior::Quit
        );
    }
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
