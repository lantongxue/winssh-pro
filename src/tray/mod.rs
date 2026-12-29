//! 系统托盘。
//!
//! 托盘管的是**把窗口藏起来**这件事：图标、右键菜单、菜单项落到窗口上的动作。
//! "藏起来"本身不在这一层 —— 它在 GPUI 的平台上（`Window::hide_window`），
//! 见 `vendor/gpui/PATCHES.md` 的补丁二。
//!
//! ## 为什么关窗能缩进来、会话还不断
//!
//! GPUI 原来只有两条路：`minimize_window()`（任务栏图标还在，点一下就回来，
//! 语义是"暂时收起"）和 `remove_window()`（窗口连同它下面的整棵元素树一起
//! 拆掉 —— `TerminalPanel` 一 Drop，PTY 与 SSH 连接跟着断，见
//! `src/ui/panels/terminal/mod.rs` 那个结构体自己持有的 `ssh` 与 `panes`）。
//! 托盘要的是第三条：窗口还在、还能画，只是不在屏幕上。补丁二加的就是它。
//!
//! ## Linux（X11 与 Wayland）与后台驻留
//!
//! 托盘图标走 ksni（StatusNotifierItem，纯 D-Bus），与显示协议无关，GNOME 的
//! AppIndicator 扩展与 KDE 托盘都能接住它。关窗缩托盘依赖平台层的窗口隐藏
//! （`App::supports_window_hiding`）：
//!
//! - X11 经 ICCCM `UnmapWindow` + 合成 `UnmapNotify` 撤回窗口；
//! - Wayland 先通过 `WgpuRenderer::unconfigure_surface` 释放 swapchain（保留
//!   GPU 设备与图集），再销毁 `xdg_toplevel` / `wl_surface`，从托盘唤回时重建
//!   表面并 `replace_surface`（见 `vendor/gpui_platform_linux/PATCHES.md`）。
//!
//! 只有无显示服务器的 Headless 平台或托盘图标本身建不起来时，[`handle_close_request`]
//! 才放行直接关闭，避免把窗口藏进没有入口召回的黑洞。
//!
//! ## 线程
//!
//! 图标要建在有消息循环的线程上：Windows 是建它的那条线程（主线程，
//! GPUI 的 `GetMessageW` 循环会替它派发），macOS 必须是主线程且事件循环
//! 已经在跑（GPUI 的 `run` 闭包正合适），Linux 走 ksni，D-Bus 服务跑在
//! 它自己的工作线程上。菜单与图标事件因此可能来自别的线程，一律经 channel
//! 送回前台任务处理，不在原生回调里碰 `App`。

// 关闭主窗口行为偏好的配置缓存与编解码已下沉到 `winssh-domain`（见
// `winssh_domain::tray`）；服务层直接用那边。这里再导出托盘 UI 与设置页
// 要用的类型和缓存读写，不在这里重复导出落库编解码。
pub use winssh_domain::tray::{
    CloseAction, global as close_action, set_global as set_close_action,
};

use std::{rc::Rc, sync::OnceLock};

use futures::StreamExt as _;
use futures::channel::mpsc::{self, UnboundedSender};
use gpui_kit::component::Root;
use gpui_kit::{AnyWindowHandle, App, Global, Window, WindowHandle};
use rust_i18n::t;
use tray_icon::TrayIcon;
use tray_icon::menu::{Menu, MenuEvent, MenuItem};

use crate::{
    assets,
    service::{SettingService, ui_logo},
    ui::{CloseChoice, CloseConfirmDialog, CloseDecision},
};

/// 菜单项 id。存 ascii 词而不是界面上那行字 —— 那行字会跟着语言变。
const MENU_SHOW: &str = "tray.show-window";
const MENU_QUIT: &str = "tray.quit";

/// 托盘图标本体。`TrayIcon` 一 Drop 图标就从托盘区消失，所以得有比 [`install`]
/// 活得久的地方拿着它。它不是 `Send`（Windows 上里头就是那个隐藏窗口的句柄），
/// 而 GPUI 的 `Global` 只要求 `'static`，正好。
struct TrayIconHandle {
    icon: TrayIcon,
    /// 主窗口。菜单上那条"显示主窗口"要靠它把窗口唤回来。
    main_window: AnyWindowHandle,
}

impl Global for TrayIconHandle {}

/// 托盘要执行的动作。原生回调里只投递，执行放在前台任务里。
enum Action {
    Show,
    Quit,
}

/// 装事件处理器。两个 `set_event_handler` 都只能装一次，装完没法换，所以整个
/// 过程只走一遍 —— 第一次 [`install`] 时。
fn arm(sender: UnboundedSender<Action>) {
    static ARMED: OnceLock<()> = OnceLock::new();
    ARMED.get_or_init(move || {
        let menu_sender = sender.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let action = match event.id.as_ref() {
                MENU_SHOW => Some(Action::Show),
                MENU_QUIT => Some(Action::Quit),
                _ => None,
            };
            if let Some(action) = action {
                let _ = menu_sender.unbounded_send(action);
            }
        }));

        // 左键点图标也唤回窗口 —— 比"左键弹菜单、再点菜单"少一步。菜单改成
        // 右键弹（`with_menu_on_left_click(false)`）。
        let click_sender = sender;
        tray_icon::TrayIconEvent::set_event_handler(Some(
            move |event: tray_icon::TrayIconEvent| {
                let tray_icon::TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                } = event
                else {
                    return;
                };
                let _ = click_sender.unbounded_send(Action::Show);
            },
        ));
    });
}

/// 从托盘把主窗口唤回来：先让它重新可见，再置顶抢焦点。
///
/// `activate_window` 不能省 —— 只 `show_window` 的话窗口回来了但不抢焦点，
/// 用户在托盘上点一下却还得再点一次窗口才输得进去字。
pub fn show_main_window(main_window: AnyWindowHandle, cx: &mut App) {
    let _ = main_window.update(cx, |_, window, _| {
        window.show_window();
        window.activate_window();
    });
}

/// 关窗时应当采取的动作（纯决策逻辑，便于单测）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseBehavior {
    /// 弹出确认提示框让用户选择最小化到托盘或直接退出。
    Prompt,
    /// 直接隐藏主窗口到系统托盘。
    HideToTray,
    /// 放行关闭并退出程序。
    Quit,
}

/// 综合用户偏好、平台藏窗能力与托盘就绪状态，算出关窗行为。
///
/// 只要平台不支持隐藏窗口或托盘图标没建起来，一律直接退出 —— 绝不能弹
/// “最小化到托盘”或把窗口藏进没有入口召回的黑洞。
fn resolve_close_behavior(
    action: CloseAction,
    supports_window_hiding: bool,
    tray_installed: bool,
) -> CloseBehavior {
    if !supports_window_hiding || !tray_installed {
        return CloseBehavior::Quit;
    }
    match action {
        CloseAction::Ask => CloseBehavior::Prompt,
        CloseAction::MinimizeToTray => CloseBehavior::HideToTray,
        CloseAction::Quit => CloseBehavior::Quit,
    }
}

/// 彻底退出应用：收掉 Clash/mihomo 后台与系统代理再退出进程。
fn quit_app(cx: &mut App) {
    crate::clash::runtime::shutdown();
    cx.quit();
}

/// 执行用户在关闭确认弹窗里做出的决定。
fn apply_close_decision(decision: CloseDecision, window: &mut Window, cx: &mut App) {
    match decision.choice {
        CloseChoice::MinimizeToTray => {
            if decision.remember {
                let default_action = decision.choice.to_default_action();
                set_close_action(default_action);
                for handle in cx.windows() {
                    let _ = handle.update(cx, |_, window, _| window.refresh());
                }
                cx.spawn(async move |_| {
                    if let Err(error) = SettingService::open()
                        .save_close_action(default_action)
                        .await
                    {
                        log::error!("保存默认关闭行为失败：{error:#}");
                    }
                })
                .detach();
            }
            // 等弹窗关闭帧落完再隐藏窗口，避免下次从托盘唤回时残留半帧弹窗。
            window.defer(cx, |window, _| window.hide_window());
        }
        CloseChoice::Quit => {
            if decision.remember {
                let default_action = decision.choice.to_default_action();
                set_close_action(default_action);
                // 进程马上要退出：必须等这一行 SQLite 落盘完成后再 quit，
                // 否则异步任务会被直接打断导致下次启动仍弹出提示。
                cx.spawn(async move |cx| {
                    if let Err(error) = SettingService::open()
                        .save_close_action(default_action)
                        .await
                    {
                        log::error!("保存默认关闭行为失败：{error:#}");
                    }
                    let _ = cx.update(quit_app);
                })
                .detach();
            } else {
                quit_app(cx);
            }
        }
    }
}

/// 关闭请求到了：按配置缩到托盘、弹出确认提示或放行关闭。
///
/// 返回 `false` 表示已拦截（缩托盘或弹窗等待用户选择），返回 `true` 表示照常关。
///
/// 两个地方都走这一个判断：[`crate::ui::workspace`] 标题栏那个 × （Linux 上
/// 它是自绘的，直接调 `window.remove_window()`，不经平台的关闭请求），以及
/// `src/main.rs` 挂在窗口上的 `on_window_should_close`（Windows、macOS 以及
/// Linux 上系统/Alt+F4 关闭走的就是它）。两条路各写一遍迟早会走岔。
pub fn handle_close_request(window: &mut Window, cx: &mut App) -> bool {
    match resolve_close_behavior(
        close_action(),
        cx.supports_window_hiding(),
        cx.try_global::<TrayIconHandle>().is_some(),
    ) {
        CloseBehavior::Quit => true,
        CloseBehavior::HideToTray => {
            window.hide_window();
            false
        }
        CloseBehavior::Prompt => {
            // 延后到当前事件轮次结束后再开窗，避免在标题栏点击或平台关闭回调栈中
            // 触发 GPUI 实体重入。
            window.defer(cx, |window, cx| {
                CloseConfirmDialog::open(Rc::new(apply_close_decision), window, cx);
            });
            false
        }
    }
}

/// 建图标。**不**拿"能否隐藏窗口"当前提 —— 那管的是关窗缩托盘那一档
/// （见 [`handle_close_request`]），图标本身走 D-Bus 与显示协议无关。
///
/// 要在窗口已经开好之后调用 —— macOS 上 `tray-icon` 要求事件循环已经在跑，
/// 而 GPUI 的 `run` 闭包正是那个时机。
pub fn install(cx: &mut App, main_window: WindowHandle<Root>) {
    if cx.try_global::<TrayIconHandle>().is_some() {
        return;
    }

    let Some(icon) = current_icon() else {
        return;
    };

    let menu = Menu::new();
    let show = MenuItem::with_id(MENU_SHOW, t!("tray.show_window"), true, None);
    let quit = MenuItem::with_id(MENU_QUIT, t!("tray.quit"), true, None);
    if let Err(error) = menu.append_items(&[&show, &quit]) {
        log::warn!("托盘菜单建不出来：{error}");
        return;
    }

    let builder = tray_icon::TrayIconBuilder::new()
        .with_id("winssh-pro")
        .with_menu(Box::new(menu))
        // 左键留给"唤回窗口"，菜单走右键。
        .with_menu_on_left_click(false)
        .with_tooltip("WinSSH Pro");

    // Linux ksni 用 `title` 填 StatusNotifierItem 的 Title 与 tooltip 标题；
    // macOS 上 `with_title` 会在状态栏图标旁边直接画文字，故仅在 Linux 设置。
    #[cfg(target_os = "linux")]
    let builder = builder.with_title("WinSSH Pro");

    #[cfg(target_os = "macos")]
    let builder = builder.with_icon_templated(icon);

    #[cfg(not(target_os = "macos"))]
    let builder = builder.with_icon(icon);

    let tray = match builder.build() {
        Ok(tray) => tray,
        Err(error) => {
            log::warn!("托盘图标建不出来，这次运行没有托盘：{error}");
            return;
        }
    };

    let (sender, mut receiver) = mpsc::unbounded::<Action>();
    arm(sender);

    cx.set_global(TrayIconHandle {
        icon: tray,
        main_window: main_window.into(),
    });

    // 收动作的循环。跑在 GPUI 的前台任务里，所以可以放心碰 `App`。
    cx.spawn(async move |cx| {
        while let Some(action) = receiver.next().await {
            match action {
                Action::Show => {
                    let main_window = cx.update(|cx| {
                        cx.try_global::<TrayIconHandle>()
                            .map(|tray| tray.main_window)
                    });
                    if let Some(main_window) = main_window {
                        cx.update(|cx| show_main_window(main_window, cx));
                    }
                }
                Action::Quit => cx.update(quit_app),
            }
        }
    })
    .detach();
}

fn current_icon() -> Option<tray_icon::Icon> {
    let logo = assets::logo(ui_logo::global());
    #[cfg(target_os = "macos")]
    let bytes = logo.macos_template;
    #[cfg(not(target_os = "macos"))]
    let bytes = logo.tray_png;
    let image = image::load_from_memory(bytes)
        .inspect_err(|error| log::warn!("托盘图标解码失败：{error}"))
        .ok()?
        .into_rgba8();
    let (width, height) = image.dimensions();
    tray_icon::Icon::from_rgba(image.into_raw(), width, height)
        .inspect_err(|error| log::warn!("创建托盘图标失败：{error}"))
        .ok()
}

/// 原地更新，不重建菜单和只允许注册一次的事件处理器。macOS 的普通
/// set_icon 会清除模板标记，切换时也必须显式走模板接口。
pub fn update_icon(cx: &App) {
    let Some(tray) = cx.try_global::<TrayIconHandle>() else {
        return;
    };
    let Some(icon) = current_icon() else {
        return;
    };
    #[cfg(target_os = "macos")]
    let result = tray.icon.set_icon_templated(Some(icon));
    #[cfg(not(target_os = "macos"))]
    let result = tray.icon.set_icon(Some(icon));
    if let Err(error) = result {
        log::warn!("更新托盘图标失败：{error}");
    }
}

#[cfg(test)]
#[path = "../tests/tray.rs"]
mod tests;
