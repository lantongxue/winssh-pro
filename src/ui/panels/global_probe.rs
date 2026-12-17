//! 全球监测中心大盘（单例 Dock 面板）。
//!
//! 对齐视觉稿 `design/sketches/global_probe.html`（V2 本机主机直采版）：
//! - 顶栏：实时脉冲 + 三主页签（节点大盘 / 网络拨测 / 告警事件）+ 刷新 / 采集策略 / 选择主机；
//! - **节点大盘**：4 格核心 KPI + 可折叠世界点阵态势图（[`WorldMapElement`]）+ 地域/排序/视图切换
//!   （卡片墙 & 定高虚拟列表紧凑表格）；
//! - **网络拨测**：全球即时多点并发速测 + 持续可用性 48 格状态条 + 多地延迟对比 `AreaChart`；
//! - **告警事件**：活跃告警一键连终端排查 / 静默 1h + 阈值规则开关 + 事件时间线；
//! - **右侧滑出节点详情抽屉**：点击任意节点滑出，不炸 Dock 标签栏，含 IP 脱敏点显、一键 SSH/SFTP、
//!   离线地理预设覆盖、CPU/每核/内存/双色网速/RTT 实时面积图、磁盘与开机累计收发。

use std::{
    collections::HashSet,
    rc::Rc,
    sync::Arc,
};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    VirtualListScrollHandle, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    chart::AreaChart,
    dock::{BasePanel, DockArea, Panel, PanelEvent, TabGroup},
    h_flex,
    input::{Input, InputState},
    menu::ContextMenuExt as _,
    scroll::{ScrollableElement as _, ScrollbarAxis},
    switch::Switch,
    v_flex, v_virtual_list,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, EventEmitter, FocusHandle,
    Focusable, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point, Render,
    SharedString, Size, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
    linear_color_stop, linear_gradient, prelude::FluentBuilder as _, px, relative, rgb, size,
    transparent_black,
};
use rust_i18n::t;

use crate::{
    probe::{
        ActiveAlert, AlertSeverity, GlobalProbeSnapshot, NetProbeKind, NetProbeSnapshot,
        NodeStatus, ProbeGeo, ProbeNodeSnapshot, ProbeRegion, UptimeSlotState, VantageMode,
        VantageProbeResult, preset_cities,
    },
    service::ProbeService,
    ui::{
        bars::format_rate,
        cards::{
            ProbeNodeCard, format_boot_bytes, link_badge_tone, probe_rtt_color, status_dot_color,
        },
        dialogs::ProbeFormTab,
        elements::{MapPin, WorldMapElement},
        menus::{ProbeNodeAction, ProbeNodeActionHandler, ProbeNodeMenu},
        theme::{AppIcon, palette},
    },
};

const TAB_DOT_SIZE: Pixels = px(7.);
const MAP_STAGE_HEIGHT: Pixels = px(236.);
const TABLE_ROW_HEIGHT: Pixels = px(38.);
const DRAWER_WIDTH: Pixels = px(460.);

/// 折线图与多地对比曲线配色轮盘。
const SERIES_COLORS: [u32; 6] = [
    0x43c1a0, // teal
    0x4c8dc0, // sky
    0xd9a03c, // amber
    0xc27e65, // coral
    0xe42b87, // magenta
    0x29c231, // green
];

/// 主页签。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeMainTab {
    Fleet,
    Network,
    Alerts,
}

/// 节点大盘展示形态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FleetViewMode {
    Cards,
    Table,
}

/// 地域与异常筛选。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionFilter {
    All,
    Apac,
    Cn,
    Eu,
    Na,
    AlertOnly,
}

/// 排序字段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeSort {
    Status,
    Rtt,
    Cpu,
    Throughput,
    Name,
}

impl NodeSort {
    fn next(self) -> Self {
        match self {
            Self::Status => Self::Rtt,
            Self::Rtt => Self::Cpu,
            Self::Cpu => Self::Throughput,
            Self::Throughput => Self::Name,
            Self::Name => Self::Status,
        }
    }

    fn label(self) -> SharedString {
        match self {
            Self::Status => t!("probe.sort_status"),
            Self::Rtt => t!("probe.sort_rtt"),
            Self::Cpu => t!("probe.sort_cpu"),
            Self::Throughput => t!("probe.sort_throughput"),
            Self::Name => t!("probe.sort_name"),
        }
        .into()
    }
}

/// 面板对外事件，交由宿主 [`crate::ui::Workspace`] 处理。
#[derive(Clone, Debug)]
pub enum GlobalProbePanelEvent {
    OpenHost(SharedString),
    OpenHostSftp(SharedString),
    OpenConfigDialog(ProbeFormTab),
}

#[derive(Clone)]
struct SinglePoint {
    label: SharedString,
    val: f64,
}

#[derive(Clone)]
struct DualPoint {
    label: SharedString,
    a: f64,
    b: f64,
}

#[derive(Clone)]
struct MultiSeriesPoint {
    label: SharedString,
    values: Vec<f64>,
}

/// 全球监测中心大盘面板。
pub struct GlobalProbePanel {
    service: ProbeService,
    snapshot: Arc<GlobalProbeSnapshot>,
    dock_area: WeakEntity<DockArea>,
    focus_handle: FocusHandle,
    main_tab: ProbeMainTab,
    fleet_view: FleetViewMode,
    region: RegionFilter,
    sort_by: NodeSort,
    search_filter: SharedString,
    map_collapsed: bool,
    hovered_pin: Option<(SharedString, Point<Pixels>)>,
    // 紧凑表格虚拟列表状态
    table_rows: Vec<ProbeNodeSnapshot>,
    table_sizes: Rc<Vec<Size<Pixels>>>,
    table_scroll: VirtualListScrollHandle,
    // 详情抽屉状态
    drawer_host_id: Option<SharedString>,
    ip_revealed: bool,
    geo_picker_open: bool,
    // 网络拨测页状态
    instant_proto: NetProbeKind,
    instant_vantage: VantageMode,
    instant_target: Entity<InputState>,
    instant_probing: bool,
    instant_results: Vec<VantageProbeResult>,
    selected_monitor_id: Option<SharedString>,
    hidden_vantages: HashSet<SharedString>,
}

impl EventEmitter<PanelEvent> for GlobalProbePanel {}
impl EventEmitter<GlobalProbePanelEvent> for GlobalProbePanel {}

impl GlobalProbePanel {
    pub fn new(
        service: ProbeService,
        dock_area: WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let snapshot = service.snapshot();
        let instant_target = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("probe.instant_target_placeholder"))
                .default_value("api.github.com:443")
        });

        // 订阅后台运行时快照变化，有新采样即刷新界面（零空转轮询）。
        let mut rx = service.subscribe();
        let svc_for_watch = service.clone();
        cx.spawn_in(window, async move |panel, cx| {
            while rx.changed().await.is_ok() {
                let next = svc_for_watch.snapshot();
                let updated = panel.update(cx, |this, cx| {
                    this.snapshot = next;
                    if let Some(id) = this.drawer_host_id.as_ref()
                        && !this.snapshot.nodes.iter().any(|n| &n.host_id == id)
                    {
                        this.drawer_host_id = None;
                        this.geo_picker_open = false;
                    }
                    if let Some((id, _)) = this.hovered_pin.as_ref()
                        && !this.snapshot.nodes.iter().any(|n| &n.host_id == id)
                    {
                        this.hovered_pin = None;
                    }
                    this.rebuild_table_rows();
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();

        let mut this = Self {
            service,
            snapshot,
            dock_area,
            focus_handle: cx.focus_handle(),
            main_tab: ProbeMainTab::Fleet,
            fleet_view: FleetViewMode::Cards,
            region: RegionFilter::All,
            sort_by: NodeSort::Status,
            search_filter: SharedString::default(),
            map_collapsed: false,
            hovered_pin: None,
            table_rows: Vec::new(),
            table_sizes: Rc::new(Vec::new()),
            table_scroll: VirtualListScrollHandle::new(),
            drawer_host_id: None,
            ip_revealed: false,
            geo_picker_open: false,
            instant_proto: NetProbeKind::Tcp,
            instant_vantage: VantageMode::AllNodes,
            instant_target,
            instant_probing: false,
            instant_results: Vec::new(),
            selected_monitor_id: None,
            hidden_vantages: HashSet::new(),
        };
        this.rebuild_table_rows();
        this
    }

    /// 供侧边栏点击节点时调用：聚焦指定节点并滑出详情抽屉。
    pub fn focus_node(&mut self, host_id: SharedString, cx: &mut Context<Self>) {
        self.drawer_host_id = Some(host_id);
        self.ip_revealed = false;
        self.geo_picker_open = false;
        cx.notify();
    }

    /// 供侧边栏同步搜索词或地域筛选。
    pub fn sync_filter(&mut self, region: RegionFilter, search: SharedString, cx: &mut Context<Self>) {
        self.region = region;
        self.search_filter = search;
        self.rebuild_table_rows();
        cx.notify();
    }

    /// 将指定主机移出全球监测列表（不删除本机主机库配置）。
    fn remove_host(
        &mut self,
        host_id: SharedString,
        host_name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.drawer_host_id.as_ref() == Some(&host_id) {
            self.drawer_host_id = None;
            self.geo_picker_open = false;
        }
        if self
            .hovered_pin
            .as_ref()
            .is_some_and(|(id, _)| id == &host_id)
        {
            self.hovered_pin = None;
        }
        let service = self.service.clone();
        cx.spawn_in(window, async move |_, cx| {
            let res = service.remove_monitored_host(&host_id).await;
            let _ = cx.update(|window, cx| match res {
                Ok(true) => window.push_notification(
                    t!("probe.toast_host_removed", name => host_name),
                    cx,
                ),
                Ok(false) => {}
                Err(err) => window.push_notification(format!("{err:#}"), cx),
            });
        })
        .detach();
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(area) = self.dock_area.upgrade() else {
            return;
        };
        let panel = cx.entity().clone();
        window.defer(cx, move |window, cx| {
            area.update(cx, |area, cx| {
                area.remove_panel(panel, window, cx);
            });
        });
    }

    fn filtered_nodes(&self) -> Vec<ProbeNodeSnapshot> {
        let q = self.search_filter.trim().to_lowercase();
        let mut list: Vec<ProbeNodeSnapshot> = self
            .snapshot
            .nodes
            .iter()
            .filter(|n| match self.region {
                RegionFilter::All => true,
                RegionFilter::Apac => n.geo.region == ProbeRegion::Apac,
                RegionFilter::Cn => n.geo.region == ProbeRegion::Cn,
                RegionFilter::Eu => n.geo.region == ProbeRegion::Eu,
                RegionFilter::Na => n.geo.region == ProbeRegion::Na,
                RegionFilter::AlertOnly => matches!(n.status, NodeStatus::Warn | NodeStatus::Offline),
            })
            .filter(|n| {
                if q.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {} {} {} {} {}",
                    n.name,
                    n.geo.city,
                    n.geo.country_code,
                    n.geo.isp,
                    n.hostname,
                    n.group_name,
                    n.link_kind.label()
                )
                .to_lowercase();
                hay.contains(&q)
            })
            .cloned()
            .collect();

        let status_rank = |s: NodeStatus| match s {
            NodeStatus::Offline => 0u8,
            NodeStatus::Warn => 1,
            NodeStatus::Pending => 2,
            NodeStatus::Online => 3,
        };
        list.sort_by(|a, b| match self.sort_by {
            NodeSort::Status => status_rank(a.status)
                .cmp(&status_rank(b.status))
                .then_with(|| a.rtt_ms.unwrap_or(u32::MAX).cmp(&b.rtt_ms.unwrap_or(u32::MAX))),
            NodeSort::Rtt => a.rtt_ms.unwrap_or(u32::MAX).cmp(&b.rtt_ms.unwrap_or(u32::MAX)),
            NodeSort::Cpu => b
                .cpu_percent
                .partial_cmp(&a.cpu_percent)
                .unwrap_or(std::cmp::Ordering::Equal),
            NodeSort::Throughput => (b.net_in_kbps + b.net_out_kbps)
                .partial_cmp(&(a.net_in_kbps + a.net_out_kbps))
                .unwrap_or(std::cmp::Ordering::Equal),
            NodeSort::Name => a.name.cmp(&b.name),
        });
        list
    }

    fn rebuild_table_rows(&mut self) {
        self.table_rows = self.filtered_nodes();
        self.table_sizes = Rc::new(vec![size(px(0.), TABLE_ROW_HEIGHT); self.table_rows.len()]);
    }

    fn run_instant_probe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.instant_probing {
            return;
        }
        let target = self.instant_target.read(cx).value().trim().to_owned();
        if target.is_empty() {
            window.push_notification(t!("probe.instant_target_placeholder"), cx);
            return;
        }
        self.instant_probing = true;
        cx.notify();

        let service = self.service.clone();
        let kind = self.instant_proto;
        let vantage = self.instant_vantage;
        let target_display = target.clone();
        cx.spawn_in(window, async move |panel, cx| {
            let results = service.run_instant_probe(kind, target, vantage).await;
            let count = results.len();
            let _ = panel.update_in(cx, |this, window, cx| {
                this.instant_probing = false;
                this.instant_results = results;
                window.push_notification(
                    t!("probe.toast_instant_done", count => count, target => target_display),
                    cx,
                );
                cx.notify();
            });
        })
        .detach();
    }

    // -----------------------------------------------------------------------
    // Header & Tabs
    // -----------------------------------------------------------------------

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_alerts = self.snapshot.alerts.iter().filter(|a| !a.muted).count();
        let running = self.snapshot.running;
        let sync_text: SharedString = if running {
            t!("probe.updated_at", time => self.snapshot.last_sync_time.as_ref()).into()
        } else {
            t!("probe.paused_label").into()
        };

        h_flex()
            .flex_shrink_0()
            .w_full()
            .px_5()
            .py_3()
            .border_b_1()
            .border_color(cx.theme().border)
            .items_center()
            .justify_between()
            .gap_3()
            .flex_wrap()
            // 左：图标 + 标题 + 脉冲点 + 副标题
            .child(
                h_flex()
                    .items_center()
                    .gap_3()
                    .min_w_0()
                    .child(
                        div()
                            .size(px(34.))
                            .flex_shrink_0()
                            .rounded(px(9.))
                            .bg(palette::teal().opacity(0.12))
                            .border_1()
                            .border_color(palette::teal().opacity(0.28))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::Globe)
                                    .with_size(px(18.))
                                    .text_color(palette::teal()),
                            ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_semibold()
                                            .text_color(cx.theme().foreground)
                                            .child(SharedString::from(t!("probe.panel_title"))),
                                    )
                                    .child(
                                        div()
                                            .size(px(7.))
                                            .rounded_full()
                                            .bg(if running {
                                                palette::green()
                                            } else {
                                                palette::amber()
                                            }),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_size(px(11.5))
                                    .text_color(palette::idle(cx))
                                    .child(SharedString::from(t!("probe.panel_subtitle")))
                                    .child("·")
                                    .child(
                                        div()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .child(sync_text),
                                    ),
                            ),
                    ),
            )
            // 中：3 个主页签
            .child(
                h_flex()
                    .p(px(2.))
                    .gap(px(2.))
                    .rounded(px(7.))
                    .bg(palette::recessed(cx))
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(self.render_main_tab(
                        ProbeMainTab::Fleet,
                        Icon::new(IconName::LayoutDashboard),
                        t!("probe.tab_fleet").into(),
                        0,
                        cx,
                    ))
                    .child(self.render_main_tab(
                        ProbeMainTab::Network,
                        Icon::new(AppIcon::Activity),
                        t!("probe.tab_network").into(),
                        0,
                        cx,
                    ))
                    .child(self.render_main_tab(
                        ProbeMainTab::Alerts,
                        Icon::new(AppIcon::Bell),
                        t!("probe.tab_alerts").into(),
                        active_alerts,
                        cx,
                    )),
            )
            // 右：刷新 / 采集策略 / 选择主机
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Button::new("probe-panel-pause")
                            .ghost()
                            .small()
                            .icon(if running {
                                IconName::Pause
                            } else {
                                IconName::Play
                            })
                            .tooltip(if running {
                                t!("probe.btn_pause")
                            } else {
                                t!("probe.btn_resume")
                            })
                            .on_click(cx.listener(|this, _, _, _| {
                                this.service.set_running(!this.service.is_running());
                            })),
                    )
                    .child(
                        Button::new("probe-panel-refresh")
                            .ghost()
                            .small()
                            .icon(IconName::RefreshCw)
                            .tooltip(t!("probe.btn_refresh"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.service.trigger_refresh();
                                window.push_notification(t!("probe.toast_refreshed"), cx);
                            })),
                    )
                    .child(
                        Button::new("probe-panel-policy")
                            .small()
                            .icon(IconName::Settings)
                            .label(t!("probe.btn_policy"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(GlobalProbePanelEvent::OpenConfigDialog(
                                    ProbeFormTab::Policy,
                                ));
                            })),
                    )
                    .child(
                        Button::new("probe-panel-select-hosts")
                            .primary()
                            .small()
                            .icon(IconName::Plus)
                            .label(t!("probe.btn_select_hosts"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(GlobalProbePanelEvent::OpenConfigDialog(
                                    ProbeFormTab::Hosts,
                                ));
                            })),
                    ),
            )
    }

    fn render_main_tab(
        &self,
        tab: ProbeMainTab,
        icon: Icon,
        label: SharedString,
        badge: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.main_tab == tab;
        h_flex()
            .id(ElementId::Name(format!("probe-mtab-{tab:?}").into()))
            .px_2p5()
            .py_1()
            .gap_1p5()
            .rounded(px(5.))
            .items_center()
            .cursor_pointer()
            .text_xs()
            .font_medium()
            .when(active, |this| {
                this.bg(cx.theme().secondary)
                    .text_color(cx.theme().foreground)
            })
            .when(!active, |this| {
                this.text_color(palette::idle(cx))
                    .hover(|s| s.text_color(cx.theme().foreground))
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.main_tab = tab;
                cx.notify();
            }))
            .child(icon.with_size(px(13.)))
            .child(label)
            .when(badge > 0, |this| {
                this.child(
                    div()
                        .px_1p5()
                        .py(px(1.))
                        .rounded_full()
                        .bg(Hsla::from(rgb(0xd0605e)).opacity(0.18))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(10.))
                        .font_semibold()
                        .text_color(rgb(0xd0605e))
                        .child(SharedString::from(badge.to_string())),
                )
            })
    }

    // -----------------------------------------------------------------------
    // Tab 1: 节点大盘 (Fleet)
    // -----------------------------------------------------------------------

    fn render_fleet_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.snapshot.nodes.is_empty() {
            return self.render_empty_fleet(cx).into_any_element();
        }

        let nodes = &self.snapshot.nodes;
        let total = nodes.len();
        let online = nodes.iter().filter(|n| n.status == NodeStatus::Online).count();
        let warn = nodes.iter().filter(|n| n.status == NodeStatus::Warn).count();
        let offline = nodes
            .iter()
            .filter(|n| n.status == NodeStatus::Offline)
            .count();
        let alive_list: Vec<&ProbeNodeSnapshot> = nodes
            .iter()
            .filter(|n| matches!(n.status, NodeStatus::Online | NodeStatus::Warn))
            .collect();
        let alive_count = alive_list.len();
        let rtts: Vec<u32> = alive_list.iter().filter_map(|n| n.rtt_ms).collect();
        let avg_rtt = if rtts.is_empty() {
            None
        } else {
            Some((rtts.iter().map(|&v| u64::from(v)).sum::<u64>() / rtts.len() as u64) as u32)
        };
        let min_rtt = rtts.iter().copied().min();
        let max_rtt = rtts.iter().copied().max();
        let avg_cpu = if alive_list.is_empty() {
            0.0
        } else {
            alive_list.iter().map(|n| n.cpu_percent).sum::<f32>() / alive_list.len() as f32
        };
        let avg_ram = if alive_list.is_empty() {
            0.0
        } else {
            alive_list.iter().map(|n| n.mem_percent).sum::<f32>() / alive_list.len() as f32
        };
        let peak_cpu = alive_list
            .iter()
            .map(|n| n.cpu_percent)
            .fold(0.0_f32, f32::max);
        let total_vcpu: u32 = nodes.iter().map(|n| n.sysinfo.vcpu).sum();
        let total_ram_gb: f32 = nodes.iter().map(|n| n.mem_total_gb).sum();
        let total_rx_kbps: f32 = alive_list.iter().map(|n| n.net_in_kbps).sum();
        let total_tx_kbps: f32 = alive_list.iter().map(|n| n.net_out_kbps).sum();
        let total_boot_bytes: u64 = nodes
            .iter()
            .map(|n| n.boot_rx_bytes.saturating_add(n.boot_tx_bytes))
            .sum();

        let mono = cx.theme().mono_font_family.clone();
        let pct_ok = if total > 0 {
            online as f32 / total as f32
        } else {
            0.0
        };
        let pct_warn = if total > 0 {
            warn as f32 / total as f32
        } else {
            0.0
        };
        let pct_down = if total > 0 {
            offline as f32 / total as f32
        } else {
            0.0
        };

        let filtered = self.filtered_nodes();

        v_flex()
            .w_full()
            .gap_3p5()
            // 1. 4 格核心 KPI
            .child(
                h_flex()
                    .w_full()
                    .gap_2p5()
                    .child(kpi_card(
                        t!("probe.kpi_online_rate").into(),
                        SharedString::from(format!(
                            "{:.1}%",
                            if total > 0 {
                                alive_count as f32 / total as f32 * 100.0
                            } else {
                                0.0
                            }
                        )),
                        palette::green(),
                        SharedString::from(format!("{alive_count} / {total}")),
                        SharedString::from(format!(
                            "{warn} {} · {offline} {}",
                            t!("probe.status_warn"),
                            t!("probe.status_offline")
                        )),
                        div()
                            .w_full()
                            .h(px(4.))
                            .rounded_full()
                            .bg(palette::recessed(cx))
                            .overflow_hidden()
                            .flex()
                            .child(div().h_full().w(relative(pct_ok)).bg(palette::green()))
                            .child(div().h_full().w(relative(pct_warn)).bg(palette::amber()))
                            .child(div().h_full().w(relative(pct_down)).bg(rgb(0xd0605e)))
                            .into_any_element(),
                        mono.clone(),
                        cx,
                    ))
                    .child(kpi_card(
                        t!("probe.kpi_avg_rtt").into(),
                        t!("probe.kpi_local_direct").into(),
                        palette::teal(),
                        SharedString::from(
                            avg_rtt
                                .map(|ms| format!("{ms} ms"))
                                .unwrap_or_else(|| "—".into()),
                        ),
                        SharedString::from(match (min_rtt, max_rtt) {
                            (Some(lo), Some(hi)) => format!("{lo} ~ {hi} ms"),
                            _ => "—".into(),
                        }),
                        div()
                            .text_size(px(11.))
                            .text_color(palette::idle(cx))
                            .child(SharedString::from(format!(
                                "{} {} · {} {}",
                                t!("probe.status_online"),
                                alive_count,
                                t!("probe.status_offline"),
                                offline
                            )))
                            .into_any_element(),
                        mono.clone(),
                        cx,
                    ))
                    .child(kpi_card(
                        t!("probe.kpi_cluster_load").into(),
                        SharedString::from(format!("{total_vcpu} vCPU · {total_ram_gb:.0} GB")),
                        palette::idle(cx),
                        SharedString::from(format!("{avg_cpu:.1}% / {avg_ram:.1}%")),
                        SharedString::from(format!("Peak {peak_cpu:.1}%")),
                        div()
                            .w_full()
                            .h(px(4.))
                            .rounded_full()
                            .bg(palette::recessed(cx))
                            .overflow_hidden()
                            .flex()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative((avg_cpu / 100.0).clamp(0.0, 1.0)))
                                    .bg(palette::teal()),
                            )
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(
                                        ((avg_ram - avg_cpu).max(0.0) / 100.0).clamp(0.0, 1.0),
                                    ))
                                    .bg(palette::sky().opacity(0.6)),
                            )
                            .into_any_element(),
                        mono.clone(),
                        cx,
                    ))
                    .child(kpi_card(
                        t!("probe.kpi_throughput").into(),
                        t!("probe.kpi_boot_total", size => format_boot_bytes(total_boot_bytes)).into(),
                        palette::idle(cx),
                        SharedString::from(format!(
                            "↓ {} / ↑ {}",
                            format_rate(total_rx_kbps),
                            format_rate(total_tx_kbps)
                        )),
                        SharedString::from(format!(
                            "{} {}",
                            self.service.config().policy.max_concurrency,
                            "SSH"
                        )),
                        div()
                            .text_size(px(11.))
                            .text_color(palette::teal())
                            .child(SharedString::from(format!(
                                "{alive_count} {}",
                                t!("probe.status_online")
                            )))
                            .into_any_element(),
                        mono,
                        cx,
                    )),
            )
            // 2. 可折叠世界点阵地图
            .child(self.render_map_card(cx))
            // 3. 筛选、排序与视图切换工具条
            .child(self.render_fleet_toolbar(cx))
            // 4. 卡片墙或定高虚拟列表紧凑表格
            .child(match self.fleet_view {
                FleetViewMode::Cards => self.render_cards_grid(&filtered, cx),
                FleetViewMode::Table => self.render_compact_table(cx),
            })
            .into_any_element()
    }

    fn render_empty_fleet(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w_full()
            .py_12()
            .px_6()
            .items_center()
            .justify_center()
            .gap_3()
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary.opacity(0.3))
            .border_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .size(px(44.))
                    .rounded(px(12.))
                    .bg(palette::teal().opacity(0.12))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(AppIcon::Radar)
                            .with_size(px(22.))
                            .text_color(palette::teal()),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .font_semibold()
                    .text_color(cx.theme().foreground)
                    .child(SharedString::from(t!("probe.empty_title"))),
            )
            .child(
                div()
                    .max_w(px(440.))
                    .text_xs()
                    .text_center()
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(t!("probe.empty_desc"))),
            )
            .child(
                Button::new("probe-empty-pick-hosts")
                    .primary()
                    .small()
                    .icon(IconName::Plus)
                    .label(t!("probe.btn_select_hosts"))
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(GlobalProbePanelEvent::OpenConfigDialog(ProbeFormTab::Hosts));
                    })),
            )
    }

    fn render_map_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let local = &self.snapshot.local_geo;
        let pins: Vec<MapPin> = self
            .snapshot
            .nodes
            .iter()
            .map(|n| MapPin {
                host_id: n.host_id.clone(),
                lon: n.geo.lon,
                lat: n.geo.lat,
                status: n.status,
                rtt_ms: n.rtt_ms,
                selected: self.drawer_host_id.as_ref() == Some(&n.host_id),
            })
            .collect();

        let hovered_node = self.hovered_pin.as_ref().and_then(|(id, pos)| {
            self.snapshot
                .nodes
                .iter()
                .find(|n| &n.host_id == id)
                .map(|n| (n.clone(), *pos))
        });

        let panel_hover = cx.weak_entity();
        let panel_click = cx.weak_entity();

        div()
            .w_full()
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary.opacity(0.35))
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(36.))
                    .px_3()
                    .items_center()
                    .justify_between()
                    .when(!self.map_collapsed, |this| {
                        this.border_b_1().border_color(cx.theme().border.opacity(0.7))
                    })
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(
                                Icon::new(IconName::Globe)
                                    .with_size(px(14.))
                                    .text_color(palette::teal()),
                            )
                            .child(SharedString::from(t!("probe.map_title"))),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_3()
                            .child(legend_dot(palette::green(), t!("probe.map_legend_ok"), cx))
                            .child(legend_dot(palette::amber(), t!("probe.map_legend_warn"), cx))
                            .child(legend_dot(
                                rgb(0xd0605e).into(),
                                t!("probe.map_legend_down"),
                                cx,
                            ))
                            .child(legend_dot(
                                palette::blue(),
                                t!("probe.map_legend_local"),
                                cx,
                            ))
                            .child(
                                Button::new("probe-map-toggle")
                                    .ghost()
                                    .xsmall()
                                    .label(if self.map_collapsed {
                                        t!("probe.map_expand")
                                    } else {
                                        t!("probe.map_collapse")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.map_collapsed = !this.map_collapsed;
                                        this.hovered_pin = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .when(!self.map_collapsed, |card| {
                card.child(
                    div()
                        .relative()
                        .w_full()
                        .h(MAP_STAGE_HEIGHT)
                        .bg(palette::recessed(cx))
                        .child(
                            WorldMapElement::new(local.lon, local.lat, pins)
                                .hovered(self.hovered_pin.as_ref().map(|(id, _)| id.clone()))
                                .on_hover(move |hit, _, cx| {
                                    let _ = panel_hover.update(cx, |this, cx| {
                                        this.hovered_pin = hit;
                                        cx.notify();
                                    });
                                })
                                .on_click(move |id, _, cx| {
                                    let _ = panel_click.update(cx, |this, cx| {
                                        this.focus_node(id, cx);
                                    });
                                }),
                        )
                        .when_some(hovered_node, |stage, (node, pos)| {
                            let tip_x = (f32::from(pos.x) + 14.0).clamp(10.0, 680.0);
                            let tip_y = (f32::from(pos.y) - 20.0).clamp(10.0, 130.0);
                            let mono = cx.theme().mono_font_family.clone();
                            stage.child(
                                div()
                                    .absolute()
                                    .left(px(tip_x))
                                    .top(px(tip_y))
                                    .w(px(220.))
                                    .p_2p5()
                                    .rounded(px(8.))
                                    .bg(cx.theme().popover)
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .shadow_md()
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .text_color(cx.theme().foreground)
                                                    .truncate()
                                                    .child(node.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .font_family(mono.clone())
                                                    .text_xs()
                                                    .text_color(probe_rtt_color(node.rtt_ms, cx))
                                                    .child(SharedString::from(
                                                        node.rtt_ms
                                                            .map(|ms| format!("{ms}ms"))
                                                            .unwrap_or_else(|| "—".into()),
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .mt(px(2.))
                                            .text_size(px(11.))
                                            .text_color(palette::idle(cx))
                                            .truncate()
                                            .child(SharedString::from(format!(
                                                "{} · {} · {}",
                                                node.geo.country_code,
                                                node.geo.city,
                                                node.link_kind.label()
                                            ))),
                                    )
                                    .child(
                                        h_flex()
                                            .mt_2()
                                            .pt_1p5()
                                            .border_t_1()
                                            .border_color(cx.theme().border.opacity(0.6))
                                            .justify_between()
                                            .font_family(mono)
                                            .text_size(px(11.))
                                            .child(SharedString::from(format!(
                                                "CPU {:.0}%",
                                                node.cpu_percent
                                            )))
                                            .child(SharedString::from(format!(
                                                "RAM {:.0}%",
                                                node.mem_percent
                                            )))
                                            .child(SharedString::from(format!(
                                                "↓{}",
                                                format_rate(node.net_in_kbps)
                                            ))),
                                    ),
                            )
                        }),
                )
            })
    }

    fn render_fleet_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let nodes = &self.snapshot.nodes;
        let count_region = |r: RegionFilter| -> usize {
            nodes
                .iter()
                .filter(|n| match r {
                    RegionFilter::All => true,
                    RegionFilter::Apac => n.geo.region == ProbeRegion::Apac,
                    RegionFilter::Cn => n.geo.region == ProbeRegion::Cn,
                    RegionFilter::Eu => n.geo.region == ProbeRegion::Eu,
                    RegionFilter::Na => n.geo.region == ProbeRegion::Na,
                    RegionFilter::AlertOnly => {
                        matches!(n.status, NodeStatus::Warn | NodeStatus::Offline)
                    }
                })
                .count()
        };

        let chips = [
            (RegionFilter::All, t!("probe.region_all")),
            (RegionFilter::Apac, t!("probe.region_apac")),
            (RegionFilter::Cn, t!("probe.region_cn")),
            (RegionFilter::Eu, t!("probe.region_eu")),
            (RegionFilter::Na, t!("probe.region_na")),
            (RegionFilter::AlertOnly, t!("probe.region_alert")),
        ];

        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .flex_wrap()
            .child(h_flex().items_center().gap_1p5().flex_wrap().children(
                chips.into_iter().map(|(filter, label)| {
                    let active = self.region == filter;
                    let cnt = count_region(filter);
                    div()
                        .id(ElementId::Name(format!("probe-region-{filter:?}").into()))
                        .px_2()
                        .py(px(3.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .border_1()
                        .when(active, |this| {
                            this.bg(palette::blue().opacity(0.18))
                                .border_color(palette::blue().opacity(0.6))
                                .text_color(cx.theme().foreground)
                                .font_medium()
                        })
                        .when(!active, |this| {
                            this.bg(cx.theme().secondary.opacity(0.4))
                                .border_color(cx.theme().border)
                                .text_color(palette::idle(cx))
                                .hover(|s| {
                                    s.bg(palette::surface(cx))
                                        .text_color(cx.theme().foreground)
                                })
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.region = filter;
                            this.rebuild_table_rows();
                            cx.notify();
                        }))
                        .child(SharedString::from(format!("{label} ({cnt})")))
                }),
            ))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("probe-sort-cycle")
                            .xsmall()
                            .label(self.sort_by.label())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sort_by = this.sort_by.next();
                                this.rebuild_table_rows();
                                cx.notify();
                            })),
                    )
                    .child(
                        h_flex()
                            .p(px(2.))
                            .gap(px(2.))
                            .rounded(px(6.))
                            .bg(palette::recessed(cx))
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(view_mode_btn(
                                "probe-vm-cards",
                                Icon::new(IconName::LayoutDashboard),
                                t!("probe.view_cards").into(),
                                self.fleet_view == FleetViewMode::Cards,
                                cx,
                                cx.listener(|this, _, _, cx| {
                                    this.fleet_view = FleetViewMode::Cards;
                                    cx.notify();
                                }),
                            ))
                            .child(view_mode_btn(
                                "probe-vm-table",
                                Icon::new(AppIcon::List),
                                t!("probe.view_table").into(),
                                self.fleet_view == FleetViewMode::Table,
                                cx,
                                cx.listener(|this, _, _, cx| {
                                    this.fleet_view = FleetViewMode::Table;
                                    this.rebuild_table_rows();
                                    cx.notify();
                                }),
                            )),
                    ),
            )
    }

    fn render_cards_grid(
        &self,
        nodes: &[ProbeNodeSnapshot],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if nodes.is_empty() {
            return div()
                .w_full()
                .py_10()
                .text_center()
                .text_xs()
                .text_color(palette::idle(cx))
                .child(SharedString::from(t!("probe.empty_filtered")))
                .into_any_element();
        }

        // 每行 3 列等分铺开（定高卡片，零嵌套内容测量）。
        let panel_select = cx.weak_entity();
        let panel_ssh = cx.weak_entity();
        let panel_sftp = cx.weak_entity();
        let panel_remove = cx.weak_entity();

        v_flex()
            .w_full()
            .gap_2p5()
            .children(nodes.chunks(3).enumerate().map(|(row_idx, chunk)| {
                let mut row = h_flex()
                    .id(ElementId::Name(format!("probe-card-row-{row_idx}").into()))
                    .w_full()
                    .gap_2p5();
                for node in chunk {
                    let selected = self.drawer_host_id.as_ref() == Some(&node.host_id);
                    let node_name = node.name.clone();
                    let ps = panel_select.clone();
                    let pssh = panel_ssh.clone();
                    let psftp = panel_sftp.clone();
                    let premove = panel_remove.clone();
                    row = row.child(
                        div().flex_1().min_w_0().child(
                            ProbeNodeCard::new(node.clone())
                                .selected(selected)
                                .on_select(move |id, _, cx| {
                                    let _ = ps.update(cx, |this, cx| this.focus_node(id, cx));
                                })
                                .on_open_ssh(move |id, _, cx| {
                                    let _ = pssh.update(cx, |_, cx| {
                                        cx.emit(GlobalProbePanelEvent::OpenHost(id));
                                    });
                                })
                                .on_open_sftp(move |id, _, cx| {
                                    let _ = psftp.update(cx, |_, cx| {
                                        cx.emit(GlobalProbePanelEvent::OpenHostSftp(id));
                                    });
                                })
                                .on_remove(move |id, window, cx| {
                                    let name = node_name.clone();
                                    let _ = premove.update(cx, |this, cx| {
                                        this.remove_host(id, name, window, cx);
                                    });
                                }),
                        ),
                    );
                }
                // 末行不足 3 张时补齐占位格，保持列宽一致不拉伸。
                for _ in chunk.len()..3 {
                    row = row.child(div().flex_1().min_w_0());
                }
                row
            }))
            .into_any_element()
    }

    fn render_compact_table(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.table_rows.is_empty() {
            return div()
                .w_full()
                .py_10()
                .text_center()
                .text_xs()
                .text_color(palette::idle(cx))
                .child(SharedString::from(t!("probe.empty_filtered")))
                .into_any_element();
        }
        let rows_height =
            px((self.table_rows.len().min(12) as f32) * f32::from(TABLE_ROW_HEIGHT));

        div()
            .w_full()
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary.opacity(0.35))
            .border_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .child(
                // 固定表头
                h_flex()
                    .w_full()
                    .h(px(30.))
                    .px_3()
                    .gap_2()
                    .items_center()
                    .bg(palette::recessed(cx))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_size(px(11.))
                    .text_color(palette::idle(cx))
                    .child(div().flex_1().min_w(px(140.)).child(SharedString::from(t!("probe.col_node"))))
                    .child(div().w(px(64.)).child(SharedString::from(t!("probe.col_link"))))
                    .child(div().w(px(84.)).child(SharedString::from(t!("probe.col_rtt"))))
                    .child(div().w(px(64.)).child(SharedString::from(t!("probe.col_cpu"))))
                    .child(div().w(px(64.)).child(SharedString::from(t!("probe.col_mem"))))
                    .child(div().w(px(50.)).child(SharedString::from(t!("probe.col_disk"))))
                    .child(div().w(px(52.)).child(SharedString::from(t!("probe.col_load"))))
                    .child(div().w(px(124.)).child(SharedString::from(t!("probe.col_net"))))
                    .child(div().w(px(68.)).child(SharedString::from(t!("probe.col_boot_total"))))
                    .child(div().w(px(68.)).child(SharedString::from(t!("probe.col_uptime"))))
                    .child(div().w(px(76.)).text_right().child(SharedString::from(t!("probe.col_action")))),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(rows_height)
                    .child(
                        v_virtual_list(
                            cx.entity().clone(),
                            "probe-compact-table-rows",
                            self.table_sizes.clone(),
                            |this, visible, _, cx| {
                                this.table_rows
                                    .iter()
                                    .skip(visible.start)
                                    .take(visible.len())
                                    .map(|node| this.render_table_row(node, cx).into_any_element())
                                    .collect()
                            },
                        )
                        .track_scroll(&self.table_scroll),
                    )
                    .scrollbar(&self.table_scroll, ScrollbarAxis::Vertical),
            )
            .into_any_element()
    }

    fn render_table_row(
        &self,
        n: &ProbeNodeSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let selected = self.drawer_host_id.as_ref() == Some(&n.host_id);
        let id_select = n.host_id.clone();
        let id_ssh = n.host_id.clone();
        let id_remove = n.host_id.clone();
        let name_remove = n.name.clone();
        let id_menu = n.host_id.clone();
        let name_menu = n.name.clone();
        let panel_menu = cx.weak_entity();
        let menu_handler: ProbeNodeActionHandler = Rc::new(move |action, window, cx| {
            let _ = panel_menu.update(cx, |this, cx| match action {
                ProbeNodeAction::ViewDetail => this.focus_node(id_menu.clone(), cx),
                ProbeNodeAction::OpenSsh => {
                    cx.emit(GlobalProbePanelEvent::OpenHost(id_menu.clone()))
                }
                ProbeNodeAction::OpenSftp => {
                    cx.emit(GlobalProbePanelEvent::OpenHostSftp(id_menu.clone()))
                }
                ProbeNodeAction::Remove => {
                    this.remove_host(id_menu.clone(), name_menu.clone(), window, cx)
                }
            });
        });
        let link_tone = link_badge_tone(n.link_kind, cx);
        let boot_total = format_boot_bytes(n.boot_rx_bytes.saturating_add(n.boot_tx_bytes));

        h_flex()
            .id(ElementId::Name(format!("probe-tbl-row-{}", n.host_id).into()))
            .w_full()
            .h(TABLE_ROW_HEIGHT)
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.5))
            .text_xs()
            .cursor_pointer()
            .when(selected, |this| this.bg(palette::selected_row()))
            .when(!selected, |this| this.hover(|s| s.bg(palette::surface(cx))))
            .when(n.status == NodeStatus::Offline, |this| this.opacity(0.66))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.focus_node(id_select.clone(), cx);
            }))
            .child(
                h_flex()
                    .flex_1()
                    .min_w(px(140.))
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .size(px(6.))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(status_dot_color(n.status, cx)),
                    )
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_size(px(10.5))
                            .text_color(palette::idle(cx))
                            .child(n.geo.country_code.clone()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .child(n.name.clone()),
                    )
                    .when(!n.geo.city.is_empty(), |row| {
                        row.child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette::idle(cx))
                                .child(n.geo.city.clone()),
                        )
                    }),
            )
            .child(
                div().w(px(64.)).child(
                    div()
                        .px_1()
                        .py(px(1.))
                        .rounded(px(3.))
                        .bg(link_tone.opacity(0.14))
                        .font_family(mono.clone())
                        .text_size(px(10.))
                        .text_color(link_tone)
                        .truncate()
                        .child(n.link_kind.label()),
                ),
            )
            .child(
                div()
                    .w(px(84.))
                    .font_family(mono.clone())
                    .text_color(probe_rtt_color(n.rtt_ms, cx))
                    .child(SharedString::from(match n.rtt_ms {
                        Some(ms) => format!("{ms}ms · {:.0}%", n.loss_percent),
                        None => t!("probe.status_offline").to_string(),
                    })),
            )
            .child(
                div()
                    .w(px(64.))
                    .font_family(mono.clone())
                    .text_color(if n.cpu_percent >= 85.0 {
                        rgb(0xd0605e).into()
                    } else {
                        cx.theme().foreground
                    })
                    .child(SharedString::from(if n.status == NodeStatus::Offline {
                        "—".into()
                    } else {
                        format!("{:.1}%", n.cpu_percent)
                    })),
            )
            .child(
                div()
                    .w(px(64.))
                    .font_family(mono.clone())
                    .child(SharedString::from(if n.status == NodeStatus::Offline {
                        "—".into()
                    } else {
                        format!("{:.0}%", n.mem_percent)
                    })),
            )
            .child(
                div()
                    .w(px(50.))
                    .font_family(mono.clone())
                    .text_color(if n.disk_percent >= 85.0 {
                        rgb(0xd0605e).into()
                    } else {
                        palette::idle(cx)
                    })
                    .child(SharedString::from(format!("{:.0}%", n.disk_percent))),
            )
            .child(
                div()
                    .w(px(52.))
                    .font_family(mono.clone())
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(if n.status == NodeStatus::Offline {
                        "—".into()
                    } else {
                        format!("{:.2}", n.load_avg[0])
                    })),
            )
            .child(
                div()
                    .w(px(124.))
                    .font_family(mono.clone())
                    .text_size(px(11.))
                    .truncate()
                    .child(SharedString::from(format!(
                        "↓{} / ↑{}",
                        format_rate(n.net_in_kbps),
                        format_rate(n.net_out_kbps)
                    ))),
            )
            .child(
                div()
                    .w(px(68.))
                    .font_family(mono.clone())
                    .text_size(px(11.))
                    .text_color(palette::idle(cx))
                    .child(boot_total),
            )
            .child(
                div()
                    .w(px(68.))
                    .font_family(mono)
                    .text_size(px(11.))
                    .text_color(palette::idle(cx))
                    .truncate()
                    .child(n.uptime.clone()),
            )
            .child(
                h_flex()
                    .w(px(76.))
                    .items_center()
                    .justify_end()
                    .gap_1()
                    .child(
                        Button::new(ElementId::Name(
                            format!("probe-tbl-ssh-{}", n.host_id).into(),
                        ))
                        .xsmall()
                        .label("SSH")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.stop_propagation();
                            cx.emit(GlobalProbePanelEvent::OpenHost(id_ssh.clone()));
                        })),
                    )
                    .child(
                        Button::new(ElementId::Name(
                            format!("probe-tbl-remove-{}", n.host_id).into(),
                        ))
                        .ghost()
                        .xsmall()
                        .icon(AppIcon::Trash)
                        .tooltip(t!("probe.btn_remove_host"))
                        .accessibility_id(t!("probe.btn_remove_host"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.remove_host(id_remove.clone(), name_remove.clone(), window, cx);
                        })),
                    ),
            )
            .context_menu(ProbeNodeMenu::items_for(Some(menu_handler)))
    }

    // -----------------------------------------------------------------------
    // Tab 2: 网络拨测 (Network Probe)
    // -----------------------------------------------------------------------

    fn render_network_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let mono = cx.theme().mono_font_family.clone();
        let selected_probe = self
            .selected_monitor_id
            .as_ref()
            .and_then(|id| self.snapshot.net_probes.iter().find(|p| &p.target.id == id))
            .or_else(|| self.snapshot.net_probes.first());

        let max_instant = self
            .instant_results
            .iter()
            .filter_map(|r| r.rtt_ms)
            .max()
            .unwrap_or(100)
            .max(60);

        v_flex()
            .w_full()
            .gap_3p5()
            // 1. 全球即时拨测条
            .child(
                v_flex()
                    .w_full()
                    .p_3p5()
                    .gap_2p5()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().secondary.opacity(0.35))
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(
                                        Icon::new(AppIcon::Zap)
                                            .with_size(px(14.))
                                            .text_color(palette::magenta()),
                                    )
                                    .child(SharedString::from(t!("probe.instant_probe_title"))),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette::idle(cx))
                                    .child(SharedString::from(t!("probe.instant_probe_sub"))),
                            ),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            .child(h_flex().gap_1().children(NetProbeKind::ALL.into_iter().map(
                                |kind| {
                                    let active = self.instant_proto == kind;
                                    div()
                                        .id(ElementId::Name(
                                            format!("instant-proto-{kind:?}").into(),
                                        ))
                                        .px_2()
                                        .py_1()
                                        .rounded(px(5.))
                                        .cursor_pointer()
                                        .font_family(mono.clone())
                                        .text_xs()
                                        .border_1()
                                        .when(active, |this| {
                                            this.bg(palette::blue().opacity(0.18))
                                                .border_color(palette::blue().opacity(0.6))
                                                .text_color(cx.theme().foreground)
                                        })
                                        .when(!active, |this| {
                                            this.bg(palette::recessed(cx))
                                                .border_color(cx.theme().border)
                                                .text_color(palette::idle(cx))
                                        })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.instant_proto = kind;
                                            cx.notify();
                                        }))
                                        .child(kind.label())
                                },
                            )))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(200.))
                                    .child(Input::new(&self.instant_target).small()),
                            )
                            .child(
                                Button::new("instant-vantage-cycle")
                                    .small()
                                    .label(self.instant_vantage.label())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let next_ix = (this.instant_vantage.index() + 1)
                                            % VantageMode::ALL.len();
                                        this.instant_vantage = VantageMode::from_index(next_ix);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("instant-probe-run")
                                    .primary()
                                    .small()
                                    .disabled(self.instant_probing)
                                    .icon(AppIcon::Zap)
                                    .label(if self.instant_probing {
                                        t!("probe.instant_probe_running")
                                    } else {
                                        t!("probe.instant_probe_run")
                                    })
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.run_instant_probe(window, cx);
                                    })),
                            ),
                    )
                    .when(!self.instant_results.is_empty(), |card| {
                        card.child(
                            h_flex()
                                .w_full()
                                .pt_2()
                                .border_t_1()
                                .border_color(cx.theme().border.opacity(0.6))
                                .flex_wrap()
                                .gap_2()
                                .children(self.instant_results.iter().map(|r| {
                                    let col = if !r.ok {
                                        rgb(0xd0605e).into()
                                    } else {
                                        probe_rtt_color(r.rtt_ms, cx)
                                    };
                                    let frac = if !r.ok {
                                        1.0
                                    } else {
                                        (r.rtt_ms.unwrap_or(0) as f32 / max_instant as f32)
                                            .clamp(0.08, 1.0)
                                    };
                                    div()
                                        .w(px(195.))
                                        .px_2p5()
                                        .py_1p5()
                                        .rounded(px(6.))
                                        .bg(palette::recessed(cx))
                                        .border_1()
                                        .border_color(cx.theme().border.opacity(0.7))
                                        .child(
                                            h_flex()
                                                .justify_between()
                                                .items_center()
                                                .text_size(px(11.5))
                                                .child(
                                                    div()
                                                        .min_w_0()
                                                        .truncate()
                                                        .text_color(cx.theme().foreground)
                                                        .child(SharedString::from(format!(
                                                            "{} {}",
                                                            r.country_code, r.label
                                                        ))),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .font_family(mono.clone())
                                                        .font_semibold()
                                                        .text_color(col)
                                                        .child(SharedString::from(if r.ok {
                                                            format!("{}ms", r.rtt_ms.unwrap_or(0))
                                                        } else {
                                                            r.detail.to_string()
                                                        })),
                                                ),
                                        )
                                        .child(
                                            div()
                                                .mt_1()
                                                .w_full()
                                                .h(px(4.))
                                                .rounded_full()
                                                .bg(cx.theme().border.opacity(0.6))
                                                .overflow_hidden()
                                                .child(
                                                    div()
                                                        .h_full()
                                                        .w(relative(frac))
                                                        .rounded_full()
                                                        .bg(col),
                                                ),
                                        )
                                })),
                        )
                    }),
            )
            // 2. 持续拨测列表 + 多地延迟对比图
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_start()
                    .child(self.render_continuous_probes_card(selected_probe, cx))
                    .child(self.render_monitor_chart_card(selected_probe, cx)),
            )
            .into_any_element()
    }

    fn render_continuous_probes_card(
        &self,
        selected: Option<&NetProbeSnapshot>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let selected_id = selected.map(|m| m.target.id.clone());

        v_flex()
            .flex_1()
            .min_w(px(320.))
            .p_3p5()
            .gap_2p5()
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary.opacity(0.35))
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(SharedString::from(t!(
                                "probe.continuous_probes_title",
                                count => self.snapshot.net_probes.len()
                            ))),
                    )
                    .child(
                        Button::new("probe-new-net-probe")
                            .xsmall()
                            .icon(IconName::Plus)
                            .label(t!("probe.btn_add_probe"))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(GlobalProbePanelEvent::OpenConfigDialog(
                                    ProbeFormTab::NetProbe,
                                ));
                            })),
                    ),
            )
            .child(if self.snapshot.net_probes.is_empty() {
                div()
                    .py_8()
                    .text_center()
                    .text_xs()
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(t!("probe.no_net_probes")))
                    .into_any_element()
            } else {
                v_flex()
                    .w_full()
                    .gap_2()
                    .children(self.snapshot.net_probes.iter().map(|m| {
                        let is_sel = selected_id.as_ref() == Some(&m.target.id);
                        let id_sel = m.target.id.clone();
                        let id_del = m.target.id.clone();
                        let meta: SharedString = {
                            let mut parts = vec![m.target.target.to_string()];
                            if let Some(days) = m.cert_days_left {
                                parts.push(format!("TLS {days}d"));
                            }
                            if let Some(rtt) = m.avg_rtt_ms {
                                parts.push(format!("{rtt}ms"));
                            }
                            parts.push(format!("{}s", m.target.interval_secs));
                            parts.join(" · ").into()
                        };

                        div()
                            .id(ElementId::Name(
                                format!("probe-net-item-{}", m.target.id).into(),
                            ))
                            .w_full()
                            .p_2p5()
                            .rounded(px(7.))
                            .bg(palette::recessed(cx))
                            .border_1()
                            .border_color(if is_sel {
                                palette::blue()
                            } else {
                                cx.theme().border.opacity(0.7)
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.selected_monitor_id = Some(id_sel.clone());
                                this.hidden_vantages.clear();
                                cx.notify();
                            }))
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .size(px(6.))
                                                    .rounded_full()
                                                    .bg(status_dot_color(m.status, cx)),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .text_color(cx.theme().foreground)
                                                    .truncate()
                                                    .child(m.target.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .px_1()
                                                    .py(px(1.))
                                                    .rounded(px(3.))
                                                    .bg(palette::sky().opacity(0.14))
                                                    .font_family(mono.clone())
                                                    .text_size(px(9.5))
                                                    .text_color(palette::sky())
                                                    .child(m.target.kind.label()),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .child(
                                                div()
                                                    .font_family(mono.clone())
                                                    .text_xs()
                                                    .font_semibold()
                                                    .text_color(if m.status == NodeStatus::Offline {
                                                        rgb(0xd0605e).into()
                                                    } else {
                                                        palette::green()
                                                    })
                                                    .child(SharedString::from(format!(
                                                        "{:.2}%",
                                                        m.uptime_percent
                                                    ))),
                                            )
                                            .child(
                                                Button::new(ElementId::Name(
                                                    format!("probe-net-del-{}", m.target.id).into(),
                                                ))
                                                .ghost()
                                                .xsmall()
                                                .icon(AppIcon::Trash)
                                                .on_click(cx.listener(move |this, _, window, cx| {
                                                    cx.stop_propagation();
                                                    let svc = this.service.clone();
                                                    let del_id = id_del.clone();
                                                    cx.spawn_in(window, async move |_, _| {
                                                        let _ = svc.remove_net_probe(&del_id).await;
                                                    })
                                                    .detach();
                                                })),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .mt(px(2.))
                                    .font_family(mono.clone())
                                    .text_size(px(11.))
                                    .text_color(palette::idle(cx))
                                    .truncate()
                                    .child(meta),
                            )
                            // 48 格状态条
                            .child(
                                h_flex()
                                    .mt_2()
                                    .w_full()
                                    .h(px(16.))
                                    .gap(px(2.))
                                    .children((0..24).map(|idx| {
                                        let offset = m.bars.len().saturating_sub(24);
                                        let slot = m.bars.get(offset + idx);
                                        let bar_col = match slot.map(|s| s.state) {
                                            Some(UptimeSlotState::Ok) => palette::green().opacity(0.85),
                                            Some(UptimeSlotState::Warn) => palette::amber(),
                                            Some(UptimeSlotState::Down) => rgb(0xd0605e).into(),
                                            None => cx.theme().border.opacity(0.45),
                                        };
                                        div().flex_1().h_full().rounded(px(2.)).bg(bar_col)
                                    })),
                            )
                    }))
                    .into_any_element()
            })
    }

    fn render_monitor_chart_card(
        &self,
        selected: Option<&NetProbeSnapshot>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let Some(m) = selected else {
            return v_flex()
                .flex_1()
                .min_w(px(300.))
                .p_6()
                .rounded(cx.theme().radius)
                .bg(cx.theme().secondary.opacity(0.35))
                .border_1()
                .border_color(cx.theme().border)
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(palette::idle(cx))
                .child(SharedString::from(t!("probe.latency_compare_title")))
                .into_any_element();
        };

        let visible_series: Vec<(usize, &crate::probe::VantageLatencySeries)> = m
            .series
            .iter()
            .enumerate()
            .filter(|(_, s)| !self.hidden_vantages.contains(&s.vantage_id))
            .collect();
        let max_len = visible_series
            .iter()
            .map(|(_, s)| s.points.len())
            .max()
            .unwrap_or(0);
        let chart_data: Vec<MultiSeriesPoint> = (0..max_len)
            .map(|ix| MultiSeriesPoint {
                label: ix.to_string().into(),
                values: visible_series
                    .iter()
                    .map(|(_, s)| s.points.get(ix).copied().unwrap_or(0) as f64)
                    .collect(),
            })
            .collect();

        let chart_el = if chart_data.len() >= 2 && !visible_series.is_empty() {
            let mut chart = AreaChart::new(chart_data)
                .id("probe-net-compare-chart")
                .appear(false)
                .x(|d| d.label.clone())
                .x_axis(false)
                .grid(true);
            for (slot_idx, (orig_idx, series)) in visible_series.iter().enumerate() {
                let col: Hsla = rgb(SERIES_COLORS[*orig_idx % SERIES_COLORS.len()]).into();
                chart = chart
                    .y(move |d: &MultiSeriesPoint| d.values.get(slot_idx).copied().unwrap_or(0.0))
                    .stroke(col)
                    .fill(linear_gradient(
                        0.,
                        linear_color_stop(col.opacity(0.18), 1.),
                        linear_color_stop(col.opacity(0.0), 0.),
                    ))
                    .name(series.label.clone());
            }
            div()
                .w_full()
                .h(px(196.))
                .child(chart.tooltip_value(|_, _, v| SharedString::from(format!("{v:.0} ms"))))
                .into_any_element()
        } else {
            div()
                .w_full()
                .h(px(196.))
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(palette::idle(cx))
                .child(SharedString::from(t!("probe.status_pending")))
                .into_any_element()
        };

        v_flex()
            .flex_1()
            .min_w(px(300.))
            .p_3p5()
            .gap_2p5()
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary.opacity(0.35))
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .min_w_0()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(SharedString::from(format!(
                                        "{} · {}",
                                        m.target.name,
                                        t!("probe.latency_compare_title")
                                    ))),
                            )
                            .child(
                                div()
                                    .font_family(mono.clone())
                                    .text_size(px(11.))
                                    .text_color(palette::idle(cx))
                                    .truncate()
                                    .child(m.target.target.clone()),
                            ),
                    ),
            )
            // 可点击图例筛选观测点
            .child(h_flex().flex_wrap().gap_1p5().children(
                m.series.iter().enumerate().map(|(ix, s)| {
                    let hidden = self.hidden_vantages.contains(&s.vantage_id);
                    let col: Hsla = rgb(SERIES_COLORS[ix % SERIES_COLORS.len()]).into();
                    let vid = s.vantage_id.clone();
                    let last = s.points.last().copied().unwrap_or(0);
                    h_flex()
                        .id(ElementId::Name(format!("probe-leg-{}", s.vantage_id).into()))
                        .px_2()
                        .py(px(2.))
                        .gap_1()
                        .rounded_full()
                        .bg(palette::recessed(cx))
                        .border_1()
                        .border_color(cx.theme().border)
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(11.))
                        .when(hidden, |this| this.opacity(0.4))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.hidden_vantages.remove(&vid) {
                                this.hidden_vantages.insert(vid.clone());
                            }
                            cx.notify();
                        }))
                        .child(div().size(px(6.)).rounded_full().bg(col))
                        .child(s.label.clone())
                        .child(
                            div()
                                .font_family(mono.clone())
                                .font_semibold()
                                .child(SharedString::from(format!("{last}ms"))),
                        )
                }),
            ))
            .child(
                div()
                    .w_full()
                    .p_2()
                    .rounded(px(7.))
                    .bg(palette::recessed(cx))
                    .border_1()
                    .border_color(cx.theme().border.opacity(0.7))
                    .child(chart_el),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(small_kv(
                        "Uptime".into(),
                        format!("{:.2}%", m.uptime_percent).into(),
                        Some(palette::green()),
                        mono.clone(),
                        cx,
                    ))
                    .child(small_kv(
                        t!("probe.dialog_probe_vantage").into(),
                        format!("{}", m.vantage_count).into(),
                        None,
                        mono.clone(),
                        cx,
                    ))
                    .child(small_kv(
                        "TLS".into(),
                        m.cert_days_left
                            .map(|d| format!("{d}d"))
                            .unwrap_or_else(|| "—".into())
                            .into(),
                        m.cert_days_left
                            .filter(|&d| d <= 21)
                            .map(|_| palette::amber()),
                        mono,
                        cx,
                    )),
            )
            .into_any_element()
    }

    // -----------------------------------------------------------------------
    // Tab 3: 告警事件 (Alerts)
    // -----------------------------------------------------------------------

    fn render_alerts_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let cfg = self.service.config();
        let active_count = self.snapshot.alerts.iter().filter(|a| !a.muted).count();
        let mono = cx.theme().mono_font_family.clone();

        v_flex()
            .w_full()
            .gap_3p5()
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(cx.theme().foreground)
                    .child(SharedString::from(t!(
                        "probe.active_alerts_title",
                        count => active_count
                    ))),
            )
            .child(if self.snapshot.alerts.is_empty() {
                div()
                    .w_full()
                    .p_4()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().secondary.opacity(0.35))
                    .border_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(t!("probe.no_active_alerts")))
                    .into_any_element()
            } else {
                v_flex()
                    .w_full()
                    .gap_2()
                    .children(
                        self.snapshot
                            .alerts
                            .iter()
                            .map(|alert| self.render_alert_row(alert, cx)),
                    )
                    .into_any_element()
            })
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_start()
                    // 左：阈值规则开关
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(300.))
                            .p_3p5()
                            .gap_2()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().secondary.opacity(0.35))
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(SharedString::from(t!("probe.alert_rules_title"))),
                            )
                            .children(cfg.alert_rules.iter().map(|rule| {
                                let rule_id = rule.id.clone();
                                h_flex()
                                    .w_full()
                                    .px_2p5()
                                    .py_2()
                                    .rounded(px(6.))
                                    .bg(palette::recessed(cx))
                                    .border_1()
                                    .border_color(cx.theme().border.opacity(0.7))
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .font_medium()
                                                    .text_color(cx.theme().foreground)
                                                    .child(rule.kind.title()),
                                            )
                                            .child(
                                                div()
                                                    .font_family(mono.clone())
                                                    .text_size(px(11.))
                                                    .text_color(palette::idle(cx))
                                                    .child(rule.condition_summary()),
                                            ),
                                    )
                                    .child(
                                        Switch::new(ElementId::Name(
                                            format!("probe-rule-sw-{}", rule.id).into(),
                                        ))
                                        .checked(rule.enabled)
                                        .small()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            let svc = this.service.clone();
                                            let id = rule_id.clone();
                                            cx.spawn_in(window, async move |_, _| {
                                                let _ = svc.toggle_alert_rule(&id).await;
                                            })
                                            .detach();
                                        })),
                                    )
                            })),
                    )
                    // 右：事件时间线
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(300.))
                            .p_3p5()
                            .gap_2()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().secondary.opacity(0.35))
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(SharedString::from(t!("probe.alert_events_title"))),
                            )
                            .child(if self.snapshot.events.is_empty() {
                                div()
                                    .py_6()
                                    .text_center()
                                    .text_xs()
                                    .text_color(palette::idle(cx))
                                    .child(SharedString::from(t!("probe.no_events")))
                                    .into_any_element()
                            } else {
                                v_flex()
                                    .w_full()
                                    .gap_1()
                                    .children(self.snapshot.events.iter().take(20).map(|ev| {
                                        let dot_col = match ev.severity {
                                            AlertSeverity::Critical => rgb(0xd0605e).into(),
                                            AlertSeverity::Warning => palette::amber(),
                                            AlertSeverity::Info => palette::green(),
                                        };
                                        h_flex()
                                            .w_full()
                                            .py_1p5()
                                            .gap_2()
                                            .items_start()
                                            .border_b_1()
                                            .border_color(cx.theme().border.opacity(0.5))
                                            .text_xs()
                                            .child(
                                                div()
                                                    .w(px(56.))
                                                    .flex_shrink_0()
                                                    .font_family(mono.clone())
                                                    .text_size(px(11.))
                                                    .text_color(palette::idle(cx))
                                                    .child(ev.time.clone()),
                                            )
                                            .child(
                                                div()
                                                    .mt(px(5.))
                                                    .size(px(6.))
                                                    .flex_shrink_0()
                                                    .rounded_full()
                                                    .bg(dot_col),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_color(cx.theme().foreground)
                                                    .child(SharedString::from(format!(
                                                        "{} · {}",
                                                        ev.target, ev.message
                                                    ))),
                                            )
                                    }))
                                    .into_any_element()
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_alert_row(&self, alert: &ActiveAlert, cx: &mut Context<Self>) -> AnyElement {
        let is_crit = alert.severity == AlertSeverity::Critical;
        let accent: Hsla = if alert.muted {
            palette::idle(cx)
        } else if is_crit {
            rgb(0xd0605e).into()
        } else {
            palette::amber()
        };
        let alert_id = alert.id.clone();
        let node_id_detail = alert.node_id.clone();
        let node_id_ssh = alert.node_id.clone();

        h_flex()
            .w_full()
            .px_3()
            .py_2p5()
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary.opacity(0.4))
            .border_1()
            .border_color(cx.theme().border)
            .border_l_3()
            .border_color(accent)
            .when(alert.muted, |this| this.opacity(0.55))
            .items_center()
            .justify_between()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(accent.opacity(0.16))
                                    .text_size(px(10.))
                                    .font_semibold()
                                    .text_color(accent)
                                    .child(SharedString::from(if is_crit {
                                        t!("probe.sev_critical")
                                    } else {
                                        t!("probe.sev_warning")
                                    })),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(alert.title.clone()),
                            )
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(11.))
                                    .text_color(palette::idle(cx))
                                    .child(alert.triggered_at.clone()),
                            ),
                    )
                    .child(
                        div()
                            .mt(px(2.))
                            .text_size(px(11.5))
                            .text_color(palette::idle(cx))
                            .truncate()
                            .child(alert.detail.clone()),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1p5()
                    .when_some(node_id_detail, |row, id| {
                        row.child(
                            Button::new(ElementId::Name(format!("alert-det-{}", alert.id).into()))
                                .xsmall()
                                .label(t!("probe.btn_view_detail"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.focus_node(id.clone(), cx);
                                })),
                        )
                    })
                    .when_some(node_id_ssh, |row, id| {
                        row.child(
                            Button::new(ElementId::Name(format!("alert-ssh-{}", alert.id).into()))
                                .primary()
                                .xsmall()
                                .icon(AppIcon::Terminal)
                                .label(t!("probe.btn_troubleshoot_ssh"))
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(GlobalProbePanelEvent::OpenHost(id.clone()));
                                })),
                        )
                    })
                    .child(
                        Button::new(ElementId::Name(format!("alert-mute-{}", alert.id).into()))
                            .ghost()
                            .xsmall()
                            .label(if alert.muted {
                                t!("probe.btn_unmute")
                            } else {
                                t!("probe.btn_mute_1h")
                            })
                            .on_click(cx.listener(move |this, _, _, _| {
                                this.service.toggle_mute_alert(&alert_id);
                            })),
                    ),
            )
            .into_any_element()
    }

    // -----------------------------------------------------------------------
    // 右侧滑出节点详情抽屉
    // -----------------------------------------------------------------------

    fn render_detail_drawer(
        &self,
        n: &ProbeNodeSnapshot,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let link_tone = link_badge_tone(n.link_kind, cx);
        let id_ssh = n.host_id.clone();
        let id_sftp = n.host_id.clone();
        let id_geo = n.host_id.clone();
        let id_remove = n.host_id.clone();
        let name_remove = n.name.clone();
        let danger_ghost = ButtonCustomVariant::new(cx)
            .color(transparent_black())
            .foreground(cx.theme().danger)
            .hover(cx.theme().danger.opacity(0.12))
            .active(cx.theme().danger.opacity(0.20));

        let ip_display: SharedString = if self.ip_revealed {
            n.hostname.clone()
        } else {
            mask_address(n.hostname.as_ref()).into()
        };

        let cpu_pts: Vec<SinglePoint> = n
            .cpu_history
            .iter()
            .enumerate()
            .map(|(i, &v)| SinglePoint {
                label: i.to_string().into(),
                val: v as f64,
            })
            .collect();
        let mem_pts: Vec<SinglePoint> = n
            .mem_history
            .iter()
            .enumerate()
            .map(|(i, &v)| SinglePoint {
                label: i.to_string().into(),
                val: v as f64,
            })
            .collect();
        let net_pts: Vec<DualPoint> = n
            .net_in_history
            .iter()
            .zip(n.net_out_history.iter())
            .enumerate()
            .map(|(i, (&dn, &up))| DualPoint {
                label: i.to_string().into(),
                a: dn as f64,
                b: up as f64,
            })
            .collect();
        let rtt_pts: Vec<SinglePoint> = n
            .rtt_history
            .iter()
            .enumerate()
            .map(|(i, &v)| SinglePoint {
                label: i.to_string().into(),
                val: v as f64,
            })
            .collect();

        let boot_total = n.boot_rx_bytes.saturating_add(n.boot_tx_bytes);
        let rx_frac = if boot_total > 0 {
            n.boot_rx_bytes as f32 / boot_total as f32
        } else {
            0.5
        };

        // 抽屉覆盖层（含点击空白关闭遮罩）
        div()
            .absolute()
            .inset_0()
            .flex()
            .child(
                div()
                    .id("probe-drawer-backdrop")
                    .flex_1()
                    .h_full()
                    .bg(gpui_kit::black().opacity(0.32))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.drawer_host_id = None;
                        this.geo_picker_open = false;
                        cx.notify();
                    })),
            )
            .child(
                v_flex()
                    .w(DRAWER_WIDTH)
                    .h_full()
                    .bg(cx.theme().sidebar)
                    .border_l_1()
                    .border_color(cx.theme().border)
                    .shadow_lg()
                    // 抽屉页头
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .px_4()
                            .py_3()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .items_start()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .size(px(8.))
                                                    .rounded_full()
                                                    .bg(status_dot_color(n.status, cx)),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_semibold()
                                                    .text_color(cx.theme().foreground)
                                                    .truncate()
                                                    .child(n.name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .px_1p5()
                                                    .py(px(1.))
                                                    .rounded(px(4.))
                                                    .bg(link_tone.opacity(0.14))
                                                    .font_family(mono.clone())
                                                    .text_size(px(10.))
                                                    .text_color(link_tone)
                                                    .child(SharedString::from(format!(
                                                        "{} · {}",
                                                        n.link_kind.label(),
                                                        n.group_name
                                                    ))),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .mt_1()
                                            .items_center()
                                            .gap_2()
                                            .text_size(px(11.5))
                                            .text_color(palette::idle(cx))
                                            .child(SharedString::from(format!(
                                                "{} · {}",
                                                n.geo.country_code, n.geo.city
                                            )))
                                            .child(
                                                div()
                                                    .id("probe-drawer-ip-toggle")
                                                    .px_1p5()
                                                    .py(px(1.))
                                                    .rounded(px(4.))
                                                    .bg(palette::surface(cx))
                                                    .border_1()
                                                    .border_color(cx.theme().border)
                                                    .font_family(mono.clone())
                                                    .text_size(px(11.))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.ip_revealed = !this.ip_revealed;
                                                        cx.notify();
                                                    }))
                                                    .child(ip_display),
                                            ),
                                    ),
                            )
                            .child(
                                Button::new("probe-drawer-close")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Close)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.drawer_host_id = None;
                                        this.geo_picker_open = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    // 快捷动作条
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .px_4()
                            .py_2()
                            .gap_1p5()
                            .items_center()
                            .flex_wrap()
                            .border_b_1()
                            .border_color(cx.theme().border.opacity(0.7))
                            .bg(palette::recessed(cx))
                            .child(
                                Button::new("probe-drawer-ssh")
                                    .primary()
                                    .xsmall()
                                    .icon(AppIcon::Terminal)
                                    .label(t!("probe.btn_open_ssh"))
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(GlobalProbePanelEvent::OpenHost(id_ssh.clone()));
                                    })),
                            )
                            .child(
                                Button::new("probe-drawer-sftp")
                                    .xsmall()
                                    .icon(IconName::Folder)
                                    .label("SFTP")
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(GlobalProbePanelEvent::OpenHostSftp(
                                            id_sftp.clone(),
                                        ));
                                    })),
                            )
                            .child(
                                Button::new("probe-drawer-geo")
                                    .xsmall()
                                    .icon(IconName::Globe)
                                    .label(t!("probe.drawer_geo_label"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.geo_picker_open = !this.geo_picker_open;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                h_flex()
                                    .ml_auto()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        Button::new("probe-drawer-refresh")
                                            .ghost()
                                            .xsmall()
                                            .icon(IconName::RefreshCw)
                                            .tooltip(t!("probe.btn_refresh"))
                                            .on_click(cx.listener(|this, _, _, _| {
                                                this.service.trigger_refresh();
                                            })),
                                    )
                                    .child(
                                        Button::new("probe-drawer-remove")
                                            .custom(danger_ghost)
                                            .xsmall()
                                            .icon(
                                                Icon::new(AppIcon::Trash)
                                                    .text_color(cx.theme().danger),
                                            )
                                            .label(t!("probe.btn_remove_short"))
                                            .tooltip(t!("probe.btn_remove_host"))
                                            .accessibility_id(t!("probe.btn_remove_host"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.remove_host(
                                                    id_remove.clone(),
                                                    name_remove.clone(),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    )
                    // 抽屉可滚主体
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .p_4()
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap_3()
                                    // 可选地理机房快速覆盖条
                                    .when(self.geo_picker_open, |body| {
                                        let id_auto = id_geo.clone();
                                        body.child(
                                            v_flex()
                                                .p_2p5()
                                                .gap_1p5()
                                                .rounded(px(7.))
                                                .bg(cx.theme().secondary.opacity(0.45))
                                                .border_1()
                                                .border_color(cx.theme().border)
                                                .child(
                                                    h_flex()
                                                        .justify_between()
                                                        .items_center()
                                                        .text_xs()
                                                        .child(SharedString::from(t!(
                                                            "probe.drawer_geo_label"
                                                        )))
                                                        .child(
                                                            Button::new("probe-geo-reset")
                                                                .ghost()
                                                                .xsmall()
                                                                .label(t!("probe.drawer_geo_auto"))
                                                                .on_click(cx.listener(
                                                                    move |this, _, window, cx| {
                                                                        let svc =
                                                                            this.service.clone();
                                                                        let id = id_auto.clone();
                                                                        this.geo_picker_open =
                                                                            false;
                                                                        cx.spawn_in(
                                                                            window,
                                                                            async move |_, _| {
                                                                                let _ = svc
                                                                                    .set_host_geo(
                                                                                        &id, None,
                                                                                    )
                                                                                    .await;
                                                                            },
                                                                        )
                                                                        .detach();
                                                                        cx.notify();
                                                                    },
                                                                )),
                                                        ),
                                                )
                                                .child(h_flex().flex_wrap().gap_1().children(
                                                    preset_cities().into_iter().enumerate().map(
                                                        |(ix, geo): (usize, ProbeGeo)| {
                                                            let id_set = id_geo.clone();
                                                            let label: SharedString = format!(
                                                                "{} {}",
                                                                geo.country_code, geo.city
                                                            )
                                                            .into();
                                                            div()
                                                                .id(ElementId::Name(
                                                                    format!("geo-preset-{ix}")
                                                                        .into(),
                                                                ))
                                                                .px_1p5()
                                                                .py(px(2.))
                                                                .rounded(px(4.))
                                                                .bg(palette::recessed(cx))
                                                                .border_1()
                                                                .border_color(cx.theme().border)
                                                                .text_size(px(11.))
                                                                .cursor_pointer()
                                                                .hover(|s| {
                                                                    s.bg(palette::surface(cx))
                                                                })
                                                                .on_click(cx.listener(
                                                                    move |this, _, window, cx| {
                                                                        let svc =
                                                                            this.service.clone();
                                                                        let id = id_set.clone();
                                                                        let chosen = geo.clone();
                                                                        this.geo_picker_open =
                                                                            false;
                                                                        cx.spawn_in(
                                                                            window,
                                                                            async move |_, _| {
                                                                                let _ = svc
                                                                                    .set_host_geo(
                                                                                        &id,
                                                                                        Some(
                                                                                            chosen,
                                                                                        ),
                                                                                    )
                                                                                    .await;
                                                                            },
                                                                        )
                                                                        .detach();
                                                                        cx.notify();
                                                                    },
                                                                ))
                                                                .child(label)
                                                        },
                                                    ),
                                                )),
                                        )
                                    })
                                    // 活跃告警 / 错误横幅
                                    .when_some(n.alert_reason.clone(), |body, reason| {
                                        let col: Hsla = if n.status == NodeStatus::Offline {
                                            rgb(0xd0605e).into()
                                        } else {
                                            palette::amber()
                                        };
                                        body.child(
                                            div()
                                                .px_2p5()
                                                .py_2()
                                                .rounded(px(6.))
                                                .bg(col.opacity(0.12))
                                                .border_1()
                                                .border_color(col.opacity(0.4))
                                                .text_xs()
                                                .text_color(col)
                                                .child(reason),
                                        )
                                    })
                                    // 4 格硬件与系统摘要
                                    .child(
                                        v_flex()
                                            .gap_1p5()
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .child(small_kv(
                                                        t!("probe.drawer_sys_kernel").into(),
                                                        format!(
                                                            "{} {}",
                                                            if n.sysinfo.os.is_empty() {
                                                                "—"
                                                            } else {
                                                                n.sysinfo.os.as_ref()
                                                            },
                                                            n.sysinfo
                                                                .kernel
                                                                .split('-')
                                                                .next()
                                                                .unwrap_or("")
                                                        )
                                                        .into(),
                                                        None,
                                                        mono.clone(),
                                                        cx,
                                                    ))
                                                    .child(small_kv(
                                                        t!("probe.drawer_cpu_spec").into(),
                                                        if n.sysinfo.cpu_model.is_empty() {
                                                            format!("{} vCPU", n.sysinfo.vcpu)
                                                                .into()
                                                        } else {
                                                            format!(
                                                                "{}C · {}",
                                                                n.sysinfo.vcpu,
                                                                n.sysinfo.cpu_model
                                                            )
                                                            .into()
                                                        },
                                                        None,
                                                        mono.clone(),
                                                        cx,
                                                    )),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_1p5()
                                                    .child(small_kv(
                                                        t!("probe.drawer_uptime_load").into(),
                                                        format!(
                                                            "{} · {:.2} {:.2}",
                                                            n.uptime, n.load_avg[0], n.load_avg[1]
                                                        )
                                                        .into(),
                                                        None,
                                                        mono.clone(),
                                                        cx,
                                                    ))
                                                    .child(small_kv(
                                                        t!("probe.drawer_rtt_loss").into(),
                                                        match n.rtt_ms {
                                                            Some(ms) => format!(
                                                                "{ms} ms · {:.1}%",
                                                                n.loss_percent
                                                            )
                                                            .into(),
                                                            None => t!("probe.status_offline")
                                                                .into(),
                                                        },
                                                        Some(probe_rtt_color(n.rtt_ms, cx)),
                                                        mono.clone(),
                                                        cx,
                                                    )),
                                            ),
                                    )
                                    // CPU 面积图 + 每核小进度条
                                    .child(drawer_chart_card(
                                        t!("probe.drawer_cpu_trend").into(),
                                        format!("{:.1}%", n.cpu_percent).into(),
                                        palette::teal(),
                                        single_area_chart(
                                            "drawer-cpu-chart",
                                            cpu_pts,
                                            palette::teal(),
                                            px(58.),
                                            "%",
                                        ),
                                        (!n.cpu_per_core.is_empty()).then(|| {
                                            h_flex()
                                                .mt_2()
                                                .flex_wrap()
                                                .gap_1()
                                                .children(n.cpu_per_core.iter().take(16).enumerate().map(
                                                    |(idx, &pct)| {
                                                        div()
                                                            .w(px(96.))
                                                            .px_1p5()
                                                            .py_1()
                                                            .rounded(px(4.))
                                                            .bg(palette::recessed(cx))
                                                            .child(
                                                                h_flex()
                                                                    .justify_between()
                                                                    .font_family(mono.clone())
                                                                    .text_size(px(10.))
                                                                    .child(SharedString::from(
                                                                        format!("C{idx}"),
                                                                    ))
                                                                    .child(SharedString::from(
                                                                        format!("{pct:.0}%"),
                                                                    )),
                                                            )
                                                            .child(
                                                                div()
                                                                    .mt(px(2.))
                                                                    .h(px(3.))
                                                                    .w_full()
                                                                    .rounded_full()
                                                                    .bg(cx.theme().border)
                                                                    .child(
                                                                        div()
                                                                            .h_full()
                                                                            .w(relative(
                                                                                (pct / 100.0)
                                                                                    .clamp(0., 1.),
                                                                            ))
                                                                            .rounded_full()
                                                                            .bg(palette::teal()),
                                                                    ),
                                                            )
                                                    },
                                                ))
                                                .into_any_element()
                                        }),
                                        mono.clone(),
                                        cx,
                                    ))
                                    // 内存面积图
                                    .child(drawer_chart_card(
                                        t!("probe.drawer_mem_trend").into(),
                                        format!(
                                            "{:.1} / {:.1} GB ({:.1}%)",
                                            n.mem_used_gb, n.mem_total_gb, n.mem_percent
                                        )
                                        .into(),
                                        palette::sky(),
                                        single_area_chart(
                                            "drawer-mem-chart",
                                            mem_pts,
                                            palette::sky(),
                                            px(48.),
                                            "%",
                                        ),
                                        None,
                                        mono.clone(),
                                        cx,
                                    ))
                                    // 双色网络吞吐图
                                    .child(drawer_chart_card(
                                        t!("probe.drawer_net_trend").into(),
                                        format!(
                                            "↓ {} / ↑ {}",
                                            format_rate(n.net_in_kbps),
                                            format_rate(n.net_out_kbps)
                                        )
                                        .into(),
                                        palette::teal(),
                                        dual_area_chart(
                                            "drawer-net-chart",
                                            net_pts,
                                            palette::teal(),
                                            palette::sky(),
                                            px(54.),
                                        ),
                                        None,
                                        mono.clone(),
                                        cx,
                                    ))
                                    // RTT 波动图
                                    .child(drawer_chart_card(
                                        t!("probe.drawer_rtt_trend").into(),
                                        n.rtt_ms
                                            .map(|ms| format!("{ms} ms"))
                                            .unwrap_or_else(|| "—".into())
                                            .into(),
                                        palette::amber(),
                                        single_area_chart(
                                            "drawer-rtt-chart",
                                            rtt_pts,
                                            palette::amber(),
                                            px(44.),
                                            " ms",
                                        ),
                                        None,
                                        mono.clone(),
                                        cx,
                                    ))
                                    // 磁盘 + 开机累计收发
                                    .child(
                                        v_flex()
                                            .w_full()
                                            .p_2p5()
                                            .gap_2p5()
                                            .rounded(px(8.))
                                            .bg(cx.theme().secondary.opacity(0.4))
                                            .border_1()
                                            .border_color(cx.theme().border)
                                            .child(
                                                v_flex()
                                                    .gap_1()
                                                    .child(
                                                        h_flex()
                                                            .justify_between()
                                                            .text_xs()
                                                            .child(SharedString::from(t!(
                                                                "probe.drawer_disk_usage"
                                                            )))
                                                            .child(
                                                                div()
                                                                    .font_family(mono.clone())
                                                                    .child(SharedString::from(
                                                                        format!(
                                                                            "{:.0} / {:.0} GB ({:.1}%)",
                                                                            n.disk_used_gb,
                                                                            n.disk_total_gb,
                                                                            n.disk_percent
                                                                        ),
                                                                    )),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .h(px(5.))
                                                            .rounded_full()
                                                            .bg(palette::recessed(cx))
                                                            .overflow_hidden()
                                                            .child(
                                                                div()
                                                                    .h_full()
                                                                    .w(relative(
                                                                        (n.disk_percent / 100.0)
                                                                            .clamp(0., 1.),
                                                                    ))
                                                                    .rounded_full()
                                                                    .bg(if n.disk_percent >= 85.0 {
                                                                        rgb(0xd0605e).into()
                                                                    } else {
                                                                        palette::coral()
                                                                    }),
                                                            ),
                                                    ),
                                            )
                                            .child(
                                                v_flex()
                                                    .gap_1()
                                                    .child(
                                                        h_flex()
                                                            .justify_between()
                                                            .text_xs()
                                                            .child(SharedString::from(t!(
                                                                "probe.drawer_boot_traffic"
                                                            )))
                                                            .child(
                                                                div()
                                                                    .font_family(mono)
                                                                    .child(SharedString::from(
                                                                        format!(
                                                                            "↓ {} / ↑ {}",
                                                                            format_boot_bytes(
                                                                                n.boot_rx_bytes
                                                                            ),
                                                                            format_boot_bytes(
                                                                                n.boot_tx_bytes
                                                                            )
                                                                        ),
                                                                    )),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .w_full()
                                                            .h(px(5.))
                                                            .rounded_full()
                                                            .bg(palette::recessed(cx))
                                                            .overflow_hidden()
                                                            .flex()
                                                            .child(
                                                                div()
                                                                    .h_full()
                                                                    .w(relative(rx_frac))
                                                                    .bg(palette::teal()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .h_full()
                                                                    .w(relative(1.0 - rx_frac))
                                                                    .bg(palette::sky()),
                                                            ),
                                                    ),
                                            ),
                                    ),
                            ),
                    ),
            )
    }
}

impl Focusable for GlobalProbePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for GlobalProbePanel {
    fn panel_name(&self) -> &'static str {
        "GlobalProbePanel"
    }

    fn on_added_to(
        &mut self,
        _: WeakEntity<TabGroup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.service.set_panel_open(true);
        cx.focus_self(window);
        cx.notify();
    }

    fn on_removed(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.service.set_panel_open(false);
    }
}

impl Panel for GlobalProbePanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.snapshot.running;
        h_flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .flex_shrink_0()
                    .size(TAB_DOT_SIZE)
                    .rounded_full()
                    .bg(if running {
                        palette::teal()
                    } else {
                        palette::idle(cx)
                    }),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(SharedString::from(t!("sidebar.probe"))),
            )
            .child(
                Button::new("global-probe-panel-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close(window, cx);
                    })),
            )
    }

    fn title_suffix(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        Some(super::SessionGroupPanel::tab_bar_create_button(
            cx.entity_id(),
            cx,
        ))
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for GlobalProbePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let drawer_node = self.drawer_host_id.as_ref().and_then(|id| {
            self.snapshot
                .nodes
                .iter()
                .find(|n| &n.host_id == id)
                .cloned()
        });

        div()
            .id("global-probe-panel")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .v_flex()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_header(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .px_5()
                    .py_4()
                    .child(match self.main_tab {
                        ProbeMainTab::Fleet => self.render_fleet_tab(cx),
                        ProbeMainTab::Network => self.render_network_tab(cx),
                        ProbeMainTab::Alerts => self.render_alerts_tab(cx),
                    }),
            )
            .when_some(drawer_node, |root, node| {
                root.child(self.render_detail_drawer(&node, cx))
            })
    }
}

// ---------------------------------------------------------------------------
// 静态辅助视图构件
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn kpi_card(
    title: SharedString,
    right_tag: SharedString,
    right_tone: Hsla,
    value: SharedString,
    sub_right: SharedString,
    bottom: AnyElement,
    mono: SharedString,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .px_3()
        .py_2p5()
        .rounded(cx.theme().radius)
        .bg(cx.theme().secondary.opacity(0.4))
        .border_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .text_size(px(11.5))
                .child(div().text_color(palette::idle(cx)).child(title))
                .child(
                    div()
                        .font_family(mono.clone())
                        .text_color(right_tone)
                        .truncate()
                        .child(right_tag),
                ),
        )
        .child(
            h_flex()
                .mt_1()
                .justify_between()
                .items_baseline()
                .gap_2()
                .child(
                    div()
                        .font_family(mono.clone())
                        .text_size(px(17.))
                        .font_semibold()
                        .text_color(cx.theme().foreground)
                        .truncate()
                        .child(value),
                )
                .child(
                    div()
                        .font_family(mono)
                        .text_size(px(11.))
                        .text_color(palette::idle(cx))
                        .flex_shrink_0()
                        .child(sub_right),
                ),
        )
        .child(div().mt_1p5().child(bottom))
}

fn legend_dot(color: Hsla, label: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_1()
        .text_size(px(11.))
        .text_color(palette::idle(cx))
        .child(div().size(px(6.)).rounded_full().bg(color))
        .child(label.into())
}

fn view_mode_btn(
    id: &'static str,
    icon: Icon,
    label: SharedString,
    active: bool,
    cx: &App,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .px_2()
        .py(px(2.))
        .gap_1()
        .rounded(px(4.))
        .items_center()
        .cursor_pointer()
        .text_size(px(11.5))
        .when(active, |this| {
            this.bg(cx.theme().secondary)
                .text_color(cx.theme().foreground)
        })
        .when(!active, |this| {
            this.text_color(palette::idle(cx))
                .hover(|s| s.text_color(cx.theme().foreground))
        })
        .on_click(on_click)
        .child(icon.with_size(px(12.)))
        .child(label)
}

fn small_kv(
    k: SharedString,
    v: SharedString,
    tone: Option<Hsla>,
    mono: SharedString,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .px_2p5()
        .py_1p5()
        .rounded(px(6.))
        .bg(cx.theme().secondary.opacity(0.4))
        .border_1()
        .border_color(cx.theme().border)
        .child(div().text_size(px(10.5)).text_color(palette::idle(cx)).child(k))
        .child(
            div()
                .mt(px(1.))
                .font_family(mono)
                .text_xs()
                .font_medium()
                .text_color(tone.unwrap_or(cx.theme().foreground))
                .truncate()
                .child(v),
        )
}

fn drawer_chart_card(
    title: SharedString,
    value: SharedString,
    value_tone: Hsla,
    chart: AnyElement,
    extra: Option<AnyElement>,
    mono: SharedString,
    cx: &App,
) -> impl IntoElement {
    div()
        .w_full()
        .p_2p5()
        .rounded(px(8.))
        .bg(cx.theme().secondary.opacity(0.4))
        .border_1()
        .border_color(cx.theme().border)
        .child(
            h_flex()
                .mb_1p5()
                .justify_between()
                .items_center()
                .text_xs()
                .child(div().text_color(palette::idle(cx)).child(title))
                .child(
                    div()
                        .font_family(mono)
                        .font_semibold()
                        .text_color(value_tone)
                        .child(value),
                ),
        )
        .child(chart)
        .when_some(extra, |card, el| card.child(el))
}

fn single_area_chart(
    id: &'static str,
    data: Vec<SinglePoint>,
    color: Hsla,
    height: Pixels,
    unit: &'static str,
) -> AnyElement {
    if data.len() < 2 {
        return div().w_full().h(height).into_any_element();
    }
    div()
        .w_full()
        .h(height)
        .child(
            AreaChart::new(data)
                .id(id)
                .appear(false)
                .x(|p| p.label.clone())
                .y(|p| p.val)
                .stroke(color)
                .fill(linear_gradient(
                    0.,
                    linear_color_stop(color.opacity(0.38), 1.),
                    linear_color_stop(color.opacity(0.02), 0.),
                ))
                .x_axis(false)
                .grid(false)
                .tooltip_value(move |_, _, v| SharedString::from(format!("{v:.1}{unit}"))),
        )
        .into_any_element()
}

fn dual_area_chart(
    id: &'static str,
    data: Vec<DualPoint>,
    c1: Hsla,
    c2: Hsla,
    height: Pixels,
) -> AnyElement {
    if data.len() < 2 {
        return div().w_full().h(height).into_any_element();
    }
    div()
        .w_full()
        .h(height)
        .child(
            AreaChart::new(data)
                .id(id)
                .appear(false)
                .x(|p| p.label.clone())
                .y(|p| p.a)
                .stroke(c1)
                .fill(linear_gradient(
                    0.,
                    linear_color_stop(c1.opacity(0.28), 1.),
                    linear_color_stop(c1.opacity(0.02), 0.),
                ))
                .name("Rx")
                .y(|p| p.b)
                .stroke(c2)
                .fill(linear_gradient(
                    0.,
                    linear_color_stop(c2.opacity(0.20), 1.),
                    linear_color_stop(c2.opacity(0.02), 0.),
                ))
                .name("Tx")
                .x_axis(false)
                .grid(false)
                .tooltip_value(|_, _, v| SharedString::from(format_rate(v as f32))),
        )
        .into_any_element()
}

/// 隐私脱敏 IPv4 地址（`154.17.184.22` → `154.17.***.22`），域名保持原样。
fn mask_address(raw: &str) -> String {
    let parts: Vec<&str> = raw.split('.').collect();
    if parts.len() == 4 && parts.iter().all(|p| p.parse::<u8>().is_ok()) {
        format!("{}.{}.***.{}", parts[0], parts[1], parts[3])
    } else {
        raw.to_owned()
    }
}
