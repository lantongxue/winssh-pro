//! 多主机上下文绑定条（28px）与主动勾选弹层（`Popover` + `Checkbox`）。
//!
//! 根据确认后的产品规则：
//! - 绑定条展示当前会话绑定的 0..N 台主机胶囊（支持直接点 `×` 解绑、或点 `+ 主机`
//!   展开多选弹层）；零主机时展示「无绑定主机 · 纯对话 / 本机」，完全可正常聊天。
//! - 主动勾选弹层**仅限勾选当前已打开且存活的 SSH 会话**；历史会话里已关闭/断连的
//!   主机仍在绑定条上以离线态标出并允许点 `×` 移除。

use std::collections::HashSet;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    popover::Popover,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::{
    Anchor, Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use rust_i18n::t;

use crate::assistant::{BoundHost, config as assistant_config};
use crate::ui::theme::{AppIcon, palette};

use super::AssistantPanel;
use super::cards::render_ribbon_pill;

impl AssistantPanel {
    /// 吸顶多主机上下文绑定条（28px），紧贴主对话顶栏下方。
    pub(super) fn render_host_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bound = self.active_bound_hosts();
        let open_ids: HashSet<&str> = self
            .open_sessions
            .iter()
            .map(|s| s.target.id.as_ref())
            .collect();
        let running = self.is_active_running();
        let auto_execute = assistant_config::global().auto_execute;

        let (bg, border_color) = if auto_execute && !running {
            (
                palette::amber().opacity(0.07),
                palette::amber().opacity(0.28),
            )
        } else {
            (palette::surface(cx), cx.theme().sidebar_border)
        };

        let max_chips = if self.last_width < px(320.) {
            1
        } else if self.last_width < px(480.) {
            2
        } else {
            3
        };
        let shown = &bound[..bound.len().min(max_chips)];
        let overflow = bound.len().saturating_sub(max_chips);

        h_flex()
            .flex_shrink_0()
            .h(px(28.))
            .px_2()
            .gap_1()
            .items_center()
            .bg(bg)
            .border_b_1()
            .border_color(border_color)
            // 左侧：已绑定主机胶囊行（或无主机纯对话标识）
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .items_center()
                    .overflow_hidden()
                    .when(bound.is_empty(), |this| {
                        this.child(
                            h_flex()
                                .id("assistant-host-bar-pure")
                                .gap_1p5()
                                .items_center()
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.host_picker_open = !this.host_picker_open;
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .size(px(6.))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .border_1()
                                        .border_color(palette::sky()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(palette::idle(cx))
                                        .child(t!("assistant.no_bound_hosts_ribbon")),
                                ),
                        )
                    })
                    .children(shown.iter().map(|host| {
                        let online = open_ids.contains(host.id.as_ref());
                        let remove_id = host.id.clone();
                        let dot_color = if running && online {
                            palette::teal()
                        } else if online {
                            palette::green()
                        } else {
                            palette::coral()
                        };
                        h_flex()
                            .id(SharedString::from(format!("assistant-hb-chip-{}", host.id)))
                            .h(px(20.))
                            .max_w(px(124.))
                            .pl_1p5()
                            .pr_1()
                            .gap_1()
                            .items_center()
                            .min_w_0()
                            .rounded(px(4.))
                            .bg(if online {
                                cx.theme().background
                            } else {
                                palette::coral().opacity(0.10)
                            })
                            .border_1()
                            .border_color(if online {
                                cx.theme().border
                            } else {
                                palette::coral().opacity(0.42)
                            })
                            .child(
                                div()
                                    .size(px(5.5))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(dot_color),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(10.5))
                                    .font_medium()
                                    .text_color(if online {
                                        cx.theme().foreground
                                    } else {
                                        palette::coral()
                                    })
                                    .child(host.name.clone()),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "assistant-hb-unbind-{}",
                                        host.id
                                    )))
                                    .size(px(14.))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(3.))
                                    .cursor_pointer()
                                    .text_color(palette::idle(cx))
                                    .hover(|this| {
                                        this.bg(palette::surface_strong(cx))
                                            .text_color(cx.theme().foreground)
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.unbind_host(&remove_id, window, cx);
                                    }))
                                    .child(Icon::new(IconName::Close).with_size(px(9.))),
                            )
                    }))
                    .when(overflow > 0, |this| {
                        this.child(
                            div()
                                .id("assistant-hb-overflow")
                                .flex_shrink_0()
                                .h(px(20.))
                                .px_1p5()
                                .flex()
                                .items_center()
                                .rounded(px(4.))
                                .bg(palette::sky().opacity(0.12))
                                .border_1()
                                .border_color(palette::sky().opacity(0.35))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(px(10.))
                                .text_color(palette::sky())
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.host_picker_open = !this.host_picker_open;
                                    cx.notify();
                                }))
                                .child(format!("+{overflow}")),
                        )
                    }),
            )
            // 右侧：「＋ 主机」主动多选弹层入口 + 模式/运行状态微标
            .child(self.render_host_picker_popover(cx))
            .when(running, |this| {
                this.child(render_ribbon_pill(
                    None,
                    t!("assistant.session_running"),
                    palette::teal(),
                ))
            })
            .when(!running && auto_execute, |this| {
                this.child(render_ribbon_pill(
                    Some(AppIcon::Zap),
                    t!("assistant.auto_run_badge"),
                    palette::amber(),
                ))
            })
    }

    /// 主动多选主机弹层（仅列当前已打开的活跃 SSH 会话）。
    fn render_host_picker_popover(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let weak_open = weak.clone();

        Popover::new("assistant-host-picker")
            .anchor(Anchor::TopRight)
            .open(self.host_picker_open)
            .on_open_change(move |open, _, cx| {
                let open = *open;
                _ = weak_open.update(cx, |this, cx| {
                    this.host_picker_open = open;
                    cx.notify();
                });
            })
            .trigger(
                Button::new("assistant-host-picker-trigger")
                    .ghost()
                    .xsmall()
                    .h(px(20.))
                    .px_1p5()
                    .icon(IconName::Plus)
                    .label(t!("assistant.add_host"))
                    .tooltip(t!("assistant.add_host_tooltip")),
            )
            .content(move |_, _, cx| {
                let Some(panel) = weak.upgrade() else {
                    return div().into_any_element();
                };
                let (open_sessions, bound_hosts, active_term_id) = {
                    let read = panel.read(cx);
                    (
                        read.open_sessions.clone(),
                        read.active_bound_hosts(),
                        read.active_terminal_host_id.clone(),
                    )
                };
                let bound_ids: HashSet<SharedString> =
                    bound_hosts.iter().map(|h| h.id.clone()).collect();
                let open_count = open_sessions.len();
                let bound_count = bound_hosts.len();

                let panel_all = panel.clone();
                let panel_cur = panel.clone();
                let panel_clear = panel.clone();
                let has_active_term = active_term_id
                    .as_ref()
                    .is_some_and(|id| open_sessions.iter().any(|s| &s.target.id == id));

                v_flex()
                    .w(px(300.))
                    .gap_1p5()
                    // 快捷操作行：全选活跃 / ＋当前终端 / 清空（纯对话）
                    .child(
                        h_flex()
                            .gap_1()
                            .flex_wrap()
                            .when(open_count > 0, |this| {
                                this.child(
                                    Button::new("assistant-picker-select-all")
                                        .outline()
                                        .xsmall()
                                        .label(
                                            t!("assistant.picker_select_all", count => open_count),
                                        )
                                        .on_click(move |_, window, cx| {
                                            panel_all.update(cx, |this, cx| {
                                                let all: Vec<BoundHost> = this
                                                    .open_sessions
                                                    .iter()
                                                    .map(|s| {
                                                        BoundHost::new(
                                                            s.target.id.clone(),
                                                            s.target.name.clone(),
                                                        )
                                                    })
                                                    .collect();
                                                this.set_active_hosts(all, window, cx);
                                            });
                                        }),
                                )
                            })
                            .when(has_active_term, |this| {
                                this.child(
                                    Button::new("assistant-picker-add-cur")
                                        .outline()
                                        .xsmall()
                                        .label(t!("assistant.picker_add_current"))
                                        .on_click(move |_, window, cx| {
                                            panel_cur.update(cx, |this, cx| {
                                                this.bind_active_terminal(window, cx);
                                            });
                                        }),
                                )
                            })
                            .when(bound_count > 0, |this| {
                                this.child(
                                    Button::new("assistant-picker-clear")
                                        .ghost()
                                        .xsmall()
                                        .label(t!("assistant.picker_clear"))
                                        .on_click(move |_, window, cx| {
                                            panel_clear.update(cx, |this, cx| {
                                                this.set_active_hosts(Vec::new(), window, cx);
                                            });
                                        }),
                                )
                            }),
                    )
                    // 分组标题
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .text_size(px(10.))
                            .font_semibold()
                            .text_color(palette::idle(cx))
                            .child(t!("assistant.picker_open_section"))
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(format!("{open_count}")),
                            ),
                    )
                    // 活跃 SSH 会话勾选列表
                    .child(
                        div()
                            .id("assistant-picker-list")
                            .max_h(px(230.))
                            .overflow_y_scrollbar()
                            .when(open_sessions.is_empty(), |this| {
                                this.child(
                                    div()
                                        .py_4()
                                        .px_2()
                                        .text_center()
                                        .text_size(px(11.5))
                                        .text_color(palette::idle(cx))
                                        .child(t!("assistant.picker_empty")),
                                )
                            })
                            .children(open_sessions.into_iter().map(|sess| {
                                let target = sess.target;
                                let checked = bound_ids.contains(&target.id);
                                let is_cur = active_term_id.as_ref() == Some(&target.id);
                                let panel_row = panel.clone();
                                let panel_chk = panel.clone();
                                let host_row =
                                    BoundHost::new(target.id.clone(), target.name.clone());
                                let host_chk = host_row.clone();

                                h_flex()
                                    .id(SharedString::from(format!(
                                        "assistant-picker-row-{}",
                                        target.id
                                    )))
                                    .h(px(30.))
                                    .px_1p5()
                                    .gap_1p5()
                                    .items_center()
                                    .rounded(px(5.))
                                    .bg(if checked {
                                        palette::blue().opacity(0.14)
                                    } else {
                                        gpui_kit::transparent_black()
                                    })
                                    .hover(|this| this.bg(palette::surface_strong(cx)))
                                    .cursor_pointer()
                                    .on_click(move |_, window, cx| {
                                        panel_row.update(cx, |this, cx| {
                                            this.toggle_bound_host(host_row.clone(), window, cx);
                                        });
                                    })
                                    .child(
                                        Checkbox::new(SharedString::from(format!(
                                            "assistant-picker-chk-{}",
                                            target.id
                                        )))
                                        .xsmall()
                                        .checked(checked)
                                        .on_click(
                                            move |_, window, cx| {
                                                cx.stop_propagation();
                                                panel_chk.update(cx, |this, cx| {
                                                    this.toggle_bound_host(
                                                        host_chk.clone(),
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            },
                                        ),
                                    )
                                    .child(
                                        div()
                                            .size(px(6.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(palette::green()),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .max_w(px(108.))
                                            .truncate()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(px(11.))
                                            .font_medium()
                                            .text_color(cx.theme().foreground)
                                            .child(target.name),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(px(10.))
                                            .text_color(palette::idle(cx))
                                            .child(target.login),
                                    )
                                    .when(is_cur, |this| {
                                        this.child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1()
                                                .h(px(15.))
                                                .rounded(px(3.))
                                                .bg(palette::teal().opacity(0.14))
                                                .border_1()
                                                .border_color(palette::teal().opacity(0.36))
                                                .text_size(px(9.))
                                                .text_color(palette::teal())
                                                .child(t!("assistant.picker_active_tab_tag")),
                                        )
                                    })
                            })),
                    )
                    // 底部状态汇总
                    .child(
                        div()
                            .pt_1()
                            .border_t_1()
                            .border_color(cx.theme().border.opacity(0.6))
                            .text_size(px(10.5))
                            .text_color(palette::idle(cx))
                            .child(if bound_count > 0 {
                                t!("assistant.picker_summary", count => bound_count)
                            } else {
                                t!("assistant.picker_pure_chat")
                            }),
                    )
                    .into_any_element()
            })
    }
}
