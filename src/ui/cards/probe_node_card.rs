//! 全球监测大盘「卡片墙」视图里的单台节点卡片。
//!
//! 固定高度（[`PROBE_CARD_HEIGHT`]）、纯装饰壳用 block `div()`，避免内容尺寸
//! 嵌套 flex 拖慢 120fps 渲染。只收数据与回调，不持有任何服务或状态。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::ContextMenuExt as _,
};
use gpui_kit::{
    App, ElementId, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, relative, rgb,
};

use crate::{
    probe::{NodeStatus, ProbeLinkKind, ProbeNodeSnapshot},
    ui::{
        bars::format_rate,
        menus::{ProbeNodeAction, ProbeNodeActionHandler, ProbeNodeMenu},
        theme::{AppIcon, palette},
    },
};

/// 节点卡片固定高度，尺寸确定避免每帧二次量测。
pub const PROBE_CARD_HEIGHT: Pixels = px(186.);

type HostActionHandler = Rc<dyn Fn(SharedString, &mut Window, &mut App)>;

/// 将字节数格式化为紧凑的累计流量字符串（例如 `862G` / `1.47T`）。
pub fn format_boot_bytes(bytes: u64) -> SharedString {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    const TB: f64 = GB * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.2}T", b / TB).into()
    } else if b >= GB {
        format!("{:.0}G", b / GB).into()
    } else if b >= MB {
        format!("{:.0}M", b / MB).into()
    } else if b >= KB {
        format!("{:.0}K", b / KB).into()
    } else {
        format!("{bytes}B").into()
    }
}

/// RTT 语义色（`<60ms` 青、`<150ms` 琥珀、`>=150ms` 红）。
pub fn probe_rtt_color(rtt_ms: Option<u32>, cx: &App) -> Hsla {
    match rtt_ms {
        None => palette::idle(cx),
        Some(ms) if ms < 60 => palette::teal(),
        Some(ms) if ms < 150 => palette::amber(),
        Some(_) => rgb(0xd0605e).into(),
    }
}

/// 非直连路径徽章语义色。
pub fn link_badge_tone(kind: ProbeLinkKind, cx: &App) -> Hsla {
    match kind {
        ProbeLinkKind::Direct => palette::idle(cx),
        ProbeLinkKind::EasyTier => palette::teal(),
        ProbeLinkKind::Socks5 | ProbeLinkKind::Clash => palette::sky(),
        ProbeLinkKind::Jump => palette::coral(),
    }
}

/// 节点状态点颜色。
pub fn status_dot_color(status: NodeStatus, cx: &App) -> Hsla {
    match status {
        NodeStatus::Online => palette::green(),
        NodeStatus::Warn => palette::amber(),
        NodeStatus::Offline => rgb(0xd0605e).into(),
        NodeStatus::Pending => palette::idle(cx),
    }
}

fn pct_bar_color(pct: f32, default_tone: Hsla) -> Hsla {
    if pct >= 85.0 {
        rgb(0xd0605e).into()
    } else if pct >= 70.0 {
        palette::amber()
    } else {
        default_tone
    }
}

/// 全球监测单节点卡片。
#[derive(IntoElement)]
pub struct ProbeNodeCard {
    node: ProbeNodeSnapshot,
    selected: bool,
    on_select: Option<HostActionHandler>,
    on_open_ssh: Option<HostActionHandler>,
    on_open_sftp: Option<HostActionHandler>,
    on_remove: Option<HostActionHandler>,
}

impl ProbeNodeCard {
    pub fn new(node: ProbeNodeSnapshot) -> Self {
        Self {
            node,
            selected: false,
            on_select: None,
            on_open_ssh: None,
            on_open_sftp: None,
            on_remove: None,
        }
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn on_select(
        mut self,
        handler: impl Fn(SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }

    pub fn on_open_ssh(
        mut self,
        handler: impl Fn(SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_open_ssh = Some(Rc::new(handler));
        self
    }

    pub fn on_open_sftp(
        mut self,
        handler: impl Fn(SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_open_sftp = Some(Rc::new(handler));
        self
    }

    pub fn on_remove(
        mut self,
        handler: impl Fn(SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_remove = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for ProbeNodeCard {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let n = &self.node;
        let host_id = n.host_id.clone();
        let dot_color = status_dot_color(n.status, cx);
        let mono = cx.theme().mono_font_family.clone();
        let border_color = if self.selected {
            palette::blue()
        } else {
            match n.status {
                NodeStatus::Warn => palette::amber().opacity(0.55),
                NodeStatus::Offline => Hsla::from(rgb(0xd0605e)).opacity(0.5),
                _ => cx.theme().border,
            }
        };

        let meta_line = build_meta_line(n);
        let rtt_text: SharedString = match (n.status, n.rtt_ms) {
            (NodeStatus::Offline, _) => rust_i18n::t!("probe.status_offline").into(),
            (NodeStatus::Pending, None) => "…".into(),
            (_, Some(ms)) => format!("{ms}ms").into(),
            (_, None) => "—".into(),
        };
        let rtt_color = probe_rtt_color(n.rtt_ms, cx);

        let on_select = self.on_select.clone();
        let on_open_ssh = self.on_open_ssh.clone();
        let on_open_sftp = self.on_open_sftp.clone();
        let on_remove = self.on_remove.clone();
        let id_select = host_id.clone();
        let id_ssh = host_id.clone();
        let id_sftp = host_id.clone();
        let id_remove = host_id.clone();

        let menu_select = self.on_select.clone();
        let menu_ssh = self.on_open_ssh.clone();
        let menu_sftp = self.on_open_sftp.clone();
        let menu_remove = self.on_remove.clone();
        let id_menu = host_id.clone();
        let menu_handler: ProbeNodeActionHandler = Rc::new(move |action, window, cx| match action {
            ProbeNodeAction::ViewDetail => {
                if let Some(cb) = menu_select.as_ref() {
                    cb(id_menu.clone(), window, cx);
                }
            }
            ProbeNodeAction::OpenSsh => {
                if let Some(cb) = menu_ssh.as_ref() {
                    cb(id_menu.clone(), window, cx);
                }
            }
            ProbeNodeAction::OpenSftp => {
                if let Some(cb) = menu_sftp.as_ref() {
                    cb(id_menu.clone(), window, cx);
                }
            }
            ProbeNodeAction::Remove => {
                if let Some(cb) = menu_remove.as_ref() {
                    cb(id_menu.clone(), window, cx);
                }
            }
        });

        let boot_total = format_boot_bytes(n.boot_rx_bytes.saturating_add(n.boot_tx_bytes));

        div()
            .id(ElementId::Name(format!("probe-card-{}", n.host_id).into()))
            .h(PROBE_CARD_HEIGHT)
            .w_full()
            .px_3()
            .py_2p5()
            .rounded(cx.theme().radius)
            .bg(cx.theme().secondary.opacity(0.42))
            .border_1()
            .border_color(border_color)
            .when(n.status == NodeStatus::Offline, |this| this.opacity(0.84))
            .cursor_pointer()
            .hover(|s| s.bg(palette::surface(cx)).border_color(cx.theme().ring.opacity(0.5)))
            .on_click(move |_, window, cx| {
                if let Some(cb) = on_select.as_ref() {
                    cb(id_select.clone(), window, cx);
                }
            })
            .flex()
            .flex_col()
            .justify_between()
            // 顶部：状态点 + 国家码 + 主机名 + 路径徽章 + RTT + 快捷按钮
            .child(
                div()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(7.))
                                    .rounded_full()
                                    .bg(dot_color),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(mono.clone())
                                    .text_size(px(10.5))
                                    .font_semibold()
                                    .text_color(palette::idle(cx))
                                    .child(n.geo.country_code.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(n.name.clone()),
                            )
                            .when(!n.link_kind.is_direct(), |row| {
                                let tone = link_badge_tone(n.link_kind, cx);
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1()
                                        .py(px(1.))
                                        .rounded(px(3.))
                                        .bg(tone.opacity(0.14))
                                        .font_family(mono.clone())
                                        .text_size(px(9.5))
                                        .text_color(tone)
                                        .child(n.link_kind.label()),
                                )
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py(px(2.))
                                    .rounded(px(4.))
                                    .bg(palette::recessed(cx))
                                    .border_1()
                                    .border_color(cx.theme().border.opacity(0.6))
                                    .font_family(mono.clone())
                                    .text_size(px(11.))
                                    .text_color(rtt_color)
                                    .child(rtt_text),
                            )
                            .child(
                                Button::new(ElementId::Name(
                                    format!("probe-card-ssh-{}", n.host_id).into(),
                                ))
                                .ghost()
                                .xsmall()
                                .icon(AppIcon::Terminal)
                                .tooltip(rust_i18n::t!("probe.btn_open_ssh"))
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    if let Some(cb) = on_open_ssh.as_ref() {
                                        cb(id_ssh.clone(), window, cx);
                                    }
                                }),
                            )
                            .child(
                                Button::new(ElementId::Name(
                                    format!("probe-card-sftp-{}", n.host_id).into(),
                                ))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Folder)
                                .tooltip("SFTP")
                                .on_click(move |_, window, cx| {
                                    cx.stop_propagation();
                                    if let Some(cb) = on_open_sftp.as_ref() {
                                        cb(id_sftp.clone(), window, cx);
                                    }
                                }),
                            )
                            .when_some(on_remove, |row, on_remove| {
                                row.child(
                                    Button::new(ElementId::Name(
                                        format!("probe-card-remove-{}", n.host_id).into(),
                                    ))
                                    .ghost()
                                    .xsmall()
                                    .icon(AppIcon::Trash)
                                    .tooltip(rust_i18n::t!("probe.btn_remove_host"))
                                    .accessibility_id(rust_i18n::t!("probe.btn_remove_host"))
                                    .on_click(move |_, window, cx| {
                                        cx.stop_propagation();
                                        on_remove(id_remove.clone(), window, cx);
                                    }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .mt(px(2.))
                            .w_full()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(palette::idle(cx))
                            .child(meta_line),
                    ),
            )
            // 中部：CPU / RAM / DISK 三条资源进度条，或离线/错误提示条
            .child(if n.status == NodeStatus::Offline {
                let msg = n
                    .alert_reason
                    .clone()
                    .unwrap_or_else(|| rust_i18n::t!("probe.status_offline").into());
                div()
                    .my_1()
                    .px_2p5()
                    .py_2()
                    .rounded(px(6.))
                    .bg(Hsla::from(rgb(0xd0605e)).opacity(0.12))
                    .border_1()
                    .border_color(Hsla::from(rgb(0xd0605e)).opacity(0.35))
                    .text_xs()
                    .text_color(rgb(0xd0605e))
                    .truncate()
                    .child(msg)
                    .into_any_element()
            } else {
                div()
                    .child(metric_bar_row(
                        "CPU",
                        n.cpu_percent,
                        pct_bar_color(n.cpu_percent, palette::teal()),
                        mono.clone(),
                        cx,
                    ))
                    .child(metric_bar_row(
                        "RAM",
                        n.mem_percent,
                        pct_bar_color(n.mem_percent, palette::sky()),
                        mono.clone(),
                        cx,
                    ))
                    .child(metric_bar_row(
                        "DSK",
                        n.disk_percent,
                        pct_bar_color(n.disk_percent, palette::coral()),
                        mono.clone(),
                        cx,
                    ))
                    .into_any_element()
            })
            // 底部：实时上下行速率 + 开机累计收发
            .child(
                h_flex()
                    .w_full()
                    .pt_2()
                    .border_t_1()
                    .border_color(cx.theme().border.opacity(0.65))
                    .items_center()
                    .justify_between()
                    .text_size(px(11.))
                    .font_family(mono)
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_color(palette::teal())
                                    .child(SharedString::from(format!(
                                        "↓ {}",
                                        format_rate(n.net_in_kbps)
                                    ))),
                            )
                            .child(
                                div()
                                    .text_color(palette::sky())
                                    .child(SharedString::from(format!(
                                        "↑ {}",
                                        format_rate(n.net_out_kbps)
                                    ))),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(palette::idle(cx))
                            .child(SharedString::from(format!(
                                "{} {boot_total}",
                                rust_i18n::t!("probe.col_boot_total")
                            ))),
                    ),
            )
            .context_menu(ProbeNodeMenu::items_for(Some(menu_handler)))
    }
}

fn metric_bar_row(
    label: &'static str,
    pct: f32,
    fill_color: Hsla,
    mono: SharedString,
    cx: &App,
) -> impl IntoElement {
    let clamped = pct.clamp(0.0, 100.0);
    h_flex()
        .w_full()
        .h(px(20.))
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(28.))
                .flex_shrink_0()
                .font_family(mono.clone())
                .text_size(px(10.5))
                .text_color(palette::idle(cx))
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .h(px(5.))
                .rounded_full()
                .bg(palette::recessed(cx))
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(relative(clamped / 100.0))
                        .rounded_full()
                        .bg(fill_color),
                ),
        )
        .child(
            div()
                .w(px(40.))
                .flex_shrink_0()
                .text_right()
                .font_family(mono)
                .text_size(px(11.))
                .text_color(if clamped >= 85.0 {
                    rgb(0xd0605e).into()
                } else {
                    cx.theme().foreground
                })
                .child(SharedString::from(format!("{clamped:.1}%"))),
        )
}

fn build_meta_line(n: &ProbeNodeSnapshot) -> SharedString {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    if !n.geo.city.is_empty() {
        parts.push(n.geo.city.to_string());
    }
    if !n.geo.isp.is_empty() {
        parts.push(n.geo.isp.to_string());
    } else if !n.group_name.is_empty() {
        parts.push(n.group_name.to_string());
    }
    if n.sysinfo.vcpu > 0 || n.mem_total_gb > 0. {
        let mut spec = String::new();
        if n.sysinfo.vcpu > 0 {
            spec.push_str(&format!("{}C", n.sysinfo.vcpu));
        }
        if n.mem_total_gb > 0. {
            if !spec.is_empty() {
                spec.push(' ');
            }
            spec.push_str(&format!("{:.0}G", n.mem_total_gb));
        }
        parts.push(spec);
    }
    if n.uptime.as_ref() != "—" && !n.uptime.is_empty() {
        parts.push(format!("Up {}", n.uptime));
    }
    if parts.is_empty() {
        format!("{}:{}", n.hostname, n.port).into()
    } else {
        parts.join(" · ").into()
    }
}
