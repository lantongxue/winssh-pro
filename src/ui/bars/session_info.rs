//! 会话基本信息栏：终端上沿那一条，说明"这个终端是谁"。
//!
//! 设计稿里它在标签页下面、终端网格上面，从左到右三段：一个跳动的连接点、
//! `user@host`、当前目录；右端是一排作用在这个终端上的动作。
//!
//! 它是这条会话身份的常驻答案。标签页上只放得下一个名字，几个终端并排的时候
//! 光看名字分不出谁是谁 —— 地址和目录写在这里，眼睛不必离开终端就知道
//! 自己在哪台机器的哪个目录下敲命令。
//!
//! 无状态：显示什么由 [`crate::ui::panels::TerminalPanel`] 每帧给，
//! 那几个动作也只是把意图发回去。**每一颗按钮都只在宿主接了它的回调时才画**
//! —— 本机 shell 那一档没有 SSH 连接，SFTP、复制会话、重连、配色这几颗就整个不出现。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenu},
    tooltip::Tooltip,
};
use gpui_kit::{
    Anchor, AnyElement, App, ClickEvent, ClipboardItem, Context, CursorStyle,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, RenderOnce, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};

use crate::terminal::scheme;
use crate::ui::{
    panels::SplitLayout,
    theme::{AppIcon, ansi, palette},
};
use rust_i18n::t;

/// 条的高度。和会话状态栏一样高：它们是同一条会话的上下两个边框，
/// 一高一矮会让中间的终端看着没落在正中。
pub const HEIGHT: Pixels = px(26.);

/// 连接点的直径。
const DOT_SIZE: Pixels = px(6.);

/// 这一条里图标的尺寸。26 高的条比列表窄，图标再收一档。
const ICON_SIZE: Pixels = px(12.);

/// 配色那一颗的方块尺寸。它不像别的按钮那样画图标 —— 自己就是一块样本，
/// 所以按条高留出上下各 4px。
const SWATCH_SIZE: Pixels = px(18.);

/// 配色那一颗的测试探针名。
///
/// 它是一块自己画的方块，没有 `Button` 那样的元素 id 可查，而"这颗按钮
/// 画没画出来"只有量一量才知道（见 [`crate::ui::panels::terminal`] 的测试
/// —— 那条用例在标签页那一层，量不到这个模块的私有名）。
pub(crate) const SCHEME_PROBE: &str = "session-info-scheme";

/// 重连按钮的测试探针名。`Button` 的元素 id 不进调试边界表（只有挂了
/// `debug_selector` 的才记），所以按钮自己挂一个；导出给标签页那一层的
/// 测试，理由同 [`SCHEME_PROBE`]。
pub(crate) const RECONNECT_PROBE: &str = "session-info-reconnect";

/// 分屏那一组的测试探针名。理由同 [`RECONNECT_PROBE`]。
pub(crate) const SPLIT_GROUP_PROBE: &str = "session-info-split-group";

/// SFTP 面板按钮的测试探针名。理由同 [`RECONNECT_PROBE`]。
pub(crate) const SFTP_PROBE: &str = "session-info-sftp";

/// 复制会话按钮的测试探针名。理由同 [`RECONNECT_PROBE`]。
pub(crate) const DUPLICATE_PROBE: &str = "session-info-duplicate";

/// 命令块模式切换按钮的测试探针名。理由同 [`RECONNECT_PROBE`]。
pub(crate) const BLOCK_MODE_PROBE: &str = "session-info-block-mode";

/// 当前目录的测试探针名。路径点击复制的用例在标签页那一层，理由同
/// [`RECONNECT_PROBE`]。
pub(crate) const DIRECTORY_PROBE: &str = "session-info-directory";

/// 命令执行时间切换按钮的测试探针名。理由同 [`RECONNECT_PROBE`]。
pub(crate) const TIMESTAMPS_PROBE: &str = "session-info-timestamps";

type Handler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// 点开「会话组」下拉时现建菜单内容，避免在渲染时缓存过期的分组列表。
type GroupMenuBuilder =
    Box<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static>;

/// 点了分屏那一组里的某一档。参数是**点中的那一档**，不是"下一档"
/// —— 三颗按钮是一个单选组，不是一个循环切换的按钮。
type SplitHandler = Box<dyn Fn(&SplitLayout, &mut Window, &mut App)>;

/// 终端上沿那一条。
#[derive(IntoElement)]
pub struct SessionInfoBar {
    address: SharedString,
    host: SharedString,
    directory: SharedString,
    connected: bool,
    on_copy: Option<Handler>,
    on_clear: Option<Handler>,
    on_sftp: Option<Handler>,
    on_duplicate: Option<Handler>,
    on_reconnect: Option<Handler>,
    reconnecting: bool,
    on_scheme: Option<Handler>,
    /// 这个终端现在用的是哪一套配色：方案 id，空串是"跟随全局"。
    /// 它决定了那颗方块画成什么颜色（见 [`Self::render_scheme`]）。
    scheme: SharedString,
    on_split: Option<Rc<SplitHandler>>,
    split: SplitLayout,
    sftp_active: bool,
    block_mode: bool,
    on_block_mode: Option<Handler>,
    command_timestamps: bool,
    on_command_timestamps: Option<Handler>,
    group_menu: Option<GroupMenuBuilder>,
}

impl SessionInfoBar {
    /// `address` 是 `user@host` 形式的登录身份，`directory` 是当前目录。
    pub fn new(
        address: impl Into<SharedString>,
        host: impl Into<SharedString>,
        directory: impl Into<SharedString>,
    ) -> Self {
        Self {
            address: address.into(),
            host: host.into(),
            directory: directory.into(),
            connected: true,
            on_copy: None,
            on_clear: None,
            on_sftp: None,
            on_duplicate: None,
            on_reconnect: None,
            reconnecting: false,
            on_scheme: None,
            scheme: SharedString::default(),
            on_split: None,
            split: SplitLayout::default(),
            sftp_active: false,
            block_mode: false,
            on_block_mode: None,
            command_timestamps: false,
            on_command_timestamps: None,
            group_menu: None,
        }
    }

    /// 独立 SSH 会话的「会话组」入口：点开下拉列出当前打开的会话组与「新建会话组…」。
    /// 没接构建器就不画（本机 shell / WSL 等不进 SSH 会话组）。
    pub fn group_menu(
        mut self,
        builder: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        self.group_menu = Some(Box::new(builder));
        self
    }

    /// 连接还在不在。断了之后点变灰，右边两个动作仍然可用 ——
    /// 断开的终端里还有一屏输出值得复制。
    pub fn connected(mut self, connected: bool) -> Self {
        self.connected = connected;
        self
    }

    /// 复制整个缓冲。
    pub fn on_copy(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_copy = Some(Box::new(handler));
        self
    }

    /// 清屏。
    pub fn on_clear(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_clear = Some(Box::new(handler));
        self
    }

    /// 现在是哪一档分屏。那一档的按钮会点亮。
    pub fn split(mut self, split: SplitLayout) -> Self {
        self.split = split;
        self
    }

    /// 点了分屏那一组里的某一档。
    pub fn on_split(
        mut self,
        handler: impl Fn(&SplitLayout, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_split = Some(Rc::new(Box::new(handler)));
        self
    }

    /// 右侧的 SFTP 面板按钮。没接回调就不画 —— 本机 shell 没有远端目录可看。
    pub fn on_sftp(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_sftp = Some(Box::new(handler));
        self
    }

    /// SFTP 按钮是不是按下状态（这一栏展开着）。
    pub fn sftp_active(mut self, active: bool) -> Self {
        self.sftp_active = active;
        self
    }

    /// 命令块模式是否开启。
    pub fn block_mode(mut self, active: bool) -> Self {
        self.block_mode = active;
        self
    }

    /// 切换命令块模式。没接回调就不画。
    pub fn on_block_mode(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_block_mode = Some(Box::new(handler));
        self
    }

    /// 命令执行时间左槽是否开启。
    pub fn command_timestamps(mut self, active: bool) -> Self {
        self.command_timestamps = active;
        self
    }

    /// 切换命令执行时间显示。没接回调就不画。
    pub fn on_command_timestamps(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_command_timestamps = Some(Box::new(handler));
        self
    }

    /// 复制会话：照着同一条主机记录再开一扇标签页、重新拨一条连接。
    /// 需要拨号的会话（SSH / Telnet / 串口）会接这个回调；本机 shell 与 WSL
    /// 没有主机记录可照，不画它。
    pub fn on_duplicate(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_duplicate = Some(Box::new(handler));
        self
    }

    /// 重连这条会话。需要拨号的会话（SSH / Telnet / 串口）会接这个回调；
    /// 本机 shell 与 WSL 没有远端可重拨，不画它。
    pub fn on_reconnect(
        mut self,
        reconnecting: bool,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.reconnecting = reconnecting;
        self.on_reconnect = Some(Box::new(handler));
        self
    }

    /// 这个终端现在用的是哪一套配色（方案 id，空串是"跟随全局"）。
    pub fn scheme(mut self, scheme: impl Into<SharedString>) -> Self {
        self.scheme = scheme.into();
        self
    }

    /// 换这台会话的配色。没接这个回调就不画那一颗 —— 和右边其余几颗同一条
    /// 规矩：本机 shell 没有主机记录，换出来的配色无处可存。
    pub fn on_scheme(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_scheme = Some(Box::new(handler));
        self
    }

    /// 配色那一颗。
    ///
    /// 它不是一颗画着图标的按钮，**它就是那块颜色本身**：该方案的底色打底、
    /// 前景色写着 `Aa`，和设置页那一行的触发器、以及选择器里那片预览同一个
    /// 样子。图标说明不了"现在用的是哪一套"，一块样本可以 —— 十二个终端并排
    /// 摆着的时候，哪一块是 Dracula 一眼就认得出。
    ///
    /// 没接 [`Self::on_scheme`] 时不画（点不动的控件比没有更让人困惑）。
    fn render_scheme(&mut self, cx: &App) -> Option<AnyElement> {
        let handler = self.on_scheme.take()?;
        let background = ansi::background_for_host(&self.scheme, cx);
        let foreground = ansi::AnsiPalette::for_host(&self.scheme, cx).foreground();
        // 空串是"跟随全局"：这一档没有自己的名字，写它跟的是哪一档。
        // 文案借主机表单那一份（"跟随全局"）—— 全局设置页那一份叫"跟随界面
        // 主题"，那是**站在全局设置页**说的，从这个终端的角度看是另一件事。
        let name = match scheme::find(&self.scheme) {
            Some(scheme) => SharedString::from(scheme.name),
            None => SharedString::from(t!("host_form.terminal_scheme_follow")),
        };
        let tooltip = SharedString::from(t!("session_info.scheme_tooltip", name => name));

        Some(
            div()
                .id("session-info-scheme")
                .debug_selector(|| SCHEME_PROBE.to_owned())
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .size(SWATCH_SIZE)
                .rounded_sm()
                .border_1()
                .border_color(cx.theme().border)
                .bg(background)
                .hover(|this| this.border_color(cx.theme().ring))
                .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                .on_click(handler)
                .child(div().text_size(px(8.)).text_color(foreground).child("Aa"))
                .into_any_element(),
        )
    }

    /// 分屏那一组：单屏 / 上下 / 左右，三选一。
    ///
    /// 做成三颗并排的按钮而不是一颗循环切换的，也不是一个下拉：
    /// 现在是哪一档，看一眼就知道；想去哪一档，一下就到。循环切换要按两次才
    /// 走得到第三档，下拉则是"点开才知道自己在哪儿"。三颗挨得比条上别的按钮更近，
    /// 读起来就是一个单选组，不必再垫一层凹槽底 —— 这条上其余按钮都是透明的，
    /// 多出来的那块底会让分屏组看着像另一个控件。
    ///
    /// 选中那一档的点亮方式和右边几颗一致：同色淡底加一圈同色描边。
    ///
    /// 没接 [`Self::on_split`] 时整组不画 —— 点不动的控件比没有更让人困惑。
    fn render_split_group(&self, cx: &App) -> AnyElement {
        let tone = palette::sky();
        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_px()
            .debug_selector(|| SPLIT_GROUP_PROBE.to_owned())
            .when_some(self.on_split.clone(), |bar, handler| {
                bar.children(SplitLayout::ALL.map(|layout| {
                    let active = layout == self.split;
                    let handler = handler.clone();
                    let mut btn = Button::new(layout.button_id())
                        .xsmall()
                        .icon(Icon::new(layout.icon()).with_size(ICON_SIZE).text_color(
                            match active {
                                true => tone,
                                false => palette::idle(cx),
                            },
                        ))
                        .tooltip(layout.tooltip())
                        .accessibility_id(layout.tooltip())
                        .on_click(move |_, window, cx| handler(&layout, window, cx));
                    btn = if active {
                        btn.custom(
                            ButtonCustomVariant::new(cx)
                                .color(tone.opacity(0.15))
                                .foreground(tone)
                                .hover(tone.opacity(0.22))
                                .active(tone.opacity(0.28)),
                        )
                        .border_1()
                        .border_color(tone.opacity(0.4))
                    } else {
                        btn.ghost()
                    };
                    btn
                }))
            })
            .into_any_element()
    }

    /// 命令执行时间那一颗。开启时以青碧色浅底与描边点亮，与命令块 / SFTP 同一套反馈。
    fn render_command_timestamps(&mut self, cx: &App) -> Option<AnyElement> {
        let handler = self.on_command_timestamps.take()?;
        let tone = palette::teal();
        let mut btn = Button::new("session-info-timestamps")
            .xsmall()
            .icon(
                Icon::new(AppIcon::Clock)
                    .with_size(ICON_SIZE)
                    .text_color(if self.command_timestamps {
                        tone
                    } else {
                        palette::idle(cx)
                    }),
            )
            .label(t!("session_info.timestamps"))
            .tooltip(if self.command_timestamps {
                t!("session_info.timestamps_hide")
            } else {
                t!("session_info.timestamps_show")
            })
            .debug_selector(|| TIMESTAMPS_PROBE.to_owned())
            .on_click(handler);
        btn = if self.command_timestamps {
            btn.custom(
                ButtonCustomVariant::new(cx)
                    .color(tone.opacity(0.15))
                    .foreground(tone)
                    .hover(tone.opacity(0.22))
                    .active(tone.opacity(0.28)),
            )
            .border_1()
            .border_color(tone.opacity(0.4))
        } else {
            btn.ghost()
        };
        Some(btn.into_any_element())
    }

    /// 命令块模式那一颗。开启时以天蓝色浅底与描边点亮，与分屏 / SFTP 按钮同一套反馈。
    fn render_block_mode(&mut self, cx: &App) -> Option<AnyElement> {
        let handler = self.on_block_mode.take()?;
        let tone = palette::sky();
        let mut btn = Button::new("session-info-block-mode")
            .xsmall()
            .icon(
                Icon::new(IconName::SquareTerminal)
                    .with_size(ICON_SIZE)
                    .text_color(if self.block_mode {
                        tone
                    } else {
                        palette::idle(cx)
                    }),
            )
            .label(t!("session_info.blocks"))
            .tooltip(if self.block_mode {
                t!("session_info.blocks_hide")
            } else {
                t!("session_info.blocks_show")
            })
            .debug_selector(|| BLOCK_MODE_PROBE.to_owned())
            .on_click(handler);
        btn = if self.block_mode {
            btn.custom(
                ButtonCustomVariant::new(cx)
                    .color(tone.opacity(0.15))
                    .foreground(tone)
                    .hover(tone.opacity(0.22))
                    .active(tone.opacity(0.28)),
            )
            .border_1()
            .border_color(tone.opacity(0.4))
        } else {
            btn.ghost()
        };
        Some(btn.into_any_element())
    }

    /// SFTP 那一颗。没接 [`Self::on_sftp`] 时不画 —— 本机 shell 没有远端目录，
    /// 画一颗点了没反应的按钮不如没有。
    fn render_sftp(&mut self, cx: &App) -> Option<AnyElement> {
        let handler = self.on_sftp.take()?;
        // 展开时整颗按钮点亮：这一栏就贴在下面，亮着的是"下面那栏开着"
        // 这件事，不是"这里有个按钮"。
        let tone = palette::teal();
        let mut btn = Button::new("session-info-sftp")
            .xsmall()
            .icon(
                Icon::new(AppIcon::FolderSync)
                    .with_size(ICON_SIZE)
                    .text_color(if self.sftp_active {
                        tone
                    } else {
                        palette::idle(cx)
                    }),
            )
            .label(t!("session_info.sftp"))
            .tooltip(if self.sftp_active {
                t!("session_info.sftp_hide")
            } else {
                t!("session_info.sftp_show")
            })
            .debug_selector(|| SFTP_PROBE.to_owned())
            .on_click(handler);
        btn = if self.sftp_active {
            btn.custom(
                ButtonCustomVariant::new(cx)
                    .color(tone.opacity(0.15))
                    .foreground(tone)
                    .hover(tone.opacity(0.22))
                    .active(tone.opacity(0.28)),
            )
            .border_1()
            .border_color(tone.opacity(0.4))
        } else {
            btn.ghost()
        };
        Some(btn.into_any_element())
    }

    /// 独立 SSH 会话的「加入会话组」下拉按钮。
    fn render_group_menu(&mut self, _cx: &App) -> Option<AnyElement> {
        let builder = self.group_menu.take()?;
        let label = t!("session_group.join_group");
        Some(
            Button::new("session-info-join-group")
                .ghost()
                .xsmall()
                .icon(
                    Icon::new(AppIcon::Layers)
                        .with_size(ICON_SIZE)
                        .text_color(palette::teal()),
                )
                .label(label.clone())
                .tooltip(t!("session_group.join_group_tooltip"))
                .accessibility_id(label)
                .dropdown_menu_with_anchor(Anchor::TopRight, builder)
                .into_any_element(),
        )
    }

    /// 复制会话那一颗：两份叠着的方框加一个加号，摆在重连左边。
    ///
    /// 它和右端"复制全部输出"那颗不是一个动作：这一颗新开一份会话，
    /// 那一颗搬走屏幕上的文本，所以图标用的是 `copy-plus`，不是 `Copy`。
    fn render_duplicate(&mut self, cx: &App) -> Option<AnyElement> {
        let handler = self.on_duplicate.take()?;
        let label = t!("session_info.duplicate");
        Some(
            Button::new("session-info-duplicate")
                .ghost()
                .xsmall()
                .icon(
                    Icon::new(AppIcon::CopyPlus)
                        .with_size(ICON_SIZE)
                        .text_color(palette::idle(cx)),
                )
                .label(label.clone())
                .tooltip(t!("session_info.duplicate_tooltip"))
                .accessibility_id(label)
                .debug_selector(|| DUPLICATE_PROBE.to_owned())
                .on_click(handler)
                .into_any_element(),
        )
    }

    /// 重连那一颗：刷新图标告诉用户"这条连接重拨一次"，而不是只刷新某个列表。
    fn render_reconnect(&mut self, cx: &App) -> Option<AnyElement> {
        let handler = self.on_reconnect.take()?;
        let label = t!("session_info.reconnect");
        Some(
            Button::new("session-info-reconnect")
                .ghost()
                .xsmall()
                .icon(
                    Icon::new(IconName::RefreshCw)
                        .with_size(ICON_SIZE)
                        .text_color(palette::idle(cx)),
                )
                .label(label.clone())
                .loading(self.reconnecting)
                .tooltip(t!("session_info.reconnect_tooltip"))
                .accessibility_id(label)
                .debug_selector(|| RECONNECT_PROBE.to_owned())
                .on_click(handler)
                .into_any_element(),
        )
    }
}

impl RenderOnce for SessionInfoBar {
    fn render(mut self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        // 先把右半边那几组画出来：下面那条链会一段段把 `self` 拆开搬进元素里，
        // 到右半边的时候就借不到 `&self` 了。
        let group_menu = self.render_group_menu(cx);
        let command_timestamps = self.render_command_timestamps(cx);
        let block_mode = self.render_block_mode(cx);
        let split_group = self.render_split_group(cx);
        let sftp = self.render_sftp(cx);
        let duplicate = self.render_duplicate(cx);
        let reconnect = self.render_reconnect(cx);
        let scheme = self.render_scheme(cx);
        let directory_for_copy = self.directory.clone();
        let directory_is_known = directory_for_copy.as_ref() != "—";

        h_flex()
            .flex_shrink_0()
            .h(HEIGHT)
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2()
            // Chrome 那一档底色，加一道下边线把它和终端网格断开：
            // 终端里什么颜色都可能出现，没有这道线的话两块底会糊在一起。
            .bg(palette::recessed(cx))
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(palette::idle(cx))
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(div().flex_shrink_0().size(DOT_SIZE).rounded_full().bg(
                        match self.connected {
                            true => palette::green(),
                            false => palette::idle(cx),
                        },
                    ))
                    .child({
                        div()
                            .id("session-info-address")
                            .flex_shrink_0()
                            .cursor(CursorStyle::PointingHand)
                            .font_family(cx.theme().mono_font_family.clone())
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .tooltip(move |window, cx| {
                                Tooltip::new(SharedString::from(t!(
                                    "session_info.copy_address_tooltip"
                                )))
                                .build(window, cx)
                            })
                            .on_click(move |_, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    self.host.to_string(),
                                ));
                                window.push_notification(t!("session_info.address_copied"), cx);
                            })
                            .child(self.address)
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(cx.theme().border)
                            .child("|"),
                    )
                    .child(
                        // 目录是这里唯一会变长的东西，所以让它吃掉截断。
                        div()
                            .id("session-info-directory")
                            .debug_selector(|| DIRECTORY_PROBE.to_owned())
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_color(palette::sky())
                            .when(directory_is_known, |this| {
                                let directory = directory_for_copy.clone();
                                this.cursor(CursorStyle::PointingHand)
                                    .hover(|style| style.text_color(cx.theme().foreground))
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(SharedString::from(t!(
                                            "session_info.copy_directory_tooltip"
                                        )))
                                        .build(window, cx)
                                    })
                                    .on_click(move |_, window, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            directory.to_string(),
                                        ));
                                        window.push_notification(
                                            t!("session_info.directory_copied"),
                                            cx,
                                        );
                                    })
                            })
                            .child(self.directory),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .children(group_menu)
                    .children(command_timestamps)
                    .children(block_mode)
                    .child(split_group)
                    .children(sftp)
                    .children(duplicate)
                    .children(reconnect)
                    .children(scheme)
                    .child(
                        Button::new("session-info-copy")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Copy).with_size(ICON_SIZE))
                            .tooltip(t!("session_info.copy_all"))
                            .accessibility_id(t!("session_info.copy_all"))
                            .when_some(self.on_copy, |this, handler| this.on_click(handler)),
                    )
                    .child(
                        Button::new("session-info-clear")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(AppIcon::Trash).with_size(ICON_SIZE))
                            .tooltip(t!("session_info.clear"))
                            .accessibility_id(t!("session_info.clear"))
                            .when_some(self.on_clear, |this, handler| this.on_click(handler)),
                    ),
            )
    }
}
