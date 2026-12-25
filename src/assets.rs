//! 应用自己的静态资源，叠在组件库自带的那一份（`gpui_kit::assets`）之上。
//!
//! `gpui_kit::component` 的 `IconName` 是在宏展开期从那份资源的 `icons` 目录生成的，
//! 所以那一套图标是固定的。设计稿要用的几个图标不在里面，就放在本仓库的
//! `assets/icons/` 下，由这里内嵌进二进制，再用 [`crate::ui::AppIcon`] 按路径取用。
//! 各操作系统的商标另放一层 `assets/icons/os/`，由 [`crate::ui::OsIcon`] 取用。
//!
//! 查找顺序是"先自己、后组件库"：同名资源以本仓库为准，其余全部透传，
//! 这样组件库里的 99 个图标依然可用。

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

use crate::service::ui_logo::LogoStyle;

/// 国旗 emoji 用的字体：Twemoji Mozilla（COLR v0，含全部国旗字形），
/// 来源与许可见 `assets/fonts/Twemoji-NOTICE.md`。打包它是因为系统的
/// emoji 字体普遍不带国旗 —— Windows 11 起的 Segoe UI Emoji 把国旗整个
/// 移除了，Linux 各发行版也没有统一带国旗的字体。选 COLR v0 格式是
/// 刻意的：gpui 的彩色 emoji 光栅化在 Windows 上只认 COLR（CBDT 位图
/// 的 Noto Color Emoji 打进来会画成空白），而这份恰好是 Firefox 自己
/// 在 Windows 上用的那份。渲染端原本画不出"纯 COLR"字形（空轮廓算出
/// 零包围盒被跳过），回归单测见 `vendor/gpui_platform_windows/PATCHES.md` 补丁二。
///
/// macOS 不用它：系统的 Apple Color Emoji 自带彩色国旗，保持系统
/// 默认的回退链就好 —— 要不要指名这个 family，用 [`flag_emoji_font_family`]
/// 问一下。
pub const FLAG_EMOJI_FONT: &[u8] = include_bytes!("../assets/fonts/Twemoji.Mozilla.ttf");

/// [`FLAG_EMOJI_FONT`] 的 family 名，即字体文件 name 表里写的那一个 ——
/// 按内部名指名，别按文件名。
pub const FLAG_EMOJI_FONT_FAMILY: &str = "Twemoji Mozilla";

/// GPUI 按路径缓存图片，每款图标必须有独立路径。原生图标直接取同一份字节。
pub struct AppLogo {
    pub path: &'static str,
    pub png: &'static [u8],
    /// 22pt @2x 的透明单色掩码，深浅色与选中态由 AppKit 着色。
    #[cfg(any(target_os = "macos", test))]
    pub macos_template: &'static [u8],
    /// Windows / Linux 直接用 32px 版本，避免在 UI 线程缩放 1024px 原图。
    #[cfg(any(not(target_os = "macos"), test))]
    pub tray_png: &'static [u8],
}

const CLASSIC: AppLogo = AppLogo {
    path: "app-icon.png",
    png: include_bytes!("../assets/app-icon.png"),
    #[cfg(any(target_os = "macos", test))]
    macos_template: include_bytes!("../assets/macos/tray-icon.png"),
    #[cfg(any(not(target_os = "macos"), test))]
    tray_png: include_bytes!("../assets/tray-icon.png"),
};

const PORCELAIN: AppLogo = AppLogo {
    path: "app-icon-porcelain.png",
    png: include_bytes!("../assets/app-icon-porcelain.png"),
    #[cfg(any(target_os = "macos", test))]
    macos_template: include_bytes!("../assets/macos/tray-icon-porcelain.png"),
    #[cfg(any(not(target_os = "macos"), test))]
    tray_png: include_bytes!("../assets/tray-icon-porcelain.png"),
};

const PROMPT: AppLogo = AppLogo {
    path: "app-icon-prompt.png",
    png: include_bytes!("../assets/app-icon-prompt.png"),
    #[cfg(any(target_os = "macos", test))]
    macos_template: include_bytes!("../assets/macos/tray-icon-prompt.png"),
    #[cfg(any(not(target_os = "macos"), test))]
    tray_png: include_bytes!("../assets/tray-icon-prompt.png"),
};

const ECHO: AppLogo = AppLogo {
    path: "app-icon-echo.png",
    png: include_bytes!("../assets/app-icon-echo.png"),
    #[cfg(any(target_os = "macos", test))]
    macos_template: include_bytes!("../assets/macos/tray-icon-echo.png"),
    #[cfg(any(not(target_os = "macos"), test))]
    tray_png: include_bytes!("../assets/tray-icon-echo.png"),
};

pub fn logo(style: LogoStyle) -> &'static AppLogo {
    match style {
        LogoStyle::Classic => &CLASSIC,
        LogoStyle::Porcelain => &PORCELAIN,
        LogoStyle::Prompt => &PROMPT,
        LogoStyle::Echo => &ECHO,
    }
}

/// 要不要给国旗那一类文本显式指名 [`FLAG_EMOJI_FONT_FAMILY`]。
/// macOS 的系统 Apple Color Emoji 自带彩色国旗，不指名走系统回退链；
/// Windows/Linux 的系统 emoji 字体没有国旗，指名打包的 Twemoji。
pub fn flag_emoji_font_family() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        None
    } else {
        Some(FLAG_EMOJI_FONT_FAMILY)
    }
}

/// 本仓库内嵌的资源，路径与 `assets/` 下的相对路径一致。
///
/// 用 `include_bytes!` 而不是 `rust-embed`：数量是个位数，编译期就能定死，
/// 不值得为此多一个依赖和一次目录遍历。
const OWNED: &[(&str, &[u8])] = &[
    (
        "icons/activity.svg",
        include_bytes!("../assets/icons/activity.svg"),
    ),
    (
        "icons/alert-triangle.svg",
        include_bytes!("../assets/icons/alert-triangle.svg"),
    ),
    (
        "icons/archive.svg",
        include_bytes!("../assets/icons/archive.svg"),
    ),
    (
        "icons/bookmark.svg",
        include_bytes!("../assets/icons/bookmark.svg"),
    ),
    (
        "icons/brain.svg",
        include_bytes!("../assets/icons/brain.svg"),
    ),
    (
        "icons/cable.svg",
        include_bytes!("../assets/icons/cable.svg"),
    ),
    (
        "icons/copy-plus.svg",
        include_bytes!("../assets/icons/copy-plus.svg"),
    ),
    (
        "icons/database.svg",
        include_bytes!("../assets/icons/database.svg"),
    ),
    (
        "icons/docker.svg",
        include_bytes!("../assets/icons/docker.svg"),
    ),
    (
        "icons/pause.svg",
        include_bytes!("../assets/icons/pause.svg"),
    ),
    (
        "icons/arrow-down.svg",
        include_bytes!("../assets/icons/arrow-down.svg"),
    ),
    (
        "icons/arrow-left-right.svg",
        include_bytes!("../assets/icons/arrow-left-right.svg"),
    ),
    (
        "icons/code-xml.svg",
        include_bytes!("../assets/icons/code-xml.svg"),
    ),
    (
        "icons/columns-2.svg",
        include_bytes!("../assets/icons/columns-2.svg"),
    ),
    (
        "icons/rows-2.svg",
        include_bytes!("../assets/icons/rows-2.svg"),
    ),
    (
        "icons/grid-2x2.svg",
        include_bytes!("../assets/icons/grid-2x2.svg"),
    ),
    (
        "icons/square.svg",
        include_bytes!("../assets/icons/square.svg"),
    ),
    (
        "icons/download.svg",
        include_bytes!("../assets/icons/download.svg"),
    ),
    (
        "icons/file-code.svg",
        include_bytes!("../assets/icons/file-code.svg"),
    ),
    (
        "icons/file-plus.svg",
        include_bytes!("../assets/icons/file-plus.svg"),
    ),
    (
        "icons/file-diff.svg",
        include_bytes!("../assets/icons/file-diff.svg"),
    ),
    (
        "icons/folder-plus.svg",
        include_bytes!("../assets/icons/folder-plus.svg"),
    ),
    (
        "icons/folder-sync.svg",
        include_bytes!("../assets/icons/folder-sync.svg"),
    ),
    (
        "icons/gauge.svg",
        include_bytes!("../assets/icons/gauge.svg"),
    ),
    (
        "icons/clock.svg",
        include_bytes!("../assets/icons/clock.svg"),
    ),
    (
        "icons/history.svg",
        include_bytes!("../assets/icons/history.svg"),
    ),
    ("icons/home.svg", include_bytes!("../assets/icons/home.svg")),
    ("icons/key.svg", include_bytes!("../assets/icons/key.svg")),
    (
        "icons/key-round.svg",
        include_bytes!("../assets/icons/key-round.svg"),
    ),
    (
        "icons/keyboard.svg",
        include_bytes!("../assets/icons/keyboard.svg"),
    ),
    ("icons/logo.svg", include_bytes!("../assets/icons/logo.svg")),
    (
        "icons/logo-slim.svg",
        include_bytes!("../assets/icons/logo-slim.svg"),
    ),
    (
        "icons/logo-slim-porcelain.svg",
        include_bytes!("../assets/icons/logo-slim-porcelain.svg"),
    ),
    (
        "icons/logo-slim-prompt.svg",
        include_bytes!("../assets/icons/logo-slim-prompt.svg"),
    ),
    (
        "icons/logo-slim-echo.svg",
        include_bytes!("../assets/icons/logo-slim-echo.svg"),
    ),
    ("logo.svg", include_bytes!("../assets/logo.svg")),
    ("logo-slim.svg", include_bytes!("../assets/logo-slim.svg")),
    (CLASSIC.path, CLASSIC.png),
    (PORCELAIN.path, PORCELAIN.png),
    (PROMPT.path, PROMPT.png),
    (ECHO.path, ECHO.png),
    (
        "icons/laptop.svg",
        include_bytes!("../assets/icons/laptop.svg"),
    ),
    (
        "icons/monitor.svg",
        include_bytes!("../assets/icons/monitor.svg"),
    ),
    (
        "icons/pencil.svg",
        include_bytes!("../assets/icons/pencil.svg"),
    ),
    ("icons/plug.svg", include_bytes!("../assets/icons/plug.svg")),
    (
        "icons/refresh-cw.svg",
        include_bytes!("../assets/icons/refresh-cw.svg"),
    ),
    (
        "icons/route.svg",
        include_bytes!("../assets/icons/route.svg"),
    ),
    (
        "icons/server.svg",
        include_bytes!("../assets/icons/server.svg"),
    ),
    (
        "icons/shield-alert.svg",
        include_bytes!("../assets/icons/shield-alert.svg"),
    ),
    (
        "icons/shield-check.svg",
        include_bytes!("../assets/icons/shield-check.svg"),
    ),
    (
        "icons/sparkles.svg",
        include_bytes!("../assets/icons/sparkles.svg"),
    ),
    (
        "icons/squircle.svg",
        include_bytes!("../assets/icons/squircle.svg"),
    ),
    (
        "icons/terminal.svg",
        include_bytes!("../assets/icons/terminal.svg"),
    ),
    (
        "icons/trash-2.svg",
        include_bytes!("../assets/icons/trash-2.svg"),
    ),
    (
        "icons/tv-minimal.svg",
        include_bytes!("../assets/icons/tv-minimal.svg"),
    ),
    (
        "icons/upload.svg",
        include_bytes!("../assets/icons/upload.svg"),
    ),
    (
        "icons/external-link.svg",
        include_bytes!("../assets/icons/external-link.svg"),
    ),
    (
        "icons/layers.svg",
        include_bytes!("../assets/icons/layers.svg"),
    ),
    (
        "icons/maximize-2.svg",
        include_bytes!("../assets/icons/maximize-2.svg"),
    ),
    (
        "icons/minimize-2.svg",
        include_bytes!("../assets/icons/minimize-2.svg"),
    ),
    (
        "icons/radio.svg",
        include_bytes!("../assets/icons/radio.svg"),
    ),
    (
        "icons/radio-off.svg",
        include_bytes!("../assets/icons/radio-off.svg"),
    ),
    (
        "icons/ungroup.svg",
        include_bytes!("../assets/icons/ungroup.svg"),
    ),
    ("icons/zap.svg", include_bytes!("../assets/icons/zap.svg")),
    (
        "icons/radar.svg",
        include_bytes!("../assets/icons/radar.svg"),
    ),
    ("icons/bell.svg", include_bytes!("../assets/icons/bell.svg")),
    ("icons/list.svg", include_bytes!("../assets/icons/list.svg")),
    // 操作系统的品牌标识，见 [`crate::ui::OsIcon`]。单独放一层 `os/`：
    // 上面那些是 Lucide 的线条图标，这一组是各家自己的商标，两套东西
    // 画法不同（一个描边、一个实心），混在一个目录里迟早有人照错样子加。
    (
        "icons/os/almalinux.svg",
        include_bytes!("../assets/icons/os/almalinux.svg"),
    ),
    (
        "icons/os/alpine.svg",
        include_bytes!("../assets/icons/os/alpine.svg"),
    ),
    (
        "icons/os/arch.svg",
        include_bytes!("../assets/icons/os/arch.svg"),
    ),
    (
        "icons/os/centos.svg",
        include_bytes!("../assets/icons/os/centos.svg"),
    ),
    (
        "icons/os/debian.svg",
        include_bytes!("../assets/icons/os/debian.svg"),
    ),
    (
        "icons/os/deepin.svg",
        include_bytes!("../assets/icons/os/deepin.svg"),
    ),
    (
        "icons/os/fedora.svg",
        include_bytes!("../assets/icons/os/fedora.svg"),
    ),
    (
        "icons/os/gentoo.svg",
        include_bytes!("../assets/icons/os/gentoo.svg"),
    ),
    (
        "icons/os/kali.svg",
        include_bytes!("../assets/icons/os/kali.svg"),
    ),
    (
        "icons/os/linux.svg",
        include_bytes!("../assets/icons/os/linux.svg"),
    ),
    (
        "icons/os/macos.svg",
        include_bytes!("../assets/icons/os/macos.svg"),
    ),
    (
        "icons/os/manjaro.svg",
        include_bytes!("../assets/icons/os/manjaro.svg"),
    ),
    (
        "icons/os/mint.svg",
        include_bytes!("../assets/icons/os/mint.svg"),
    ),
    (
        "icons/os/nixos.svg",
        include_bytes!("../assets/icons/os/nixos.svg"),
    ),
    (
        "icons/os/opensuse.svg",
        include_bytes!("../assets/icons/os/opensuse.svg"),
    ),
    (
        "icons/os/redhat.svg",
        include_bytes!("../assets/icons/os/redhat.svg"),
    ),
    (
        "icons/os/rocky.svg",
        include_bytes!("../assets/icons/os/rocky.svg"),
    ),
    (
        "icons/os/ubuntu.svg",
        include_bytes!("../assets/icons/os/ubuntu.svg"),
    ),
    (
        "icons/os/windows.svg",
        include_bytes!("../assets/icons/os/windows.svg"),
    ),
];

/// 注册给 `gpui_kit::application().with_assets(..)` 的资源源。
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = OWNED.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }

        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(
            OWNED
                .iter()
                .filter(|(name, _)| name.starts_with(path))
                .map(|(name, _)| SharedString::from(*name)),
        );
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
#[path = "tests/assets.rs"]
mod tests;
