//! 终端智能拖入文件设置。
//!
//! 缓存与落库的分工照 [`crate::cursor`] 与 [`crate::right_click`] 那一套：
//! 库是正本，进程里留一份缓存（[`global`]），启动时由
//! [`crate::service::SettingService::prime`] 灌一次，设置里改一次写一次。
//!
//! 默认开启：将本地文件拖入远端终端（SSH / WSL / 容器）时自动上传到远端当前目录，
//! 并将转义后的远端路径插入光标位置；关闭时则直接将本地路径插入终端。

use std::sync::{LazyLock, RwLock};

static GLOBAL: LazyLock<RwLock<bool>> = LazyLock::new(|| RwLock::new(true));

/// 是否启用智能拖入文件上传。
pub fn global() -> bool {
    *GLOBAL
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 更新进程级缓存。落库归 `SettingService`。
pub fn set_global(enabled: bool) {
    *GLOBAL
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = enabled;
}

pub fn encode(enabled: bool) -> String {
    enabled.to_string()
}

/// 未配置或无法识别时默认开启。
pub fn decode(raw: &str) -> bool {
    match raw.trim() {
        "false" => false,
        _ => true,
    }
}

/// 测试串行修改这份进程级配置，并在守卫 drop 时恢复默认值。
#[doc(hidden)]
pub fn exclusive_for_test() -> impl Drop {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct Restore(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_global(true);
        }
    }
    Restore(
        SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}

#[cfg(test)]
#[path = "tests/terminal/smart_drop.rs"]
mod tests;
