//! 类 Gemini 左侧会话管理栏（形态 A：380px 窄栏滑出抽屉 ↔ ≥560px 宽屏常驻双栏）。
//!
//! 每条会话标签正下方直接展示该会话绑定的主机胶囊（在线绿点、未打开虚线灰点、
//! 超 2 台收拢为 `+N`、零台标 `无绑定主机 · 纯对话`），并把后台运行中 / 待审批 /
//! 待选主机的会话浮到顶部的「进行中」分组，切走也不会漏掉审批。

use std::collections::HashSet;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::Input,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    SharedString, StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
    px,
};
use rust_i18n::t;

use crate::assistant::{BoundHost, Conversation};
use crate::ui::Workspace;
use crate::ui::theme::{AppIcon, palette};
use crate::ui::views::HEADER_HEIGHT;

use super::{AssistantPanel, SIDEBAR_DRAWER_WIDTH, SIDEBAR_WIDE_WIDTH};

/// 侧边栏顶部的会话快捷筛子。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SidebarFilter {
    #[default]
    All,
    Active,
    CurrentHost,
}

/// 一条会话此刻的运行关注度，决定状态点、右侧微标与是否置顶到「进行中」分组。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RunBadge {
    Idle,
    Running,
    Approval,
    SelectHosts,
}

impl AssistantPanel {
    /// 某条会话此刻的运行状态角标。
    pub(super) fn run_badge(&self, conv_id: &str) -> RunBadge {
        let Some(run) = self.runs.get(conv_id) else {
            return RunBadge::Idle;
        };
        if !run.approvals.is_empty() {
            RunBadge::Approval
        } else if run.host_selection.is_some() {
            RunBadge::SelectHosts
        } else {
            RunBadge::Running
        }
    }

    /// 除当前正在看的那条外，是否有后台会话正等待用户审批或选择主机（收起抽屉时在 ☰ 上亮微点）。
    pub(super) fn has_background_attention(&self) -> bool {
        self.runs.iter().any(|(id, run)| {
            self.active.as_ref() != Some(id)
                && (!run.approvals.is_empty() || run.host_selection.is_some())
        })
    }

    /// 渲染类 Gemini 左侧会话侧边栏本体（宽屏直接当左列，窄屏叠在绝对定位抽屉里）。
    pub(super) fn render_session_sidebar(&self, wide: bool, cx: &mut Context<Self>) -> AnyElement {
        let width: Pixels = if wide {
            SIDEBAR_WIDE_WIDTH
        } else {
            SIDEBAR_DRAWER_WIDTH
        };
        let query = self.sidebar_search.read(cx).value().trim().to_lowercase();
        let active_run_count = self.runs.len();
        let open_ids: HashSet<&str> = self
            .open_sessions
            .iter()
            .map(|s| s.target.id.as_ref())
            .collect();
        let active_terminal = self.active_terminal_host_id.as_deref();

        // 过滤：支持按标题与绑定主机名双维度搜索，外加三档快捷筛子。
        let filtered: Vec<&Conversation> = self
            .conversations
            .iter()
            .filter(|chat| {
                match self.sidebar_filter {
                    SidebarFilter::All => {}
                    SidebarFilter::Active => {
                        if !self.runs.contains_key(&chat.id) {
                            return false;
                        }
                    }
                    SidebarFilter::CurrentHost => {
                        let Some(cur) = active_terminal else {
                            return false;
                        };
                        if !chat.has_host(cur) {
                            return false;
                        }
                    }
                }
                if query.is_empty() {
                    return true;
                }
                chat.title.to_lowercase().contains(&query)
                    || chat.hosts.iter().any(|host| {
                        host.name.to_lowercase().contains(&query)
                            || host.id.to_lowercase().contains(&query)
                    })
            })
            .collect();

        let today_prefix = chrono::Local::now().format("%Y-%m-%d").to_string();
        let mut group_running = Vec::new();
        let mut group_pinned = Vec::new();
        let mut group_today = Vec::new();
        let mut group_earlier = Vec::new();

        for chat in filtered {
            if self.runs.contains_key(&chat.id) {
                group_running.push(chat);
            } else if chat.pinned {
                group_pinned.push(chat);
            } else if chat.updated_at.starts_with(&today_prefix) || chat.updated_at.is_empty() {
                group_today.push(chat);
            } else {
                group_earlier.push(chat);
            }
        }

        let sections: Vec<(SharedString, Vec<&Conversation>)> = [
            (t!("assistant.group_running").into(), group_running),
            (t!("assistant.group_pinned").into(), group_pinned),
            (t!("assistant.group_today").into(), group_today),
            (t!("assistant.group_earlier").into(), group_earlier),
        ]
        .into_iter()
        .filter(|(_, items)| !items.is_empty())
        .collect();

        let total_count = self.conversations.len();
        let open_count = self.open_sessions.len();
        let filter = self.sidebar_filter;

        let mut section_elements: Vec<AnyElement> = Vec::with_capacity(sections.len());
        for (label, items) in sections {
            let count = items.len();
            let mut rows = Vec::with_capacity(items.len());
            for chat in items {
                rows.push(
                    self.render_conversation_row(chat, &open_ids, cx)
                        .into_any_element(),
                );
            }
            section_elements.push(
                div()
                    .mb_1p5()
                    .child(
                        h_flex()
                            .px_1p5()
                            .py_1()
                            .items_center()
                            .justify_between()
                            .text_size(px(10.))
                            .font_semibold()
                            .text_color(palette::idle(cx))
                            .child(label)
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(count.to_string()),
                            ),
                    )
                    .children(rows)
                    .into_any_element(),
            );
        }

        v_flex()
            .id("assistant-session-sidebar")
            .w(width)
            .h_full()
            .flex_shrink_0()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .when(!wide, |this| this.shadow_xl())
            // ── 顶部 36px 标题行（与右侧对话顶栏齐平） ──
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(HEADER_HEIGHT)
                    .px_2()
                    .gap_1()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().sidebar_border.opacity(0.6))
                    .child(
                        Button::new("assistant-sidebar-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::PanelLeftClose)
                            .tooltip(t!("assistant.sidebar_toggle"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drawer_open = false;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(t!("assistant.sidebar_title")),
                    )
                    .child(
                        div()
                            .px_1()
                            .h(px(16.))
                            .rounded(px(4.))
                            .bg(palette::surface(cx))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.))
                            .text_color(palette::idle(cx))
                            .child(total_count.to_string()),
                    )
                    .child(
                        Button::new("assistant-sidebar-pin-layout")
                            .ml_auto()
                            .ghost()
                            .xsmall()
                            .icon(if wide {
                                IconName::PanelRightClose
                            } else {
                                IconName::PanelLeftOpen
                            })
                            .tooltip(t!("assistant.sidebar_pin"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if wide {
                                    this.drawer_open = false;
                                    Workspace::set_right_sidebar_width(px(380.), window, cx);
                                } else {
                                    this.drawer_open = true;
                                    Workspace::set_right_sidebar_width(px(640.), window, cx);
                                }
                                cx.notify();
                            })),
                    ),
            )
            // ── 新建会话 + 搜索 + 三档筛选 ──
            .child(
                div()
                    .flex_shrink_0()
                    .p_2()
                    .border_b_1()
                    .border_color(cx.theme().sidebar_border.opacity(0.6))
                    .child(
                        h_flex()
                            .id("assistant-sidebar-new-chat")
                            .h(px(30.))
                            .px_2p5()
                            .gap_1p5()
                            .items_center()
                            .rounded(px(7.))
                            .bg(palette::surface(cx))
                            .border_1()
                            .border_color(cx.theme().border)
                            .hover(|this| {
                                this.bg(palette::surface_strong(cx))
                                    .border_color(palette::blue())
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_conversation(window, cx);
                            }))
                            .child(
                                Icon::new(IconName::Plus)
                                    .with_size(px(13.))
                                    .flex_shrink_0()
                                    .text_color(palette::teal()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.))
                                    .font_medium()
                                    .text_color(cx.theme().foreground)
                                    .child(t!("assistant.sidebar_new_chat")),
                            ),
                    )
                    .child(
                        div().mt_1p5().child(
                            Input::new(&self.sidebar_search)
                                .xsmall()
                                .cleanable(true)
                                .prefix(
                                    Icon::new(IconName::Search)
                                        .with_size(px(12.))
                                        .text_color(palette::idle(cx)),
                                ),
                        ),
                    )
                    .child(
                        h_flex()
                            .mt_1p5()
                            .gap_1()
                            .child(self.render_filter_pill(
                                "assistant-filter-all",
                                t!("assistant.filter_all").into(),
                                filter == SidebarFilter::All,
                                None,
                                SidebarFilter::All,
                                cx,
                            ))
                            .child(self.render_filter_pill(
                                "assistant-filter-active",
                                if active_run_count > 0 {
                                    format!(
                                        "{} ({active_run_count})",
                                        t!("assistant.filter_active")
                                    )
                                    .into()
                                } else {
                                    t!("assistant.filter_active").into()
                                },
                                filter == SidebarFilter::Active,
                                (active_run_count > 0).then(palette::teal),
                                SidebarFilter::Active,
                                cx,
                            ))
                            .child(self.render_filter_pill(
                                "assistant-filter-cur",
                                t!("assistant.filter_current_host").into(),
                                filter == SidebarFilter::CurrentHost,
                                None,
                                SidebarFilter::CurrentHost,
                                cx,
                            )),
                    ),
            )
            // ── 分组会话列表（标题正下方展示绑定主机胶囊） ──
            .child(
                div()
                    .id("assistant-sidebar-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .px_1p5()
                    .py_1p5()
                    .when(section_elements.is_empty(), |this| {
                        this.child(
                            div()
                                .py_6()
                                .px_2()
                                .text_center()
                                .text_size(px(11.5))
                                .text_color(palette::idle(cx))
                                .child(if self.conversations.is_empty() {
                                    t!("assistant.no_chats")
                                } else {
                                    t!("assistant.sidebar_empty_search")
                                }),
                        )
                    })
                    .children(section_elements),
            )
            // ── 底部状态栏 ──
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(28.))
                    .px_2p5()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(cx.theme().sidebar_border.opacity(0.6))
                    .text_size(px(10.))
                    .text_color(palette::idle(cx))
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(div().size(px(5.)).rounded_full().bg(if open_count > 0 {
                                palette::green()
                            } else {
                                palette::idle(cx)
                            }))
                            .child(t!("assistant.sidebar_open_sessions", count => open_count)),
                    )
                    .child(t!("assistant.sidebar_decoupled_hint")),
            )
            .into_any_element()
    }

    fn render_filter_pill(
        &self,
        id: &'static str,
        label: SharedString,
        selected: bool,
        dot: Option<gpui_kit::Hsla>,
        target: SidebarFilter,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .id(id)
            .flex_1()
            .min_w_0()
            .h(px(21.))
            .px_1()
            .gap_1()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .border_color(if selected {
                cx.theme().border
            } else {
                gpui_kit::transparent_black()
            })
            .bg(if selected {
                palette::surface_strong(cx)
            } else {
                gpui_kit::transparent_black()
            })
            .hover(|this| {
                this.bg(palette::surface(cx))
                    .text_color(cx.theme().foreground)
            })
            .cursor_pointer()
            .text_size(px(10.5))
            .text_color(if selected {
                cx.theme().foreground
            } else {
                palette::idle(cx)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.sidebar_filter = target;
                cx.notify();
            }))
            .when_some(dot, |this, color| {
                this.child(div().size(px(5.)).flex_shrink_0().rounded_full().bg(color))
            })
            .child(div().truncate().child(label))
    }

    /// 渲染侧边栏里单条会话卡片：行 1 为状态点 + 标题 + 角标/悬停操作，
    /// 行 2 紧贴标题下方展示当前会话绑定的主机胶囊！
    fn render_conversation_row(
        &self,
        chat: &Conversation,
        open_ids: &HashSet<&str>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.active.as_ref() == Some(&chat.id);
        let badge = self.run_badge(&chat.id);
        let id = chat.id.clone();
        let id_pin = chat.id.clone();
        let id_del = chat.id.clone();
        let pinned = chat.pinned;
        let group_name: SharedString = format!("assistant-conv-row-{}", chat.id).into();
        let short_time = format_short_time(&chat.updated_at);

        let status_dot = match badge {
            RunBadge::Idle => None,
            RunBadge::Running => Some(palette::teal()),
            RunBadge::Approval => Some(palette::amber()),
            RunBadge::SelectHosts => Some(palette::sky()),
        };

        div()
            .id(SharedString::from(format!("assistant-conv-{}", chat.id)))
            .group(group_name.clone())
            .relative()
            .w_full()
            .min_w_0()
            .mb_0p5()
            .pl(px(9.))
            .pr(px(7.))
            .py(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(if selected {
                cx.theme().border
            } else {
                gpui_kit::transparent_black()
            })
            .bg(if selected {
                palette::surface_strong(cx)
            } else {
                gpui_kit::transparent_black()
            })
            .hover(|this| this.bg(palette::surface(cx)))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_conversation(id.clone(), window, cx);
            }))
            // 选中态左侧 2.5px 品牌蓝指示条
            .when(selected, |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(6.))
                        .bottom(px(6.))
                        .w(px(2.5))
                        .rounded_r(px(2.))
                        .bg(palette::blue()),
                )
            })
            // 行 1：运行状态点 + 会话标题 + 右端状态角标 / 时间
            .child(
                h_flex()
                    .h(px(18.))
                    .gap_1()
                    .items_center()
                    .min_w_0()
                    .when_some(status_dot, |this, color| {
                        this.child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(color))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .when(selected, |this| this.font_semibold())
                            .when(!selected, |this| this.font_medium())
                            .text_color(if selected {
                                cx.theme().foreground
                            } else {
                                cx.theme().foreground.opacity(0.85)
                            })
                            .child(chat.title.clone()),
                    )
                    .child(match badge {
                        RunBadge::Approval => render_mini_status(
                            t!("assistant.badge_approval").into(),
                            palette::amber(),
                        )
                        .into_any_element(),
                        RunBadge::SelectHosts => render_mini_status(
                            t!("assistant.badge_select_hosts").into(),
                            palette::sky(),
                        )
                        .into_any_element(),
                        RunBadge::Running => render_mini_status(
                            t!("assistant.badge_running").into(),
                            palette::teal(),
                        )
                        .into_any_element(),
                        RunBadge::Idle => div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(9.5))
                            .text_color(palette::idle(cx))
                            .child(short_time)
                            .into_any_element(),
                    }),
            )
            // 行 2：紧贴会话标签正下方的绑定主机胶囊行！
            .child(div().mt_1().child(render_sidebar_host_chips(
                &chat.hosts,
                open_ids,
                badge == RunBadge::SelectHosts,
                selected,
                cx,
            )))
            // 悬停右上角快捷动作：置顶 / 删除（不占常驻行宽）
            .child(
                h_flex()
                    .absolute()
                    .right(px(4.))
                    .top(px(4.))
                    .gap_0p5()
                    .px_0p5()
                    .rounded(px(4.))
                    .bg(if selected {
                        palette::surface_strong(cx)
                    } else {
                        cx.theme().sidebar
                    })
                    .opacity(0.)
                    .group_hover(group_name, |this| this.opacity(1.))
                    .child(
                        Button::new(SharedString::from(format!("assistant-pin-{}", chat.id)))
                            .ghost()
                            .xsmall()
                            .icon(if pinned {
                                IconName::StarFill
                            } else {
                                IconName::Star
                            })
                            .tooltip(if pinned {
                                t!("assistant.unpin_chat")
                            } else {
                                t!("assistant.pin_chat")
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.toggle_pin_conversation(id_pin.clone(), cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("assistant-del-{}", chat.id)))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(AppIcon::Trash))
                            .tooltip(t!("assistant.delete_chat"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.delete_conversation_by_id(id_del.clone(), window, cx);
                            })),
                    ),
            )
    }
}

fn render_mini_status(label: SharedString, tone: gpui_kit::Hsla) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .px_1()
        .h(px(15.))
        .rounded(px(3.))
        .bg(tone.opacity(0.14))
        .border_1()
        .border_color(tone.opacity(0.36))
        .text_size(px(9.5))
        .font_medium()
        .text_color(tone)
        .child(label)
}

/// 会话标题正下方的主机标签行：最多直接画 2 个主机胶囊 + `+N` 角标；零主机时画纯对话虚线微标。
fn render_sidebar_host_chips(
    hosts: &[BoundHost],
    open_ids: &HashSet<&str>,
    waiting_selection: bool,
    selected: bool,
    cx: &App,
) -> impl IntoElement {
    if hosts.is_empty() {
        return h_flex().min_w_0().child(
            div()
                .h(px(16.))
                .px_1p5()
                .rounded(px(3.5))
                .border_1()
                .border_color(cx.theme().border.opacity(0.7))
                .text_size(px(9.5))
                .text_color(palette::idle(cx))
                .child(if waiting_selection {
                    t!("assistant.waiting_host_selection")
                } else {
                    t!("assistant.no_bound_hosts_short")
                }),
        );
    }

    let shown = &hosts[..hosts.len().min(2)];
    let overflow = hosts.len().saturating_sub(2);

    h_flex()
        .gap_1()
        .items_center()
        .min_w_0()
        .overflow_hidden()
        .children(shown.iter().map(|host| {
            let online = open_ids.contains(host.id.as_ref());
            h_flex()
                .h(px(16.))
                .max_w(px(96.))
                .px_1()
                .gap_1()
                .items_center()
                .min_w_0()
                .rounded(px(3.5))
                .bg(if selected {
                    cx.theme().sidebar
                } else {
                    palette::surface(cx)
                })
                .border_1()
                .border_color(if online {
                    cx.theme().border.opacity(0.8)
                } else {
                    palette::coral().opacity(0.35)
                })
                .when(!online, |this| this.opacity(0.7))
                .child(
                    div()
                        .size(px(4.5))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(if online {
                            palette::green()
                        } else {
                            palette::idle(cx)
                        }),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(9.5))
                        .text_color(if selected {
                            cx.theme().foreground
                        } else {
                            cx.theme().muted_foreground
                        })
                        .child(host.name.clone()),
                )
        }))
        .when(overflow > 0, |this| {
            this.child(
                div()
                    .flex_shrink_0()
                    .h(px(16.))
                    .px_1()
                    .rounded(px(3.5))
                    .bg(palette::sky().opacity(0.12))
                    .border_1()
                    .border_color(palette::sky().opacity(0.32))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(9.5))
                    .text_color(palette::sky())
                    .child(format!("+{overflow}")),
            )
        })
}

/// 把 `YYYY-MM-DD HH:MM:SS` 压缩成列表右端紧凑时间：`HH:MM`（今天）或 `MM-DD`（更早）。
fn format_short_time(updated_at: &str) -> SharedString {
    if updated_at.len() < 16 {
        return SharedString::default();
    }
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    if updated_at.starts_with(&today) {
        updated_at[11..16].to_owned().into()
    } else {
        updated_at[5..10].to_owned().into()
    }
}
