//! 全球监测左侧边栏视图（[`ProbeView`]）。
//!
//! 与 [`super::ClashView`] 同构：左侧边栏负责高密度速览、按地域/状态筛选与快速切换，
//! 中心 Dock 区域只开一块单例 [`GlobalProbePanel`] 大盘。点击任意主机行即在中心大盘
//! 滑出该节点的详情抽屉；点击行尾 `>_` 图标可直接打开该主机的 SSH 终端。

use std::{rc::Rc, sync::Arc};

use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _, StyledExt as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dock::{DockArea, DockPlacement, panel_handle},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::ContextMenuExt as _,
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, ElementId, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
    prelude::FluentBuilder as _, px, relative, rgb,
};
use rust_i18n::t;

use super::{SidebarView, collapse_button, view_header};
use crate::{
    host::HostGroup,
    probe::{GlobalProbeSnapshot, NodeStatus, ProbeNodeSnapshot, ProbeRegion},
    service::ProbeService,
    ui::{
        cards::{link_badge_tone, probe_rtt_color, status_dot_color},
        dialogs::{ProbeFormDialog, ProbeFormTab},
        menus::{ProbeNodeAction, ProbeNodeActionHandler, ProbeNodeMenu},
        panels::{GlobalProbePanel, GlobalProbePanelEvent, RegionFilter},
        theme::{AppIcon, palette},
    },
};

/// 侧边栏对外事件，由 [`crate::ui::Workspace`] 承接。
#[derive(Clone, Debug)]
pub enum ProbeViewEvent {
    Collapse,
    OpenHost(SharedString),
    OpenHostSftp(SharedString),
}

pub struct ProbeView {
    service: ProbeService,
    snapshot: Arc<GlobalProbeSnapshot>,
    host_groups: Vec<HostGroup>,
    panel: Option<Entity<GlobalProbePanel>>,
    search: Entity<InputState>,
    region: RegionFilter,
    selected: Option<SharedString>,
    dock_area: WeakEntity<DockArea>,
    focus_handle: FocusHandle,
}

impl EventEmitter<ProbeViewEvent> for ProbeView {}

impl ProbeView {
    pub fn new(
        service: ProbeService,
        dock_area: WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("probe.search_placeholder")));
        cx.subscribe(&search, |this, _, _: &InputEvent, cx| {
            let query = this.search.read(cx).value();
            if let Some(panel) = this.panel.as_ref() {
                let region = this.region;
                panel.update(cx, |p, cx| p.sync_filter(region, query, cx));
            }
            cx.notify();
        })
        .detach();

        let snapshot = service.snapshot();
        let mut rx = service.subscribe();
        let svc_watch = service.clone();
        cx.spawn_in(window, async move |view, cx| {
            while rx.changed().await.is_ok() {
                let next = svc_watch.snapshot();
                if view
                    .update(cx, |this, cx| {
                        this.snapshot = next;
                        if let Some(sel) = this.selected.as_ref()
                            && !this.snapshot.nodes.iter().any(|n| &n.host_id == sel)
                        {
                            this.selected = None;
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        Self {
            service,
            snapshot,
            host_groups: Vec::new(),
            panel: None,
            search,
            region: RegionFilter::All,
            selected: None,
            dock_area,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn service(&self) -> ProbeService {
        self.service.clone()
    }

    /// 活跃且未静默的告警数量，供左活动栏画数字角标。
    pub fn active_alert_count(&self) -> usize {
        self.snapshot.alerts.iter().filter(|a| !a.muted).count()
    }

    /// 同步本机主机库的最新主机分组。
    pub fn set_host_groups(&mut self, groups: Vec<HostGroup>, cx: &mut Context<Self>) {
        self.service.sync_host_groups(&groups);
        self.host_groups = groups;
        self.snapshot = self.service.snapshot();
        cx.notify();
    }

    /// 在中心区打开或激活单例 [`GlobalProbePanel`]。
    pub fn ensure_panel_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = match self.panel.clone() {
            Some(panel) => panel,
            None => {
                let panel = cx.new(|cx| {
                    GlobalProbePanel::new(self.service.clone(), self.dock_area.clone(), window, cx)
                });
                cx.subscribe_in(
                    &panel,
                    window,
                    |this, _, event: &GlobalProbePanelEvent, window, cx| match event {
                        GlobalProbePanelEvent::OpenHost(id) => {
                            cx.emit(ProbeViewEvent::OpenHost(id.clone()));
                        }
                        GlobalProbePanelEvent::OpenHostSftp(id) => {
                            cx.emit(ProbeViewEvent::OpenHostSftp(id.clone()));
                        }
                        GlobalProbePanelEvent::OpenConfigDialog(tab) => {
                            this.open_config_dialog(*tab, window, cx);
                        }
                    },
                )
                .detach();
                self.panel = Some(panel.clone());
                panel
            }
        };

        let Some(area) = self.dock_area.upgrade() else {
            return;
        };
        let handle = panel_handle(panel);
        let id = handle.panel_id(cx);
        area.update(cx, |area, cx| {
            if area.panel(id).is_some() {
                area.select_panel(id, window, cx);
            } else {
                area.add_panel_view(handle, DockPlacement::Center, None, window, cx);
            }
        });
    }

    /// 打开配置弹窗（仅本机主机选择 / 网络拨测 / 采集策略）。
    pub fn open_config_dialog(
        &self,
        tab: ProbeFormTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        ProbeFormDialog::open(
            self.service.clone(),
            self.host_groups.clone(),
            tab,
            window,
            cx,
        );
    }

    fn select_node(&mut self, host_id: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = Some(host_id.clone());
        self.ensure_panel_open(window, cx);
        if let Some(panel) = self.panel.as_ref() {
            panel.update(cx, |p, cx| p.focus_node(host_id, cx));
        }
        cx.notify();
    }

    fn remove_host(
        &mut self,
        host_id: SharedString,
        host_name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected.as_ref() == Some(&host_id) {
            self.selected = None;
        }
        let service = self.service.clone();
        cx.spawn_in(window, async move |_, cx| {
            let res = service.remove_monitored_host(&host_id).await;
            let _ = cx.update(|window, cx| match res {
                Ok(true) => {
                    window.push_notification(t!("probe.toast_host_removed", name => host_name), cx)
                }
                Ok(false) => {}
                Err(err) => window.push_notification(format!("{err:#}"), cx),
            });
        })
        .detach();
        cx.notify();
    }

    fn set_region(&mut self, region: RegionFilter, cx: &mut Context<Self>) {
        self.region = region;
        let query = self.search.read(cx).value();
        if let Some(panel) = self.panel.as_ref() {
            panel.update(cx, |p, cx| p.sync_filter(region, query, cx));
        }
        cx.notify();
    }

    fn filtered_nodes(&self, cx: &App) -> Vec<&ProbeNodeSnapshot> {
        let q = self.search.read(cx).value().trim().to_lowercase();
        self.snapshot
            .nodes
            .iter()
            .filter(|n| match self.region {
                RegionFilter::All => true,
                RegionFilter::Apac => n.geo.region == ProbeRegion::Apac,
                RegionFilter::Cn => n.geo.region == ProbeRegion::Cn,
                RegionFilter::Eu => n.geo.region == ProbeRegion::Eu,
                RegionFilter::Na => n.geo.region == ProbeRegion::Na,
                RegionFilter::AlertOnly => {
                    matches!(n.status, NodeStatus::Warn | NodeStatus::Offline)
                }
            })
            .filter(|n| {
                if q.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {} {} {}",
                    n.name, n.geo.city, n.geo.country_code, n.hostname, n.group_name
                )
                .to_lowercase();
                hay.contains(&q)
            })
            .collect()
    }

    fn render_node_row(&self, n: &ProbeNodeSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let selected = self.selected.as_ref() == Some(&n.host_id);
        let id_sel = n.host_id.clone();
        let id_ssh = n.host_id.clone();
        let id_remove = n.host_id.clone();
        let name_remove = n.name.clone();
        let id_menu = n.host_id.clone();
        let name_menu = n.name.clone();
        let view_menu = cx.weak_entity();
        let menu_handler: ProbeNodeActionHandler = Rc::new(move |action, window, cx| {
            let _ = view_menu.update(cx, |this, cx| match action {
                ProbeNodeAction::ViewDetail => this.select_node(id_menu.clone(), window, cx),
                ProbeNodeAction::OpenSsh => cx.emit(ProbeViewEvent::OpenHost(id_menu.clone())),
                ProbeNodeAction::OpenSftp => cx.emit(ProbeViewEvent::OpenHostSftp(id_menu.clone())),
                ProbeNodeAction::Remove => {
                    this.remove_host(id_menu.clone(), name_menu.clone(), window, cx)
                }
            });
        });
        let rtt_txt: SharedString = match (n.status, n.rtt_ms) {
            (NodeStatus::Offline, _) => t!("probe.status_offline").into(),
            (_, Some(ms)) => format!("{ms}ms").into(),
            (_, None) => "…".into(),
        };

        h_flex()
            .id(ElementId::Name(
                format!("probe-sb-item-{}", n.host_id).into(),
            ))
            .w_full()
            .h(px(44.))
            .px_2()
            .gap_2()
            .rounded(px(6.))
            .items_center()
            .cursor_pointer()
            .when(selected, |this| this.bg(palette::selected_row()))
            .when(!selected, |this| this.hover(|s| s.bg(palette::surface(cx))))
            .when(n.status == NodeStatus::Offline, |this| this.opacity(0.66))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_node(id_sel.clone(), window, cx);
            }))
            // 国别码角标 + 状态点
            .child(
                div()
                    .relative()
                    .w(px(26.))
                    .h(px(20.))
                    .flex_shrink_0()
                    .rounded(px(4.))
                    .bg(palette::recessed(cx))
                    .border_1()
                    .border_color(cx.theme().border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(mono.clone())
                    .text_size(px(9.5))
                    .font_semibold()
                    .text_color(cx.theme().foreground)
                    .child(n.geo.country_code.clone())
                    .child(
                        div()
                            .absolute()
                            .right(px(-2.5))
                            .bottom(px(-2.5))
                            .size(px(7.))
                            .rounded_full()
                            .bg(status_dot_color(n.status, cx)),
                    ),
            )
            // 节点名 + 路径徽章 + 城市 + CPU/RAM 微型条
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(cx.theme().foreground)
                                    .child(n.name.clone()),
                            )
                            .when(!n.link_kind.is_direct(), |row| {
                                let tone = link_badge_tone(n.link_kind, cx);
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1()
                                        .rounded(px(3.))
                                        .bg(tone.opacity(0.14))
                                        .font_family(mono.clone())
                                        .text_size(px(9.))
                                        .text_color(tone)
                                        .child(n.link_kind.label()),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .mt(px(2.))
                            .items_center()
                            .gap_1p5()
                            .text_size(px(10.5))
                            .text_color(palette::idle(cx))
                            .child(div().truncate().child(if n.geo.city.is_empty() {
                                n.group_name.clone()
                            } else {
                                n.geo.city.clone()
                            }))
                            .when(n.status != NodeStatus::Offline, |row| {
                                row.child(
                                    h_flex()
                                        .w(px(52.))
                                        .flex_shrink_0()
                                        .gap(px(3.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .h(px(3.))
                                                .rounded_full()
                                                .bg(cx.theme().border)
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(relative(
                                                            (n.cpu_percent / 100.0).clamp(0., 1.),
                                                        ))
                                                        .bg(if n.cpu_percent >= 85.0 {
                                                            rgb(0xd0605e).into()
                                                        } else {
                                                            palette::teal()
                                                        }),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .h(px(3.))
                                                .rounded_full()
                                                .bg(cx.theme().border)
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(relative(
                                                            (n.mem_percent / 100.0).clamp(0., 1.),
                                                        ))
                                                        .bg(palette::sky()),
                                                ),
                                        ),
                                )
                            }),
                    ),
            )
            // 右侧：RTT + 快捷 SSH / 移出监测图标
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_0p5()
                    .child(
                        div()
                            .mr_0p5()
                            .font_family(mono)
                            .text_size(px(11.))
                            .text_color(probe_rtt_color(n.rtt_ms, cx))
                            .child(rtt_txt),
                    )
                    .child(
                        Button::new(ElementId::Name(
                            format!("probe-sb-ssh-{}", n.host_id).into(),
                        ))
                        .ghost()
                        .xsmall()
                        .icon(AppIcon::Terminal)
                        .tooltip(t!("probe.btn_open_ssh"))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            cx.emit(ProbeViewEvent::OpenHost(id_ssh.clone()));
                        })),
                    )
                    .child(
                        Button::new(ElementId::Name(
                            format!("probe-sb-remove-{}", n.host_id).into(),
                        ))
                        .ghost()
                        .xsmall()
                        .icon(AppIcon::Trash)
                        .tooltip(t!("probe.btn_remove_host"))
                        .accessibility_id(t!("probe.btn_remove_host"))
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.remove_host(
                                    id_remove.clone(),
                                    name_remove.clone(),
                                    window,
                                    cx,
                                );
                            },
                        )),
                    ),
            )
            .context_menu(ProbeNodeMenu::items_for(Some(menu_handler)))
    }
}

impl Focusable for ProbeView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ProbeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let nodes = &self.snapshot.nodes;
        let alive = nodes
            .iter()
            .filter(|n| matches!(n.status, NodeStatus::Online | NodeStatus::Warn))
            .count();
        let warn = nodes
            .iter()
            .filter(|n| n.status == NodeStatus::Warn)
            .count();
        let down = nodes
            .iter()
            .filter(|n| n.status == NodeStatus::Offline)
            .count();
        let proxied = nodes.iter().filter(|n| !n.link_kind.is_direct()).count();
        let interval = self.service.config().policy.interval_secs;
        let running = self.snapshot.running;
        let mono = cx.theme().mono_font_family.clone();

        let filtered = self.filtered_nodes(cx);
        let chips = [
            (RegionFilter::All, t!("probe.region_all")),
            (RegionFilter::AlertOnly, t!("probe.region_alert")),
            (RegionFilter::Apac, t!("probe.region_apac")),
            (RegionFilter::Cn, t!("probe.region_cn")),
            (RegionFilter::Eu, t!("probe.region_eu")),
            (RegionFilter::Na, t!("probe.region_na")),
        ];

        v_flex()
            .id("probe-sidebar-view")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            // 1. 统一 36px 侧边栏标题行
            .child(
                view_header(SidebarView::Probe, cx)
                    .child(
                        Button::new("probe-sb-add")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .tooltip(t!("probe.btn_select_hosts"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_config_dialog(ProbeFormTab::Hosts, window, cx);
                            })),
                    )
                    .child(
                        Button::new("probe-sb-refresh")
                            .ghost()
                            .xsmall()
                            .icon(IconName::RefreshCw)
                            .tooltip(t!("probe.btn_refresh"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.service.trigger_refresh();
                                window.push_notification(t!("probe.toast_refreshed"), cx);
                            })),
                    )
                    .child(collapse_button().on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(ProbeViewEvent::Collapse);
                    }))),
            )
            // 2. 在线 / 告警 / 离线摘要条 + 暂停/周期切换
            .child(
                h_flex()
                    .flex_shrink_0()
                    .px_2p5()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().sidebar_border.opacity(0.6))
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2p5()
                            .text_size(px(11.))
                            .child(status_pill(
                                palette::green(),
                                alive,
                                t!("probe.status_online"),
                                mono.clone(),
                            ))
                            .child(status_pill(
                                palette::amber(),
                                warn,
                                t!("probe.status_warn"),
                                mono.clone(),
                            ))
                            .child(status_pill(
                                rgb(0xd0605e).into(),
                                down,
                                t!("probe.status_offline"),
                                mono.clone(),
                            )),
                    )
                    .child(
                        Button::new("probe-sb-pause")
                            .ghost()
                            .xsmall()
                            .icon(if running {
                                IconName::Pause
                            } else {
                                IconName::Play
                            })
                            .label(format!("{interval}s"))
                            .on_click(cx.listener(|this, _, _, _| {
                                this.service.set_running(!this.service.is_running());
                            })),
                    ),
            )
            // 3. 搜索框 + 地域筛选片
            .child(
                v_flex()
                    .flex_shrink_0()
                    .px_2p5()
                    .py_2()
                    .gap_1p5()
                    .child(Input::new(&self.search).small().cleanable(true))
                    .child(h_flex().flex_wrap().gap_1().children(chips.into_iter().map(
                        |(filter, label)| {
                            let active = self.region == filter;
                            div()
                                .id(ElementId::Name(format!("probe-sb-chip-{filter:?}").into()))
                                .px_1p5()
                                .py(px(2.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .text_size(px(11.))
                                .border_1()
                                .when(active, |this| {
                                    this.bg(palette::blue().opacity(0.18))
                                        .border_color(palette::blue().opacity(0.55))
                                        .text_color(cx.theme().foreground)
                                })
                                .when(!active, |this| {
                                    this.bg(palette::surface(cx))
                                        .border_color(gpui_kit::transparent_black())
                                        .text_color(palette::idle(cx))
                                        .hover(|s| s.text_color(cx.theme().foreground))
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_region(filter, cx);
                                }))
                                .child(SharedString::from(label))
                        },
                    ))),
            )
            // 4. 按地域分组的节点列表
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .px_1p5()
                    .pb_2()
                    .child(if self.snapshot.nodes.is_empty() {
                        v_flex()
                            .w_full()
                            .py_8()
                            .px_3()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .text_center()
                                    .text_color(palette::idle(cx))
                                    .child(SharedString::from(t!("probe.empty_title"))),
                            )
                            .child(
                                Button::new("probe-sb-empty-pick")
                                    .primary()
                                    .xsmall()
                                    .icon(IconName::Plus)
                                    .label(t!("probe.btn_select_hosts"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_config_dialog(ProbeFormTab::Hosts, window, cx);
                                    })),
                            )
                            .into_any_element()
                    } else if filtered.is_empty() {
                        div()
                            .py_8()
                            .text_center()
                            .text_xs()
                            .text_color(palette::idle(cx))
                            .child(SharedString::from(t!("probe.empty_filtered")))
                            .into_any_element()
                    } else {
                        let mut sections = v_flex().w_full().gap_0p5();
                        for region in ProbeRegion::ALL {
                            let group_items: Vec<&ProbeNodeSnapshot> = filtered
                                .iter()
                                .copied()
                                .filter(|n| n.geo.region == region)
                                .collect();
                            if group_items.is_empty() {
                                continue;
                            }
                            sections = sections.child(
                                h_flex()
                                    .px_2()
                                    .pt_2()
                                    .pb_1()
                                    .items_center()
                                    .justify_between()
                                    .text_size(px(11.))
                                    .text_color(palette::idle(cx))
                                    .child(region.label())
                                    .child(
                                        div().font_family(mono.clone()).text_size(px(10.)).child(
                                            SharedString::from(group_items.len().to_string()),
                                        ),
                                    ),
                            );
                            for node in group_items {
                                sections = sections.child(self.render_node_row(node, cx));
                            }
                        }
                        sections.into_any_element()
                    }),
            )
            // 5. 侧栏底部采集策略条
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(36.))
                    .px_2p5()
                    .border_t_1()
                    .border_color(cx.theme().sidebar_border)
                    .items_center()
                    .justify_between()
                    .text_size(px(11.))
                    .text_color(palette::idle(cx))
                    .child(
                        div()
                            .font_family(mono)
                            .truncate()
                            .child(SharedString::from(t!(
                                "probe.footer_summary",
                                total => nodes.len(),
                                proxied => proxied
                            ))),
                    )
                    .child(
                        Button::new("probe-sb-policy")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Settings)
                            .label(t!("probe.btn_policy"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_config_dialog(ProbeFormTab::Policy, window, cx);
                            })),
                    ),
            )
    }
}

fn status_pill(
    color: gpui_kit::Hsla,
    count: usize,
    label: impl Into<SharedString>,
    mono: SharedString,
) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_1()
        .child(div().size(px(6.)).rounded_full().bg(color))
        .child(
            div()
                .font_family(mono)
                .font_semibold()
                .child(SharedString::from(count.to_string())),
        )
        .child(label.into())
}
