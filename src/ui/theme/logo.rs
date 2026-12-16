//! 同一款应用图标在界面和 macOS Dock 里的画法。

use gpui_kit::{Div, ParentElement as _, Pixels, Styled as _, div, img, px};

use crate::{assets, service::ui_logo::LogoStyle};

/// 除经典款外，1024px 桌面图标四边各留 88px，界面按中间的 848px 对齐。
pub fn image(style: LogoStyle, side: Pixels) -> Div {
    let inset = match style {
        LogoStyle::Classic => px(0.),
        LogoStyle::Porcelain | LogoStyle::Prompt | LogoStyle::Echo => side * (88. / 848.),
    };
    div()
        .relative()
        .flex_shrink_0()
        .size(side)
        .rounded(side * 0.24)
        .overflow_hidden()
        .child(
            img(assets::logo(style).path)
                .absolute()
                .top(-inset)
                .left(-inset)
                .size(side + inset * 2.),
        )
}

/// 只改当前进程的 Dock 图标，不动已签名的应用包。托盘另用透明单色模板。
#[cfg(target_os = "macos")]
pub fn apply_dock_icon() {
    use objc2::{AllocAnyThread as _, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;

    let Some(mtm) = MainThreadMarker::new() else {
        log::warn!("无法在非主线程更新 Dock 图标");
        return;
    };
    let data = NSData::with_bytes(assets::logo(crate::service::ui_logo::global()).png);
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        log::warn!("Dock 图标解码失败");
        return;
    };
    // SAFETY: 主线程调用，传入已成功解码的非空 NSImage，调用期间由 image 持有。
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
}
