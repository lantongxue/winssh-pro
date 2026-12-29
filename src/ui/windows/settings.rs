//! 设置窗口：独立的原生设置窗口，承载应用级偏好配置。
//!
//! 基于 `gpui-kit` 的 `Settings` 系列组件构建（[`Settings`], [`SettingPage`], [`SettingGroup`], [`SettingItem`], [`SettingField`]）。
//! 版式照桌面端偏好设置习惯：
//! - 顶部原生标题栏（[`TitleBar`]）
//! - 左栏分类导航与全局实时搜索过滤（通用外观、终端偏好、网络代理、关于软件）
//! - 右侧内容区（卡片式分组、开关、下拉菜单、输入框）
//!
//! **每一项都是真能改的。** 摆一行读数当装饰（"渲染管线：120+ FPS"、
//! "回滚行数：10,000 行"）看着丰满，但用户点不动它，只会去找哪里能改
//! —— 找不到就成了一处骗人的界面。同理，一句能从标题读出来的说明也不写：
//! 每一行说明都要占掉一行版面，读第二遍的人得从里面重新找那个开关。
//!
//! 单例由这一扇窗自己管（见 [`SettingsWindow::open`]），多次点击设置入口
//! 只会把已开着的窗口激活置顶，不会重复开窗。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Colorize as _, Icon, IconName, Root, Selectable as _, Sizable as _,
    StyledExt as _, ThemeMode, TitleBar, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonGroup, ButtonVariants as _},
    group_box::GroupBoxVariant,
    h_flex,
    input::{Input, InputContentType, InputEvent, InputState, NumberInput},
    setting::{
        RenderOptions, SelectIndex, SettingField, SettingGroup, SettingItem, SettingPage, Settings,
    },
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Bounds, Context, Entity, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions, Render,
    SharedString, Styled as _, Subscription, Window, WindowBounds, WindowHandle, WindowKind,
    WindowOptions, div, prelude::FluentBuilder as _, px, size,
};

use crate::backup::{self, BackupConfig, BackupProtocol, S3Config, S3Preset, WebdavConfig};
use crate::i18n;
use crate::proxy::{self, GlobalProxy, ProxyConfig};
use crate::service::{
    BackupService, SettingService, UpdateService,
    ui_font::{self, UiFont},
    ui_logo::{self, LogoStyle},
    update as update_prefs,
};
use crate::terminal::block_mode;
use crate::terminal::cursor;
use crate::terminal::font::{self, TerminalFont};
use crate::terminal::right_click::{self, RightClickMode};
use crate::terminal::scheme;
use crate::terminal::smart_drop;
use crate::terminal::timestamps;
use crate::ui::dialogs::{BackupRestoreDialog, UpdateDialog};
use crate::ui::pickers::scheme_picker::{
    SchemeFontSize, SchemePicker, SchemePickerOptions, scheme_trigger,
};
use crate::ui::pickers::theme_picker::{ThemePicker, ThemePickerOptions, theme_trigger};
use crate::ui::theme::{AppIcon, appearance, font as theme_font, logo, palette};
use crate::zmodem::config as zmodem_config;
use rust_i18n::t;

/// 全局代理那个下拉的两档。存的是这两个 ascii 词而不是界面上那行字 ——
/// 那行字会跟着语言变。
const PROXY_OFF: &str = "off";
const PROXY_ON: &str = "on";

/// 帧率浮层开着没有。
///
/// 状态放全局：画那块浮层的是主窗口外壳（[`crate::ui::Workspace`]），
/// 两边都读同一处。
struct ShowFpsMonitor(bool);

impl Global for ShowFpsMonitor {}

/// 这一帧要不要画帧率浮层。主窗口外壳每帧读它。
pub fn show_fps_monitor(cx: &App) -> bool {
    cx.try_global::<ShowFpsMonitor>()
        .is_some_and(|state| state.0)
}

/// 开关帧率浮层。通知当前窗口与所有其它窗口（包括主窗口）立即重绘。
pub fn set_show_fps_monitor(show: bool, window: Option<&mut Window>, cx: &mut App) {
    cx.set_global(ShowFpsMonitor(show));
    if let Some(w) = window {
        w.refresh();
    }
    for handle in cx.windows() {
        _ = handle.update(cx, |_, window, _| window.refresh());
    }
}

/// 换掉全局代理：进程里那份缓存立刻生效，落库派到后台。
///
/// 缓存先换是因为界面与拨号都读它（见 [`crate::proxy::global`]）；落库失败
/// 只影响"下次启动还记不记得"，那时候弹个通知也没有窗口在手，记一行日志就够。
///
/// 服务是在这儿才 `open` 的，不在窗口构造时：那一步会真的去开用户的库，
/// 而这扇窗在测试里是要画得起来的。
fn persist_proxy(global: GlobalProxy, cx: &mut App) {
    proxy::set_global(global.clone());
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open().save_global_proxy(global).await {
            log::error!("全局代理存不下去：{error:#}");
        }
    })
    .detach();
}

/// 换掉终端字体：进程里那份缓存立刻生效，落库派到后台。
///
/// 缓存换完要把所有窗口重画一遍 —— 改的是主窗口里那些终端的字体，而这一下
/// 点在设置窗口上，不主动叫一声的话主窗口那边这一帧什么都不知道。
///
/// 落库与失败处理同 [`persist_proxy`]。
fn persist_terminal_font(value: TerminalFont, cx: &mut App) {
    font::set_global(value.clone());
    for handle in cx.windows() {
        _ = handle.update(cx, |_, window, _| window.refresh());
    }
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open().save_terminal_font(value).await {
            log::error!("终端字体存不下去：{error:#}");
        }
    })
    .detach();
}

/// 换掉全局界面字体／字号：进程里那份缓存立刻生效，经主题写进整棵界面树，
/// 落库派到后台。
///
/// 不用手动重画窗口 —— [`theme_font::apply_saved`] 走的 `Theme::update`
/// 自己把主题同步进底层 token 并刷新所有窗口。落库与失败处理同
/// [`persist_proxy`]。
fn persist_ui_font(value: UiFont, cx: &mut App) {
    ui_font::set_global(value.clone());
    theme_font::apply_saved(cx);
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open().save_ui_font(value).await {
            log::error!("界面字体存不下去：{error:#}");
        }
    })
    .detach();
}

/// 换掉界面主题名并落库。
///
/// 不再重新应用主题：选的时候已经经 [`ThemePicker`] 应用过了（预览即界面），
/// 这里只管"下次启动还记不记得"。缓存先换，理由同 [`persist_proxy`]；
/// 空串是"恢复默认"（下次启动跟随系统、用组件库出厂主题）。
fn persist_ui_theme(name: SharedString, cx: &mut App) {
    crate::service::ui_theme::set_global(name.clone());
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open().save_ui_theme(name).await {
            log::error!("界面主题存不下去：{error:#}");
        }
    })
    .detach();
}

fn persist_ui_logo(style: LogoStyle, cx: &mut App) {
    if style == ui_logo::global() {
        return;
    }
    let save = SettingService::open().save_ui_logo(style);
    crate::tray::update_icon(cx);
    #[cfg(target_os = "macos")]
    logo::apply_dock_icon();
    cx.refresh_windows();
    cx.background_spawn(async move {
        if let Err(error) = save.await {
            log::error!("应用图标偏好存不下去：{error:#}");
        }
        #[cfg(target_os = "windows")]
        if let Err(error) = crate::desktop_shortcut::sync_current() {
            log::warn!("更新桌面快捷方式图标失败：{error:#}");
        }
    })
    .detach();
}

fn logo_selector(
    options: &RenderOptions,
    selected: LogoStyle,
    on_select: impl Fn(LogoStyle, &mut App) + Copy + 'static,
) -> ButtonGroup {
    // 名称放在预览下方，窄栏中改用悬停提示，四个选项始终并排。
    let compact = options.layout() == gpui_kit::Axis::Vertical;
    ButtonGroup::new("settings-logo")
        .outline()
        .small()
        .children(LogoStyle::ALL.map(|style| {
            let (id, label) = match style {
                LogoStyle::Classic => ("settings-logo-classic", t!("settings.logo_classic")),
                LogoStyle::Porcelain => ("settings-logo-porcelain", t!("settings.logo_porcelain")),
                LogoStyle::Prompt => ("settings-logo-prompt", t!("settings.logo_prompt")),
                LogoStyle::Echo => ("settings-logo-echo", t!("settings.logo_echo")),
            };
            let label = SharedString::from(label);
            Button::new(id)
                .debug_selector(|| id.to_string())
                .px_0()
                .selected(selected == style)
                .accessibility_label(label.clone())
                .map(|button| {
                    if compact {
                        button
                            .w(px(48.))
                            .h(px(40.))
                            .tooltip(label)
                            .child(logo::image(style, px(24.)))
                    } else {
                        button.w(px(80.)).h(px(64.)).child(
                            v_flex()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .gap_1()
                                .text_xs()
                                .child(logo::image(style, px(28.)))
                                .child(label),
                        )
                    }
                })
                .when(selected == style, |button| {
                    button.child(
                        Icon::new(IconName::Check)
                            .absolute()
                            .top(px(3.))
                            .right(px(2.))
                            .with_size(px(if compact { 10. } else { 14. })),
                    )
                })
                .on_click(move |_, _, cx| on_select(style, cx))
        }))
}

/// 打开界面主题选择器：左栏一列可搜索的主题（明暗分节），点选即在整个界面上
/// 预览（见 [`crate::ui::pickers::theme_picker`]）。
///
/// 只有"确定"会走到 [`persist_ui_theme`]；取消那几条路把主题还原成打开那一刻。
fn open_theme_picker(window: &mut Window, cx: &mut App) {
    ThemePicker::open(
        ThemePickerOptions {
            current: cx.theme().theme_name().clone(),
            on_confirm: Rc::new(|name, _window, cx| persist_ui_theme(name, cx)),
        },
        window,
        cx,
    );
}

/// 换掉终端配色方案并落库。缓存立刻生效、重画所有窗口、落库派到后台，
/// 三步都同 [`persist_terminal_font`]。
fn persist_terminal_scheme(id: SharedString, cx: &mut App) {
    scheme::set_global(&id);
    for handle in cx.windows() {
        _ = handle.update(cx, |_, window, _| window.refresh());
    }
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open().save_terminal_scheme(id).await {
            log::error!("终端配色存不下去：{error:#}");
        }
    })
    .detach();
}

/// 打开终端配色选择器：左栏一列可搜索的方案，右栏一整片真终端预览
/// （见 [`crate::ui::pickers::scheme_picker`]）。
///
/// 只有"确定"会走到这儿 —— 选中本身只换选择器里那片预览，开着的终端一直等到
/// 落了库、重画过窗口才跟着换。
fn open_scheme_picker(window: &mut Window, cx: &mut App) {
    SchemePicker::open(
        SchemePickerOptions {
            title: t!("settings.terminal_scheme").to_string().into(),
            follow_label: t!("settings.terminal_scheme_follow").to_string().into(),
            hint: t!("scheme_picker.hint_settings").to_string().into(),
            selected: scheme::global(),
            font_size: SchemeFontSize::Global(font::global().size),
            on_confirm: Rc::new(|result, _, cx| {
                persist_terminal_scheme(result.scheme, cx);
                if let SchemeFontSize::Global(size) = result.font_size {
                    let current = font::global();
                    let next_size = font::clamp_size(size);
                    if (next_size - current.size).abs() > f32::EPSILON {
                        persist_terminal_font(
                            TerminalFont {
                                size: next_size,
                                ..current
                            },
                            cx,
                        );
                    }
                }
            }),
        },
        window,
        cx,
    );
}

/// 换掉自动更新的偏好。缓存立刻生效、落库派到后台；不用重画窗口 ——
/// 读它的只有"关于"页的开关本身与下一次启动检查。
fn persist_update_preferences(preferences: update_prefs::UpdatePreferences, cx: &mut App) {
    update_prefs::set_global(preferences.clone());
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open()
            .save_update_preferences(preferences)
            .await
        {
            log::error!("更新偏好存不下去：{error:#}");
        }
    })
    .detach();
}

/// 换掉终端光标闪烁设置。缓存立刻生效、重画所有窗口、落库派到后台，
/// 三步都同 [`persist_terminal_font`]。
fn persist_cursor_blink(blink: bool, cx: &mut App) {
    cursor::set_global(blink);
    for handle in cx.windows() {
        _ = handle.update(cx, |_, window, _| window.refresh());
    }
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open().save_cursor_blink(blink).await {
            log::error!("终端光标闪烁存不下去：{error:#}");
        }
    })
    .detach();
}

/// 换掉终端右键行为：缓存立刻生效、重画所有窗口、落库派到后台。
fn persist_terminal_right_click(mode: RightClickMode, cx: &mut App) {
    right_click::set_global(mode);
    for handle in cx.windows() {
        _ = handle.update(cx, |_, window, _| window.refresh());
    }
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open()
            .save_terminal_right_click(mode)
            .await
        {
            log::error!("终端右键行为存不下去：{error:#}");
        }
    })
    .detach();
}

/// 换掉终端智能拖入文件设置：缓存立刻生效、重画所有窗口、落库派到后台。
fn persist_terminal_smart_drop(enabled: bool, cx: &mut App) {
    smart_drop::set_global(enabled);
    for handle in cx.windows() {
        _ = handle.update(cx, |_, window, _| window.refresh());
    }
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open()
            .save_terminal_smart_drop(enabled)
            .await
        {
            log::error!("终端智能拖入文件设置存不下去：{error:#}");
        }
    })
    .detach();
}

/// 换掉终端默认命令块模式设置：缓存立刻生效、重画所有窗口、落库派到后台。
fn persist_terminal_command_blocks(enabled: bool, cx: &mut App) {
    block_mode::set_global(enabled);
    for handle in cx.windows() {
        _ = handle.update(cx, |_, window, _| window.refresh());
    }
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open()
            .save_terminal_command_blocks(enabled)
            .await
        {
            log::error!("终端命令块模式设置存不下去：{error:#}");
        }
    })
    .detach();
}

/// 换掉终端默认显示命令执行时间设置：缓存立刻生效、重画所有窗口、落库派到后台。
fn persist_terminal_command_timestamps(enabled: bool, cx: &mut App) {
    timestamps::set_global(enabled);
    for handle in cx.windows() {
        _ = handle.update(cx, |_, window, _| window.refresh());
    }
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open()
            .save_terminal_command_timestamps(enabled)
            .await
        {
            log::error!("终端命令执行时间设置存不下去：{error:#}");
        }
    })
    .detach();
}

/// 换掉 ZMODEM 收发偏好。缓存立刻生效、重画所有窗口、落库派到后台，
/// 三步都同 [`persist_terminal_font`]。
///
/// 重画是必需的：这一页那个"默认接收目录"是把当前值直接画出来的，
/// 不叫一声还停在旧值上。
fn persist_zmodem_config(config: zmodem_config::ZmodemConfig, cx: &mut App) {
    zmodem_config::set_global(config.clone());
    for handle in cx.windows() {
        _ = handle.update(cx, |_, window, _| window.refresh());
    }
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open().save_zmodem_config(config).await {
            log::error!("ZMODEM 设置存不下去：{error:#}");
        }
    })
    .detach();
}

/// 换掉数据备份同步配置：进程里那份缓存立刻生效，落库派到后台。
///
/// 重画所有窗口 —— 备份页的协议切换、厂商下拉当前项、路径寻址开关都是在
/// render 时按缓存值读出来的，不重画就还停在旧值上。
fn persist_backup(config: BackupConfig, cx: &mut App) {
    backup::set_global(config.clone());
    for handle in cx.windows() {
        _ = handle.update(cx, |_, window, _| window.refresh());
    }
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open().save_backup_config(config).await {
            log::error!("备份配置存不下去：{error:#}");
        }
    })
    .detach();
}

/// 切换「开启自动备份」开关：若要启用则必须设置非空的备份加密密码。
fn try_toggle_auto_backup(config: &mut BackupConfig, checked: bool) -> bool {
    if checked && !config.has_encryption_password() {
        return false;
    }
    config.enabled = checked;
    true
}

/// 在设置窗口里弹一条提示并刷新，确保被拦截或联动的开关立即可见。
fn notify_settings_window(message: impl Into<SharedString>, cx: &mut App) {
    let message = message.into();
    defer_with_settings_window(cx, move |window, cx| {
        window.push_notification(message, cx);
        window.refresh();
    });
}

/// 设置窗口单例句柄。
struct ActiveSettingsWindow(WindowHandle<Root>);

impl Global for ActiveSettingsWindow {}

/// 借设置窗口那份 [`Window`] 做一件事，推到这一轮 effect 收尾时再做。
///
/// 往输入框里回填要一个 `Window`，而下拉、开关那些回调只给得到 `&mut App`
/// —— 那一刻正跑在这扇窗自己的事件派发里，GPUI 已经把 `Window` 从窗口表里
/// 取走了（`App::update_window_erased` 那一下 `Option::take`），同一扇窗当场
/// 再 `update` 一次只拿得到 `Err`，回填就是这么悄悄没的。推到 effect 收尾时
/// 窗口已经放回表里，那时候再借得到 —— [`Window::defer`] 自己就是这么写的。
fn defer_with_settings_window(cx: &mut App, f: impl FnOnce(&mut Window, &mut App) + 'static) {
    let Some(handle) = cx.try_global::<ActiveSettingsWindow>().map(|open| open.0) else {
        return;
    };
    cx.defer(move |cx| {
        // 必须走 `cx.update_window`（`AnyWindowHandle`）而不是 `WindowHandle<Root>::update`：
        // 后者会先借出 `Root` 实体，回调里再调 `window.push_notification` 去读 `Root` 会重入 panic。
        _ = cx.update_window(handle.into(), move |_, window, cx| f(window, cx));
    });
}

/// 设置分类。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[allow(dead_code)]
pub enum SettingsTab {
    /// 通用设置：外观主题、界面语言、性能读数。
    #[default]
    General,
    /// 终端设置：字体、字号、光标、缓冲区。
    Terminal,
    /// 网络代理：全局 SOCKS5 代理。
    Proxy,
    /// 数据备份：WebDAV 与 S3 云端备份同步。
    Backup,
    /// 关于与数据。
    About,
}

#[allow(dead_code)]
impl SettingsTab {
    pub const ALL: [Self; 5] = [
        Self::General,
        Self::Terminal,
        Self::Proxy,
        Self::Backup,
        Self::About,
    ];
}

pub struct SettingsWindow {
    self_entity: Entity<Self>,
    tab: SettingsTab,
    tab_seq: usize,
    focus_handle: FocusHandle,
    _appearance: Subscription,
    /// 全局代理那四格，见 [`ProxyInputs`]。
    proxy: ProxyInputs,
    _proxy_inputs: Vec<Subscription>,
    /// 数据备份同步那几格，见 [`BackupInputs`]。
    backup: BackupInputs,
    _backup_inputs: Vec<Subscription>,
}

/// 全局代理那四格输入框。
///
/// 用自己的 [`InputState`] 而不是 [`SettingField::input`]，是为了密码那一格
/// 能打码（组件库那一档只有明文输入框），端口那一格也好按数字读；而且值归
/// 这扇窗自己管，切走那一页再回来还是同一份状态。
///
/// 每敲一个字就写回一次：这一页没有"保存"按钮，别的项（主题、语言）也都是
/// 改完即生效。落库是异步的，界面不等它。
#[derive(Clone)]
struct ProxyInputs {
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    password: Entity<InputState>,
}

impl ProxyInputs {
    /// 照着现在的全局代理预填四格。
    fn new(global: &GlobalProxy, window: &mut Window, cx: &mut App) -> Self {
        Self {
            host: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.proxy_host_placeholder"))
                    .default_value(global.config.host.to_string())
            }),
            port: cx.new(|cx| {
                InputState::new(window, cx).default_value(match global.config.port {
                    // 还没配过时摆惯例端口而不是一个 0：选了"配置代理"的人
                    // 十有八九就用这个数。
                    0 => proxy::DEFAULT_PORT.to_string(),
                    port => port.to_string(),
                })
            }),
            username: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.proxy_optional"))
                    .default_value(global.config.username.to_string())
            }),
            password: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.proxy_optional"))
                    .masked(true)
                    .default_value(global.config.password.to_string())
            }),
        }
    }

    fn all(&self) -> [&Entity<InputState>; 4] {
        [&self.host, &self.port, &self.username, &self.password]
    }

    /// 四格现在的样子。
    fn read(&self, cx: &App) -> ProxyConfig {
        ProxyConfig {
            host: self.host.read(cx).value().trim().to_string().into(),
            // 空着或者不是数字就是 0。不替用户补一个惯例端口：连到 1080 而他
            // 填的是别的数字，那是更难查的一种错；0 会被
            // [`crate::proxy::route`] 在开会话时说清楚。
            port: self
                .port
                .read(cx)
                .value()
                .trim()
                .parse::<u16>()
                .unwrap_or_default(),
            // 用户名密码不 trim：空格是它们的一部分。
            username: self.username.read(cx).value().to_string().into(),
            password: self.password.read(cx).value().to_string().into(),
        }
    }
}

/// 数据备份同步那几格输入框。
#[derive(Clone)]
struct BackupInputs {
    interval_mins: Entity<InputState>,
    retention_count: Entity<InputState>,
    webdav_endpoint: Entity<InputState>,
    webdav_root: Entity<InputState>,
    webdav_username: Entity<InputState>,
    webdav_password: Entity<InputState>,
    s3_endpoint: Entity<InputState>,
    s3_region: Entity<InputState>,
    s3_bucket: Entity<InputState>,
    s3_root: Entity<InputState>,
    s3_access_key_id: Entity<InputState>,
    s3_secret_access_key: Entity<InputState>,
    password: Entity<InputState>,
}

impl BackupInputs {
    fn new(config: &BackupConfig, window: &mut Window, cx: &mut App) -> Self {
        Self {
            interval_mins: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.backup_interval_placeholder"))
                    .default_value(match config.interval_mins {
                        0 => "60".to_string(),
                        mins => mins.to_string(),
                    })
                    .step(1.)
                    .min(1.)
                    .max(525600.)
            }),
            retention_count: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.backup_retention_placeholder"))
                    .default_value(match config.retention_count {
                        0 => "10".to_string(),
                        count => count.to_string(),
                    })
                    .step(1.)
                    .min(1.)
                    .max(999.)
            }),
            webdav_endpoint: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("https://dav.example.com")
                    .default_value(config.webdav.endpoint.clone())
            }),
            webdav_root: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("/winssh_backups")
                    .default_value(config.webdav.root.clone())
            }),
            webdav_username: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.proxy_optional"))
                    .default_value(config.webdav.username.clone())
            }),
            webdav_password: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.proxy_optional"))
                    .masked(true)
                    .default_value(config.webdav.password.clone())
            }),
            s3_endpoint: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("https://s3.amazonaws.com")
                    .default_value(config.s3.endpoint.clone())
            }),
            s3_region: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("us-east-1")
                    .default_value(config.s3.region.clone())
            }),
            s3_bucket: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("my-backup-bucket")
                    .default_value(config.s3.bucket.clone())
            }),
            s3_root: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("winssh_backups")
                    .default_value(config.s3.root.clone())
            }),
            s3_access_key_id: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("AKIA...")
                    .default_value(config.s3.access_key_id.clone())
            }),
            s3_secret_access_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("wJalrXUtn...")
                    .masked(true)
                    .default_value(config.s3.secret_access_key.clone())
            }),
            password: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.backup_password_placeholder"))
                    .masked(true)
                    .default_value(config.password.clone())
            }),
        }
    }

    fn all(&self) -> [&Entity<InputState>; 13] {
        [
            &self.interval_mins,
            &self.retention_count,
            &self.webdav_endpoint,
            &self.webdav_root,
            &self.webdav_username,
            &self.webdav_password,
            &self.s3_endpoint,
            &self.s3_region,
            &self.s3_bucket,
            &self.s3_root,
            &self.s3_access_key_id,
            &self.s3_secret_access_key,
            &self.password,
        ]
    }

    fn read(&self, cx: &App) -> BackupConfig {
        let cached = backup::global();
        let interval_mins = self
            .interval_mins
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .unwrap_or(cached.interval_mins)
            .max(1);
        let retention_count = self
            .retention_count
            .read(cx)
            .value()
            .trim()
            .parse::<u32>()
            .unwrap_or(cached.retention_count)
            .max(1);

        BackupConfig {
            enabled: cached.enabled,
            protocol: cached.protocol,
            interval_mins,
            retention_count,
            password: self.password.read(cx).value().to_string(),
            webdav: WebdavConfig {
                endpoint: self.webdav_endpoint.read(cx).value().trim().to_string(),
                root: self.webdav_root.read(cx).value().trim().to_string(),
                username: self.webdav_username.read(cx).value().to_string(),
                password: self.webdav_password.read(cx).value().to_string(),
            },
            s3: S3Config {
                preset: cached.s3.preset,
                endpoint: self.s3_endpoint.read(cx).value().trim().to_string(),
                region: self.s3_region.read(cx).value().trim().to_string(),
                bucket: self.s3_bucket.read(cx).value().trim().to_string(),
                root: self.s3_root.read(cx).value().trim().to_string(),
                access_key_id: self.s3_access_key_id.read(cx).value().trim().to_string(),
                secret_access_key: self
                    .s3_secret_access_key
                    .read(cx)
                    .value()
                    .trim()
                    .to_string(),
                path_style: cached.s3.path_style,
            },
            last_backup_at: cached.last_backup_at,
            last_backup_status: cached.last_backup_status,
        }
    }

    /// 选中一家预设厂商：那家的默认值先进缓存，再回填 endpoint / region 两格。
    ///
    /// 回填是这一步的正事，不是顺带 —— 挑"阿里云 OSS"的人要的就是不用自己
    /// 去翻那串 `oss-cn-hangzhou.aliyuncs.com`。
    fn apply_s3_preset(&self, preset: &'static S3Preset, cx: &mut App) {
        let mut config = self.read(cx);
        config.s3.preset = preset.id.to_string();
        config.s3.endpoint = preset.default_endpoint.to_string();
        config.s3.region = preset.default_region.to_string();
        config.s3.path_style = preset.path_style;
        persist_backup(config, cx);

        self.fill_s3_endpoint_and_region(preset.default_endpoint, preset.default_region, cx);
    }

    /// 把 endpoint / region 两格的值换掉。
    ///
    /// 走 [`defer_with_settings_window`] 而不是当场借窗口，理由见那儿。
    /// [`InputState::set_value`] 不发 [`InputEvent::Change`]，所以这一下不会
    /// 再触发一轮落库 —— 缓存由调用方自己写。
    fn fill_s3_endpoint_and_region(
        &self,
        endpoint: impl Into<SharedString>,
        region: impl Into<SharedString>,
        cx: &mut App,
    ) {
        let (endpoint, region) = (endpoint.into(), region.into());
        let inputs = self.clone();
        defer_with_settings_window(cx, move |window, cx| {
            inputs
                .s3_endpoint
                .update(cx, |state, cx| state.set_value(endpoint, window, cx));
            inputs
                .s3_region
                .update(cx, |state, cx| state.set_value(region, window, cx));
        });
    }
}

impl SettingsWindow {
    /// 打开设置窗口；已经开着就将其激活置顶。
    pub fn open(cx: &mut App) {
        Self::open_inner(None, cx);
    }

    /// 打开设置窗口并翻到某一页（已经开着就激活它再翻过去）。
    #[allow(dead_code)]
    pub fn open_at(tab: SettingsTab, cx: &mut App) {
        Self::open_inner(Some(tab), cx);
    }

    fn open_inner(initial_tab: Option<SettingsTab>, cx: &mut App) {
        if let Some(open) = cx.try_global::<ActiveSettingsWindow>() {
            let handle = open.0;
            if handle
                .update(cx, |root, window, cx| {
                    window.activate_window();
                    if let Some(tab) = initial_tab
                        && let Ok(shell) = root.view().clone().downcast::<Self>()
                    {
                        shell.update(cx, |shell, cx| shell.set_tab(tab, cx));
                    }
                })
                .is_ok()
            {
                return;
            }
        }

        let mut window_size = size(px(800.), px(560.));
        if let Some(display) = cx.primary_display() {
            let display_size = display.bounds().size;
            window_size.width = window_size.width.min(display_size.width * 0.9);
            window_size.height = window_size.height.min(display_size.height * 0.9);
        }

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                window_size,
                cx,
            ))),
            window_min_size: Some(size(px(640.), px(440.))),
            kind: WindowKind::Normal,
            #[cfg(target_os = "linux")]
            window_background: gpui_kit::WindowBackgroundAppearance::Transparent,
            #[cfg(target_os = "linux")]
            window_decorations: Some(gpui_kit::WindowDecorations::Client),
            ..TitleBar::window_options()
        };

        let opened = cx.open_window(options, move |window, cx| {
            let shell = cx.new(|cx| {
                let mut shell = Self::new(window, cx);
                if let Some(tab) = initial_tab {
                    shell.set_tab(tab, cx);
                }
                shell
            });
            cx.new(|cx| Root::new(shell, window, cx))
        });

        cx.spawn(async move |cx| {
            match opened.await {
                Ok(handle) => cx.update(|cx| cx.set_global(ActiveSettingsWindow(handle))),
                Err(error) => log::error!("打开设置窗口失败：{error:#}"),
            }
        })
        .detach();
    }

    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let _appearance = appearance::observe(window, cx);

        // 读的是进程里那份缓存，不是库：启动时已经灌过一次
        // （[`SettingService::prime`]），这里再查一次库只会让开窗慢一拍。
        let proxy = ProxyInputs::new(&proxy::global(), window, cx);
        let _proxy_inputs = proxy
            .all()
            .map(|input| {
                cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let config = this.proxy.read(cx);
                        // 开关那一位不动 —— 它归下拉管。
                        persist_proxy(
                            GlobalProxy {
                                enabled: proxy::global().enabled,
                                config,
                            },
                            cx,
                        );
                    }
                })
            })
            .into_iter()
            .collect();

        let self_entity = cx.entity().clone();
        let backup = BackupInputs::new(&backup::global(), window, cx);
        let _backup_inputs = backup
            .all()
            .map(|input| {
                cx.subscribe(input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let mut config = this.backup.read(cx);
                        let auto_disabled = config.sanitize_auto_backup();
                        persist_backup(config, cx);
                        if auto_disabled {
                            notify_settings_window(
                                t!("settings.backup_auto_disabled_no_password"),
                                cx,
                            );
                        }
                    }
                })
            })
            .into_iter()
            .collect();

        Self {
            self_entity,
            tab: SettingsTab::General,
            tab_seq: 0,
            focus_handle: cx.focus_handle(),
            _appearance,
            proxy,
            _proxy_inputs,
            backup,
            _backup_inputs,
        }
    }

    #[allow(dead_code)]
    pub fn set_tab(&mut self, tab: SettingsTab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.tab_seq += 1;
        cx.notify();
    }

    /// 标题栏。
    fn render_title_bar(&self) -> impl IntoElement {
        TitleBar::new().child(
            h_flex()
                .gap_2()
                .items_center()
                .child(
                    Icon::new(IconName::Settings)
                        .with_size(px(14.))
                        .flex_shrink_0()
                        .text_color(palette::blue()),
                )
                .child(
                    div()
                        .text_sm()
                        .font_medium()
                        .child(SharedString::from(t!("settings.window_title"))),
                ),
        )
    }

    /// 构建 Settings 核心组件。
    fn render_settings(&self, cx: &App) -> impl IntoElement {
        let default_index = match self.tab {
            SettingsTab::General => SelectIndex {
                page_ix: 0,
                group_ix: None,
            },
            SettingsTab::Terminal => SelectIndex {
                page_ix: 1,
                group_ix: None,
            },
            SettingsTab::Proxy => SelectIndex {
                page_ix: 2,
                group_ix: None,
            },
            SettingsTab::Backup => SelectIndex {
                page_ix: 3,
                group_ix: None,
            },
            SettingsTab::About => SelectIndex {
                page_ix: 4,
                group_ix: None,
            },
        };

        Settings::new(("winssh-settings", self.tab_seq))
            .with_group_variant(GroupBoxVariant::Fill)
            .sidebar_width(px(210.))
            .default_selected_index(default_index)
            .page(self.general_page(cx))
            .page(self.terminal_page(cx))
            .page(self.proxy_page())
            .page(self.backup_page(cx))
            .page(self.about_page())
    }

    fn general_page(&self, cx: &App) -> SettingPage {
        // 字体下拉的第一档是"跟随平台默认"（空串），其余是本机装着的族名。
        // 挑过的那个如今没装了也要补进去 —— 不然按钮上写着它，展开却没
        // 这一项、一个勾都不打（同终端页那一条的理由）。
        let picked = ui_font::global().family;
        let installed = theme_font::families(cx);
        let mut font_options = vec![(
            SharedString::default(),
            t!("settings.ui_font_default").to_string().into(),
        )];
        font_options.extend(installed.iter().map(|family| (family.clone(), family.clone())));
        if !picked.is_empty() && !installed.contains(&picked) {
            font_options.push((picked.clone(), picked));
        }

        // 字号同理：库里那个数不一定正好落在选单的档位上（手改过、或者是
        // 早先版本存下来的），补进去那一列里才有它、才打得上勾。
        let picked_size = ui_font::global().size;
        let mut steps = ui_font::SIZES.to_vec();
        if !steps.contains(&picked_size) {
            steps.push(picked_size);
            steps.sort_by(f32::total_cmp);
        }
        let size_options: Vec<(SharedString, SharedString)> = steps
            .into_iter()
            .map(|size| {
                let label = ui_font::size_label(size);
                (label.clone(), label)
            })
            .collect();

        SettingPage::new(t!("settings.tab_general"))
            .icon(IconName::Settings)
            .default_open(true)
            .resettable(false)
            .group(
                SettingGroup::new()
                    .title(t!("settings.appearance"))
                    .item(SettingItem::new(
                        t!("settings.theme"),
                        // 三十来套主题摆不平一列下拉，所以这一格只摆一条触发行
                        // （当前主题的色板、名字与色点），点开才是那个明暗分节、
                        // 可搜索、点选即预览的选择器（见
                        // [`crate::ui::pickers::theme_picker`]）。
                        SettingField::render(|_options, _window, cx: &mut App| {
                            h_flex().w_full().justify_end().child(
                                div().w(px(260.)).child(theme_trigger(
                                    "settings-theme",
                                    |_, window, cx| open_theme_picker(window, cx),
                                    cx,
                                )),
                            )
                        }),
                    ))
                    .item(SettingItem::new(
                        t!("settings.dark_theme"),
                        SettingField::switch(
                            |cx: &App| cx.theme().is_dark(),
                            |checked: bool, cx: &mut App| {
                                appearance::set_theme_mode(
                                    if checked {
                                        ThemeMode::Dark
                                    } else {
                                        ThemeMode::Light
                                    },
                                    None,
                                    cx,
                                );
                            },
                        ),
                    ))
                    .item(
                        SettingItem::new(
                            t!("settings.app_logo"),
                            SettingField::render(|options, _, _| {
                                logo_selector(options, ui_logo::global(), persist_ui_logo)
                            }),
                        )
                        .keywords([
                            "Logo",
                            "Icon",
                            "Classic",
                            "Porcelain",
                            "Prompt",
                            "Echo",
                            "经典",
                            "白瓷",
                            "提示符",
                            "回音",
                            "双燕",
                        ]),
                    )
                    .item(SettingItem::new(
                        t!("settings.language"),
                        SettingField::dropdown(
                            i18n::AVAILABLE
                                .iter()
                                .map(|(code, name)| {
                                    (SharedString::from(*code), SharedString::from(*name))
                                })
                                .collect(),
                            |_cx: &App| SharedString::from(&*i18n::locale()),
                            |new_code: SharedString, cx: &mut App| {
                                if new_code.as_str() != &*i18n::locale() {
                                    i18n::set_locale(new_code.as_str());
                                    for handle in cx.windows() {
                                        _ = handle.update(cx, |_, window, _| window.refresh());
                                    }
                                }
                            },
                        ),
                    ))
                    .item(SettingItem::new(
                        t!("settings.ui_font"),
                        // 可滚动的那一档：装了几百个字体族的机器不少，
                        // 不滚的话后面那些会被顶到屏幕外面去。
                        SettingField::scrollable_dropdown(
                            font_options,
                            |_cx: &App| ui_font::global().family,
                            |family: SharedString, cx: &mut App| {
                                persist_ui_font(
                                    UiFont {
                                        family,
                                        ..ui_font::global()
                                    },
                                    cx,
                                );
                            },
                        ),
                    ))
                    .item(SettingItem::new(
                        t!("settings.ui_font_size"),
                        SettingField::dropdown(
                            size_options,
                            |_cx: &App| ui_font::size_label(ui_font::global().size),
                            |label: SharedString, cx: &mut App| {
                                persist_ui_font(
                                    UiFont {
                                        size: ui_font::parse_size(&label),
                                        ..ui_font::global()
                                    },
                                    cx,
                                );
                            },
                        ),
                    )),
            )
            .group(
                SettingGroup::new()
                    .title(t!("settings.performance"))
                    .item(SettingItem::new(
                        t!("settings.fps_monitor"),
                        SettingField::switch(
                            |cx: &App| show_fps_monitor(cx),
                            |checked: bool, cx: &mut App| {
                                set_show_fps_monitor(checked, None, cx);
                            },
                        ),
                    ))
                    .item(
                        SettingItem::new(
                            t!("settings.close_action"),
                            SettingField::dropdown(
                                vec![
                                    (
                                        SharedString::from(
                                            crate::tray::CloseAction::Ask.as_str(),
                                        ),
                                        SharedString::from(t!("settings.close_action_ask")),
                                    ),
                                    (
                                        SharedString::from(
                                            crate::tray::CloseAction::MinimizeToTray.as_str(),
                                        ),
                                        SharedString::from(t!("settings.close_action_minimize")),
                                    ),
                                    (
                                        SharedString::from(
                                            crate::tray::CloseAction::Quit.as_str(),
                                        ),
                                        SharedString::from(t!("settings.close_action_quit")),
                                    ),
                                ],
                                |_: &App| SharedString::from(crate::tray::close_action().as_str()),
                                |value: SharedString, cx: &mut App| {
                                    let action = winssh_domain::tray::decode(value.as_ref());
                                    crate::tray::set_close_action(action);
                                    cx.spawn(async move |_| {
                                        if let Err(error) =
                                            SettingService::open().save_close_action(action).await
                                        {
                                            log::error!("关闭主窗口行为存不下去：{error:#}");
                                        }
                                    })
                                    .detach();
                                },
                            ),
                        )
                        // 藏不了窗口的平台（如 Headless）禁掉这一条：摆一个
                        // 选了也不生效的选项，只会让人以为它坏了。
                        .disabled(!cx.supports_window_hiding())
                        .description(if cx.supports_window_hiding() {
                            t!("settings.close_action_desc").to_string()
                        } else {
                            t!("settings.close_to_tray_unsupported").to_string()
                        }),
                    ),
            )
    }

    /// 终端页。眼下只有配色、字体与字号这三项 —— 它们是真接到渲染上的
    /// （[`crate::ui::panels::terminal`] 每帧读 [`font::global`] 与
    /// [`scheme::active`]），别的先不摆。
    fn terminal_page(&self, cx: &App) -> SettingPage {
        // 下拉里除了本机装着的等宽字体，还要有"现在用的这个"：没挑过时用的是
        // 主题给的那个族名，它未必在筛出来的清单里（那个名字恰好过不了筛子
        // 就会漏掉）。漏掉的话按钮上还是写着它，但展开的那列里没有它这一项，
        // 一个勾都不打 —— 看着像"当前没有选中任何字体"。
        let current = font::global().family_or(cx.theme().mono_font_family.clone());
        let mut families = font::monospace_families(cx).to_vec();
        if !families.contains(&current) {
            families.push(current);
            families.sort_unstable();
        }

        // 字号同理：库里那个数不一定正好落在选单的档位上（手改过、或者是
        // 早先版本存下来的），补进去那一列里才有它、才打得上勾。
        let picked = font::global().size;
        let mut steps = font::SIZES.to_vec();
        if !steps.contains(&picked) {
            steps.push(picked);
            steps.sort_by(f32::total_cmp);
        }
        let sizes: Vec<(SharedString, SharedString)> = steps
            .into_iter()
            .map(|size| {
                let label = font::size_label(size);
                (label.clone(), label)
            })
            .collect();

        SettingPage::new(t!("settings.tab_terminal"))
            .icon(AppIcon::Terminal)
            .default_open(true)
            .resettable(false)
            .group(
                SettingGroup::new()
                    .title(t!("settings.terminal_appearance"))
                    .item(SettingItem::new(
                        t!("settings.terminal_scheme"),
                        // 两百来套内置方案摆不平一列下拉，所以这一格只摆一条
                        // 触发行（当前那套的底色、前景与 16 色都在上面），点开
                        // 才是那个左右分栏、带真终端预览的选择器
                        // （见 [`crate::ui::pickers::scheme_picker`]）。
                        SettingField::render(|_, _, cx: &mut App| {
                            h_flex().w_full().justify_end().child(
                                div().w(px(260.)).child(scheme_trigger(
                                    "settings-terminal-scheme",
                                    scheme::global(),
                                    SharedString::from(
                                        t!("settings.terminal_scheme_follow").to_string(),
                                    ),
                                    |_, window, cx| open_scheme_picker(window, cx),
                                    cx,
                                )),
                            )
                        }),
                    ))
                    .item(SettingItem::new(
                        t!("settings.terminal_font"),
                        // 可滚动的那一档：装了几十个等宽字体的机器不少，
                        // 不滚的话后面那些会被顶到屏幕外面去。
                        SettingField::scrollable_dropdown(
                            families
                                .into_iter()
                                .map(|family| (family.clone(), family))
                                .collect(),
                            |cx: &App| {
                                font::global().family_or(cx.theme().mono_font_family.clone())
                            },
                            |family: SharedString, cx: &mut App| {
                                persist_terminal_font(
                                    TerminalFont {
                                        family,
                                        ..font::global()
                                    },
                                    cx,
                                );
                            },
                        ),
                    ))
                    .item(SettingItem::new(
                        t!("settings.terminal_font_size"),
                        SettingField::scrollable_dropdown(
                            sizes,
                            |_cx: &App| font::size_label(font::global().size),
                            |label: SharedString, cx: &mut App| {
                                persist_terminal_font(
                                    TerminalFont {
                                        size: font::parse_size(&label),
                                        ..font::global()
                                    },
                                    cx,
                                );
                            },
                        ),
                    ))
                    .item(SettingItem::new(
                        t!("settings.terminal_cursor_blink"),
                        SettingField::switch(
                            |_cx: &App| cursor::global(),
                            |checked: bool, cx: &mut App| persist_cursor_blink(checked, cx),
                        ),
                    ))
                    .item(SettingItem::new(
                        t!("settings.terminal_right_click"),
                        SettingField::dropdown(
                            vec![
                                (
                                    RightClickMode::Menu.as_str().into(),
                                    t!("settings.terminal_right_click_menu").into(),
                                ),
                                (
                                    RightClickMode::Paste.as_str().into(),
                                    t!("settings.terminal_right_click_paste").into(),
                                ),
                            ],
                            |_cx: &App| right_click::global().as_str().into(),
                            |value: SharedString, cx: &mut App| {
                                persist_terminal_right_click(right_click::decode(&value), cx);
                            },
                        ),
                    ))
                    .item(
                        SettingItem::new(
                            t!("settings.terminal_smart_drop"),
                            SettingField::switch(
                                |_cx: &App| smart_drop::global(),
                                |checked: bool, cx: &mut App| {
                                    persist_terminal_smart_drop(checked, cx)
                                },
                            ),
                        )
                        .description(SharedString::from(t!(
                            "settings.terminal_smart_drop_desc"
                        ))),
                    )
                    .item(
                        SettingItem::new(
                            t!("settings.terminal_command_blocks"),
                            SettingField::switch(
                                |_cx: &App| block_mode::global(),
                                |checked: bool, cx: &mut App| {
                                    persist_terminal_command_blocks(checked, cx)
                                },
                            ),
                        )
                        .description(SharedString::from(t!(
                            "settings.terminal_command_blocks_desc"
                        ))),
                    )
                    .item(
                        SettingItem::new(
                            t!("settings.terminal_command_timestamps"),
                            SettingField::switch(
                                |_cx: &App| timestamps::global(),
                                |checked: bool, cx: &mut App| {
                                    persist_terminal_command_timestamps(checked, cx)
                                },
                            ),
                        )
                        .description(SharedString::from(t!(
                            "settings.terminal_command_timestamps_desc"
                        ))),
                    ),
            )
            // ZMODEM：终端流里的 rz / sz 收发。三档一起摆着："认不认"、
            // "收了之后问不问"、"问不到的时候落哪儿"。
            .group(
                SettingGroup::new()
                    .title(t!("settings.zmodem_group"))
                    .item(SettingItem::new(
                        t!("settings.zmodem_enabled"),
                        SettingField::switch(
                            |_cx: &App| zmodem_config::global().enabled,
                            |checked: bool, cx: &mut App| {
                                persist_zmodem_config(
                                    zmodem_config::ZmodemConfig {
                                        enabled: checked,
                                        ..zmodem_config::global()
                                    },
                                    cx,
                                );
                            },
                        ),
                    ))
                    .item(SettingItem::new(
                        t!("settings.zmodem_ask_receive"),
                        SettingField::switch(
                            |_cx: &App| zmodem_config::global().ask_before_receive,
                            |checked: bool, cx: &mut App| {
                                persist_zmodem_config(
                                    zmodem_config::ZmodemConfig {
                                        ask_before_receive: checked,
                                        ..zmodem_config::global()
                                    },
                                    cx,
                                );
                            },
                        ),
                    ))
                    .item(SettingItem::new(
                        t!("settings.zmodem_download_dir"),
                        SettingField::render(|_options, _window, cx: &mut App| {
                            let picked = zmodem_config::global().download_dir.clone();
                            let following = picked.trim().is_empty();
                            let label = match following {
                                true => SharedString::from(
                                    t!("settings.zmodem_download_dir_follow").to_string(),
                                ),
                                false => picked.clone(),
                            };
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_end()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .text_color(match following {
                                            true => cx.theme().muted_foreground,
                                            false => cx.theme().foreground,
                                        })
                                        .child(SharedString::from(label.to_string())),
                                )
                                .child(
                                    Button::new("settings-zmodem-dir")
                                        .ghost()
                                        .small()
                                        .label(t!("settings.zmodem_choose_dir"))
                                        .on_click(|_, _, cx: &mut App| {
                                            let picked = cx.prompt_for_paths(PathPromptOptions {
                                                files: false,
                                                directories: true,
                                                multiple: false,
                                                prompt: Some(
                                                    t!("settings.zmodem_download_dir")
                                                        .to_string()
                                                        .into(),
                                                ),
                                            });
                                            cx.spawn(async move |cx| {
                                                let Ok(Ok(Some(paths))) = picked.await else {
                                                    return;
                                                };
                                                let Some(dir) = paths.into_iter().next() else {
                                                    return;
                                                };
                                                cx.update(|cx| {
                                                    persist_zmodem_config(
                                                        zmodem_config::ZmodemConfig {
                                                            download_dir: dir
                                                                .display()
                                                                .to_string()
                                                                .into(),
                                                            ..zmodem_config::global()
                                                        },
                                                        cx,
                                                    );
                                                });
                                            })
                                            .detach();
                                        }),
                                )
                        }),
                    )),
            )
    }

    /// 网络代理页。全局只有两档：不使用代理、配置代理 —— "跟随全局"是主机
    /// 那一层的事（见 [`crate::proxy`]），全局自己没有可跟随的上一级。
    ///
    /// 选了"不使用代理"时下面那四格整个不画：一页永远摆着但不生效的输入框，
    /// 只会让人以为自己填了就有用。
    fn proxy_page(&self) -> SettingPage {
        let enabled = proxy::global().enabled;
        // 打开那一刻要连四格现在的样子一起存下去：还没配过时端口那一格摆的是
        // 惯例端口 1080，而缓存里还是 0 —— 只读缓存的话，用户开了代理却只填
        // 地址就走人，存下来的端口会是那个 0。
        let inputs = self.proxy.clone();

        let mut group =
            SettingGroup::new()
                .title(t!("settings.proxy_socks5"))
                .item(SettingItem::new(
                    t!("settings.proxy_mode"),
                    SettingField::dropdown(
                        vec![
                            (PROXY_OFF.into(), t!("proxy.mode_disabled").into()),
                            (PROXY_ON.into(), t!("proxy.mode_custom").into()),
                        ],
                        |_cx: &App| match proxy::global().enabled {
                            true => SharedString::from(PROXY_ON),
                            false => SharedString::from(PROXY_OFF),
                        },
                        move |value: SharedString, cx: &mut App| {
                            persist_proxy(
                                GlobalProxy {
                                    enabled: value.as_ref() == PROXY_ON,
                                    config: inputs.read(cx),
                                },
                                cx,
                            );
                            // 下面那四格要不要露出来跟着这一位走，得重画一遍。
                            for handle in cx.windows() {
                                _ = handle.update(cx, |_, window, _| window.refresh());
                            }
                        },
                    ),
                ));

        if enabled {
            group = group
                .item(SettingItem::new(
                    t!("settings.proxy_host"),
                    self.text_input(&self.proxy.host, false),
                ))
                .item(SettingItem::new(
                    t!("settings.proxy_port"),
                    self.text_input(&self.proxy.port, false),
                ))
                .item(SettingItem::new(
                    t!("settings.proxy_username"),
                    self.text_input(&self.proxy.username, false),
                ))
                .item(SettingItem::new(
                    t!("settings.proxy_password"),
                    self.text_input(&self.proxy.password, true),
                ));
        }

        SettingPage::new(t!("settings.tab_proxy"))
            .icon(IconName::Globe)
            .default_open(true)
            .resettable(false)
            .group(group)
    }

    /// 代理与助手那几格共用的一个输入框字段。
    ///
    /// 走 [`SettingField::render`] 而不是 [`SettingField::input`]：后者自己在
    /// 内部按"第几页第几组第几项"造 [`InputState`]，密码那一格没法打码，
    /// 值也不归这扇窗管。这里把状态留在窗口自己手上（见 [`ProxyInputs`] 与 [`BackupInputs`]），写回走那几条输入订阅。
    fn text_input(&self, input: &Entity<InputState>, masked: bool) -> SettingField<SharedString> {
        let input = input.clone();
        SettingField::render(move |_options: &RenderOptions, _window, cx| {
            Input::new(&input)
                .font_family(cx.theme().mono_font_family.clone())
                .when(masked, |this| {
                    this.content_type(InputContentType::Password).mask_toggle()
                })
                .w_64()
        })
    }

    /// 数字输入框字段：使用 [`NumberInput`] 限制数字输入并提供增减步进操作。
    fn number_input(&self, input: &Entity<InputState>) -> SettingField<SharedString> {
        let input = input.clone();
        SettingField::render(move |_options: &RenderOptions, _window, _cx| {
            NumberInput::new(&input).w_64()
        })
    }

    /// 数据备份与恢复页：WebDAV 与 S3 兼容协议配置、频率、保留副本数、AES 加密与操作。
    fn backup_page(&self, _cx: &App) -> SettingPage {
        let current_backup = backup::global();
        let protocol = current_backup.protocol;
        let inputs = self.backup.clone();

        let general_group = SettingGroup::new()
            .title(t!("settings.backup_group_general"))
            .item(
                SettingItem::new(
                    t!("settings.backup_enabled"),
                    SettingField::switch(|_cx: &App| backup::global().enabled, {
                        let inputs = inputs.clone();
                        move |checked: bool, cx: &mut App| {
                            let mut config = inputs.read(cx);
                            if try_toggle_auto_backup(&mut config, checked) {
                                persist_backup(config, cx);
                            } else {
                                notify_settings_window(
                                    t!("settings.backup_auto_requires_password"),
                                    cx,
                                );
                            }
                        }
                    }),
                )
                .description(SharedString::from(t!("settings.backup_enabled_desc"))),
            )
            .item(SettingItem::new(
                t!("settings.backup_protocol"),
                SettingField::dropdown(
                    BackupProtocol::ALL
                        .into_iter()
                        .map(|p| {
                            (
                                SharedString::from(p.as_str()),
                                SharedString::from(p.label()),
                            )
                        })
                        .collect(),
                    |_cx: &App| SharedString::from(backup::global().protocol.as_str()),
                    {
                        let inputs = inputs.clone();
                        move |proto_str: SharedString, cx: &mut App| {
                            let new_protocol = BackupProtocol::from_str_or_default(&proto_str);
                            let mut config = inputs.read(cx);
                            config.protocol = new_protocol;

                            // 切换到 S3 时，如果当前 preset 存在但 endpoint/region
                            // 输入框为空（旧配置或从未配过），用 preset 的默认值
                            // 回填，否则切换过去看到的就是一排空输入框。
                            if new_protocol == BackupProtocol::S3
                                && let Some(preset) = backup::find_s3_preset(&config.s3.preset)
                            {
                                if config.s3.endpoint.trim().is_empty() {
                                    config.s3.endpoint = preset.default_endpoint.to_string();
                                }
                                if config.s3.region.trim().is_empty() {
                                    config.s3.region = preset.default_region.to_string();
                                }
                            }

                            let (endpoint, region) =
                                (config.s3.endpoint.clone(), config.s3.region.clone());
                            persist_backup(config, cx);

                            // persist_backup 已经重画了所有窗口，但如果上面回填了
                            // endpoint/region，还需要把输入框的值也同步过去。没回填
                            // 的那一路这两格本来就是这个值，写回去是空操作。
                            if new_protocol == BackupProtocol::S3 {
                                inputs.fill_s3_endpoint_and_region(endpoint, region, cx);
                            }
                        }
                    },
                ),
            ))
            .item(SettingItem::new(
                t!("settings.backup_interval"),
                self.number_input(&self.backup.interval_mins),
            ))
            .item(SettingItem::new(
                t!("settings.backup_retention"),
                self.number_input(&self.backup.retention_count),
            ));

        let security_group = SettingGroup::new()
            .title(t!("settings.backup_group_security"))
            .item(SettingItem::new(
                t!("settings.backup_password"),
                self.text_input(&self.backup.password, true),
            ));

        let mut storage_group = SettingGroup::new().title(t!("settings.backup_group_storage"));

        match protocol {
            BackupProtocol::Webdav => {
                storage_group = storage_group
                    .item(SettingItem::new(
                        t!("settings.backup_webdav_endpoint"),
                        self.text_input(&self.backup.webdav_endpoint, false),
                    ))
                    .item(SettingItem::new(
                        t!("settings.backup_webdav_root"),
                        self.text_input(&self.backup.webdav_root, false),
                    ))
                    .item(SettingItem::new(
                        t!("settings.backup_webdav_username"),
                        self.text_input(&self.backup.webdav_username, false),
                    ))
                    .item(SettingItem::new(
                        t!("settings.backup_webdav_password"),
                        self.text_input(&self.backup.webdav_password, true),
                    ));
            }
            BackupProtocol::S3 => {
                let s3_preset_options: Vec<(SharedString, SharedString)> = backup::S3_PRESETS
                    .iter()
                    .map(|p| (SharedString::from(p.id), SharedString::from(p.name)))
                    .collect();

                storage_group = storage_group
                    .item(SettingItem::new(
                        t!("settings.backup_s3_preset"),
                        SettingField::dropdown(
                            s3_preset_options,
                            |_cx: &App| SharedString::from(backup::global().s3.preset),
                            {
                                let inputs = inputs.clone();
                                move |preset_id: SharedString, cx: &mut App| {
                                    let Some(preset) = backup::find_s3_preset(&preset_id) else {
                                        return;
                                    };
                                    inputs.apply_s3_preset(preset, cx);
                                }
                            },
                        ),
                    ))
                    .item(SettingItem::new(
                        t!("settings.backup_s3_bucket"),
                        self.text_input(&self.backup.s3_bucket, false),
                    ))
                    .item(SettingItem::new(
                        t!("settings.backup_s3_endpoint"),
                        self.text_input(&self.backup.s3_endpoint, false),
                    ))
                    .item(SettingItem::new(
                        t!("settings.backup_s3_region"),
                        self.text_input(&self.backup.s3_region, false),
                    ))
                    .item(SettingItem::new(
                        t!("settings.backup_s3_root"),
                        self.text_input(&self.backup.s3_root, false),
                    ))
                    .item(SettingItem::new(
                        t!("settings.backup_s3_path_style"),
                        SettingField::switch(|_cx: &App| backup::global().s3.path_style, {
                            let inputs = inputs.clone();
                            move |checked: bool, cx: &mut App| {
                                let mut config = inputs.read(cx);
                                config.s3.path_style = checked;
                                persist_backup(config, cx);
                            }
                        }),
                    ))
                    .item(SettingItem::new(
                        t!("settings.backup_s3_ak"),
                        self.text_input(&self.backup.s3_access_key_id, false),
                    ))
                    .item(SettingItem::new(
                        t!("settings.backup_s3_sk"),
                        self.text_input(&self.backup.s3_secret_access_key, true),
                    ));
            }
        }

        let this_entity = self.self_entity.clone();
        let actions_group = SettingGroup::new()
            .title(t!("settings.backup_group_actions"))
            .item(SettingItem::new(
                t!("settings.backup_last_time"),
                SettingField::render(|_opt, _win, cx| {
                    let time_str = backup::global()
                        .last_backup_at
                        .unwrap_or_else(|| t!("settings.backup_none").to_string());
                    div()
                        .text_xs()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_color(palette::idle(cx))
                        .child(time_str)
                }),
            ))
            .item(SettingItem::new(
                t!("settings.backup_last_status"),
                SettingField::render(|_opt, _win, cx| {
                    let status_str = backup::global()
                        .last_backup_status
                        .unwrap_or_else(|| t!("settings.backup_none").to_string());
                    let is_success = status_str.contains("成功");
                    let is_none = status_str == t!("settings.backup_none");
                    div()
                        .text_xs()
                        .text_color(if is_success {
                            palette::green()
                        } else if is_none {
                            palette::idle(cx)
                        } else {
                            cx.theme().danger
                        })
                        .child(status_str)
                }),
            ))
            .item(SettingItem::render(move |_opt, _win, cx| {
                let this = this_entity.clone();
                let blue = palette::blue();
                let backup_variant = ButtonCustomVariant::new(cx)
                    .color(blue)
                    .foreground(palette::on_accent())
                    .hover(blue.lighten(0.08))
                    .active(blue.darken(0.08));

                let this_test = this.clone();
                let this_backup = this.clone();
                let this_restore = this.clone();

                h_flex()
                    .gap_2()
                    .pt_2()
                    .child(
                        Button::new("backup-test-conn")
                            .outline()
                            .label(t!("settings.backup_btn_test"))
                            .on_click(move |_, window, cx| {
                                this_test.update(cx, |this, cx| {
                                    this.test_backup_connection(window, cx);
                                });
                            }),
                    )
                    .child(
                        Button::new("backup-now-btn")
                            .custom(backup_variant)
                            .bg(blue)
                            .rounded(cx.theme().radius)
                            .label(t!("settings.backup_btn_backup_now"))
                            .on_click(move |_, window, cx| {
                                this_backup.update(cx, |this, cx| {
                                    this.perform_backup_now(window, cx);
                                });
                            }),
                    )
                    .child(
                        Button::new("backup-restore-open-btn")
                            .outline()
                            .label(t!("settings.backup_btn_restore"))
                            .on_click(move |_, window, cx| {
                                this_restore.update(cx, |this, cx| {
                                    this.open_restore_dialog(window, cx);
                                });
                            }),
                    )
            }));

        SettingPage::new(t!("settings.tab_backup"))
            .icon(AppIcon::FolderSync)
            .default_open(true)
            .resettable(false)
            .group(general_group)
            .group(security_group)
            .group(storage_group)
            .group(actions_group)
    }

    fn test_backup_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.backup.read(cx);
        window.push_notification(t!("settings.backup_testing"), cx);
        cx.spawn_in(window, async move |_this, cx| {
            let res = BackupService::open().test_connection(&config).await;
            _ = cx.update(|window, cx| match res {
                Ok(()) => window.push_notification(t!("settings.backup_test_success"), cx),
                Err(e) => window.push_notification(
                    t!("settings.backup_test_failed", error => format!("{e:#}")),
                    cx,
                ),
            });
        })
        .detach();
    }

    fn perform_backup_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.backup.read(cx);
        if !config.has_encryption_password() {
            window.push_notification(t!("settings.backup_requires_password"), cx);
            return;
        }
        window.push_notification(t!("settings.backup_running"), cx);
        cx.spawn_in(window, async move |_this, cx| {
            let res = BackupService::open().perform_backup(&config).await;
            _ = cx.update(|window, cx| {
                match res {
                    Ok(file) => {
                        window.push_notification(t!("settings.backup_success", file => file), cx)
                    }
                    Err(e) => window.push_notification(
                        t!("settings.backup_failed", error => format!("{e:#}")),
                        cx,
                    ),
                }
                window.refresh();
            });
        })
        .detach();
    }

    fn open_restore_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = self.backup.read(cx);
        BackupRestoreDialog::open(config, window, cx);
    }

    /// 关于页：图标、名字、版本号，就这三样。
    ///
    /// 以前那两段介绍（"跨平台高性能…"、"使用 Rust、GPUI 与 Russh 深度构建…"）
    /// 是写给还没装的人看的，装完之后每次开设置都要再读一遍。
    fn about_page(&self) -> SettingPage {
        SettingPage::new(t!("settings.tab_about"))
            .icon(IconName::Info)
            .resettable(false)
            .group(
                SettingGroup::new().item(
                    SettingItem::render(|_options: &RenderOptions, _window, cx| {
                        v_flex()
                            .w_full()
                            .items_center()
                            .justify_center()
                            .py_8()
                            .gap_3()
                            .child(logo::image(ui_logo::global(), px(64.)))
                            .child(div().text_lg().font_bold().child("WinSSH Pro"))
                            .child(
                                div()
                                    .px_2p5()
                                    .py_0p5()
                                    .rounded_full()
                                    .bg(cx.theme().muted)
                                    .text_xs()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(palette::idle(cx))
                                    .child(concat!("v", env!("CARGO_PKG_VERSION"))),
                            )
                    })
                    .keywords(["WinSSH", "Version", "About"]),
                ),
            )
            .group(
                SettingGroup::new()
                    .title(t!("settings.update"))
                    .item(SettingItem::new(
                        t!("settings.auto_check_updates"),
                        SettingField::switch(
                            |_: &App| crate::service::update::global().auto_check_updates,
                            |checked: bool, cx: &mut App| {
                                let preferences = crate::service::update::UpdatePreferences {
                                    auto_check_updates: checked,
                                    ..crate::service::update::global()
                                };
                                persist_update_preferences(preferences, cx);
                            },
                        ),
                    )),
            )
            .group(SettingGroup::new().item(SettingItem::render({
                let this_entity = self.self_entity.clone();
                move |_options: &RenderOptions, _window, cx| {
                    let this_check = this_entity.clone();
                    let blue = palette::blue();
                    let variant = ButtonCustomVariant::new(cx)
                        .color(blue)
                        .foreground(palette::on_accent())
                        .hover(blue.lighten(0.08))
                        .active(blue.darken(0.08));
                    h_flex().gap_2().pt_2().child(
                        Button::new("settings-check-updates")
                            .custom(variant)
                            .bg(blue)
                            .rounded(cx.theme().radius)
                            .label(t!("settings.check_updates"))
                            .on_click(move |_, window, cx| {
                                this_check.update(cx, |this, cx| {
                                    this.check_updates(window, cx);
                                });
                            }),
                    )
                }
            })))
    }

    /// "检查更新"按钮：无论自动检查开没开都真的去查一次，并把结果告诉用户。
    ///
    /// 查出新版本就弹 [`UpdateDialog`]；没有就说"已是最新"。检查失败要把
    /// 原因摆出来 —— 静默失败会让用户以为按钮坏了。
    fn check_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.push_notification(t!("update.checking"), cx);
        cx.spawn_in(window, async move |_this, cx| {
            let result = UpdateService.check(env!("CARGO_PKG_VERSION")).await;
            _ = cx.update(|window, cx| match result {
                Ok(Some(update)) => UpdateDialog::open(update, window, cx),
                Ok(None) => window.push_notification(t!("update.up_to_date"), cx),
                Err(error) => window.push_notification(
                    t!("update.check_failed", error => format!("{error:#}")),
                    cx,
                ),
            });
        })
        .detach();
    }
}

impl Focusable for SettingsWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .relative()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_title_bar())
            .child(div().flex_1().min_h_0().child(self.render_settings(cx)))
    }
}

#[cfg(test)]
#[path = "../../tests/ui/windows/settings.rs"]
mod tests;
