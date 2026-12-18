//! 全球监测配置弹窗：仅围绕本机主机库展开，不含任何外部数据源入口。
//!
//! 三个页签：
//! 1. **从主机库选择（零部署）**：多选已保存的本机主机纳入全球监测；
//! 2. **新增网络拨测**：创建 TCP / HTTPS / ICMP / DNS 持续可用性监测；
//! 3. **采集与保活策略**：配置采集周期、并发通道、活跃终端复用与后台低频告警。

use std::collections::HashSet;

use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    scroll::ScrollableElement as _,
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, div, prelude::FluentBuilder as _, px,
};
use rust_i18n::t;

use crate::{
    host::{Host, HostGroup},
    probe::{NetProbeKind, NetProbeTarget, ProbeLinkKind, ProbePolicy, VantageMode},
    service::{ProbeService, proxy},
    ui::{
        cards::link_badge_tone,
        dialogs::max_form_height,
        theme::{AppIcon, palette},
    },
};

const DIALOG_WIDTH: Pixels = px(580.);
const LIST_MAX_HEIGHT: Pixels = px(280.);

/// 弹窗默认落到的页签。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeFormTab {
    Hosts,
    NetProbe,
    Policy,
}

pub struct ProbeFormDialog {
    service: ProbeService,
    tab: ProbeFormTab,
    // Tab 1: 本机主机库选择
    host_groups: Vec<HostGroup>,
    host_filter: Entity<InputState>,
    selected_hosts: HashSet<SharedString>,
    // Tab 2: 新增网络拨测
    probe_name: Entity<InputState>,
    probe_target: Entity<InputState>,
    probe_kind: NetProbeKind,
    probe_interval_secs: u32,
    probe_vantage: VantageMode,
    // Tab 3: 采集与保活策略
    policy: ProbePolicy,
}

impl ProbeFormDialog {
    pub fn open(
        service: ProbeService,
        host_groups: Vec<HostGroup>,
        initial_tab: ProbeFormTab,
        window: &mut Window,
        cx: &mut App,
    ) {
        let cfg = service.config();
        let selected_hosts: HashSet<SharedString> =
            cfg.hosts.iter().map(|h| h.host_id.clone()).collect();
        let policy = cfg.policy;

        let dialog = cx.new(|cx| {
            let host_filter = cx
                .new(|cx| InputState::new(window, cx).placeholder(t!("probe.search_placeholder")));
            cx.subscribe(&host_filter, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();

            let probe_name =
                cx.new(|cx| InputState::new(window, cx).placeholder(t!("probe.dialog_probe_name")));
            let probe_target = cx.new(|cx| {
                InputState::new(window, cx).placeholder(t!("probe.instant_target_placeholder"))
            });

            Self {
                service: service.clone(),
                tab: initial_tab,
                host_groups,
                host_filter,
                selected_hosts,
                probe_name,
                probe_target,
                probe_kind: NetProbeKind::Https,
                probe_interval_secs: 30,
                probe_vantage: VantageMode::AllNodes,
                policy,
            }
        });

        let max_h = max_form_height(window);
        window.open_dialog(cx, move |modal, _, cx| {
            let view = dialog.clone();
            let (active_tab, selected_count) = {
                let d = view.read(cx);
                (d.tab, d.selected_hosts.len())
            };
            let primary_label: SharedString = match active_tab {
                ProbeFormTab::Hosts => t!("probe.dialog_save_hosts").into(),
                ProbeFormTab::NetProbe => t!("probe.dialog_create_probe").into(),
                ProbeFormTab::Policy => t!("probe.dialog_save_policy").into(),
            };
            let foot_hint: SharedString = match active_tab {
                ProbeFormTab::Hosts => {
                    t!("probe.dialog_selected_count", count => selected_count).into()
                }
                ProbeFormTab::NetProbe => t!("probe.instant_probe_sub").into(),
                ProbeFormTab::Policy => t!("probe.dialog_policy_hint").into(),
            };

            modal
                .w(DIALOG_WIDTH)
                .max_h(max_h)
                .title(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(AppIcon::Radar)
                                .with_size(px(15.))
                                .text_color(palette::teal()),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .child(SharedString::from(t!("probe.dialog_title"))),
                        ),
                )
                .child(dialog.clone())
                .footer(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .pt_3()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(palette::idle(cx))
                                .child(foot_hint),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("probe-dialog-cancel")
                                        .ghost()
                                        .small()
                                        .label(t!("session_group.cancel"))
                                        .on_click(|_, window, cx| window.close_dialog(cx)),
                                )
                                .child(
                                    Button::new("probe-dialog-submit")
                                        .primary()
                                        .small()
                                        .label(primary_label)
                                        .on_click(move |_, window, cx| {
                                            view.update(cx, |this, cx| {
                                                this.submit(window, cx);
                                            });
                                        }),
                                ),
                        ),
                )
        });
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let service = self.service.clone();
        match self.tab {
            ProbeFormTab::Hosts => {
                // 按主机库顺序保持稳定排列。
                let mut ordered = Vec::new();
                for group in &self.host_groups {
                    for host in &group.hosts {
                        if self.selected_hosts.contains(&host.id) {
                            ordered.push(host.id.clone());
                        }
                    }
                }
                let count = ordered.len();
                window.close_dialog(cx);
                cx.spawn_in(window, async move |_, cx| {
                    let res = service.set_monitored_hosts(ordered).await;
                    let _ = cx.update(|window, cx| match res {
                        Ok(()) => window
                            .push_notification(t!("probe.toast_hosts_saved", count => count), cx),
                        Err(err) => window.push_notification(format!("{err:#}"), cx),
                    });
                })
                .detach();
            }
            ProbeFormTab::NetProbe => {
                let target_text = self.probe_target.read(cx).value().trim().to_owned();
                if target_text.is_empty() {
                    window.push_notification(t!("probe.instant_target_placeholder"), cx);
                    return;
                }
                let raw_name = self.probe_name.read(cx).value().trim().to_owned();
                let name = if raw_name.is_empty() {
                    target_text.clone()
                } else {
                    raw_name
                };
                let target = NetProbeTarget {
                    id: "".into(),
                    name: name.clone().into(),
                    kind: self.probe_kind,
                    target: target_text.into(),
                    interval_secs: self.probe_interval_secs,
                    vantage: self.probe_vantage,
                    enabled: true,
                };
                window.close_dialog(cx);
                cx.spawn_in(window, async move |_, cx| {
                    let res = service.add_net_probe(target).await;
                    let _ = cx.update(|window, cx| match res {
                        Ok(()) => window
                            .push_notification(t!("probe.toast_probe_created", name => name), cx),
                        Err(err) => window.push_notification(format!("{err:#}"), cx),
                    });
                })
                .detach();
            }
            ProbeFormTab::Policy => {
                let policy = self.policy.clamped();
                window.close_dialog(cx);
                cx.spawn_in(window, async move |_, cx| {
                    let res = service.save_policy(policy).await;
                    let _ = cx.update(|window, cx| match res {
                        Ok(()) => window.push_notification(t!("probe.toast_policy_saved"), cx),
                        Err(err) => window.push_notification(format!("{err:#}"), cx),
                    });
                })
                .detach();
            }
        }
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = [
            (ProbeFormTab::Hosts, t!("probe.dialog_tab_hosts")),
            (ProbeFormTab::NetProbe, t!("probe.dialog_tab_probe")),
            (ProbeFormTab::Policy, t!("probe.dialog_tab_policy")),
        ];
        h_flex()
            .w_full()
            .gap_1()
            .pb_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .children(tabs.into_iter().map(|(tab, label)| {
                let active = self.tab == tab;
                div()
                    .id(ElementId::Name(format!("probe-form-tab-{tab:?}").into()))
                    .px_2p5()
                    .py_1()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_xs()
                    .font_medium()
                    .when(active, |this| {
                        this.bg(palette::blue().opacity(0.18))
                            .border_1()
                            .border_color(palette::blue().opacity(0.6))
                            .text_color(cx.theme().foreground)
                    })
                    .when(!active, |this| {
                        this.text_color(palette::idle(cx))
                            .hover(|s| s.bg(palette::surface(cx)).text_color(cx.theme().foreground))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tab;
                        cx.notify();
                    }))
                    .child(SharedString::from(label))
            }))
    }

    fn render_hosts_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.host_filter.read(cx).value().trim().to_lowercase();
        let global_proxy = proxy::global().enabled;
        let mono = cx.theme().mono_font_family.clone();

        let mut rows: Vec<(Host, SharedString)> = Vec::new();
        for group in &self.host_groups {
            for host in &group.hosts {
                if !query.is_empty() {
                    let hay = format!(
                        "{} {} {} {}",
                        host.name, host.hostname, group.name, host.platform
                    )
                    .to_lowercase();
                    if !hay.contains(&query) {
                        continue;
                    }
                }
                rows.push((host.clone(), group.name.clone()));
            }
        }

        v_flex()
            .w_full()
            .gap_2p5()
            .child(
                div()
                    .text_xs()
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(t!("probe.dialog_hosts_hint"))),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.host_filter).small().cleanable(true)),
                    )
                    .when(!self.selected_hosts.is_empty(), |row| {
                        row.child(
                            Button::new("probe-dialog-clear-hosts")
                                .ghost()
                                .small()
                                .label(t!("probe.dialog_clear_selection"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.selected_hosts.clear();
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(if rows.is_empty() {
                div()
                    .py_6()
                    .text_center()
                    .text_xs()
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(t!("probe.dialog_no_saved_hosts")))
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .max_h(LIST_MAX_HEIGHT)
                    .overflow_y_scrollbar()
                    .child(v_flex().w_full().gap_1p5().children(rows.into_iter().map(
                        |(host, group_name)| {
                            let checked = self.selected_hosts.contains(&host.id);
                            let id = host.id.clone();
                            let id_cb = host.id.clone();
                            let link = ProbeLinkKind::from_host(&host, global_proxy);
                            let tone = link_badge_tone(link, cx);
                            let addr: SharedString = format!(
                                "{} · {} · {}",
                                host.address(),
                                group_name,
                                host.kind.label()
                            )
                            .into();
                            h_flex()
                                .id(ElementId::Name(
                                    format!("probe-pick-host-{}", host.id).into(),
                                ))
                                .w_full()
                                .px_2p5()
                                .py_2()
                                .rounded(px(6.))
                                .bg(if checked {
                                    palette::blue().opacity(0.12)
                                } else {
                                    cx.theme().secondary.opacity(0.4)
                                })
                                .border_1()
                                .border_color(if checked {
                                    palette::blue().opacity(0.55)
                                } else {
                                    cx.theme().border
                                })
                                .cursor_pointer()
                                .items_center()
                                .gap_2p5()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.selected_hosts.remove(&id) {
                                        this.selected_hosts.insert(id.clone());
                                    }
                                    cx.notify();
                                }))
                                .child(
                                    Checkbox::new(ElementId::Name(
                                        format!("probe-pick-cb-{}", host.id).into(),
                                    ))
                                    .checked(checked)
                                    .on_click(cx.listener(
                                        move |this, next: &bool, _, cx| {
                                            cx.stop_propagation();
                                            if *next {
                                                this.selected_hosts.insert(id_cb.clone());
                                            } else {
                                                this.selected_hosts.remove(&id_cb);
                                            }
                                            cx.notify();
                                        },
                                    )),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .font_medium()
                                                .text_color(cx.theme().foreground)
                                                .child(host.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .font_family(mono.clone())
                                                .text_size(px(10.5))
                                                .text_color(palette::idle(cx))
                                                .child(addr),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(2.))
                                        .rounded(px(4.))
                                        .bg(tone.opacity(0.14))
                                        .font_family(mono.clone())
                                        .text_size(px(10.))
                                        .text_color(tone)
                                        .child(link.label()),
                                )
                        },
                    )))
                    .into_any_element()
            })
    }

    fn render_net_probe_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(field_label(t!("probe.dialog_probe_name"), cx))
                    .child(Input::new(&self.probe_name).small()),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(field_label(t!("probe.dialog_probe_target"), cx))
                    .child(Input::new(&self.probe_target).small()),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(field_label(t!("probe.dialog_probe_proto"), cx))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .children(NetProbeKind::ALL.into_iter().map(|kind| {
                                let active = self.probe_kind == kind;
                                pill_choice(
                                    ElementId::Name(format!("probe-kind-{kind:?}").into()),
                                    kind.label(),
                                    active,
                                    cx,
                                    cx.listener(move |this, _, _, cx| {
                                        this.probe_kind = kind;
                                        cx.notify();
                                    }),
                                )
                            })),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(field_label(t!("probe.dialog_probe_interval"), cx))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .children([15u32, 30, 60, 120].into_iter().map(|secs| {
                                let active = self.probe_interval_secs == secs;
                                pill_choice(
                                    ElementId::Name(format!("probe-iv-{secs}").into()),
                                    format!("{secs}s").into(),
                                    active,
                                    cx,
                                    cx.listener(move |this, _, _, cx| {
                                        this.probe_interval_secs = secs;
                                        cx.notify();
                                    }),
                                )
                            })),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(field_label(t!("probe.dialog_probe_vantage"), cx))
                    .child(h_flex().flex_wrap().gap_1p5().children(
                        VantageMode::ALL.into_iter().map(|mode| {
                            let active = self.probe_vantage == mode;
                            pill_choice(
                                ElementId::Name(format!("probe-vantage-{mode:?}").into()),
                                mode.label(),
                                active,
                                cx,
                                cx.listener(move |this, _, _, cx| {
                                    this.probe_vantage = mode;
                                    cx.notify();
                                }),
                            )
                        }),
                    )),
            )
    }

    fn render_policy_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.policy;
        v_flex()
            .w_full()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(t!("probe.dialog_policy_hint"))),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(field_label(t!("probe.dialog_interval_secs"), cx))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .children([2u32, 3, 5, 10, 15].into_iter().map(|secs| {
                                let active = p.interval_secs == secs;
                                pill_choice(
                                    ElementId::Name(format!("policy-iv-{secs}").into()),
                                    format!("{secs}s").into(),
                                    active,
                                    cx,
                                    cx.listener(move |this, _, _, cx| {
                                        this.policy.interval_secs = secs;
                                        cx.notify();
                                    }),
                                )
                            })),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(field_label(t!("probe.dialog_concurrency"), cx))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .children([4usize, 8, 12, 16].into_iter().map(|conc| {
                                let active = p.max_concurrency == conc;
                                pill_choice(
                                    ElementId::Name(format!("policy-conc-{conc}").into()),
                                    format!("{conc}").into(),
                                    active,
                                    cx,
                                    cx.listener(move |this, _, _, cx| {
                                        this.policy.max_concurrency = conc;
                                        cx.notify();
                                    }),
                                )
                            })),
                    ),
            )
            .child(policy_switch_row(
                "policy-reuse-sessions",
                t!("probe.dialog_reuse_sessions"),
                t!("probe.dialog_reuse_sessions_desc"),
                p.reuse_active_sessions,
                cx,
                cx.listener(|this, checked: &bool, _, cx| {
                    this.policy.reuse_active_sessions = *checked;
                    cx.notify();
                }),
            ))
            .child(policy_switch_row(
                "policy-bg-monitor",
                t!("probe.dialog_bg_monitor"),
                t!("probe.dialog_bg_monitor_desc"),
                p.background_monitor,
                cx,
                cx.listener(|this, checked: &bool, _, cx| {
                    this.policy.background_monitor = *checked;
                    cx.notify();
                }),
            ))
            .child(policy_switch_row(
                "policy-auto-geo",
                t!("probe.dialog_auto_geo"),
                t!("probe.dialog_auto_geo_desc"),
                p.auto_geo,
                cx,
                cx.listener(|this, checked: &bool, _, cx| {
                    this.policy.auto_geo = *checked;
                    cx.notify();
                }),
            ))
    }
}

impl Render for ProbeFormDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap_3()
            .child(self.render_tabs(cx))
            .child(match self.tab {
                ProbeFormTab::Hosts => self.render_hosts_tab(cx).into_any_element(),
                ProbeFormTab::NetProbe => self.render_net_probe_tab(cx).into_any_element(),
                ProbeFormTab::Policy => self.render_policy_tab(cx).into_any_element(),
            })
    }
}

fn field_label(text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .font_medium()
        .text_color(palette::idle(cx))
        .child(text.into())
}

fn pill_choice(
    id: ElementId,
    label: SharedString,
    active: bool,
    cx: &App,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px_2p5()
        .py_1()
        .rounded(px(5.))
        .cursor_pointer()
        .text_xs()
        .border_1()
        .when(active, |this| {
            this.bg(palette::blue().opacity(0.18))
                .border_color(palette::blue().opacity(0.65))
                .text_color(cx.theme().foreground)
                .font_medium()
        })
        .when(!active, |this| {
            this.bg(cx.theme().secondary.opacity(0.4))
                .border_color(cx.theme().border)
                .text_color(palette::idle(cx))
                .hover(|s| s.bg(palette::surface(cx)).text_color(cx.theme().foreground))
        })
        .on_click(on_click)
        .child(label)
}

fn policy_switch_row(
    id: &'static str,
    title: impl Into<SharedString>,
    desc: impl Into<SharedString>,
    checked: bool,
    cx: &App,
    on_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .px_2p5()
        .py_2()
        .rounded(px(6.))
        .bg(cx.theme().secondary.opacity(0.4))
        .border_1()
        .border_color(cx.theme().border)
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_xs()
                        .font_medium()
                        .text_color(cx.theme().foreground)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(palette::idle(cx))
                        .child(desc.into()),
                ),
        )
        .child(Switch::new(id).checked(checked).small().on_click(on_change))
}
