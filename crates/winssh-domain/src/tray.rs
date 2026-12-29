//! 关闭主窗口行为配置（纯配置缓存，与托盘 UI 本身无关，故落在领域层）。
//!
//! 缓存与落库的分工照终端 cursor 那一套：库是正本，进程里留一份缓存
//! （[`global`]），启动时由服务层的 `SettingService::prime` 灌一次，设置里或
//! 关窗确认弹窗里改一次写一次。这个值每次关窗都要读，去查库是不可能的。
//!
//! 托盘图标本身（`install` / `show_main_window` / `handle_close_request`）在根包
//! 的 `src/tray/`，依赖 gpui；那半边经 `pub use winssh_domain::tray::*` 用这里
//! 的缓存与编解码，服务层也直接用这里，不必反向依赖托盘 UI。

use std::sync::{LazyLock, RwLock};

/// 关闭主窗口时的行为偏好。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloseAction {
    /// 每次关闭主窗口时弹出提示框，让用户选择最小化到托盘或直接退出（出厂默认）。
    #[default]
    Ask,
    /// 直接最小化到系统托盘，不再提示。
    MinimizeToTray,
    /// 直接退出应用，不再提示。
    Quit,
}

impl CloseAction {
    /// 用于设置页下拉与数据库持久化的稳定标识符。
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::MinimizeToTray => "minimize",
            Self::Quit => "quit",
        }
    }
}

/// 进程里的那一份缓存。正本在库里（`settings` 表）。
///
/// 出厂档是 [`CloseAction::Ask`]：首次关闭主窗口时明确询问用户是最小化到托盘
/// 还是直接退出，用户可按需勾选“不再提示”设为默认行为，避免误以为应用卡死或
/// 意外断开 SSH 会话。
static GLOBAL: LazyLock<RwLock<CloseAction>> = LazyLock::new(|| RwLock::new(CloseAction::Ask));

/// 当前生效的关闭主窗口行为。
///
/// 锁中毒了就拿里面那份值继续用：这是一份配置快照，读到一份可能过时的值
/// 远好过让关窗这件事 panic。
pub fn global() -> CloseAction {
    *GLOBAL
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 换掉关闭主窗口行为缓存。落库是调用方（服务层的 `SettingService`）的事。
pub fn set_global(action: CloseAction) {
    *GLOBAL
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = action;
}

/// 写成 `settings` 表里那一行的值。
pub fn encode(action: CloseAction) -> String {
    action.as_str().to_owned()
}

/// 从 `settings` 表里那一行读回来。
///
/// 兼容早期布尔配置：`"true"` 映射为 [`CloseAction::MinimizeToTray`]，
/// `"false"` 映射为 [`CloseAction::Quit`]；空串或无法识别的值回退到出厂档
/// [`CloseAction::Ask`]。
pub fn decode(raw: &str) -> CloseAction {
    match raw.trim() {
        "minimize" | "true" => CloseAction::MinimizeToTray,
        "quit" | "false" => CloseAction::Quit,
        "ask" | "" => CloseAction::Ask,
        _ => CloseAction::Ask,
    }
}

/// 测试用：把"这条测试要动全局开关"串起来。守卫掉地时把全局放回出厂档。
// 不用 `#[cfg(test)]` 门：上层 crate（根包 / service）的测试也要用它。
#[doc(hidden)]
pub fn exclusive_for_test() -> impl Drop {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct Restore(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_global(CloseAction::Ask);
        }
    }
    Restore(
        SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}

#[cfg(test)]
#[path = "tests/tray.rs"]
mod tests;
