//! SSH 会话组顶栏：贴在分组终端网格上沿，说明「这是哪一组、谁在焦点、是否正在广播」。
//!
//! 高度 30px，与单会话的 [`super::SessionInfoBar`]（26px）同属面板 chrome。
//! 广播关闭时呈现安静的中性顶栏；勾选「命令广播」后，整条下边线与广播主控件
//! 同步亮起琥珀语义色（[`palette::amber`]），余光一眼即可分辨当前处于同步输入态。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    tooltip::Tooltip,
};
use gpui_kit::{
    AnyElement, App, ClickEvent, CursorStyle, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, RenderOnce, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _, px, relative,
};
use rust_i18n::t;

use crate::ui::theme::{AppIcon, palette};

/// 顶栏高度。比单会话信息栏高 4px，给广播复选胶囊留足上下呼吸余量。
pub const HEIGHT: Pixels = px(30.);

const ICON_SIZE: Pixels = px(12.);

/// 会话组内的终端排布方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum GroupLayoutMode {
    /// 按成员数自动择优排布（2→左右，3→1+2，4→四宫格，5~6→3×2，7~9→3×3）。
    #[default]
    Auto,
    /// 全部成员左右并排。
    Columns,
    /// 全部成员上下叠放。
    Rows,
}

impl GroupLayoutMode {
    pub const ALL: [Self; 3] = [Self::Auto, Self::Columns, Self::Rows];

    pub fn icon(self) -> AppIcon {
        match self {
            Self::Auto => AppIcon::Grid2x2,
            Self::Columns => AppIcon::Columns2,
            Self::Rows => AppIcon::Rows2,
        }
    }

    pub fn tooltip(self) -> SharedString {
        match self {
            Self::Auto => t!("session_group.layout_auto"),
            Self::Columns => t!("session_group.layout_columns"),
            Self::Rows => t!("session_group.layout_rows"),
        }
        .into()
    }

    pub fn button_id(self) -> &'static str {
        match self {
            Self::Auto => "session-group-layout-auto",
            Self::Columns => "session-group-layout-columns",
            Self::Rows => "session-group-layout-rows",
        }
    }
}

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type LayoutHandler = Rc<dyn Fn(&GroupLayoutMode, &mut Window, &mut App)>;

enum GroupToggle {
    Distribution,
    Broadcast,
}

/// 会话组顶栏（无状态，每帧由 [`crate::ui::panels::SessionGroupPanel`] 装配）。
#[derive(IntoElement)]
pub struct SessionGroupBar {
    group_name: SharedString,
    online_count: usize,
    total_count: usize,
    focused_host: Option<SharedString>,
    focused_cwd: Option<SharedString>,
    distribution: bool,
    broadcast: bool,
    broadcast_active: usize,
    layout: GroupLayoutMode,
    sftp_active: bool,
    on_toggle_distribution: Option<ClickHandler>,
    on_toggle_broadcast: Option<ClickHandler>,
    on_layout: Option<LayoutHandler>,
    on_sftp: Option<ClickHandler>,
    scope_popover: Option<AnyElement>,
    add_popover: Option<AnyElement>,
    menu: Option<AnyElement>,
}

impl SessionGroupBar {
    pub fn new(
        group_name: impl Into<SharedString>,
        online_count: usize,
        total_count: usize,
    ) -> Self {
        Self {
            group_name: group_name.into(),
            online_count,
            total_count,
            focused_host: None,
            focused_cwd: None,
            distribution: false,
            broadcast: false,
            broadcast_active: 0,
            layout: GroupLayoutMode::Auto,
            sftp_active: false,
            on_toggle_distribution: None,
            on_toggle_broadcast: None,
            on_layout: None,
            on_sftp: None,
            scope_popover: None,
            add_popover: None,
            menu: None,
        }
    }

    pub fn focused(mut self, host: impl Into<SharedString>, cwd: impl Into<SharedString>) -> Self {
        self.focused_host = Some(host.into());
        self.focused_cwd = Some(cwd.into());
        self
    }

    pub fn distribution(
        mut self,
        enabled: bool,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.distribution = enabled;
        self.on_toggle_distribution = Some(Box::new(handler));
        self
    }

    pub fn broadcast(mut self, enabled: bool, active_targets: usize) -> Self {
        self.broadcast = enabled;
        self.broadcast_active = active_targets;
        self
    }

    pub fn on_toggle_broadcast(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_toggle_broadcast = Some(Box::new(handler));
        self
    }

    pub fn scope_popover(mut self, element: AnyElement) -> Self {
        self.scope_popover = Some(element);
        self
    }

    pub fn layout(mut self, layout: GroupLayoutMode) -> Self {
        self.layout = layout;
        self
    }

    pub fn on_layout(
        mut self,
        handler: impl Fn(&GroupLayoutMode, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_layout = Some(Rc::new(handler));
        self
    }

    pub fn add_popover(mut self, element: AnyElement) -> Self {
        self.add_popover = Some(element);
        self
    }

    pub fn sftp_active(mut self, active: bool) -> Self {
        self.sftp_active = active;
        self
    }

    pub fn on_sftp(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_sftp = Some(Box::new(handler));
        self
    }

    pub fn menu(mut self, element: AnyElement) -> Self {
        self.menu = Some(element);
        self
    }

    fn render_toggle(&mut self, kind: GroupToggle, cx: &App) -> AnyElement {
        let (on, tone, id, text_id, icon, label, tooltip, on_toggle, scope_popover) = match kind {
            GroupToggle::Distribution => (
                self.distribution,
                palette::teal(),
                "session-group-distribution-toggle",
                "session-group-distribution-text",
                AppIcon::Upload,
                t!("distribution.title"),
                t!("distribution.tooltip"),
                self.on_toggle_distribution.take(),
                None,
            ),
            GroupToggle::Broadcast => {
                let shortcut = if cfg!(target_os = "macos") {
                    "⌘⇧B"
                } else {
                    "Ctrl+Shift+B"
                };
                (
                    self.broadcast,
                    palette::amber(),
                    "session-group-broadcast-toggle",
                    "session-group-broadcast-text",
                    AppIcon::Radio,
                    if self.broadcast {
                        t!("session_group.broadcast_active")
                    } else {
                        t!("session_group.broadcast")
                    },
                    t!("session_group.broadcast_tooltip", shortcut => shortcut),
                    self.on_toggle_broadcast.take(),
                    self.scope_popover.take(),
                )
            }
        };
        let tooltip = SharedString::from(tooltip);
        let toggle_trigger = h_flex()
            .id(id)
            .debug_selector(move || id.to_string())
            .h(px(22.))
            .px_2()
            .gap_1p5()
            .items_center()
            .cursor(CursorStyle::PointingHand)
            .text_xs()
            .line_height(relative(1.))
            .font_medium()
            .text_color(if on { tone } else { cx.theme().foreground })
            .hover(move |style| {
                style.bg(if on {
                    tone.opacity(0.22)
                } else {
                    palette::surface_strong(cx)
                })
            })
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .when_some(on_toggle, |this, handler| this.on_click(handler))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(13.))
                    .rounded(px(3.))
                    .border_1()
                    .border_color(if on { tone } else { palette::idle(cx) })
                    .when(on, |box_div| {
                        box_div.bg(tone).child(
                            Icon::new(IconName::Check)
                                .with_size(px(9.))
                                .text_color(cx.theme().background),
                        )
                    }),
            )
            .child(Icon::new(icon).with_size(ICON_SIZE).text_color(if on {
                tone
            } else {
                palette::idle(cx)
            }))
            .child(
                div()
                    .debug_selector(move || text_id.to_string())
                    .child(SharedString::from(label)),
            );

        h_flex()
            .flex_shrink_0()
            .items_center()
            .rounded(px(6.))
            .overflow_hidden()
            .border_1()
            .border_color(if on {
                tone.opacity(0.68)
            } else {
                cx.theme().border
            })
            .bg(if on {
                tone.opacity(0.14)
            } else {
                palette::surface(cx)
            })
            .child(toggle_trigger)
            .when_some(scope_popover, |this, pop| {
                this.child(
                    h_flex()
                        .h(px(22.))
                        .items_center()
                        .justify_center()
                        .border_l_1()
                        .border_color(if on {
                            tone.opacity(0.32)
                        } else {
                            cx.theme().border
                        })
                        .child(pop),
                )
            })
            .into_any_element()
    }

    fn render_layout_group(&self, cx: &App) -> AnyElement {
        let tone = palette::sky();
        h_flex()
            .flex_shrink_0()
            .items_center()
            .gap_px()
            .when_some(self.on_layout.clone(), |bar, handler| {
                bar.children(GroupLayoutMode::ALL.map(|mode| {
                    let active = mode == self.layout;
                    let handler = handler.clone();
                    let mut btn = Button::new(mode.button_id())
                        .xsmall()
                        .icon(
                            Icon::new(mode.icon())
                                .with_size(ICON_SIZE)
                                .text_color(if active { tone } else { palette::idle(cx) }),
                        )
                        .tooltip(mode.tooltip())
                        .accessibility_id(mode.tooltip())
                        .on_click(move |_, window, cx| handler(&mode, window, cx));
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

    fn render_sftp(&mut self, cx: &App) -> Option<AnyElement> {
        let handler = self.on_sftp.take()?;
        let tone = palette::teal();
        let mut btn = Button::new("session-group-sftp")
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
}

impl RenderOnce for SessionGroupBar {
    fn render(mut self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let distribution_ctrl = self.render_toggle(GroupToggle::Distribution, cx);
        let broadcast_ctrl = self.render_toggle(GroupToggle::Broadcast, cx);
        let layout_group = self.render_layout_group(cx);
        let sftp = self.render_sftp(cx);
        let add_popover = self.add_popover.take();
        let menu = self.menu.take();

        let all_online = self.online_count == self.total_count && self.total_count > 0;
        let online_tone = if all_online {
            palette::green()
        } else {
            palette::amber()
        };
        let online_text: SharedString = t!(
            "session_group.online_count",
            online => self.online_count,
            total => self.total_count
        )
        .into();

        let amber = palette::amber();
        let bg = if self.broadcast {
            palette::recessed(cx).blend(amber.opacity(0.08))
        } else {
            palette::recessed(cx)
        };
        let border_bottom = if self.broadcast {
            amber.opacity(0.45)
        } else {
            cx.theme().border
        };

        h_flex()
            .id("session-group-bar")
            .flex_shrink_0()
            .h(HEIGHT)
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2()
            .bg(bg)
            .border_b_1()
            .border_color(border_bottom)
            .text_xs()
            .text_color(palette::idle(cx))
            // 左段：组图标 + 组名 + 在线数胶囊 + 当前焦点面包屑
            .child(
                h_flex()
                    .min_w_0()
                    .overflow_hidden()
                    .flex_1()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(AppIcon::Layers)
                            .with_size(px(13.))
                            .flex_shrink_0()
                            .text_color(if self.broadcast {
                                amber
                            } else {
                                palette::teal()
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(180.))
                            .truncate()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(self.group_name),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .rounded_full()
                            .border_1()
                            .border_color(online_tone.opacity(0.32))
                            .bg(online_tone.opacity(0.11))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.5))
                            .text_color(online_tone)
                            .child(online_text),
                    )
                    .when_some(self.focused_host, |this, host| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .text_color(cx.theme().border)
                                .child("|"),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.))
                                .text_color(palette::idle(cx))
                                .child(SharedString::from(t!("session_group.focus_label"))),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .max_w(px(140.))
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .font_medium()
                                .text_color(cx.theme().foreground)
                                .child(host),
                        )
                        .when_some(self.focused_cwd, |this, cwd| {
                            this.child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_color(palette::sky())
                                    .child(cwd),
                            )
                        })
                    }),
            )
            // 右段：多机文件分发 + 命令广播胶囊 + 布局切换 + 添加 + SFTP + 更多菜单
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1p5()
                    .child(distribution_ctrl)
                    .child(broadcast_ctrl)
                    .child(div().w(px(1.)).h(px(14.)).bg(cx.theme().border))
                    .child(layout_group)
                    .children(add_popover)
                    .children(sftp)
                    .children(menu),
            )
    }
}
