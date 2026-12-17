//! 主机列表里代表一台主机的平铺行（v2 极简对齐版）。
//!
//! 定高 46px，去边框、去离线灰点、去右侧常驻占位，让 300px 侧边栏里
//! 名字与地址对齐在同一条主轴上，地址独享第二行全宽：
//!
//! 1. 左端一枚 26×26 无边框柔底圆角块，内嵌 14px 协议矢量图标（10 种协议
//!    各有一枚清晰轮廓，告别 8px 压缩字母方框）。仅在**有活动会话**时，
//!    图标底色微微提亮并在右下角亮起带底色镂空环的绿色角标（与终端标签页
//!    同色呼应）—— 离线主机零噪点，也不把名字推偏。
//! 2. 右侧两行严格共享同一左对齐轴线：
//!    - 第一行：主机名（占满左侧）＋ 静默右缘标签（SSH 显示发行版简称，
//!      其余协议显示等宽协议微标；无平台则不占空间）。
//!    - 第二行：等宽地址独占全宽，不再被右侧系统标识或 48px 空洞腰斩。
//! 3. 悬停时第一行右缘标签隐去，行右缘垂直居中浮出「▶ 连接 ＋ ⋮」两枚按钮，
//!    与左端 26×26 图标呈水平中轴对称；浮层使用与行底色实色混合后的不透明底，
//!    无半透明叠加色差，且每枚按钮各自保留清晰的悬停反馈。
//!
//! 操作菜单有两个入口，内容是同一份 [`HostMenu::items_for`]：右端的 ⋮ 按钮，
//! 以及在行上右键。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, IconNamed, Sizable as _, StyledExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    menu::ContextMenuExt as _,
    v_flex,
};
use gpui_kit::{
    App, ClickEvent, ElementId, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, RenderOnce, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _, px, transparent_black,
};
use rust_i18n::t;

use crate::{
    host::{Host, HostKind, HostStatus},
    ui::{
        menus::{HostAction, HostActionHandler, HostMenu},
        theme::{AppIcon, palette},
    },
};

/// 行高。定死高度供虚拟列表算滚动，也保证一列主机扫读节奏整齐。
pub const HOST_CARD_HEIGHT: Pixels = px(46.);

/// 行左右留白：左略宽于右，与分组头下沿构成柔和层级缩进。
const PADDING_LEFT: Pixels = px(10.);
const PADDING_RIGHT: Pixels = px(8.);

/// 左侧图标块与正文列之间的间距。
const SECTION_GAP: Pixels = px(10.);

/// 左侧协议图标块的边长与内嵌矢量图标尺寸。
const TILE_SIZE: Pixels = px(26.);
const TILE_ICON_SIZE: Pixels = px(14.);

/// 活动会话角标点的直径（含 1.5px 镂空环，锚在图标块右下角）。
const LIVE_BADGE_SIZE: Pixels = px(8.);
const LIVE_BADGE_OFFSET: Pixels = px(-2.);

/// 名字行高度与两行间距。
const NAME_HEIGHT: Pixels = px(18.);
const ROW_GAP: Pixels = px(2.);

/// 地址行字号与行高。
const ADDR_TEXT_SIZE: Pixels = px(11.);
const ADDR_LINE_HEIGHT: Pixels = px(15.);

/// 可达性指示点直径。
const LATENCY_DOT: Pixels = px(5.);

/// 选中时左缘那条品牌蓝竖条的宽度与上下留白。
const SELECTION_BAR: Pixels = px(2.);
const SELECTION_INSET: Pixels = px(10.);

/// 延迟超过这个数不再算“快”。
const SLOW_LATENCY_MS: u32 = 200;

/// 这一行悬停区域的名字：用于联动第一行右缘标签隐去、操作浮层显形与角标镂空环色。
const HOVER_GROUP: &str = "host-card";

/// 第一行右缘静默展示的补充信息。
///
/// SSH 是默认连接类型，右缘给更有区分度的发行版简称（没填平台就不画，让长名字
/// 拿满整行）；其余协议在右缘给一枚安静的协议微标，扫一眼就能从大群 SSH 中认出。
#[derive(Clone, Debug, PartialEq, Eq)]
enum RightMeta {
    Platform(SharedString),
    Protocol(SharedString),
}

fn right_meta(host: &Host) -> Option<RightMeta> {
    if host.kind == HostKind::Ssh {
        let tag = host.platform_tag();
        (!tag.is_empty()).then_some(RightMeta::Platform(tag))
    } else {
        Some(RightMeta::Protocol(host.kind.label()))
    }
}

/// 每种协议对应的左侧矢量图标（同时给渲染与单测共用，单一事实来源）。
#[derive(Clone)]
pub(crate) enum ProtocolIcon {
    App(AppIcon),
    BuiltIn(IconName),
}

impl IconNamed for ProtocolIcon {
    fn path(self) -> SharedString {
        match self {
            Self::App(icon) => icon.path(),
            Self::BuiltIn(icon) => icon.path(),
        }
    }
}

pub(crate) fn protocol_icon(kind: HostKind) -> ProtocolIcon {
    match kind {
        HostKind::Ssh => ProtocolIcon::App(AppIcon::Terminal),
        HostKind::Sftp => ProtocolIcon::App(AppIcon::FolderSync),
        HostKind::Ftp => ProtocolIcon::BuiltIn(IconName::Folder),
        HostKind::S3 => ProtocolIcon::App(AppIcon::Database),
        HostKind::Webdav => ProtocolIcon::BuiltIn(IconName::Globe),
        HostKind::Vnc => ProtocolIcon::App(AppIcon::TvMinimal),
        HostKind::Rdp => ProtocolIcon::App(AppIcon::Monitor),
        HostKind::Telnet => ProtocolIcon::App(AppIcon::Plug),
        HostKind::Serial => ProtocolIcon::App(AppIcon::Cable),
        HostKind::EasyTier => ProtocolIcon::BuiltIn(IconName::Network),
    }
}

/// 侧边栏悬停/选中时的实色底：把半透明强调色预混合到 `sidebar` 上，
/// 悬停操作浮层与角标镂空环才能与行底无缝齐色，不会把半透明色叠厚一层。
fn row_hover_bg(cx: &App) -> Hsla {
    cx.theme()
        .sidebar
        .blend(cx.theme().sidebar_accent.opacity(0.45))
}

fn row_selected_bg(cx: &App) -> Hsla {
    cx.theme()
        .sidebar
        .blend(cx.theme().sidebar_accent.opacity(0.68))
}

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// 列表里的一台主机。
#[derive(IntoElement)]
pub struct HostCard {
    id: ElementId,
    host: Host,
    status: HostStatus,
    selected: bool,
    dragging: bool,
    on_click: Option<ClickHandler>,
    on_action: Option<HostActionHandler>,
}

impl HostCard {
    pub fn new(id: impl Into<ElementId>, host: Host, status: HostStatus) -> Self {
        Self {
            id: id.into(),
            host,
            status,
            selected: false,
            dragging: false,
            on_click: None,
            on_action: None,
        }
    }

    /// 这台主机是不是当前正在看的那台。
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// 这张卡片正在被拖着走：原位压成半透明。
    pub fn dragging(mut self, dragging: bool) -> Self {
        self.dragging = dragging;
        self
    }

    /// 点击行。单击与双击的区别由宿主从 [`ClickEvent::click_count`] 里读。
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    /// 悬停连接钮、⋮ 下拉或右键菜单触发的动作，统一往外报。
    pub fn on_action(
        mut self,
        handler: impl Fn(&HostAction, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_action = Some(Rc::new(handler));
        self
    }

    /// 左端 26×26 无边框协议矢量图标块；有活动会话时底色微亮并在右下角亮绿色角标。
    fn render_tile(&self, hover_bg: Hsla, selected_bg: Hsla, cx: &App) -> impl IntoElement {
        let connected = self.status.connected;
        let tile_bg = if connected {
            palette::green().opacity(0.12)
        } else {
            palette::surface(cx)
        };
        let icon_color = if connected {
            cx.theme().sidebar_foreground
        } else {
            palette::idle(cx)
        };
        let cutout_bg = if self.selected {
            selected_bg
        } else {
            cx.theme().sidebar
        };

        div()
            .relative()
            .flex_shrink_0()
            .size(TILE_SIZE)
            .rounded(px(6.))
            .bg(tile_bg)
            .flex()
            .items_center()
            .justify_center()
            .child(
                Icon::new(protocol_icon(self.host.kind))
                    .with_size(TILE_ICON_SIZE)
                    .text_color(icon_color),
            )
            .when(connected, |this| {
                this.child(
                    div()
                        .absolute()
                        .right(LIVE_BADGE_OFFSET)
                        .bottom(LIVE_BADGE_OFFSET)
                        .size(LIVE_BADGE_SIZE)
                        .rounded_full()
                        .bg(palette::green())
                        .border(px(1.5))
                        .border_color(cutout_bg)
                        .when(!self.selected && !self.dragging, |dot| {
                            dot.group_hover(HOVER_GROUP, |style| style.border_color(hover_bg))
                        }),
                )
            })
    }

    /// 正文两行：名字与地址严格共享同一左对齐轴线；
    /// 右缘补充信息仅停在第一行末尾，第二行地址独享整行全宽。
    fn render_body(&self, cx: &App) -> impl IntoElement {
        let meta = right_meta(&self.host);

        v_flex()
            .flex_1()
            .min_w_0()
            .gap(ROW_GAP)
            .child(
                h_flex()
                    .h(NAME_HEIGHT)
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            // medium 而不是 semibold：Windows 雅黑无 600 字重，
                            // semibold 会落到 700 显得偏粗。
                            .font_medium()
                            .text_color(cx.theme().sidebar_foreground)
                            .child(self.host.name.clone()),
                    )
                    .children(self.render_latency(cx))
                    .when_some(meta, |this, meta| {
                        this.child(self.render_right_meta(meta, cx))
                    }),
            )
            .child(
                div()
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(ADDR_TEXT_SIZE)
                    .line_height(ADDR_LINE_HEIGHT)
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(self.host.address())),
            )
    }

    /// 第一行末尾的静默标签，悬停时隐去让位给快速操作按钮。
    fn render_right_meta(&self, meta: RightMeta, cx: &App) -> impl IntoElement {
        match meta {
            RightMeta::Platform(platform) => div()
                .flex_shrink_0()
                .text_size(px(11.))
                .text_color(palette::idle(cx).opacity(0.75))
                .group_hover(HOVER_GROUP, |style| style.invisible())
                .child(platform),
            RightMeta::Protocol(protocol) => div()
                .flex_shrink_0()
                .h(px(16.))
                .px(px(5.))
                .rounded(px(4.))
                .bg(palette::surface(cx))
                .flex()
                .items_center()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(10.))
                .text_color(palette::idle(cx))
                .group_hover(HOVER_GROUP, |style| style.invisible())
                .child(protocol),
        }
    }

    /// 可达性读数：仅在有探测结果时显示在第一行右缘，悬停时随右缘标签一并隐去。
    fn render_latency(&self, cx: &App) -> Option<impl IntoElement> {
        let latency_ms = self.status.latency_ms?;
        let tone = if latency_ms <= SLOW_LATENCY_MS {
            palette::green()
        } else {
            cx.theme().warning
        };

        Some(
            h_flex()
                .flex_shrink_0()
                .gap_1()
                .items_center()
                .group_hover(HOVER_GROUP, |style| style.invisible())
                .child(
                    div()
                        .flex_shrink_0()
                        .size(LATENCY_DOT)
                        .rounded_full()
                        .bg(tone),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(tone)
                        .child(SharedString::from(format!("{latency_ms}ms"))),
                ),
        )
    }

    /// 悬停时在行右缘垂直居中浮出的「▶ 连接 ＋ ⋮」操作层。
    /// 使用实色混合底遮挡长地址尾部，与左端 26px 图标呈水平中轴对称。
    fn render_actions(
        &self,
        action_bg: Hsla,
        quick_connected: Entity<bool>,
        cx: &App,
    ) -> impl IntoElement {
        let connect_action = self.on_action.clone();
        let menu_action = self.on_action.clone();
        let connect_probe_id = self.host.id.clone();
        let play_variant = ButtonCustomVariant::new(cx)
            .color(transparent_black())
            .foreground(palette::green())
            .hover(palette::green().opacity(0.14))
            .active(palette::green().opacity(0.22));

        h_flex()
            .absolute()
            .right(px(6.))
            .top_0()
            .bottom_0()
            .pl(px(10.))
            .items_center()
            .gap(px(2.))
            .bg(action_bg)
            .invisible()
            .when(!self.dragging, |this| {
                this.group_hover(HOVER_GROUP, |style| style.visible())
            })
            .child(
                Button::new(SharedString::from(format!(
                    "host-card-connect:{}",
                    self.host.id
                )))
                .custom(play_variant)
                .xsmall()
                .icon(Icon::new(IconName::Play).text_color(palette::green()))
                .tooltip(t!("host_card.connect"))
                .accessibility_id(t!("host_card.connect"))
                .debug_selector(move || format!("host-card-connect:{connect_probe_id}"))
                .when_some(connect_action, |this, on_action| {
                    this.on_click(move |event, window, cx| {
                        // 这一击只连接，不冒泡成行上的选中 / 双击打开；
                        // 若用户在双击主机时落在这个按钮上，同一组连击内不重复触发连接。
                        cx.stop_propagation();
                        let trigger = quick_connected.update(cx, |connected_in_streak, _| {
                            decide_quick_connect(event.click_count(), connected_in_streak)
                        });
                        if trigger {
                            on_action(&HostAction::OpenTerminal, window, cx);
                        }
                    })
                }),
            )
            .child(
                // 菜单的开合状态按元素 id 存在窗口上，取主机 id 防筛选/展开后串位。
                HostMenu::new(SharedString::from(format!(
                    "host-card-menu:{}",
                    self.host.id
                )))
                .when(self.host.kind == HostKind::Ssh, |menu| {
                    menu.persistent_host(self.host.clone())
                })
                .transparent()
                .when_some(menu_action, |this, on_action| {
                    this.on_action(move |action, window, cx| on_action(action, window, cx))
                }),
            )
    }
}

/// 同一连击序列内快捷连接按钮的去重判定：
/// 首次点击按钮立即连接并记住标记，后续连击（`click_count >= 2`）不再重复连接；
/// 若首击落在卡片空白处（未连接）而次击落到按钮，则允许补开一次连接。
fn decide_quick_connect(click_count: usize, connected_in_streak: &mut bool) -> bool {
    if click_count <= 1 {
        *connected_in_streak = click_count == 1;
        true
    } else if *connected_in_streak {
        false
    } else {
        *connected_in_streak = true;
        true
    }
}

/// 同一连击序列内整行点击的去重判定：
/// 若首击已通过 ▶ 按钮完成连接，次击即便滑出按钮落在卡片行上也不再按双击打开。
fn decide_row_click(click_count: usize, connected_in_streak: &mut bool) -> bool {
    if click_count <= 1 {
        *connected_in_streak = false;
        true
    } else {
        !*connected_in_streak
    }
}

impl RenderOnce for HostCard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let on_click = self.on_click.clone();
        let on_action = self.on_action.clone();
        let hover_bg = row_hover_bg(cx);
        let selected_bg = row_selected_bg(cx);
        let action_bg = if self.selected { selected_bg } else { hover_bg };
        let quick_connected = window.use_keyed_state(
            (ElementId::from(self.host.id.clone()), "quick-connect"),
            cx,
            |_, _| false,
        );
        let quick_connected_row = quick_connected.clone();
        let card_probe_id = self.host.id.clone();
        let session_host = (self.host.kind == HostKind::Ssh).then(|| self.host.clone());

        h_flex()
            .id(self.id.clone())
            .debug_selector(move || format!("host-card:{card_probe_id}"))
            .group(HOVER_GROUP)
            .relative()
            .w_full()
            .h(HOST_CARD_HEIGHT)
            .pl(PADDING_LEFT)
            .pr(PADDING_RIGHT)
            .gap(SECTION_GAP)
            .items_center()
            .rounded(px(7.))
            .when(self.selected, |this| this.bg(selected_bg))
            .when(!self.selected && !self.dragging, |this| {
                this.hover(move |this| this.bg(hover_bg))
            })
            .when(self.selected, |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(SELECTION_INSET)
                        .bottom(SELECTION_INSET)
                        .w(SELECTION_BAR)
                        .rounded_full()
                        .bg(palette::blue()),
                )
            })
            .when(self.dragging, |this| this.opacity(0.45))
            .child(self.render_tile(hover_bg, selected_bg, cx))
            .child(self.render_body(cx))
            .child(self.render_actions(action_bg, quick_connected, cx))
            .when_some(on_click, |this, on_click| {
                this.on_click(move |event, window, cx| {
                    let forward = quick_connected_row.update(cx, |connected_in_streak, _| {
                        decide_row_click(event.click_count(), connected_in_streak)
                    });
                    if forward {
                        on_click(event, window, cx);
                    }
                })
            })
            // 右键菜单挂在整行链尾，与悬停浮层里的 ⋮ 共用同一份菜单项。
            .context_menu(HostMenu::items_for(on_action, session_host))
    }
}

#[cfg(test)]
#[path = "../../tests/ui/cards/host_card.rs"]
mod tests;
