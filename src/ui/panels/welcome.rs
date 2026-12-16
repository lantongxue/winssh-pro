//! 欢迎面板：中心区还没有会话时的那一页。
//!
//! 视觉稿见 `design/sketches/welcome_v2.html`（极简单轴版）：
//! 520px 单轴光学居中，只留四层 —— 品牌标识、一行速连框、三个起手动作、
//! 以及无边框的最近主机列表（首次启动 0 主机时退成示例直连提示与协议一览）；
//! 最底下一行极轻的快捷键提示。
//!
//! 这一层不自己读库也不持有会话：宿主（[`crate::ui::Workspace`]）在主机列表或
//! 活跃会话变动时把快照推进来，面板只负责展示、过滤与发出意图 [`WelcomeEvent`]。

use std::collections::HashSet;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    dock::{BasePanel, Panel, PanelEvent},
    h_flex,
    input::{Input, InputEvent, InputState},
    kbd::Kbd,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, Hsla, InteractiveElement as _, IntoElement, Keystroke, MouseButton,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Window, deferred, div, linear_color_stop, linear_gradient, prelude::FluentBuilder as _,
    px, rgb, transparent_black,
};
use rust_i18n::t;

use crate::{
    host::{AuthMethod, Host, HostGroup, HostKind, MonitorIntervals},
    service::ui_logo,
    ui::{
        cards::protocol_icon,
        theme::{AppIcon, logo, palette},
    },
};

/// 单轴主内容最大宽度。与视觉稿 520px 对齐，宽窗下留出呼吸感。
const CONTENT_MAX_WIDTH: Pixels = px(520.);
/// 品牌徽标边长。
const LOGO_SIZE: Pixels = px(44.);
/// 速连输入框高度。
const CONSOLE_HEIGHT: Pixels = px(44.);
/// 起手动作按钮高度。
const ACTION_HEIGHT: Pixels = px(36.);
/// 最近主机列表单行定高（固定高度便于排版缓存命中）。
const RECENT_ROW_HEIGHT: Pixels = px(38.);
/// 速连浮层单行定高。
const POPOVER_ROW_HEIGHT: Pixels = px(36.);
/// 最近主机列表最多展示的条目数。
const MAX_RECENT_HOSTS: usize = 5;
/// 速连浮层最多展示的匹配主机数。
const MAX_POPOVER_MATCHES: usize = 5;
/// 首次启动空态下展示的示例直连地址。
const EMPTY_EXAMPLES: [&str; 3] = [
    "ops@10.0.1.11",
    "sftp://deploy@192.168.10.8",
    "rdp://192.168.50.18",
];

pub struct WelcomePanel {
    focus_handle: FocusHandle,
    quick_input: Entity<InputState>,
    input_focused: bool,
    popover_open: bool,
    groups: Vec<HostGroup>,
    live_ids: HashSet<SharedString>,
    recent_ids: Vec<SharedString>,
    total_hosts: usize,
    recent_hosts: Vec<Host>,
}

/// 欢迎页对外发出的用户意图。面板不知道宿主如何打开标签页或弹窗，
/// 只把“要做什么”交给 [`crate::ui::Workspace`] 落地。
#[derive(Clone, Debug)]
pub enum WelcomeEvent {
    /// 关闭欢迎页。
    Close,
    /// 打开或切到这台已保存主机的会话。
    OpenHost(Host),
    /// 直接以独立 SFTP 面板打开这台 SSH 主机。
    OpenHostSftp(Host),
    /// 按速连框解析出的临时目标发起直连。
    QuickConnect(Host),
    /// 以速连框解析出的目标预填「新建主机」窗口。
    NewHostPrefilled(Host),
    /// 打开全局命令面板。
    OpenCommandPalette,
    /// 新建一台主机。
    NewHost,
    /// 开一条本地 Shell。
    OpenLocalShell,
    /// 新建一个会话组。
    NewSessionGroup,
    /// 展开或聚焦左侧主机列表。
    ShowHosts,
    /// 切换左侧边栏显隐。
    ToggleSidebar,
    /// 打开凭据保险箱窗口。
    OpenVault,
    /// 打开应用设置窗口。
    OpenSettings,
}

/// 速连框解析出的临时直连目标。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QuickTarget {
    pub kind: HostKind,
    pub user: String,
    pub hostname: String,
    pub port: u16,
}

impl QuickTarget {
    /// 面向界面展示的紧凑目标文本（例如 `ops@10.0.1.11:2222` 或 `/dev/ttyUSB0`）。
    pub(crate) fn display_label(&self) -> String {
        if matches!(
            self.kind,
            HostKind::Serial | HostKind::S3 | HostKind::Webdav | HostKind::EasyTier
        ) {
            return self.hostname.clone();
        }
        let default_port = self.kind.default_port();
        let port_suffix = if self.port != 0 && self.port != default_port {
            format!(":{}", self.port)
        } else {
            String::new()
        };
        if self.user.is_empty() {
            format!("{}{}", self.hostname, port_suffix)
        } else {
            format!("{}@{}{}", self.user, self.hostname, port_suffix)
        }
    }

    /// 组装为可直接交给会话面板或「新建主机」表单预填的临时 [`Host`]。
    pub(crate) fn to_host(&self) -> Host {
        let name = if self.hostname.is_empty() {
            self.kind.label()
        } else {
            SharedString::from(self.hostname.clone())
        };
        let user = if self.user.is_empty() && matches!(self.kind, HostKind::Ssh | HostKind::Sftp) {
            "root".to_string()
        } else {
            self.user.clone()
        };
        let port = if self.port == 0 {
            self.kind.default_port()
        } else {
            self.port
        };

        Host {
            id: SharedString::default(),
            name,
            kind: self.kind,
            user: SharedString::from(user),
            hostname: SharedString::from(self.hostname.clone()),
            port,
            platform: SharedString::default(),
            auth_method: AuthMethod::Password,
            password: SharedString::default(),
            key_content: SharedString::default(),
            key_passphrase: SharedString::default(),
            jump_host_id: None,
            monitor_intervals: MonitorIntervals::default(),
            forwards: Vec::new(),
            tags: Vec::new(),
            proxy: Default::default(),
            vnc: Default::default(),
            rdp: Default::default(),
            serial: Default::default(),
            easytier: Default::default(),
            s3: Default::default(),
            ftp: Default::default(),
            webdav: Default::default(),
            sftp: Default::default(),
            terminal_scheme: SharedString::default(),
            shell_integration: false,
            favorites: Vec::new(),
        }
    }
}

impl WelcomePanel {
    pub fn new(window: &mut Window, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let quick_input = cx.new(|cx| {
                InputState::new(window, cx).placeholder(t!("welcome.quick_placeholder"))
            });
            cx.subscribe_in(
                &quick_input,
                window,
                |this: &mut Self, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        this.popover_open = !this.query(cx).is_empty();
                        cx.notify();
                    }
                    InputEvent::Focus => {
                        this.input_focused = true;
                        this.popover_open = !this.query(cx).is_empty();
                        cx.notify();
                    }
                    InputEvent::Blur => {
                        this.input_focused = false;
                        cx.notify();
                    }
                    InputEvent::PressEnter { secondary, .. } => {
                        this.submit_query(*secondary, window, cx);
                    }
                },
            )
            .detach();

            Self {
                focus_handle: cx.focus_handle(),
                quick_input,
                input_focused: false,
                popover_open: false,
                groups: Vec::new(),
                live_ids: HashSet::new(),
                recent_ids: Vec::new(),
                total_hosts: 0,
                recent_hosts: Vec::new(),
            }
        })
    }

    /// 同步主机分组快照。
    pub fn set_groups(&mut self, groups: Vec<HostGroup>, cx: &mut Context<Self>) {
        self.total_hosts = groups.iter().map(|group| group.hosts.len()).sum();
        self.groups = groups;
        self.rebuild_recent();
        cx.notify();
    }

    /// 同步活跃会话主机集合与本次运行最近打开顺序。
    pub fn set_sessions(
        &mut self,
        live_ids: HashSet<SharedString>,
        recent_ids: Vec<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.live_ids = live_ids;
        self.recent_ids = recent_ids;
        self.rebuild_recent();
        cx.notify();
    }

    fn rebuild_recent(&mut self) {
        self.recent_hosts = select_recent_hosts(
            &self.groups,
            &self.live_ids,
            &self.recent_ids,
            MAX_RECENT_HOSTS,
        );
    }

    fn is_empty(&self) -> bool {
        self.total_hosts == 0
    }

    fn query(&self, cx: &App) -> String {
        self.quick_input.read(cx).value().trim().to_string()
    }

    fn clear_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.popover_open = false;
        self.quick_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    fn fill_query(&mut self, value: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.quick_input.update(cx, |input, cx| {
            input.set_value(value, window, cx);
            input.focus(window, cx);
        });
        self.popover_open = true;
        cx.notify();
    }

    /// 确认速连输入：
    /// - 若有匹配到同一台已保存主机，直接打开已保存配置（带凭据与转发规则）；
    /// - 否则若能解析为直连目标，`secondary`（`⌘↵` / `Ctrl+↵`）预填新建主机，普通回车直接发起连接；
    /// - 若是普通关键词且命中已有主机，打开第一条匹配项。
    fn submit_query(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.query(cx);
        if query.is_empty() {
            self.quick_input
                .update(cx, |input, cx| input.focus(window, cx));
            return;
        }

        let parsed = parse_quick_target(&query);
        if let Some(target) = parsed {
            if !save {
                if let Some(existing) = find_exact_host(&self.groups, &target) {
                    self.clear_query(window, cx);
                    cx.emit(WelcomeEvent::OpenHost(existing));
                    return;
                }
                self.clear_query(window, cx);
                cx.emit(WelcomeEvent::QuickConnect(target.to_host()));
            } else {
                self.clear_query(window, cx);
                cx.emit(WelcomeEvent::NewHostPrefilled(target.to_host()));
            }
            return;
        }

        let matches = match_hosts(&self.groups, &query, 1);
        if let Some(host) = matches.into_iter().next() {
            self.clear_query(window, cx);
            cx.emit(WelcomeEvent::OpenHost(host));
        }
    }

    // ─── 1. 品牌标识 ────────────────────────────────────────────────────────

    fn render_brand(&self, colors: &WelcomeColors) -> AnyElement {
        v_flex()
            .items_center()
            .gap(px(12.))
            .mb(px(26.))
            .child(
                logo::image(ui_logo::global(), LOGO_SIZE)
                    .border_1()
                    .border_color(colors.logo_border)
                    .shadow_md(),
            )
            .child(
                div()
                    .text_size(px(20.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors.fg)
                    .child("WinSSH Pro"),
            )
            .into_any_element()
    }

    // ─── 2. 一行速连框与浮动解析层 ──────────────────────────────────────────

    fn render_console(&self, colors: &WelcomeColors, cx: &Context<Self>) -> AnyElement {
        let query = self.query(cx);
        let has_query = !query.is_empty();
        let border = if self.input_focused {
            colors.teal_ring
        } else {
            colors.border_strong
        };

        let go_variant = if has_query {
            ButtonCustomVariant::new(cx)
                .color(palette::blue())
                .foreground(palette::on_accent())
                .hover(colors.blue_hover)
                .active(palette::blue())
        } else {
            ButtonCustomVariant::new(cx)
                .color(transparent_black())
                .foreground(colors.faint)
                .hover(colors.surface)
                .active(colors.surface_hover)
        };

        let mut wrap = div().relative().w_full().mb(px(14.)).child(
            h_flex()
                .id("welcome-console-box")
                .h(CONSOLE_HEIGHT)
                .w_full()
                .items_center()
                .gap(px(8.))
                .pl(px(13.))
                .pr(px(6.))
                .rounded(px(10.))
                .bg(if self.input_focused {
                    colors.console_focus
                } else {
                    colors.console_bg
                })
                .border_1()
                .border_color(border)
                .shadow_sm()
                .on_mouse_down(MouseButton::Left, |_, _, cx| {
                    cx.stop_propagation();
                })
                .child(
                    Icon::new(IconName::ChevronRight)
                        .with_size(px(14.))
                        .flex_shrink_0()
                        .text_color(colors.teal),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .font_family(colors.mono.clone())
                        .child(
                            Input::new(&self.quick_input)
                                .appearance(false)
                                .cleanable(true),
                        ),
                )
                .child(
                    Button::new("welcome-console-go")
                        .custom(go_variant)
                        .h(px(30.))
                        .px(px(10.))
                        .rounded(px(7.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(5.))
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .child(SharedString::from(t!("welcome.connect")))
                                .child(
                                    div()
                                        .font_family(colors.mono.clone())
                                        .text_size(px(11.))
                                        .opacity(0.8)
                                        .child("↵"),
                                ),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.submit_query(false, window, cx);
                        })),
                ),
        );

        if self.popover_open && has_query {
            wrap = wrap.child(self.render_popover(&query, colors, cx));
        }

        wrap.into_any_element()
    }

    fn render_popover(
        &self,
        query: &str,
        colors: &WelcomeColors,
        cx: &Context<Self>,
    ) -> AnyElement {
        let parsed = parse_quick_target(query);
        let matches = match_hosts(&self.groups, query, MAX_POPOVER_MATCHES);
        let exact_match = parsed
            .as_ref()
            .and_then(|target| find_exact_host(&self.groups, target));

        let mut list = div()
            .id("welcome-console-popover")
            .absolute()
            .top(CONSOLE_HEIGHT + px(6.))
            .left_0()
            .right_0()
            .rounded(px(9.))
            .bg(colors.popover_bg)
            .border_1()
            .border_color(colors.border_strong)
            .shadow_lg()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            });

        let mut has_rows = false;

        if let Some(target) = parsed
            && exact_match.is_none()
        {
            has_rows = true;
            let host_connect = target.to_host();
            let host_save = host_connect.clone();
            let label = target.display_label();
            let proto = target.kind.label();
            let mod_key = if cfg!(target_os = "macos") {
                "⌘"
            } else {
                "Ctrl+"
            };

            list = list.child(
                h_flex()
                    .id("welcome-popover-direct")
                    .h(px(40.))
                    .px(px(12.))
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .bg(colors.teal_soft)
                    .cursor_pointer()
                    .hover({
                        let hover = colors.teal_soft_hover;
                        move |s| s.bg(hover)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.clear_query(window, cx);
                            cx.emit(WelcomeEvent::QuickConnect(host_connect.clone()));
                        }),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.))
                                    .py(px(2.))
                                    .rounded(px(4.))
                                    .bg(colors.sky_soft)
                                    .font_family(colors.mono.clone())
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors.sky)
                                    .child(proto),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(colors.mono.clone())
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.fg)
                                    .child(SharedString::from(label)),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(colors.idle)
                                    .child(SharedString::from(t!(
                                        "welcome.direct_hint",
                                        mod_key => mod_key
                                    ))),
                            )
                            .child(
                                div()
                                    .id("welcome-popover-save")
                                    .h(px(22.))
                                    .px(px(7.))
                                    .flex()
                                    .items_center()
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(colors.border_strong)
                                    .bg(colors.bg)
                                    .text_size(px(11.))
                                    .text_color(colors.soft)
                                    .cursor_pointer()
                                    .hover({
                                        let fg = colors.fg;
                                        let hover = colors.surface_hover;
                                        move |s| s.text_color(fg).bg(hover)
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.clear_query(window, cx);
                                            cx.emit(WelcomeEvent::NewHostPrefilled(
                                                host_save.clone(),
                                            ));
                                        }),
                                    )
                                    .child(SharedString::from(t!("welcome.save"))),
                            ),
                    ),
            );
        }

        for (index, host) in matches.into_iter().enumerate() {
            let show_sep = has_rows || index > 0;
            has_rows = true;
            let host_click = host.clone();
            let addr = display_address(&host);
            let live = self.live_ids.contains(&host.id);

            list = list.child(
                h_flex()
                    .id(SharedString::from(format!("welcome-popover-host-{index}")))
                    .h(POPOVER_ROW_HEIGHT)
                    .px(px(12.))
                    .items_center()
                    .gap(px(9.))
                    .when(show_sep, |this| {
                        this.border_t_1().border_color(colors.hairline)
                    })
                    .cursor_pointer()
                    .hover({
                        let hover = colors.row_hover;
                        move |s| s.bg(hover)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.clear_query(window, cx);
                            cx.emit(WelcomeEvent::OpenHost(host_click.clone()));
                        }),
                    )
                    .child(render_host_icon(host.kind, live, colors))
                    .child(
                        div()
                            .max_w(px(140.))
                            .truncate()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors.fg)
                            .child(host.name.clone()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(colors.mono.clone())
                            .text_size(px(11.5))
                            .text_color(colors.idle)
                            .child(SharedString::from(addr)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(colors.mono.clone())
                            .text_size(px(10.5))
                            .text_color(if live {
                                palette::green()
                            } else {
                                colors.faint
                            })
                            .child(if live {
                                SharedString::from(t!("welcome.live"))
                            } else {
                                host.kind.label()
                            }),
                    ),
            );
        }

        if !has_rows {
            list = list.child(
                h_flex()
                    .h(POPOVER_ROW_HEIGHT)
                    .px(px(12.))
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(colors.idle)
                            .child(SharedString::from(t!("welcome.no_match"))),
                    )
                    .child(
                        div()
                            .id("welcome-popover-new")
                            .h(px(22.))
                            .px(px(7.))
                            .flex()
                            .items_center()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(colors.border)
                            .text_size(px(11.))
                            .text_color(colors.soft)
                            .cursor_pointer()
                            .hover({
                                let fg = colors.fg;
                                let border = colors.border_strong;
                                move |s| s.text_color(fg).border_color(border)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.clear_query(window, cx);
                                    cx.emit(WelcomeEvent::NewHost);
                                }),
                            )
                            .child(SharedString::from(t!("welcome.action_new_host"))),
                    ),
            );
        }

        deferred(list).with_priority(1).into_any_element()
    }

    // ─── 3. 三个起手动作 ────────────────────────────────────────────────────

    fn render_quick_actions(&self, colors: &WelcomeColors, cx: &Context<Self>) -> AnyElement {
        let empty = self.is_empty();
        h_flex()
            .w_full()
            .gap(px(8.))
            .mb(px(34.))
            .child(quick_action_button(
                "welcome-action-new-host",
                IconName::Plus,
                SharedString::from(t!("welcome.action_new_host")),
                empty,
                colors,
                cx,
                cx.listener(|_, _, _, cx| cx.emit(WelcomeEvent::NewHost)),
            ))
            .child(quick_action_button(
                "welcome-action-local-shell",
                AppIcon::Terminal,
                SharedString::from(t!("welcome.action_local_shell")),
                false,
                colors,
                cx,
                cx.listener(|_, _, _, cx| cx.emit(WelcomeEvent::OpenLocalShell)),
            ))
            .child(quick_action_button(
                "welcome-action-session-group",
                AppIcon::Layers,
                SharedString::from(t!("welcome.action_session_group")),
                false,
                colors,
                cx,
                cx.listener(|_, _, _, cx| cx.emit(WelcomeEvent::NewSessionGroup)),
            ))
            .into_any_element()
    }

    // ─── 4A. 常规态：无边框最近列表 ─────────────────────────────────────────

    fn render_recent(&self, colors: &WelcomeColors, cx: &Context<Self>) -> AnyElement {
        let header = h_flex()
            .items_center()
            .justify_between()
            .pb(px(8.))
            .mb(px(4.))
            .border_b_1()
            .border_color(colors.hairline)
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.faint)
                    .child(SharedString::from(t!("welcome.recent"))),
            )
            .child(
                div()
                    .id("welcome-all-hosts")
                    .text_size(px(11.5))
                    .text_color(colors.faint)
                    .cursor_pointer()
                    .hover({
                        let fg = colors.fg;
                        move |s| s.text_color(fg)
                    })
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(WelcomeEvent::ShowHosts)))
                    .child(SharedString::from(t!(
                        "welcome.all_hosts",
                        n => self.total_hosts
                    ))),
            );

        let mut rows = div();
        for (index, host) in self.recent_hosts.iter().enumerate() {
            rows = rows.child(self.render_recent_row(index, host, colors, cx));
        }

        div().w_full().child(header).child(rows).into_any_element()
    }

    fn render_recent_row(
        &self,
        index: usize,
        host: &Host,
        colors: &WelcomeColors,
        cx: &Context<Self>,
    ) -> AnyElement {
        let group_name: SharedString = format!("welcome-recent-row-{index}").into();
        let live = self.live_ids.contains(&host.id);
        let addr = display_address(host);
        let is_ssh = host.kind == HostKind::Ssh;

        let host_open = host.clone();
        let host_btn = host.clone();
        let host_sftp = host.clone();

        let hover_bg = colors.row_hover;
        let act_border = colors.border;
        let act_border_hover = colors.border_strong;
        let act_bg = colors.bg;
        let act_fg = colors.soft;
        let act_fg_hover = colors.fg;

        h_flex()
            .id(SharedString::from(format!("welcome-recent-{index}")))
            .group(group_name.clone())
            .relative()
            .h(RECENT_ROW_HEIGHT)
            .mx(px(-10.))
            .px(px(10.))
            .rounded(px(7.))
            .items_center()
            .gap(px(10.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(WelcomeEvent::OpenHost(host_open.clone()));
            }))
            .child(render_host_icon(host.kind, live, colors))
            .child(
                div()
                    .w(px(138.))
                    .flex_shrink_0()
                    .truncate()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.fg)
                    .child(host.name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(colors.mono.clone())
                    .text_size(px(12.))
                    .text_color(colors.idle)
                    .child(SharedString::from(addr)),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(colors.mono.clone())
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if live {
                        palette::green()
                    } else {
                        colors.faint
                    })
                    .group_hover(group_name.clone(), |s| s.invisible())
                    .child(if live {
                        SharedString::from(t!("welcome.live"))
                    } else {
                        host.kind.label()
                    }),
            )
            .child(
                h_flex()
                    .absolute()
                    .right(px(8.))
                    .top_0()
                    .bottom_0()
                    .pl(px(12.))
                    .items_center()
                    .gap(px(4.))
                    .bg(hover_bg)
                    .invisible()
                    .group_hover(group_name, |s| s.visible())
                    .when(is_ssh, |this| {
                        this.child(
                            div()
                                .id(SharedString::from(format!("welcome-recent-sftp-{index}")))
                                .h(px(22.))
                                .px(px(7.))
                                .flex()
                                .items_center()
                                .rounded(px(5.))
                                .border_1()
                                .border_color(act_border)
                                .bg(act_bg)
                                .text_size(px(11.))
                                .text_color(act_fg)
                                .cursor_pointer()
                                .hover(move |s| {
                                    s.text_color(act_fg_hover).border_color(act_border_hover)
                                })
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(WelcomeEvent::OpenHostSftp(host_sftp.clone()));
                                }))
                                .child("SFTP"),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("welcome-recent-open-{index}")))
                            .h(px(22.))
                            .px(px(7.))
                            .flex()
                            .items_center()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(act_border)
                            .bg(act_bg)
                            .text_size(px(11.))
                            .text_color(act_fg)
                            .cursor_pointer()
                            .hover(move |s| {
                                s.text_color(act_fg_hover).border_color(act_border_hover)
                            })
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.stop_propagation();
                                cx.emit(WelcomeEvent::OpenHost(host_btn.clone()));
                            }))
                            .child(SharedString::from(if live {
                                t!("welcome.switch")
                            } else {
                                t!("welcome.connect")
                            })),
                    ),
            )
            .into_any_element()
    }

    // ─── 4B. 首次空态：示例直连 + 协议一览 ──────────────────────────────────

    fn render_empty_hint(&self, colors: &WelcomeColors, cx: &Context<Self>) -> AnyElement {
        let protocols = HostKind::ALL
            .iter()
            .map(|kind| kind.label().to_string())
            .collect::<Vec<_>>()
            .join(" · ");

        let chips = h_flex()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(colors.faint)
                    .child(SharedString::from(t!("welcome.try_direct"))),
            )
            .children(EMPTY_EXAMPLES.iter().enumerate().map(|(index, sample)| {
                let text = *sample;
                let border = colors.border;
                let hover_border = colors.teal_ring;
                let hover_bg = colors.teal_soft;
                let hover_fg = colors.teal;

                div()
                    .id(SharedString::from(format!("welcome-example-{index}")))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(5.))
                    .border_1()
                    .border_color(border)
                    .font_family(colors.mono.clone())
                    .text_size(px(11.))
                    .text_color(colors.idle)
                    .cursor_pointer()
                    .hover(move |s| {
                        s.text_color(hover_fg)
                            .border_color(hover_border)
                            .bg(hover_bg)
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.fill_query(text, window, cx);
                    }))
                    .child(text)
            }));

        v_flex()
            .items_center()
            .gap(px(14.))
            .pt(px(6.))
            .child(chips)
            .child(
                div()
                    .text_center()
                    .font_family(colors.mono.clone())
                    .text_size(px(11.))
                    .text_color(colors.faint)
                    .child(SharedString::from(protocols)),
            )
            .into_any_element()
    }

    // ─── 5. 底栏：极轻快捷键提示 ────────────────────────────────────────────

    fn render_footer(&self, colors: &WelcomeColors, cx: &Context<Self>) -> AnyElement {
        #[cfg(target_os = "macos")]
        let (k_palette, k_sidebar, k_settings) = ("cmd-k", "cmd-b", "cmd-,");
        #[cfg(not(target_os = "macos"))]
        let (k_palette, k_sidebar, k_settings) = ("ctrl-k", "ctrl-b", "ctrl-,");

        h_flex()
            .flex_shrink_0()
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap_x(px(18.))
            .gap_y(px(8.))
            .px(px(24.))
            .pb(px(18.))
            .child(footer_shortcut(
                "welcome-foot-palette",
                k_palette,
                SharedString::from(t!("welcome.shortcut_palette")),
                colors,
                cx.listener(|_, _, _, cx| cx.emit(WelcomeEvent::OpenCommandPalette)),
            ))
            .child(footer_shortcut(
                "welcome-foot-sidebar",
                k_sidebar,
                SharedString::from(t!("welcome.shortcut_sidebar")),
                colors,
                cx.listener(|_, _, _, cx| cx.emit(WelcomeEvent::ToggleSidebar)),
            ))
            .child(footer_shortcut(
                "welcome-foot-vault",
                "alt-3",
                SharedString::from(t!("welcome.shortcut_vault")),
                colors,
                cx.listener(|_, _, _, cx| cx.emit(WelcomeEvent::OpenVault)),
            ))
            .child(footer_shortcut(
                "welcome-foot-settings",
                k_settings,
                SharedString::from(t!("welcome.shortcut_settings")),
                colors,
                cx.listener(|_, _, _, cx| cx.emit(WelcomeEvent::OpenSettings)),
            ))
            .into_any_element()
    }
}

impl EventEmitter<PanelEvent> for WelcomePanel {}
impl EventEmitter<WelcomeEvent> for WelcomePanel {}

impl Focusable for WelcomePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for WelcomePanel {
    fn panel_name(&self) -> &'static str {
        "WelcomePanel"
    }
}

impl Panel for WelcomePanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .items_center()
            .gap_1()
            .child(SharedString::from(t!("welcome.title")))
            .child(
                Button::new("welcome-panel-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(t!("welcome.close"))
                    .accessibility_id(t!("welcome.close"))
                    .on_click(cx.listener(|_, _, _, cx| {
                        // 关闭按钮位于标签标题中，不能让这一下再触发标签选中。
                        cx.stop_propagation();
                        cx.emit(WelcomeEvent::Close);
                    })),
            )
    }

    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        Some(super::SessionGroupPanel::tab_bar_create_button(
            cx.entity_id(),
            cx,
        ))
    }
}

impl Render for WelcomePanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = WelcomeColors::new(cx);

        v_flex()
            .id("welcome-panel")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(colors.bg)
            .text_color(colors.fg)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.popover_open {
                        this.popover_open = false;
                        cx.notify();
                    }
                }),
            )
            // 极淡的一抹顶光，给画布留一点空间纵深，无点阵无噪音。
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(240.))
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(colors.top_glow, 0.),
                        linear_color_stop(colors.bg.opacity(0.), 1.),
                    )),
            )
            .child(
                div()
                    .id("welcome-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(
                        v_flex()
                            .w_full()
                            .min_h_full()
                            .items_center()
                            .justify_center()
                            .px(px(24.))
                            .pt(px(24.))
                            .pb(px(40.))
                            .child(
                                // 主列用 block div 而不是额外套一层 v_flex，减少排版遍数。
                                div()
                                    .w_full()
                                    .max_w(CONTENT_MAX_WIDTH)
                                    .child(self.render_brand(&colors))
                                    .child(self.render_console(&colors, cx))
                                    .child(self.render_quick_actions(&colors, cx))
                                    .child(if self.is_empty() {
                                        self.render_empty_hint(&colors, cx)
                                    } else {
                                        self.render_recent(&colors, cx)
                                    }),
                            ),
                    ),
            )
            .child(self.render_footer(&colors, cx))
    }
}

// ─── 视觉组件辅助 ────────────────────────────────────────────────────────────

fn render_host_icon(kind: HostKind, live: bool, colors: &WelcomeColors) -> AnyElement {
    div()
        .relative()
        .size(px(18.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            Icon::new(protocol_icon(kind))
                .with_size(px(14.))
                .text_color(colors.idle),
        )
        .when(live, |this| {
            this.child(
                div()
                    .absolute()
                    .right_0()
                    .top_0()
                    .size(px(5.5))
                    .rounded_full()
                    .bg(palette::green()),
            )
        })
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn quick_action_button(
    id: &'static str,
    icon: impl Into<Icon>,
    label: SharedString,
    primary: bool,
    colors: &WelcomeColors,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let variant = if primary {
        ButtonCustomVariant::new(cx)
            .color(palette::blue())
            .foreground(palette::on_accent())
            .hover(colors.blue_hover)
            .active(palette::blue())
    } else {
        ButtonCustomVariant::new(cx)
            .color(colors.surface)
            .foreground(colors.soft)
            .hover(colors.surface_hover)
            .active(colors.surface_strong)
    };
    let icon_color = if primary {
        palette::on_accent()
    } else {
        colors.idle
    };

    Button::new(id)
        .custom(variant)
        .flex_1()
        .h(ACTION_HEIGHT)
        .rounded(px(8.))
        .when(!primary, |this| {
            this.border_1().border_color(colors.border)
        })
        .child(
            h_flex()
                .items_center()
                .justify_center()
                .gap(px(7.))
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .child(Icon::new(icon).with_size(px(14.)).text_color(icon_color))
                .child(label),
        )
        .on_click(on_click)
        .into_any_element()
}

fn footer_shortcut(
    id: &'static str,
    keys: &'static str,
    label: SharedString,
    colors: &WelcomeColors,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let keystroke = Keystroke::parse(keys).ok();
    let hover_fg = colors.fg;

    h_flex()
        .id(id)
        .items_center()
        .gap(px(5.))
        .text_size(px(11.))
        .text_color(colors.faint)
        .cursor_pointer()
        .hover(move |s| s.text_color(hover_fg))
        .on_click(on_click)
        .children(keystroke.map(|stroke| {
            Kbd::new(stroke)
                .outline()
                .text_size(px(10.))
                .px(px(5.))
                .py(px(1.5))
                .text_color(colors.idle)
        }))
        .child(label)
        .into_any_element()
}

/// 这一页用到的主题派生色。结构色跟主题走，品牌语义色对齐 [`palette`]。
#[derive(Clone)]
struct WelcomeColors {
    bg: Hsla,
    console_bg: Hsla,
    console_focus: Hsla,
    popover_bg: Hsla,
    surface: Hsla,
    surface_hover: Hsla,
    surface_strong: Hsla,
    row_hover: Hsla,
    border: Hsla,
    border_strong: Hsla,
    hairline: Hsla,
    logo_border: Hsla,
    fg: Hsla,
    soft: Hsla,
    idle: Hsla,
    faint: Hsla,
    teal: Hsla,
    teal_soft: Hsla,
    teal_soft_hover: Hsla,
    teal_ring: Hsla,
    sky: Hsla,
    sky_soft: Hsla,
    blue_hover: Hsla,
    top_glow: Hsla,
    mono: SharedString,
}

impl WelcomeColors {
    fn new(cx: &App) -> Self {
        let theme = cx.theme();
        let is_dark = theme.is_dark();
        let bg = theme.background;
        let fg = theme.foreground;
        let muted = theme.muted_foreground;

        let teal: Hsla = if is_dark {
            palette::teal()
        } else {
            rgb(0x128568).into()
        };
        let sky: Hsla = if is_dark {
            palette::sky()
        } else {
            rgb(0x2f72a8).into()
        };
        let blue_hover: Hsla = if is_dark {
            rgb(0x1574d8).into()
        } else {
            rgb(0x0a55a6).into()
        };

        // 悬停底色预混合到背景上，行右缘浮层不会产生半透明叠厚色差。
        let row_hover = bg.blend(fg.opacity(if is_dark { 0.068 } else { 0.055 }));
        let console_bg = if is_dark {
            bg.blend(fg.opacity(0.032))
        } else {
            bg
        };
        let console_focus = if is_dark {
            bg.blend(fg.opacity(0.048))
        } else {
            bg
        };
        let popover_bg = if is_dark {
            bg.blend(fg.opacity(0.045))
        } else {
            bg
        };

        Self {
            bg,
            console_bg,
            console_focus,
            popover_bg,
            surface: fg.opacity(if is_dark { 0.042 } else { 0.032 }),
            surface_hover: fg.opacity(if is_dark { 0.072 } else { 0.058 }),
            surface_strong: fg.opacity(if is_dark { 0.095 } else { 0.08 }),
            row_hover,
            border: theme.border,
            border_strong: if is_dark {
                fg.opacity(0.14)
            } else {
                fg.opacity(0.16)
            },
            hairline: theme.border.opacity(0.6),
            logo_border: if is_dark {
                Hsla::from(rgb(0x38bdf8)).opacity(0.22)
            } else {
                fg.opacity(0.1)
            },
            fg,
            soft: fg.opacity(if is_dark { 0.78 } else { 0.74 }),
            idle: muted,
            faint: muted.opacity(0.68),
            teal,
            teal_soft: teal.opacity(if is_dark { 0.11 } else { 0.09 }),
            teal_soft_hover: teal.opacity(if is_dark { 0.16 } else { 0.13 }),
            teal_ring: teal.opacity(if is_dark { 0.42 } else { 0.36 }),
            sky,
            sky_soft: sky.opacity(if is_dark { 0.14 } else { 0.11 }),
            blue_hover,
            top_glow: teal.opacity(if is_dark { 0.048 } else { 0.042 }),
            mono: theme.mono_font_family.clone(),
        }
    }
}

// ─── 纯逻辑：直连解析、主机检索与最近排序 ────────────────────────────────────

/// 列表里展示的地址串：SSH/SFTP 等带用户名时拼成 `user@host[:port]`，
/// 串口 / S3 / WebDAV / EasyTier 直接用原始地址。
pub(crate) fn display_address(host: &Host) -> String {
    let addr = host.address();
    if matches!(
        host.kind,
        HostKind::Serial | HostKind::S3 | HostKind::Webdav | HostKind::EasyTier
    ) || host.user.is_empty()
    {
        addr
    } else {
        format!("{}@{addr}", host.user)
    }
}

/// 从速连框输入解析临时连接目标。
///
/// 支持：
/// - 协议 URI：`ssh://`、`sftp://`、`ftp://`、`s3://`、`webdav://`、`vnc://`、`rdp://`、`telnet://`
/// - `ssh [-p <port>] [user@]host` 简写
/// - `[user@]host[:port]`（兼容 IPv6 `[::1]:2222`）
/// - 串口路径：`/dev/tty*`、`/dev/cu.*`、`COM1`…
///
/// 纯关键词（例如 `prod`、`web`）返回 `None`，交给已有主机检索。
pub(crate) fn parse_quick_target(raw: &str) -> Option<QuickTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if is_serial_path(trimmed) {
        return Some(QuickTarget {
            kind: HostKind::Serial,
            user: String::new(),
            hostname: trimmed.to_string(),
            port: 0,
        });
    }

    let (scheme_kind, body_after_scheme) = split_scheme(trimmed);
    if let Some(kind @ (HostKind::S3 | HostKind::Webdav)) = scheme_kind {
        if body_after_scheme.is_empty() {
            return None;
        }
        return Some(QuickTarget {
            kind,
            user: String::new(),
            hostname: trimmed.to_string(),
            port: 0,
        });
    }

    let (ssh_cmd, mut explicit_port, body) = if scheme_kind.is_none() {
        strip_ssh_prefix(trimmed)?
    } else {
        (false, None, body_after_scheme)
    };

    let body = body.trim().trim_end_matches('/');
    if body.is_empty() || body.contains(char::is_whitespace) {
        return None;
    }

    let (user, host_port) = match body.rsplit_once('@') {
        Some((user, rest)) => (user.trim().to_string(), rest.trim()),
        None => (String::new(), body),
    };
    if host_port.is_empty() {
        return None;
    }

    let (hostname, inline_port) = split_host_port(host_port)?;
    if explicit_port.is_none() {
        explicit_port = inline_port;
    }

    let looks_like_target = scheme_kind.is_some()
        || ssh_cmd
        || !user.is_empty()
        || explicit_port.is_some()
        || looks_like_address(&hostname);
    if !looks_like_target {
        return None;
    }

    let kind = scheme_kind.unwrap_or(HostKind::Ssh);
    let port = explicit_port.unwrap_or_else(|| kind.default_port());

    Some(QuickTarget {
        kind,
        user,
        hostname,
        port,
    })
}

fn is_serial_path(text: &str) -> bool {
    if text.starts_with("/dev/tty") || text.starts_with("/dev/cu.") {
        return true;
    }
    if text.len() >= 4 && text[..3].eq_ignore_ascii_case("com") {
        return text[3..].bytes().all(|b| b.is_ascii_digit());
    }
    false
}

fn split_scheme(text: &str) -> (Option<HostKind>, &str) {
    let Some((scheme, rest)) = text.split_once("://") else {
        return (None, text);
    };
    let kind = match scheme.to_ascii_lowercase().as_str() {
        "ssh" => Some(HostKind::Ssh),
        "sftp" => Some(HostKind::Sftp),
        "ftp" | "ftps" => Some(HostKind::Ftp),
        "s3" => Some(HostKind::S3),
        "webdav" | "dav" | "davs" => Some(HostKind::Webdav),
        "vnc" => Some(HostKind::Vnc),
        "rdp" => Some(HostKind::Rdp),
        "telnet" => Some(HostKind::Telnet),
        _ => None,
    };
    (kind, rest)
}

/// 剥离可选的 `ssh [-p <port>]` 前缀。若不是 `ssh ...` 形式则原样返回。
fn strip_ssh_prefix(text: &str) -> Option<(bool, Option<u16>, &str)> {
    let rest = text
        .strip_prefix("ssh ")
        .or_else(|| text.strip_prefix("SSH "));
    let Some(rest) = rest else {
        return Some((false, None, text));
    };

    let mut tokens = rest.split_whitespace();
    let mut port = None;
    let mut target = None;
    while let Some(token) = tokens.next() {
        if token == "-p" {
            let value = tokens.next()?.parse::<u16>().ok()?;
            if value == 0 {
                return None;
            }
            port = Some(value);
        } else if let Some(inline) = token.strip_prefix("-p") {
            let value = inline.parse::<u16>().ok()?;
            if value == 0 {
                return None;
            }
            port = Some(value);
        } else if target.is_none() {
            target = Some(token);
        } else {
            return None;
        }
    }
    Some((true, port, target?))
}

fn split_host_port(host_port: &str) -> Option<(String, Option<u16>)> {
    if let Some(rest) = host_port.strip_prefix('[') {
        let (host, tail) = rest.split_once(']')?;
        if host.is_empty() {
            return None;
        }
        if tail.is_empty() {
            return Some((host.to_string(), None));
        }
        let port = tail.strip_prefix(':')?.parse::<u16>().ok()?;
        if port == 0 {
            return None;
        }
        return Some((host.to_string(), Some(port)));
    }

    if let Some((host, port_str)) = host_port.rsplit_once(':') {
        // 裸 IPv6（含多个冒号）不拆端口，整串当主机地址。
        if host.contains(':') {
            return Some((host_port.to_string(), None));
        }
        if host.is_empty() {
            return None;
        }
        let port = port_str.parse::<u16>().ok()?;
        if port == 0 {
            return None;
        }
        return Some((host.to_string(), Some(port)));
    }

    Some((host_port.to_string(), None))
}

fn looks_like_address(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") || host.contains(':') {
        return true;
    }
    if let Some((left, right)) = host.split_once('.') {
        return !left.is_empty() && !right.is_empty() && !host.ends_with('.');
    }
    false
}

/// 查找与速连目标完全吻合的已保存主机（避免重复建临时连接、丢掉已有凭据）。
pub(crate) fn find_exact_host(groups: &[HostGroup], target: &QuickTarget) -> Option<Host> {
    groups
        .iter()
        .flat_map(|group| group.hosts.iter())
        .find(|host| {
            host.kind == target.kind
                && host.hostname.eq_ignore_ascii_case(&target.hostname)
                && (target.port == 0 || host.port == target.port)
                && (target.user.is_empty() || host.user.as_ref() == target.user)
        })
        .cloned()
}

/// 按名称、地址、用户名、协议、分组或标签筛选已有主机。
pub(crate) fn match_hosts(groups: &[HostGroup], query: &str, limit: usize) -> Vec<Host> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() || limit == 0 {
        return Vec::new();
    }

    let mut out = Vec::new();
    for group in groups {
        let group_matches = group.name.to_ascii_lowercase().contains(&q);
        for host in &group.hosts {
            let hit = group_matches
                || host.name.to_ascii_lowercase().contains(&q)
                || host.hostname.to_ascii_lowercase().contains(&q)
                || host.user.to_ascii_lowercase().contains(&q)
                || host.kind.label().to_ascii_lowercase().contains(&q)
                || host.address().to_ascii_lowercase().contains(&q)
                || host
                    .tags
                    .iter()
                    .any(|tag| tag.to_ascii_lowercase().contains(&q));
            if hit {
                out.push(host.clone());
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

/// 挑选欢迎页「最近」列表要展示的主机：
/// 1. 当前活跃会话主机优先；
/// 2. 其次是本次运行最近打开过的主机（最新在前）；
/// 3. 其余按分组先后补齐到 `limit` 条，去重。
pub(crate) fn select_recent_hosts(
    groups: &[HostGroup],
    live_ids: &HashSet<SharedString>,
    recent_ids: &[SharedString],
    limit: usize,
) -> Vec<Host> {
    if limit == 0 {
        return Vec::new();
    }

    let all: Vec<&Host> = groups
        .iter()
        .flat_map(|group| group.hosts.iter())
        .collect();
    let mut picked: Vec<Host> = Vec::with_capacity(limit.min(all.len()));
    let mut seen: HashSet<SharedString> = HashSet::new();

    // 1. 活跃会话优先（同时按最近打开顺序排活跃主机）
    for id in recent_ids {
        if picked.len() >= limit {
            return picked;
        }
        if live_ids.contains(id)
            && seen.insert(id.clone())
            && let Some(host) = all.iter().find(|host| &host.id == id)
        {
            picked.push((*host).clone());
        }
    }
    for host in &all {
        if picked.len() >= limit {
            return picked;
        }
        if live_ids.contains(&host.id) && seen.insert(host.id.clone()) {
            picked.push((*host).clone());
        }
    }

    // 2. 本次运行最近打开过的非活跃主机
    for id in recent_ids {
        if picked.len() >= limit {
            return picked;
        }
        if seen.insert(id.clone())
            && let Some(host) = all.iter().find(|host| &host.id == id)
        {
            picked.push((*host).clone());
        }
    }

    // 3. 其余已保存主机按顺序补齐
    for host in all {
        if picked.len() >= limit {
            break;
        }
        if seen.insert(host.id.clone()) {
            picked.push(host.clone());
        }
    }

    picked
}

#[cfg(test)]
#[path = "../../tests/ui/panels/welcome.rs"]
mod tests;
