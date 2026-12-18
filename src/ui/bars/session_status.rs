//! 会话状态栏：终端下沿那一条，说明"这条连接现在什么状况"。
//!
//! 和上沿的 [`super::SessionInfoBar`] 分工：那一条答的是"我是谁"（`user@host`、
//! 当前目录、这个终端上能做的动作），一眼看完就不用再看；这一条答的是
//! "现在怎么样"，一直在变。主机名在两条上都留了一格 —— 终端占满视野时，
//! 下沿才是余光扫得到的地方；登录地址不重复，那串字太长。
//!
//! 剩下这几格就是全部内容：
//!
//! | 格 | 回答的问题 |
//! | --- | --- |
//! | 主机名 | 这个终端连着哪台机器 |
//! | 连接点 | 这条连接还通不通 |
//! | RTT | 敲下去到看见回显要等多久 |
//! | CPU / MEM / DISK | 对端那台机器忙不忙、还剩多少余量 |
//! | ↓ / ↑ | 对端网卡正在收发多少（下载 / 上传） |
//! | 网格 | 这个终端现在多大（改窗口、分屏之后要看一眼） |
//!
//! 砍掉的是不随时间变的东西（`SSH-2.0`、`UTF-8` 永远是这两个值）、上面那条
//! 已经说过的东西（登录地址），以及和数字说同一件事的东西（进度条、
//! 平均负载的三个数、内存的绝对值 —— 绝对值挪进了 MEM 的悬浮提示）。
//! 状态栏是用余光扫的，格子越少，扫到异常越快。
//!
//! **布局稳定**是这一条的硬要求：它就贴在终端网格下面，自己动一下比什么都刺眼。
//! 三条办法 ——
//!
//! 1. 每格的值都装在写死宽度的盒子里（见 `*_WIDTH`），位数从 `9%` 涨到 `100%`
//!    只是吃掉预留的空白，不推右边的邻居；
//! 2. 格子从不增减。没采到读数、连接断了，那一格显示破折号或"已断开"，
//!    位置照旧 —— 数字要么是真的，要么明确说"还不知道"，但格子一直在；
//! 3. 左边一组读数与右边的网格之间是一个可伸缩的空白，宽度的变化全被它吸收。
//!
//! 除了网格，其余读数都来自 [`crate::session::SessionTelemetry`] ——
//! 右侧监控面板每次采集顺带带回来的那一份（见 [`crate::service::MonitorService`]）。

use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, h_flex, tooltip::Tooltip,
};
use gpui_kit::{
    AnyElement, App, ClickEvent, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    session::SessionTelemetry,
    ui::theme::{AppIcon, palette},
};
use rust_i18n::t;

/// 条的高度。与 [`super::session_info::HEIGHT`] 一致，见那里的说明。
pub const HEIGHT: Pixels = px(26.);

/// 连接点的直径。
const DOT_SIZE: Pixels = px(6.);

/// 各格值的盒子宽度。按各自的最坏情况留：RTT 要装得下 `9999ms` 和"已断开"，
/// 百分比要装得下 `100%`，速率要装得下 `1023 KB/s`，网格要装得下 `999×999`。
/// 留够了就不会有那一下位移。
const LATENCY_WIDTH: Pixels = px(52.);
const PERCENT_WIDTH: Pixels = px(34.);
const RATE_WIDTH: Pixels = px(66.);
const GRID_WIDTH: Pixels = px(58.);
/// FPS 的值只有数字，四位（`9999`）封顶够任何真实屏幕刷新率。
const FPS_WIDTH: Pixels = px(30.);

/// 主机名的最大宽度。名字长短差得很远，不封顶的话一个长名字会把右边的
/// 读数整排推走；超出的部分截断，完整名字留给悬浮提示。
const HOST_WIDTH: Pixels = px(180.);

/// 占用率的三档分界，`(该看一眼了, 过线了)`。低于第一档不上色。
///
/// CPU 与内存共用这一套：过半就算忙起来了。
const BUSY: (f32, f32) = (50., 80.);

/// 磁盘另算一套。根分区六成满是一台机器的常态，照 CPU 那套染色的话这一格
/// 长年挂着警告色，等到真的快写不下了反而看不出区别 —— 盘要满到没法收工
/// 才值得叫一声。
const DISK_BUSY: (f32, f32) = (85., 95.);

/// 时延的三档分界，单位毫秒。
const SLOW_MS: u32 = 80;
const BAD_MS: u32 = 200;

/// 没有读数时那一格的样子。
const UNKNOWN: &str = "—";

/// 终端下沿那一条。
#[derive(IntoElement)]
pub struct SessionStatusBar {
    /// 对端的读数。还没采到第一次时是 `None`。
    telemetry: Option<SessionTelemetry>,
    /// 这条会话连着哪台主机：主机表单里起的显示名，不是 `user@host`。
    host_name: Option<SharedString>,
    connected: bool,
    /// 网格的列数与行数。这是终端自己量出来的，不是示例值。
    grid: (usize, usize),
    /// 会话组开启命令广播时的摘要：`(当前参与广播数, 组内总数)`。非广播或单机标签为 `None`。
    broadcast_status: Option<(usize, usize)>,
    /// 命令块模式开启且已有已完成块时的统计：`(总数, 已折叠数)`。
    block_counts: Option<(usize, usize)>,
    on_toggle_all_blocks: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>>,
}

impl SessionStatusBar {
    pub fn new(telemetry: Option<SessionTelemetry>) -> Self {
        Self {
            telemetry,
            host_name: None,
            connected: true,
            grid: (0, 0),
            broadcast_status: None,
            block_counts: None,
            on_toggle_all_blocks: None,
        }
    }

    /// 命令块模式开启且存在已完成块时的计数摘要（显示在网格尺寸左侧，点击可全部折叠/展开）。
    pub fn block_counts(mut self, counts: Option<(usize, usize)>) -> Self {
        self.block_counts = counts.filter(|(total, _)| *total > 0);
        self
    }

    /// 点击状态栏命令块统计胶囊时的动作（一键全部折叠或全部展开）。
    pub fn on_toggle_all_blocks(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_toggle_all_blocks = Some(Box::new(handler));
        self
    }

    /// 会话组命令广播摘要（仅在广播开启时显示在网格尺寸左侧）。
    pub fn broadcast_status(mut self, status: Option<(usize, usize)>) -> Self {
        self.broadcast_status = status;
        self
    }

    /// 主机显示名。和连接点一起摆在最左边 —— 名字回答"这是哪台"，
    /// 点回答"还通不通"，两者都是这条连接的即时状态。
    pub fn host_name(mut self, name: impl Into<SharedString>) -> Self {
        self.host_name = Some(name.into());
        self
    }

    /// 连接还在不在。
    pub fn connected(mut self, connected: bool) -> Self {
        self.connected = connected;
        self
    }

    /// 网格尺寸：`(列, 行)`。
    pub fn grid(mut self, columns: usize, lines: usize) -> Self {
        self.grid = (columns, lines);
        self
    }
}

impl RenderOnce for SessionStatusBar {
    fn render(mut self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let (columns, lines) = self.grid;
        let on_toggle_all_blocks = self.on_toggle_all_blocks.take();

        h_flex()
            .flex_shrink_0()
            .h(HEIGHT)
            .w_full()
            .items_center()
            .gap_4()
            .px_2()
            .bg(palette::recessed(cx))
            .border_t_1()
            .border_color(cx.theme().border)
            // 等宽字体是"布局稳定"的地基：比例字体下 `1` 比 `0` 窄，
            // 光是数字翻一下，同一格里的字就会晃。
            .font_family(cx.theme().mono_font_family.clone())
            .text_xs()
            .text_color(palette::idle(cx))
            .child(
                // 连接点和主机名是一组：点说“通不通”，名字说“是哪台”。
                // 名字会随窗口变窄而截断，所以给它一个上限，别去挤右边的读数。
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
                    .when_some(self.host_name.clone(), |this, name| {
                        let full = name.clone();
                        this.child(
                            div()
                                .id("session-status-host")
                                .min_w_0()
                                .max_w(HOST_WIDTH)
                                .truncate()
                                .font_semibold()
                                .text_color(cx.theme().foreground)
                                .child(name)
                                .tooltip(move |window, cx| {
                                    Tooltip::new(full.clone()).build(window, cx)
                                }),
                        )
                    }),
            )
            .child(self.render_latency(cx))
            // 一道细竖线把"这条连接"和"那台机器"分开：格子多到四个之后，
            // 光靠间距读起来是一长串不相干的数。
            .child(divider(cx))
            .child(self.render_cpu(cx))
            .child(self.render_memory(cx))
            .child(self.render_disk(cx))
            .child(self.render_download(cx))
            .child(self.render_upload(cx))
            // 左边一组和右边的网格之间留一段会伸缩的空白：条变宽变窄、
            // 数字长短变化，全由它吸收，两边的格子都不动。
            .child(div().flex_1().min_w_0())
            .when_some(self.broadcast_status, |this, (active, total)| {
                let amber = palette::amber();
                this.child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1()
                        .text_color(amber)
                        .font_semibold()
                        .child(
                            Icon::new(AppIcon::Radio)
                                .with_size(px(12.))
                                .text_color(amber),
                        )
                        .child(SharedString::from(t!(
                            "session_group.broadcast_status",
                            active => active,
                            total => total
                        ))),
                )
                .child(divider(cx))
            })
            .when_some(self.block_counts, |this, (total, collapsed)| {
                let label = if collapsed > 0 {
                    SharedString::from(t!(
                        "command_blocks.status_folded",
                        total => total,
                        collapsed => collapsed
                    ))
                } else {
                    SharedString::from(t!("command_blocks.status_total", total => total))
                };
                let tip = SharedString::from(if collapsed < total {
                    t!("command_blocks.collapse_all")
                } else {
                    t!("command_blocks.expand_all")
                });
                let pill = div()
                    .id("session-status-blocks")
                    .flex_shrink_0()
                    .h(px(18.))
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(palette::surface(cx))
                    .text_size(px(10.5))
                    .text_color(cx.theme().foreground.opacity(0.82))
                    .hover(|this| {
                        this.border_color(cx.theme().ring)
                            .text_color(cx.theme().foreground)
                    })
                    .cursor_pointer()
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .when_some(on_toggle_all_blocks, |pill, handler| pill.on_click(handler))
                    .child(label);
                this.child(pill).child(divider(cx))
            })
            .child(
                div()
                    .flex_shrink_0()
                    .w(GRID_WIDTH)
                    .text_right()
                    .child(SharedString::from(format!("{columns}×{lines}"))),
            )
    }
}

impl SessionStatusBar {
    /// RTT。断了就不报上一次探测留下的数字 —— 那个数此刻已经不成立了，
    /// 这一格改说"已断开"，而不是让一个过期的毫秒数继续挂在那儿。
    fn render_latency(&self, cx: &App) -> impl IntoElement {
        let (value, color) = match (self.connected, self.telemetry) {
            (false, _) => (
                SharedString::from(t!("session_status.disconnected")),
                palette::idle(cx),
            ),
            (true, None) => (SharedString::from(UNKNOWN), palette::idle(cx)),
            (true, Some(telemetry)) => {
                let latency = telemetry.latency_ms;
                (
                    SharedString::from(format!("{latency}ms")),
                    latency_color(latency, cx),
                )
            }
        };

        cell("RTT", value, color, LATENCY_WIDTH, cx)
    }

    /// 还作数的那份读数。断了之后上一次采集的数字就不作数了 —— 那是对端
    /// 某一刻的样子，不是现在的。
    fn reading(&self) -> Option<SessionTelemetry> {
        self.telemetry.filter(|_| self.connected)
    }

    fn render_cpu(&self, cx: &App) -> impl IntoElement {
        let (value, color) = percent(
            self.reading().map(|telemetry| telemetry.cpu_percent),
            BUSY,
            cx,
        );

        cell("CPU", value, color, PERCENT_WIDTH, cx)
    }

    fn render_memory(&self, cx: &App) -> impl IntoElement {
        let reading = self.reading().map(|telemetry| {
            (
                telemetry.memory_percent(),
                telemetry.memory_used_gb,
                telemetry.memory_total_gb,
            )
        });

        self.render_capacity(
            "MEM",
            "session-status-memory",
            reading,
            BUSY,
            t!("session_status.memory").into(),
            cx,
        )
    }

    /// 磁盘说的是根分区（采集脚本那句 `df` 问的就是 `/`），不是所有挂载点加起来。
    /// 轻量采集不带这一段，那时候整格是破折号 —— 不能因为没问就报成 0%，
    /// 那会读成"盘是空的"。
    fn render_disk(&self, cx: &App) -> impl IntoElement {
        let reading = self.reading().and_then(|telemetry| {
            Some((
                telemetry.disk_percent()?,
                telemetry.disk_used_gb,
                telemetry.disk_total_gb,
            ))
        });

        self.render_capacity(
            "DISK",
            "session-status-disk",
            reading,
            DISK_BUSY,
            t!("session_status.root_volume").into(),
            cx,
        )
    }

    /// 内存和磁盘那两格：条上只给百分比 —— 用余光扫的是"满没满"，
    /// 绝对值是追问，追问就该等到悬停再回答。
    ///
    /// `reading` 是 `(百分比, 已用 GiB, 总量 GiB)`，没采到是 `None`；
    /// `bands` 是这一格自己的告警分界，两格不共用（见 [`DISK_BUSY`]）。
    fn render_capacity(
        &self,
        label: &'static str,
        id: &'static str,
        reading: Option<(f32, f32, f32)>,
        bands: (f32, f32),
        subject: SharedString,
        cx: &App,
    ) -> impl IntoElement {
        let (value, color) = percent(reading.map(|(percent, _, _)| percent), bands, cx);

        div()
            .id(id)
            .flex_shrink_0()
            .child(cell(label, value, color, PERCENT_WIDTH, cx))
            .when_some(reading, |this, (_, used, total)| {
                let detail = SharedString::from(t!(
                    "session_status.capacity_detail",
                    subject => subject,
                    used => format!("{used:.1}"),
                    total => format!("{total:.1}"),
                ));
                this.tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
            })
    }

    /// 下载：对端网卡收到的字节。
    fn render_download(&self, cx: &App) -> impl IntoElement {
        self.render_rate("↓", "session-status-download", |t| t.net_in_kbps, cx)
    }

    /// 上传：对端网卡发出的字节。这条 SSH 会话的回显也走在里面。
    fn render_upload(&self, cx: &App) -> impl IntoElement {
        self.render_rate("↑", "session-status-upload", |t| t.net_out_kbps, cx)
    }

    /// 一格速率。方向只由箭头表示 —— `↓`/`↑` 比 `In`/`Out` 短，而且不用先想
    /// 一下"In 是相对谁"。
    ///
    /// 值不上色：`0 KB/s` 和 `12 MB/s` 都是正常状态，网速没有"过线"这一说，
    /// 颜色在这条里是留给 RTT 和 CPU/MEM 那两档告警的。
    fn render_rate(
        &self,
        arrow: &'static str,
        id: &'static str,
        pick: impl Fn(&SessionTelemetry) -> f32,
        cx: &App,
    ) -> impl IntoElement {
        let kbps = self.reading().map(|telemetry| pick(&telemetry));
        let (value, color) = match kbps {
            Some(kbps) => (format_rate(kbps), cx.theme().foreground),
            None => (SharedString::from(UNKNOWN), palette::idle(cx)),
        };

        div()
            .id(id)
            .flex_shrink_0()
            .child(cell(arrow, value, color, RATE_WIDTH, cx))
            .tooltip(move |window, cx| {
                Tooltip::new(SharedString::from(t!("session_status.rate_tooltip")))
                    .build(window, cx)
            })
    }
}

/// 两组读数之间那道细竖线。写死尺寸，不参与任何伸缩。
fn divider(cx: &App) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .w_px()
        .h(px(10.))
        .bg(cx.theme().border)
}

/// 一格读数：暗色标签 + 写死宽度的值。
///
/// 宽度写在值那个盒子上而不是整格上：标签是常量，长度不会变，让值自己占住
/// 最坏情况的宽度就够了，位数再怎么变都只是吃掉盒子里的空白。
fn cell(
    label: &'static str,
    value: SharedString,
    color: Hsla,
    width: Pixels,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .flex_shrink_0()
        .items_center()
        .gap_1p5()
        .child(div().text_color(palette::idle(cx)).child(label))
        .child(div().w(width).text_color(color).child(value))
}

/// 百分比那几格的文本与配色。取整到个位：状态栏是用余光扫的，
/// 小数位每秒翻一次只是噪声，扫不出更多东西。
///
/// `bands` 是这一格自己的分界（[`BUSY`] 或 [`DISK_BUSY`]）—— 同样是百分比，
/// "多少算高"每一格不一样。
fn percent(value: Option<f32>, bands: (f32, f32), cx: &App) -> (SharedString, Hsla) {
    match value {
        Some(percent) => (
            SharedString::from(format!("{percent:.0}%")),
            usage_color(percent, bands, cx),
        ),
        None => (SharedString::from(UNKNOWN), palette::idle(cx)),
    }
}

/// 速率的文本。采集给的单位是 KB/s，这里按 1024 逐级换到 MB/s、GB/s。
///
/// 有效数字压到三位以内（`8.4 MB/s`、`132 KB/s`），换算之后的数一定落在
/// `0`–`1023` 之间，所以最长就是 `1023 KB/s` 九个字符 —— [`RATE_WIDTH`]
/// 是照这个宽度留的。不这么压的话，`1023.9 KB/s` 跳到 `1.0 MB/s` 会让这一格
/// 的字忽长忽短，正是这条状态栏要避免的事。
pub(crate) fn format_rate(kbps: f32) -> SharedString {
    let kbps = kbps.max(0.);
    let (value, unit) = match kbps {
        kbps if kbps >= 1024. * 1024. => (kbps / (1024. * 1024.), "GB/s"),
        kbps if kbps >= 1024. => (kbps / 1024., "MB/s"),
        kbps => (kbps, "KB/s"),
    };

    // 上了三位数就不要小数了：`132.4` 和 `132` 说的是同一件事，多出来的那位
    // 每次采集都在翻。
    SharedString::from(match value {
        value if value >= 100. => format!("{value:.0} {unit}"),
        value => format!("{value:.1} {unit}"),
    })
}

/// 占用率的配色。闲着的时候就是普通前景色 —— 一条读数全是彩色等于全都不显眼，
/// 颜色留给"该看一眼了"和"过线了"这两档，扫到一抹颜色就是有事。
fn usage_color(percent: f32, (busy, critical): (f32, f32), cx: &App) -> Hsla {
    match percent {
        percent if percent >= critical => cx.theme().danger,
        percent if percent >= busy => palette::coral(),
        _ => cx.theme().foreground,
    }
}

/// 时延的配色。分档和占用率是同一套语义，只是阈值换成毫秒。
pub(crate) fn latency_color(latency_ms: u32, cx: &App) -> Hsla {
    match latency_ms {
        latency if latency >= BAD_MS => cx.theme().danger,
        latency if latency >= SLOW_MS => palette::coral(),
        _ => cx.theme().foreground,
    }
}

/// 桌面面板（RDP / VNC）信息栏上的三格链路读数：`RTT` + `↓` + `↑`，前面垫一道
/// 竖线和它左边的身份信息分开。和终端 [`SessionStatusBar`] 共用同一套格子画法与
/// 配色，但**口径不同**：这里的速率是这条会话自己上线的字节、时延是向对端做握手
/// 探测量到的往返时间（见 [`crate::netstats`]），不是终端状态栏那对来自远端采集、
/// 属于整台机器网卡的数。悬浮提示由调用方给，好让它说清是哪一路。
///
/// `stats` 还没采到时三格都是破折号 —— 数字要么是真的，要么明确说"还不知道"。
pub(crate) fn link_stats_group(
    stats: Option<crate::netstats::LinkStats>,
    latency_tip: SharedString,
    rate_tip: SharedString,
    cx: &App,
) -> AnyElement {
    let latency = stats.and_then(|stats| stats.latency_ms);
    let (latency_text, latency_tone) = match latency {
        Some(ms) => (SharedString::from(format!("{ms}ms")), latency_color(ms, cx)),
        None => (SharedString::from(UNKNOWN), palette::idle(cx)),
    };
    let (down, up) = match stats {
        Some(stats) => (format_rate(stats.down_kbps()), format_rate(stats.up_kbps())),
        None => (SharedString::from(UNKNOWN), SharedString::from(UNKNOWN)),
    };

    h_flex()
        .flex_shrink_0()
        .items_center()
        .gap_2()
        .child(divider(cx))
        .child(
            div()
                .id("link-latency")
                .flex_shrink_0()
                .child(cell("RTT", latency_text, latency_tone, LATENCY_WIDTH, cx))
                .tooltip(move |window, cx| Tooltip::new(latency_tip.clone()).build(window, cx)),
        )
        .child(
            div()
                .id("link-download")
                .flex_shrink_0()
                .child(cell("↓", down, cx.theme().foreground, RATE_WIDTH, cx))
                .tooltip({
                    let rate_tip = rate_tip.clone();
                    move |window, cx| Tooltip::new(rate_tip.clone()).build(window, cx)
                }),
        )
        .child(
            div()
                .id("link-upload")
                .flex_shrink_0()
                .child(cell("↑", up, cx.theme().foreground, RATE_WIDTH, cx))
                .tooltip(move |window, cx| Tooltip::new(rate_tip.clone()).build(window, cx)),
        )
        .into_any_element()
}

/// 桌面面板（RDP / VNC）的帧率格：上一秒呈现到画面的桌面平均帧率，计数在
/// [`winssh_desktop::FpsMeter`]，面板按一秒一拍采样后交给这里画。和速率格
/// 一样值不上色 —— 0 FPS（画面空闲）与 120 FPS 都是正常状态。
///
/// `None` 是还没采到第一拍，摆破折号；悬浮提示由调用方给，好让它说清口径。
pub(crate) fn fps_cell(fps: Option<u32>, tip: SharedString, cx: &App) -> AnyElement {
    let (value, color) = match fps {
        Some(fps) => (SharedString::from(format!("{fps}")), cx.theme().foreground),
        None => (SharedString::from(UNKNOWN), palette::idle(cx)),
    };

    div()
        .id("desktop-fps")
        .flex_shrink_0()
        .child(cell("FPS", value, color, FPS_WIDTH, cx))
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .into_any_element()
}

#[cfg(test)]
#[path = "../../tests/ui/bars/session_status.rs"]
mod tests;
