//! 命令块模式全局默认开关。
//!
//! 缓存与落库的分工照 [`crate::cursor`] 与 [`crate::right_click`] 那一套：
//! 库是正本，进程里留一份缓存（[`global`]），启动时由
//! [`crate::service::SettingService::prime`] 灌一次，设置里改一次写一次。
//! 新开终端窗格读取它作为初始模式；单条会话在信息栏里随时可以临时切换。

use std::sync::{LazyLock, RwLock};

/// 命令块模式默认开关在进程里的那一份缓存。正本在库里（`settings` 表）。
/// 出厂默认关闭，保持传统终端体验；用户可在设置或终端信息栏随时开启。
static GLOBAL: LazyLock<RwLock<bool>> = LazyLock::new(|| RwLock::new(false));

/// 新开终端是否默认开启命令块模式。
///
/// 锁中毒了就拿里面那份值继续用：这是一份配置快照，读到一份可能过时的值
/// 远好过让渲染 panic。
pub fn global() -> bool {
    *GLOBAL
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 换掉全局默认开关。落库是调用方（[`crate::service::SettingService`]）的事。
pub fn set_global(enabled: bool) {
    *GLOBAL
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = enabled;
}

/// 写成 `settings` 表里那一行的值。
pub fn encode(enabled: bool) -> String {
    enabled.to_string()
}

/// 从 `settings` 表里那一行读回来。读不动或未写过就当关着（出厂档）。
pub fn decode(raw: &str) -> bool {
    matches!(raw.trim(), "true")
}

/// 测试用：把"这条测试要动全局命令块模式开关"串起来。守卫掉地时放回出厂档。
// 不用 `#[cfg(test)]` 门：上层 crate（根包 / service）的测试也要用它。
#[doc(hidden)]
pub fn exclusive_for_test() -> impl Drop {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct Restore(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_global(false);
        }
    }
    Restore(
        SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}

#[cfg(test)]
#[path = "tests/terminal/block_mode.rs"]
mod tests;
