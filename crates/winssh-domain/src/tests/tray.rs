//! 关闭主窗口行为偏好的编解码与进程缓存测试。
//!
//! 测的是 [`crate::tray`] 里的纯函数与进程缓存 —— 托盘图标本身建不出来也不该让
//! 测试挂掉（无头环境里没有托盘区），所以那部分不在这里测。

use super::*;

/// 全新安装出厂档是"每次询问"，首次关闭主窗口时会提示用户选择最小化到托盘或直接退出。
#[test]
fn a_fresh_install_asks_on_close() {
    assert_eq!(decode(""), CloseAction::Ask);
}

#[test]
fn every_close_action_round_trips_through_its_row() {
    for action in [
        CloseAction::Ask,
        CloseAction::MinimizeToTray,
        CloseAction::Quit,
    ] {
        assert_eq!(decode(&encode(action)), action);
    }
}

/// 兼容早先版本的布尔值（`true` / `false`）以及带前后空白的行。
#[test]
fn legacy_boolean_values_remain_compatible() {
    assert_eq!(decode("true"), CloseAction::MinimizeToTray);
    assert_eq!(decode(" true\n"), CloseAction::MinimizeToTray);
    assert_eq!(decode("false"), CloseAction::Quit);
    assert_eq!(decode(" false\n"), CloseAction::Quit);
}

/// 认不出来的值回退到出厂档 `Ask`，避免悄悄改变用户退出预期。
#[test]
fn an_unreadable_value_falls_back_to_ask() {
    assert_eq!(decode("yes"), CloseAction::Ask);
    assert_eq!(decode("1"), CloseAction::Ask);
    assert_eq!(decode("  "), CloseAction::Ask);
}

#[test]
fn the_global_cache_follows_the_last_write() {
    let _guard = exclusive_for_test();

    set_global(CloseAction::Quit);
    assert_eq!(global(), CloseAction::Quit);
    set_global(CloseAction::MinimizeToTray);
    assert_eq!(global(), CloseAction::MinimizeToTray);
    set_global(CloseAction::Ask);
    assert_eq!(global(), CloseAction::Ask);
}

/// 守卫掉地之后全局要回到出厂档，否则同一条线程上后面的测试会看见别人留下的值。
#[test]
fn the_guard_restores_the_factory_default() {
    {
        let _guard = exclusive_for_test();
        set_global(CloseAction::Quit);
        assert_eq!(global(), CloseAction::Quit);
    }
    assert_eq!(global(), CloseAction::Ask);
}
