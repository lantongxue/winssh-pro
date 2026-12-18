//! 进程详情抽屉：从右侧监控面板点击任意进程后滑出。
//!
//! 展示单个进程的完整运行画像：
//! - 实时资源 KPI（CPU / 内存 RSS / 线程与 FD / 磁盘 I/O）与双面积趋势图
//!   （打开瞬间即用 `MonitorCollector` 攒好的历史预填充，随后每 2 秒增量续采）；
//! - 所属容器及服务（Docker / containerd / Podman / Kubernetes / LXC + systemd 单元），
//!   支持一键跳到容器详情标签页、查看 systemd 日志或打开单元文件所在目录；
//! - 工作目录、可执行文件、chroot 根目录等相关路径，支持一键在底部 SFTP 文件面板
//!   打开对应目录或在终端执行 `cd`；
//! - NUL 切分还原的启动参数（完整可复制命令 + 高亮结构化参数列表）；
//! - 基础元信息（含可点击跳转的父进程 PPID、启动时间、优先级、内存细分）与监听端口。
//!
//! 载体是 `gpui_kit::component::Sheet`（右滑抽屉），通过 `window.open_sheet` 挂载：
//! - 抽屉关闭时自动取消后台轮询任务，零常驻开销；
//! - 危险动作（`SIGTERM` / `SIGKILL`）弹出的 `AlertDialog` 落在 `dialog_layer`，
//!   自然叠在 `sheet_layer` 之上；
//! - 对外全部通过 [`ProcessDetailActions`] 回调与宿主解耦，不直接认识 `TerminalPanel`。

use std::{rc::Rc, time::Duration};

use chrono::{DateTime, Local};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    chart::AreaChart,
    clipboard::Clipboard,
    dialog::DialogButtonProps,
    h_flex,
    tag::Tag,
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, WeakEntity, Window, div, linear_color_stop,
    linear_gradient, prelude::FluentBuilder as _, px, rgb,
};
use rust_i18n::t;

use crate::{
    host::Host,
    monitor::{
        ContainerRuntime, PathRead, ProcessContainerInfo, ProcessDetail, ProcessDetailCollector,
        ProcessDetailUpdate, ProcessItem, ProcessServiceInfo, ProcessState, ProcessTrendPoint,
        detail::parent_dir, format_bytes, format_cpu_time, format_duration_secs, format_memory_kb,
        shell_quote,
    },
    service::MonitorService,
    ui::bars::format_rate,
    ui::theme::{AppIcon, palette},
};

/// 详情抽屉展开期间的实时趋势采样间隔。
const DETAIL_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// 采集失败后重试等待时间。
const DETAIL_RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// 趋势面积图高度。
const TREND_CHART_HEIGHT: Pixels = px(82.);

/// 启动参数列表默认折叠阈值：常见长命令行（如 Java / Kubelet）超过这一档提供展开按钮，
/// 避免一次性画几百条参数把滚动高度拉爆。
const COLLAPSED_ARG_LIMIT: usize = 16;

/// 进程详情抽屉向宿主会话发出的快捷动作回调。
#[derive(Clone)]
pub struct ProcessDetailActions {
    /// 在底部文件面板（SFTP / WSL）中快速打开指定目录。
    pub on_open_directory: Rc<dyn Fn(SharedString, &mut Window, &mut App)>,
    /// 向当前活动终端发送一条命令（如 `cd '/path'` 或 `journalctl -u ...`）。
    pub on_run_command: Rc<dyn Fn(SharedString, &mut Window, &mut App)>,
    /// 若进程归属 Docker 容器且当前会话支持容器管理，则打开中心区容器详情标签页。
    pub on_open_docker: Option<Rc<dyn Fn(SharedString, &mut Window, &mut App)>>,
    /// 进程被终止后通知监控面板立即重采进程列表。
    pub on_process_killed: Rc<dyn Fn(&mut Window, &mut App)>,
}

/// 进程跳转栈里的一条种子记录（支持点 PPID / MainPID 钻取后一键返回）。
#[derive(Clone, Debug)]
struct ProcessSeed {
    pid: u32,
    name: SharedString,
    user: SharedString,
    command: SharedString,
    cpu: f32,
    state: ProcessState,
}

impl From<&ProcessItem> for ProcessSeed {
    fn from(item: &ProcessItem) -> Self {
        let name = short_command_name(item.command.as_str());
        Self {
            pid: item.pid,
            name,
            user: item.user.clone(),
            command: item.command.clone(),
            cpu: item.cpu,
            state: ProcessState::from_code(item.state.as_str()),
        }
    }
}

/// 进程详情抽屉主体视图。
pub struct ProcessDetailDrawer {
    service: MonitorService,
    actions: ProcessDetailActions,
    seed: ProcessSeed,
    collector: ProcessDetailCollector,
    detail: Option<ProcessDetail>,
    /// 上一次查看的进程栈（点父进程 / 服务主进程跳转后可返回）。
    nav_stack: Vec<ProcessSeed>,
    loading: bool,
    paused: bool,
    exited: bool,
    samples_collected: usize,
    args_expanded: bool,
    error: Option<SharedString>,
    poll: Option<Task<()>>,
}

/// 抽屉底部的固定动作栏：单独作为一个小视图观察 [`ProcessDetailDrawer`]，
/// 这样 `Sheet::footer` 固定贴在抽屉底沿，同时能跟着进程存活/暂停/采样状态实时刷新。
struct ProcessDetailFooter {
    drawer: Entity<ProcessDetailDrawer>,
}

impl ProcessDetailFooter {
    fn new(drawer: Entity<ProcessDetailDrawer>, cx: &mut Context<Self>) -> Self {
        cx.observe(&drawer, |_, _, cx| cx.notify()).detach();
        Self { drawer }
    }
}

impl Render for ProcessDetailFooter {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.drawer.read(cx);
        let pid = state.seed.pid;
        let exited = state.exited;
        let paused = state.paused;
        let samples = state.samples_collected;
        let error = state.error.is_some();
        let drawer = self.drawer.clone();

        let (dot_color, status_text): (Hsla, SharedString) = if exited {
            (palette::amber(), t!("monitor.detail.status_exited").into())
        } else if paused {
            (palette::amber(), t!("monitor.detail.status_paused").into())
        } else if error {
            (cx.theme().danger, t!("monitor.detail.status_error").into())
        } else {
            (
                palette::green(),
                t!("monitor.detail.status_live", count => samples).into(),
            )
        };

        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .min_w_0()
                    .child(
                        div()
                            .size(px(7.))
                            .rounded_full()
                            .bg(dot_color)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(status_text),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .flex_shrink_0()
                    .child(
                        Button::new("proc-detail-term")
                            .outline()
                            .small()
                            .disabled(exited)
                            .icon(Icon::new(AppIcon::Trash).with_size(px(12.)))
                            .label(t!("monitor.detail.btn_sigterm"))
                            .tooltip(SharedString::from(format!("kill -15 {pid}")))
                            .on_click({
                                let drawer = drawer.clone();
                                move |_, window, cx| {
                                    drawer.update(cx, |this, cx| {
                                        this.confirm_kill(false, window, cx)
                                    });
                                }
                            }),
                    )
                    .child(
                        Button::new("proc-detail-kill")
                            .danger()
                            .small()
                            .disabled(exited)
                            .label(t!("monitor.detail.btn_sigkill"))
                            .tooltip(SharedString::from(format!("kill -9 {pid}")))
                            .on_click({
                                let drawer = drawer.clone();
                                move |_, window, cx| {
                                    drawer
                                        .update(cx, |this, cx| this.confirm_kill(true, window, cx));
                                }
                            }),
                    )
                    .child(
                        Button::new("proc-detail-close")
                            .ghost()
                            .small()
                            .label(t!("monitor.detail.btn_close"))
                            .on_click(|_, window, cx| {
                                window.close_sheet(cx);
                            }),
                    ),
            )
    }
}

impl ProcessDetailDrawer {
    /// 以右侧滑出抽屉打开指定进程的详情，返回弱句柄供监控面板在断线重连时停止轮询。
    pub fn open(
        host: Host,
        service: MonitorService,
        process: &ProcessItem,
        actions: ProcessDetailActions,
        window: &mut Window,
        cx: &mut App,
    ) -> WeakEntity<Self> {
        let seed = ProcessSeed::from(process);
        let drawer = cx.new(|cx| Self::new(service, seed, actions, cx));
        let footer = cx.new(|cx| ProcessDetailFooter::new(drawer.clone(), cx));
        let weak = drawer.downgrade();

        let host_subtitle: SharedString = format!("{} ({})", host.name, host.hostname).into();
        let sheet_width = (window.viewport_size().width * 0.68)
            .min(px(620.))
            .max(px(460.));

        let drawer_for_close = drawer.downgrade();
        window.open_sheet(cx, move |sheet, _, cx| {
            let drawer_for_close = drawer_for_close.clone();
            sheet
                .size(sheet_width)
                .resizable(false)
                .title(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .min_w_0()
                        .child(
                            Icon::new(IconName::Cpu)
                                .with_size(px(15.))
                                .text_color(palette::teal()),
                        )
                        .child(
                            v_flex()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_semibold()
                                        .text_color(cx.theme().foreground)
                                        .child(SharedString::from(t!(
                                            "monitor.detail.drawer_title"
                                        ))),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_normal()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_color(cx.theme().muted_foreground)
                                        .child(host_subtitle.clone()),
                                ),
                        ),
                )
                .on_close(move |_, _, cx| {
                    _ = drawer_for_close.update(cx, |this, _| this.stop());
                })
                .child(drawer.clone())
                .footer(footer.clone())
        });

        weak
    }

    fn new(
        service: MonitorService,
        seed: ProcessSeed,
        actions: ProcessDetailActions,
        cx: &mut Context<Self>,
    ) -> Self {
        let seeded_trend = service.process_history(seed.pid);
        let has_initial_cpu = seed.cpu > 0. || !seeded_trend.is_empty();
        let collector = ProcessDetailCollector::new(
            seed.user.clone(),
            seed.command.clone(),
            seed.cpu,
            seeded_trend,
        );
        let mut this = Self {
            service,
            actions,
            seed,
            collector,
            detail: None,
            nav_stack: Vec::new(),
            loading: true,
            paused: false,
            exited: false,
            samples_collected: 0,
            args_expanded: false,
            error: None,
            poll: None,
        };
        this.start_polling(true, !has_initial_cpu, cx);
        this
    }

    /// 停掉后台轮询任务（抽屉关闭或会话断开时调用）。
    pub fn stop(&mut self) {
        self.poll = None;
        self.loading = false;
    }

    /// 切换到另一个 PID（例如点击父进程 PPID 或服务主进程 MainPID）。
    fn inspect_other_pid(
        &mut self,
        pid: u32,
        hint_name: Option<SharedString>,
        push_history: bool,
        cx: &mut Context<Self>,
    ) {
        if pid == 0 || pid == self.seed.pid {
            return;
        }
        if push_history {
            let current_seed = match &self.detail {
                Some(d) => ProcessSeed {
                    pid: d.pid,
                    name: d.name.clone(),
                    user: d.user.clone(),
                    command: d.command_line.clone(),
                    cpu: d.cpu_percent,
                    state: d.state,
                },
                None => self.seed.clone(),
            };
            self.nav_stack.push(current_seed);
        }

        let seeded_trend = self.service.process_history(pid);
        let initial_cpu = seeded_trend.last().map_or(0., |p| p.cpu_percent);
        let has_history = !seeded_trend.is_empty();

        let name = hint_name.unwrap_or_else(|| SharedString::from(format!("PID {pid}")));
        let seed = ProcessSeed {
            pid,
            name: name.clone(),
            user: "-".into(),
            command: name,
            cpu: initial_cpu,
            state: ProcessState::Unknown('?'),
        };
        self.collector = ProcessDetailCollector::new(
            seed.user.clone(),
            seed.command.clone(),
            seed.cpu,
            seeded_trend,
        );
        self.seed = seed;
        self.detail = None;
        self.exited = false;
        self.paused = false;
        self.error = None;
        self.samples_collected = 0;
        self.args_expanded = false;
        self.start_polling(true, !has_history, cx);
        cx.notify();
    }

    fn navigate_back(&mut self, cx: &mut Context<Self>) {
        let Some(prev) = self.nav_stack.pop() else {
            return;
        };
        let pid = prev.pid;
        let seeded_trend = self.service.process_history(pid);
        let has_history = !seeded_trend.is_empty() || prev.cpu > 0.;
        self.collector = ProcessDetailCollector::new(
            prev.user.clone(),
            prev.command.clone(),
            prev.cpu,
            seeded_trend,
        );
        self.seed = prev;
        self.detail = None;
        self.exited = false;
        self.paused = false;
        self.error = None;
        self.samples_collected = 0;
        self.args_expanded = false;
        self.start_polling(true, !has_history, cx);
        cx.notify();
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if self.exited {
            return;
        }
        self.paused = !self.paused;
        if self.paused {
            self.poll = None;
            self.loading = false;
        } else {
            let need_meta = self.collector.needs_metadata();
            self.start_polling(need_meta, false, cx);
        }
        cx.notify();
    }

    fn refresh_now(&mut self, cx: &mut Context<Self>) {
        self.exited = false;
        self.paused = false;
        self.error = None;
        self.start_polling(true, false, cx);
        cx.notify();
    }

    fn start_polling(
        &mut self,
        first_with_metadata: bool,
        first_with_window: bool,
        cx: &mut Context<Self>,
    ) {
        self.poll = Some(cx.spawn(async move |this, cx| {
            let mut next_metadata = first_with_metadata;
            let mut next_window = first_with_window;
            loop {
                let Ok(Some((service, pid, with_metadata, with_window))) =
                    this.update(cx, |this, cx| {
                        if this.paused || this.exited {
                            return None;
                        }
                        this.loading = true;
                        cx.notify();
                        let need_meta = next_metadata || this.collector.needs_metadata();
                        Some((this.service.clone(), this.seed.pid, need_meta, next_window))
                    })
                else {
                    return;
                };

                next_metadata = false;
                next_window = false;

                let outcome = service
                    .inspect_process(pid, with_metadata, with_window)
                    .await;

                let Ok(wait) = this.update(cx, |this, cx| {
                    // 轮询期间用户如果已切去看了别的 PID，这条旧结果直接丢掉。
                    if this.seed.pid != pid {
                        return None;
                    }
                    this.loading = false;
                    match outcome {
                        Ok(probe) => match this.collector.ingest(probe) {
                            ProcessDetailUpdate::Alive(detail) => {
                                this.detail = Some(*detail);
                                this.error = None;
                                this.exited = false;
                                this.samples_collected += 1;
                                cx.notify();
                                (!this.paused).then_some(DETAIL_POLL_INTERVAL)
                            }
                            ProcessDetailUpdate::Exited => {
                                this.exited = true;
                                this.error = None;
                                cx.notify();
                                None
                            }
                        },
                        Err(error) => {
                            this.error = Some(SharedString::from(format!("{error:#}")));
                            cx.notify();
                            (!this.paused).then_some(DETAIL_RETRY_INTERVAL)
                        }
                    }
                }) else {
                    return;
                };

                let Some(wait) = wait else {
                    return;
                };
                cx.background_executor().timer(wait).await;
            }
        }));
    }

    fn confirm_kill(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let pid = self.seed.pid;
        let command = self
            .detail
            .as_ref()
            .map(|d| d.command_line.clone())
            .unwrap_or_else(|| self.seed.command.clone());
        let drawer = cx.entity().downgrade();
        let (title, desc, ok_label): (SharedString, SharedString, SharedString) = if force {
            (
                t!("monitor.detail.kill9_title").into(),
                t!("monitor.detail.kill9_confirm", command => command, pid => pid).into(),
                t!("monitor.detail.btn_sigkill").into(),
            )
        } else {
            (
                t!("monitor.kill_title").into(),
                t!("monitor.kill_confirm", command => command, pid => pid).into(),
                t!("monitor.kill_ok").into(),
            )
        };

        window.open_alert_dialog(cx, move |alert, _, _| {
            let drawer = drawer.clone();
            alert
                .title(title.clone())
                .description(desc.clone())
                .confirm()
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(ok_label.clone())
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text(t!("monitor.cancel"))
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    _ = drawer.update(cx, |this, cx| this.execute_kill(pid, force, window, cx));
                    true
                })
        });
    }

    fn execute_kill(&mut self, pid: u32, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let on_killed = self.actions.on_process_killed.clone();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = service.kill_process(pid, force).await;
            _ = this.update_in(cx, |this, window, cx| {
                match outcome {
                    Ok(()) => {
                        this.error = None;
                        window.push_notification(
                            SharedString::from(t!("monitor.detail.kill_sent", pid => pid)),
                            cx,
                        );
                        on_killed(window, cx);
                        // 发完信号后立即补采一次，让界面尽快反映进程是否已退出。
                        this.start_polling(false, false, cx);
                    }
                    Err(error) => {
                        this.error = Some(SharedString::from(t!(
                            "monitor.kill_failed",
                            pid => pid,
                            error => format!("{error:#}"),
                        )));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_directory(&self, path: SharedString, window: &mut Window, cx: &mut App) {
        (self.actions.on_open_directory)(path.clone(), window, cx);
        window.close_sheet(cx);
        window.push_notification(
            SharedString::from(t!("monitor.detail.opened_dir", path => path)),
            cx,
        );
    }

    fn cd_in_terminal(&self, path: SharedString, window: &mut Window, cx: &mut App) {
        let cmd: SharedString = format!("cd {}", shell_quote(path.as_str())).into();
        (self.actions.on_run_command)(cmd, window, cx);
        window.close_sheet(cx);
    }

    fn open_service_logs(&self, service: &ProcessServiceInfo, window: &mut Window, cx: &mut App) {
        let flag = if service.user_unit { "--user " } else { "" };
        let cmd: SharedString = format!(
            "journalctl {flag}-u {} -n 50 --no-pager",
            shell_quote(service.unit.as_str())
        )
        .into();
        (self.actions.on_run_command)(cmd, window, cx);
        window.close_sheet(cx);
    }

    fn open_docker_container(&self, target: SharedString, window: &mut Window, cx: &mut App) {
        if let Some(cb) = &self.actions.on_open_docker {
            cb(target, window, cx);
            window.close_sheet(cx);
        }
    }

    // ─── 渲染各区块 ─────────────────────────────────────────────────────────

    fn render_hero(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let detail = self.detail.as_ref();
        let pid = detail.map_or(self.seed.pid, |d| d.pid);
        let name = detail
            .map(|d| d.name.clone())
            .unwrap_or_else(|| self.seed.name.clone());
        let state = detail.map_or(self.seed.state, |d| d.state);
        let user = detail
            .map(|d| d.user.clone())
            .unwrap_or_else(|| self.seed.user.clone());
        let elapsed = detail
            .and_then(|d| d.elapsed_secs)
            .map(format_duration_secs);
        let state_color = if self.exited {
            palette::amber()
        } else {
            state_tone(state, cx)
        };
        let state_label = if self.exited {
            SharedString::from(t!("monitor.detail.state_exited"))
        } else {
            state_display_label(state)
        };
        let back_target = self.nav_stack.last().cloned();

        v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .bg(cx.theme().sidebar)
            .border_1()
            .border_color(cx.theme().border)
            .when_some(back_target, |this, prev| {
                this.child(
                    h_flex().child(
                        Button::new("proc-detail-back")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ArrowLeft)
                            .label(SharedString::from(t!(
                                "monitor.detail.back_to",
                                name => prev.name,
                                pid => prev.pid,
                            )))
                            .on_click(cx.listener(|this, _, _, cx| this.navigate_back(cx))),
                    ),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_1()
                            .items_center()
                            .gap_2p5()
                            .child(
                                div()
                                    .size(px(34.))
                                    .rounded(cx.theme().radius)
                                    .bg(state_color.opacity(0.14))
                                    .border_1()
                                    .border_color(state_color.opacity(0.32))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .child(
                                        Icon::new(IconName::Cpu)
                                            .with_size(px(16.))
                                            .text_color(state_color),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .flex_1()
                                    .gap_0p5()
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_1p5()
                                            .flex_wrap()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_semibold()
                                                    .text_color(cx.theme().foreground)
                                                    .child(name),
                                            )
                                            .child(
                                                Tag::secondary().small().child(
                                                    div()
                                                        .font_family(
                                                            cx.theme().mono_font_family.clone(),
                                                        )
                                                        .child(SharedString::from(format!(
                                                            "PID {pid}"
                                                        ))),
                                                ),
                                            )
                                            .child(
                                                Tag::custom(
                                                    state_color.opacity(0.14),
                                                    state_color,
                                                    state_color.opacity(0.35),
                                                )
                                                .small()
                                                .child(state_label),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap_2()
                                            .text_xs()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_color(cx.theme().muted_foreground)
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .child(
                                                        Icon::new(IconName::User)
                                                            .with_size(px(11.)),
                                                    )
                                                    .child(user),
                                            )
                                            .when_some(elapsed, |row, up| {
                                                row.child(SharedString::from(format!(
                                                    "· {} {up}",
                                                    t!("monitor.detail.running_for")
                                                )))
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .flex_shrink_0()
                            .child(
                                Button::new("proc-detail-pause")
                                    .ghost()
                                    .xsmall()
                                    .disabled(self.exited)
                                    .icon(if self.paused {
                                        IconName::Play
                                    } else {
                                        IconName::Pause
                                    })
                                    .tooltip(if self.paused {
                                        t!("monitor.detail.resume_polling")
                                    } else {
                                        t!("monitor.detail.pause_polling")
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))),
                            )
                            .child(
                                Button::new("proc-detail-refresh")
                                    .ghost()
                                    .xsmall()
                                    .disabled(self.loading)
                                    .icon(IconName::RefreshCw)
                                    .tooltip(t!("monitor.refresh_now"))
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh_now(cx))),
                            ),
                    ),
            )
    }

    fn render_banners(&self, cx: &App) -> Option<AnyElement> {
        if !self.exited && self.error.is_none() {
            return None;
        }
        let mut box_el = v_flex().w_full().gap_1p5();
        if self.exited {
            let amber = palette::amber();
            box_el = box_el.child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .bg(amber.opacity(0.12))
                    .border_1()
                    .border_color(amber.opacity(0.32))
                    .text_xs()
                    .text_color(amber)
                    .child(Icon::new(IconName::Info).with_size(px(13.)).flex_shrink_0())
                    .child(
                        div()
                            .min_w_0()
                            .child(SharedString::from(t!("monitor.detail.exited_banner"))),
                    ),
            );
        }
        if let Some(error) = &self.error {
            box_el = box_el.child(
                h_flex()
                    .w_full()
                    .items_start()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().danger.opacity(0.12))
                    .border_1()
                    .border_color(cx.theme().danger.opacity(0.32))
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .with_size(px(13.))
                            .flex_shrink_0(),
                    )
                    .child(div().min_w_0().child(error.clone())),
            );
        }
        Some(box_el.into_any_element())
    }

    fn render_loading_placeholder(&self, cx: &App) -> impl IntoElement {
        v_flex()
            .w_full()
            .items_center()
            .justify_center()
            .gap_2()
            .py_8()
            .rounded(cx.theme().radius)
            .bg(cx.theme().sidebar)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                Icon::new(IconName::LoaderCircle)
                    .with_size(px(20.))
                    .text_color(palette::teal()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(t!("monitor.detail.loading"))),
            )
    }

    /// 区块一：4 格实时 KPI + CPU / 内存双趋势面积图。
    fn render_resources_section(&self, detail: &ProcessDetail, cx: &App) -> impl IntoElement {
        let blue: Hsla = rgb(0x569CD6).into();
        let teal: Hsla = rgb(0x4EC9B0).into();
        let purple: Hsla = rgb(0xC586C0).into();
        let coral: Hsla = rgb(0xCE9178).into();
        let mono = cx.theme().mono_font_family.clone();

        let fd_sub: SharedString = match (detail.open_fds, &detail.fd_soft_limit) {
            (Some(fds), Some(limit)) => format!("FD {fds} / {limit}").into(),
            (Some(fds), None) => format!("FD {fds}").into(),
            (None, _) => t!("monitor.detail.fd_denied").into(),
        };

        let (io_value, io_sub): (SharedString, SharedString) =
            match (detail.io, detail.io_read_kbps, detail.io_write_kbps) {
                (Some(io), Some(rk), Some(wk)) => (
                    format!("↓{} ↑{}", format_rate(rk), format_rate(wk)).into(),
                    t!(
                        "monitor.detail.io_total",
                        read => format_bytes(io.read_bytes),
                        write => format_bytes(io.write_bytes),
                    )
                    .into(),
                ),
                (Some(io), _, _) => (
                    format!(
                        "{} / {}",
                        format_bytes(io.read_bytes),
                        format_bytes(io.write_bytes)
                    )
                    .into(),
                    t!("monitor.detail.io_sampling").into(),
                ),
                (None, _, _) => ("—".into(), t!("monitor.detail.permission_needed").into()),
            };

        let cpu_points = trend_chart_points(&detail.trend);
        let cpu_peak = detail
            .trend
            .iter()
            .map(|p| p.cpu_percent)
            .fold(detail.cpu_percent, f32::max);
        let cpu_domain_max = ((cpu_peak as f64) * 1.15).max(5.0);

        let mem_points = trend_chart_points(&detail.trend);
        let mem_peak_mb = detail
            .trend
            .iter()
            .map(|p| p.rss_kb as f64 / 1024.)
            .fold(detail.memory.rss_kb as f64 / 1024., f64::max);
        let mem_domain_max = (mem_peak_mb * 1.15).max(1.0);

        v_flex()
            .w_full()
            .gap_2()
            // 4 格实时 KPI 摘要条
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        self.render_kpi_tile(
                            t!("monitor.detail.kpi_cpu").into(),
                            format!("{:.1}%", detail.cpu_percent).into(),
                            t!(
                                "monitor.detail.cpu_total",
                                time => format_cpu_time(detail.total_cpu_secs)
                            )
                            .into(),
                            blue,
                            cx,
                        ),
                    )
                    .child(
                        self.render_kpi_tile(
                            t!("monitor.detail.kpi_memory").into(),
                            format_memory_kb(detail.memory.rss_kb).into(),
                            format!(
                                "{:.1}% · VSZ {}",
                                detail.mem_percent,
                                format_memory_kb(detail.memory.vmsize_kb)
                            )
                            .into(),
                            teal,
                            cx,
                        ),
                    )
                    .child(self.render_kpi_tile(
                        t!("monitor.detail.kpi_threads").into(),
                        detail.threads.to_string().into(),
                        fd_sub,
                        purple,
                        cx,
                    ))
                    .child(self.render_kpi_tile(
                        t!("monitor.detail.kpi_io").into(),
                        io_value,
                        io_sub,
                        coral,
                        cx,
                    )),
            )
            // CPU + 内存 双趋势面积图
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .p_2()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().sidebar)
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .child(
                                        Icon::new(IconName::Cpu)
                                            .with_size(px(12.))
                                            .text_color(blue),
                                    )
                                    .child(
                                        div()
                                            .font_semibold()
                                            .text_color(cx.theme().foreground)
                                            .child(SharedString::from(t!(
                                                "monitor.detail.trend_cpu"
                                            ))),
                                    )
                                    .child(
                                        div()
                                            .ml_auto()
                                            .font_family(mono.clone())
                                            .text_color(cx.theme().muted_foreground)
                                            .child(SharedString::from(t!(
                                                "monitor.detail.trend_peak",
                                                value => format!("{cpu_peak:.1}%")
                                            ))),
                                    ),
                            )
                            .child(div().w_full().h(TREND_CHART_HEIGHT).child(
                                if cpu_points.is_empty() {
                                    render_empty_chart(cx).into_any_element()
                                } else {
                                    AreaChart::new(cpu_points)
                                        .id("proc-detail-cpu-trend")
                                        .appear(false)
                                        .x(|p| p.label.clone())
                                        .y(|p| p.cpu as f64)
                                        .y_domain(0., cpu_domain_max)
                                        .stroke(blue)
                                        .fill(linear_gradient(
                                            0.,
                                            linear_color_stop(blue.opacity(0.42), 1.),
                                            linear_color_stop(blue.opacity(0.02), 0.),
                                        ))
                                        .x_axis(false)
                                        .grid(false)
                                        .tooltip_value(|_, _, v| {
                                            SharedString::from(format!("{v:.1}%"))
                                        })
                                        .into_any_element()
                                },
                            )),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .p_2()
                            .rounded(cx.theme().radius)
                            .bg(cx.theme().sidebar)
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .child(
                                        Icon::new(IconName::MemoryStick)
                                            .with_size(px(12.))
                                            .text_color(teal),
                                    )
                                    .child(
                                        div()
                                            .font_semibold()
                                            .text_color(cx.theme().foreground)
                                            .child(SharedString::from(t!(
                                                "monitor.detail.trend_mem"
                                            ))),
                                    )
                                    .child(
                                        div()
                                            .ml_auto()
                                            .font_family(mono)
                                            .text_color(cx.theme().muted_foreground)
                                            .child(SharedString::from(format!(
                                                "{:.1}%",
                                                detail.mem_percent
                                            ))),
                                    ),
                            )
                            .child(div().w_full().h(TREND_CHART_HEIGHT).child(
                                if mem_points.is_empty() {
                                    render_empty_chart(cx).into_any_element()
                                } else {
                                    AreaChart::new(mem_points)
                                        .id("proc-detail-mem-trend")
                                        .appear(false)
                                        .x(|p| p.label.clone())
                                        .y(|p| p.rss_kb as f64 / 1024.)
                                        .y_domain(0., mem_domain_max)
                                        .stroke(teal)
                                        .fill(linear_gradient(
                                            0.,
                                            linear_color_stop(teal.opacity(0.42), 1.),
                                            linear_color_stop(teal.opacity(0.02), 0.),
                                        ))
                                        .x_axis(false)
                                        .grid(false)
                                        .tooltip_value(|pt, _, _| {
                                            SharedString::from(format!(
                                                "{} ({:.1}%)",
                                                format_memory_kb(pt.rss_kb),
                                                pt.mem_percent
                                            ))
                                        })
                                        .into_any_element()
                                },
                            )),
                    ),
            )
    }

    fn render_kpi_tile(
        &self,
        label: SharedString,
        value: SharedString,
        sub: SharedString,
        accent: Hsla,
        cx: &App,
    ) -> impl IntoElement {
        div()
            .flex_1()
            .min_w_0()
            .p_2()
            .rounded(cx.theme().radius)
            .bg(cx.theme().sidebar)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(cx.theme().muted_foreground)
                    .truncate()
                    .child(label),
            )
            .child(
                div()
                    .mt(px(2.))
                    .text_xs()
                    .font_bold()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(accent)
                    .truncate()
                    .child(value),
            )
            .child(
                div()
                    .mt(px(2.))
                    .text_size(px(10.))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(palette::idle(cx))
                    .truncate()
                    .child(sub),
            )
    }

    /// 区块二：所属容器及 systemd 服务。
    fn render_ownership_section(
        &self,
        detail: &ProcessDetail,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let has_container = detail.container.is_some();
        let has_service = detail.service.is_some();

        v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .bg(cx.theme().sidebar)
            .border_1()
            .border_color(cx.theme().border)
            .child(render_section_header(
                Icon::new(AppIcon::Layers).text_color(palette::sky()),
                t!("monitor.detail.section_ownership").into(),
                None,
                cx,
            ))
            .when_some(detail.container.as_ref(), |this, container| {
                this.child(self.render_container_card(container, cx))
            })
            .when_some(detail.service.as_ref(), |this, service| {
                this.child(self.render_service_card(service, detail.pid, cx))
            })
            .when(!has_container && !has_service, |this| {
                let note: SharedString = if detail.inside_container_host {
                    t!("monitor.detail.inside_container_note").into()
                } else {
                    t!("monitor.detail.standalone_host_process").into()
                };
                this.child(
                    div()
                        .px_2p5()
                        .py_2()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().background)
                        .border_1()
                        .border_color(cx.theme().border.opacity(0.6))
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(note),
                )
            })
            .when_some(detail.cgroup_path.as_ref(), |this, cg| {
                this.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .px_2()
                        .py_1()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().background.opacity(0.6))
                        .text_size(px(11.))
                        .font_family(mono)
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(palette::idle(cx))
                                .child("cgroup"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(cx.theme().muted_foreground)
                                .child(cg.clone()),
                        )
                        .child(
                            Clipboard::new("proc-detail-copy-cgroup")
                                .value(cg.clone())
                                .tooltip(t!("monitor.detail.copy_cgroup")),
                        ),
                )
            })
    }

    fn render_container_card(
        &self,
        container: &ProcessContainerInfo,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let is_docker = container.runtime == ContainerRuntime::Docker;
        let can_open_docker = is_docker && self.actions.on_open_docker.is_some();
        let open_target = container
            .name
            .clone()
            .unwrap_or_else(|| container.id.clone());
        let icon = if is_docker {
            Icon::new(AppIcon::Docker).text_color(palette::sky())
        } else {
            Icon::new(AppIcon::Layers).text_color(palette::sky())
        };
        let display_name = container
            .name
            .clone()
            .unwrap_or_else(|| container.short_id.clone());
        let compose_label = match (&container.compose_project, &container.compose_service) {
            (Some(p), Some(s)) => Some(SharedString::from(format!("{p} / {s}"))),
            (Some(p), None) => Some(p.clone()),
            (None, Some(s)) => Some(s.clone()),
            (None, None) => None,
        };

        v_flex()
            .w_full()
            .gap_1p5()
            .p_2p5()
            .rounded(cx.theme().radius)
            .bg(cx.theme().background)
            .border_1()
            .border_color(palette::sky().opacity(0.35))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_1()
                            .items_center()
                            .gap_1p5()
                            .flex_wrap()
                            .child(icon.with_size(px(14.)))
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(display_name),
                            )
                            .child(
                                Tag::custom(
                                    palette::sky().opacity(0.14),
                                    palette::sky(),
                                    palette::sky().opacity(0.35),
                                )
                                .small()
                                .child(container.runtime.label()),
                            )
                            .when_some(container.status.as_ref(), |row, status| {
                                let tone = if status.as_ref() == "running" {
                                    palette::green()
                                } else {
                                    palette::amber()
                                };
                                row.child(
                                    Tag::custom(tone.opacity(0.14), tone, tone.opacity(0.35))
                                        .small()
                                        .child(status.clone()),
                                )
                            }),
                    )
                    .when(can_open_docker, |row| {
                        let target = open_target.clone();
                        row.child(
                            Button::new("proc-detail-open-docker")
                                .outline()
                                .xsmall()
                                .icon(Icon::new(AppIcon::ExternalLink).with_size(px(11.)))
                                .label(t!("monitor.detail.open_container"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_docker_container(target.clone(), window, cx);
                                })),
                        )
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .text_xs()
                    .child(
                        div()
                            .w(px(72.))
                            .flex_shrink_0()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(t!("monitor.detail.container_id"))),
                    )
                    .child(
                        div()
                            .font_family(mono.clone())
                            .text_color(cx.theme().foreground)
                            .child(container.short_id.clone()),
                    )
                    .child(
                        Clipboard::new("proc-detail-copy-cid")
                            .value(container.id.clone())
                            .tooltip(t!("monitor.detail.copy_container_id")),
                    ),
            )
            .when_some(container.image.as_ref(), |card, image| {
                card.child(render_kv_line(
                    t!("monitor.detail.container_image").into(),
                    image.clone(),
                    true,
                    cx,
                ))
            })
            .when_some(compose_label, |card, compose| {
                card.child(render_kv_line("Compose".into(), compose, true, cx))
            })
            .when_some(container.pod_uid.as_ref(), |card, pod_uid| {
                card.child(render_kv_line("Pod UID".into(), pod_uid.clone(), true, cx))
            })
            .when_some(container.working_dir.as_ref(), |card, dir| {
                card.child(render_kv_line(
                    t!("monitor.detail.container_workdir").into(),
                    dir.clone(),
                    true,
                    cx,
                ))
            })
    }

    fn render_service_card(
        &self,
        service: &ProcessServiceInfo,
        current_pid: u32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let active_label = match (&service.active_state, &service.sub_state) {
            (Some(a), Some(s)) => Some(SharedString::from(format!("{a} ({s})"))),
            (Some(a), None) => Some(a.clone()),
            _ => None,
        };
        let active_tone = match service.active_state.as_deref() {
            Some("active") => palette::green(),
            Some("failed") => cx.theme().danger,
            Some("activating" | "reloading" | "deactivating") => palette::amber(),
            _ => cx.theme().muted_foreground,
        };
        let can_journal = service.unit.ends_with(".service")
            || service.unit.ends_with(".socket")
            || service.unit.ends_with(".timer");
        let service_for_logs = service.clone();

        v_flex()
            .w_full()
            .gap_1p5()
            .p_2p5()
            .rounded(cx.theme().radius)
            .bg(cx.theme().background)
            .border_1()
            .border_color(palette::teal().opacity(0.35))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_1()
                            .items_center()
                            .gap_1p5()
                            .flex_wrap()
                            .child(
                                Icon::new(IconName::Settings2)
                                    .with_size(px(14.))
                                    .text_color(palette::teal()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .font_family(mono.clone())
                                    .text_color(cx.theme().foreground)
                                    .child(service.unit.clone()),
                            )
                            .when_some(active_label, |row, label| {
                                row.child(
                                    Tag::custom(
                                        active_tone.opacity(0.14),
                                        active_tone,
                                        active_tone.opacity(0.35),
                                    )
                                    .small()
                                    .child(label),
                                )
                            })
                            .when_some(service.enabled_state.as_ref(), |row, enabled| {
                                row.child(Tag::secondary().small().child(enabled.clone()))
                            })
                            .when(service.user_unit, |row| {
                                row.child(Tag::secondary().small().child(SharedString::from(t!(
                                    "monitor.detail.service_user_scope"
                                ))))
                            }),
                    )
                    .when(can_journal, |row| {
                        row.child(
                            Button::new("proc-detail-service-logs")
                                .outline()
                                .xsmall()
                                .icon(Icon::new(AppIcon::Terminal).with_size(px(11.)))
                                .label(t!("monitor.detail.view_service_logs"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_service_logs(&service_for_logs, window, cx);
                                })),
                        )
                    }),
            )
            .when_some(service.description.as_ref(), |card, desc| {
                card.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(desc.clone()),
                )
            })
            .when_some(service.slice.as_ref(), |card, slice| {
                card.child(render_kv_line("Slice".into(), slice.clone(), true, cx))
            })
            .when_some(service.main_pid, |card, main_pid| {
                card.child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_xs()
                        .child(
                            div()
                                .w(px(72.))
                                .flex_shrink_0()
                                .text_color(cx.theme().muted_foreground)
                                .child("Main PID"),
                        )
                        .child(if main_pid != current_pid {
                            Button::new("proc-detail-jump-mainpid")
                                .ghost()
                                .xsmall()
                                .label(SharedString::from(format!("PID {main_pid}")))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.inspect_other_pid(main_pid, None, true, cx);
                                }))
                                .into_any_element()
                        } else {
                            div()
                                .font_family(mono.clone())
                                .text_color(cx.theme().foreground)
                                .child(SharedString::from(format!(
                                    "{main_pid} ({})",
                                    t!("monitor.detail.current_process")
                                )))
                                .into_any_element()
                        }),
                )
            })
            .when_some(service.fragment_path.as_ref(), |card, unit_file| {
                let unit_dir = parent_dir(unit_file.as_str()).map(SharedString::from);
                card.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap_1p5()
                        .text_xs()
                        .child(
                            div()
                                .w(px(72.))
                                .flex_shrink_0()
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(t!("monitor.detail.unit_file"))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono)
                                .text_color(cx.theme().foreground)
                                .child(unit_file.clone()),
                        )
                        .when_some(unit_dir, |row, dir| {
                            row.child(
                                Button::new("proc-detail-open-unit-dir")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::FolderOpen)
                                    .tooltip(SharedString::from(t!(
                                        "monitor.detail.open_dir_tooltip",
                                        path => dir
                                    )))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_directory(dir.clone(), window, cx);
                                    })),
                            )
                        })
                        .child(
                            Clipboard::new("proc-detail-copy-unit-file")
                                .value(unit_file.clone())
                                .tooltip(t!("monitor.detail.copy_path")),
                        ),
                )
            })
    }

    /// 区块三：工作目录、程序路径与快捷打开目录。
    fn render_directories_section(
        &self,
        detail: &ProcessDetail,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let show_root = matches!(&detail.root, PathRead::Available(r) if r.as_str() != "/");

        v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .bg(cx.theme().sidebar)
            .border_1()
            .border_color(cx.theme().border)
            .child(render_section_header(
                Icon::new(IconName::FolderOpen).text_color(palette::teal()),
                t!("monitor.detail.section_directories").into(),
                None,
                cx,
            ))
            .child(self.render_path_row(
                0,
                t!("monitor.detail.cwd_label").into(),
                &detail.cwd,
                None,
                false,
                true,
                cx,
            ))
            .child(
                self.render_path_row(
                    1,
                    t!("monitor.detail.exe_label").into(),
                    &detail.exe,
                    detail
                        .exe
                        .as_str()
                        .and_then(parent_dir)
                        .map(SharedString::from),
                    detail.exe_deleted,
                    false,
                    cx,
                ),
            )
            .when(show_root, |card| {
                card.child(self.render_path_row(
                    2,
                    t!("monitor.detail.root_label").into(),
                    &detail.root,
                    None,
                    false,
                    false,
                    cx,
                ))
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_path_row(
        &self,
        key: usize,
        label: SharedString,
        read: &PathRead,
        open_dir_override: Option<SharedString>,
        deleted_badge: bool,
        primary_action: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();

        v_flex()
            .w_full()
            .gap_1()
            .p_2()
            .rounded(cx.theme().radius)
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border.opacity(0.65))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .font_semibold()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(label),
                            )
                            .when(deleted_badge, |row| {
                                let amber = palette::amber();
                                row.child(
                                    Tag::custom(amber.opacity(0.14), amber, amber.opacity(0.35))
                                        .small()
                                        .child(SharedString::from(t!(
                                            "monitor.detail.exe_deleted"
                                        ))),
                                )
                            }),
                    )
                    .when_some(read.as_str().map(str::to_owned), |row, full_path| {
                        let full = SharedString::from(full_path);
                        let dir_target = open_dir_override.clone().unwrap_or_else(|| full.clone());
                        let dir_for_sftp = dir_target.clone();
                        let dir_for_cd = dir_target.clone();

                        let open_btn = Button::new(("proc-detail-open-dir", key))
                            .xsmall()
                            .map(|btn| {
                                if primary_action {
                                    btn.primary()
                                } else {
                                    btn.outline()
                                }
                            })
                            .icon(IconName::FolderOpen)
                            .label(t!("monitor.detail.open_dir"))
                            .tooltip(SharedString::from(t!(
                                "monitor.detail.open_dir_tooltip",
                                path => dir_target
                            )))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_directory(dir_for_sftp.clone(), window, cx);
                            }));

                        row.child(
                            h_flex()
                                .items_center()
                                .gap_1()
                                .flex_shrink_0()
                                .child(open_btn)
                                .child(
                                    Button::new(("proc-detail-cd", key))
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(AppIcon::Terminal).with_size(px(12.)))
                                        .tooltip(SharedString::from(t!(
                                            "monitor.detail.cd_in_terminal",
                                            path => dir_for_cd
                                        )))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.cd_in_terminal(dir_for_cd.clone(), window, cx);
                                        })),
                                )
                                .child(
                                    Clipboard::new(("proc-detail-copy-path", key))
                                        .value(full)
                                        .tooltip(t!("monitor.detail.copy_path")),
                                ),
                        )
                    }),
            )
            .child(match read {
                PathRead::Available(path) => div()
                    .w_full()
                    .text_xs()
                    .font_family(mono)
                    .text_color(cx.theme().foreground)
                    .child(path.clone())
                    .into_any_element(),
                PathRead::PermissionDenied => h_flex()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .text_color(palette::amber())
                    .child(Icon::new(IconName::TriangleAlert).with_size(px(11.)))
                    .child(SharedString::from(t!(
                        "monitor.detail.path_permission_denied"
                    )))
                    .into_any_element(),
                PathRead::Unavailable => div()
                    .text_xs()
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(t!("monitor.detail.path_unavailable")))
                    .into_any_element(),
            })
    }

    /// 区块四：启动参数（完整命令行 + 结构化参数拆解）。
    fn render_arguments_section(
        &self,
        detail: &ProcessDetail,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let arg_count = detail.args.len();
        let show_limit = if self.args_expanded {
            arg_count
        } else {
            arg_count.min(COLLAPSED_ARG_LIMIT)
        };
        let hidden = arg_count.saturating_sub(show_limit);

        v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .bg(cx.theme().sidebar)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(render_section_header(
                        Icon::new(AppIcon::CodeXml).text_color(rgb(0x569CD6)),
                        t!("monitor.detail.section_args").into(),
                        (arg_count > 0).then(|| {
                            SharedString::from(t!("monitor.detail.args_count", count => arg_count))
                        }),
                        cx,
                    ))
                    .child(
                        Clipboard::new("proc-detail-copy-cmdline")
                            .value(detail.command_line.clone())
                            .tooltip(t!("monitor.detail.copy_cmdline")),
                    ),
            )
            // 完整启动命令行（可直接整段复制）
            .child(
                div()
                    .w_full()
                    .p_2()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().background)
                    .border_1()
                    .border_color(cx.theme().border.opacity(0.65))
                    .text_xs()
                    .font_family(mono.clone())
                    .text_color(cx.theme().foreground)
                    .child(detail.command_line.clone()),
            )
            .when(arg_count == 0, |card| {
                card.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(t!("monitor.detail.kernel_thread_hint"))),
                )
            })
            // 参数多于 1 个时，按 argv 下标逐条拆解，方便排查长命令行
            .when(arg_count > 1, |card| {
                card.child(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .children(
                            detail
                                .args
                                .iter()
                                .take(show_limit)
                                .enumerate()
                                .map(|(ix, arg)| render_arg_row(ix, arg, &mono, cx)),
                        )
                        .when(
                            hidden > 0 || (self.args_expanded && arg_count > COLLAPSED_ARG_LIMIT),
                            |list| {
                                let label: SharedString = if hidden > 0 {
                                    t!("monitor.detail.args_show_more", count => hidden).into()
                                } else {
                                    t!("monitor.detail.args_collapse").into()
                                };
                                list.child(
                                    h_flex().pt_1().child(
                                        Button::new("proc-detail-toggle-args")
                                            .ghost()
                                            .xsmall()
                                            .label(label)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.args_expanded = !this.args_expanded;
                                                cx.notify();
                                            })),
                                    ),
                                )
                            },
                        ),
                )
            })
    }

    /// 区块五：进程基础属性与监听端口。
    fn render_metadata_section(
        &self,
        detail: &ProcessDetail,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono = cx.theme().mono_font_family.clone();
        let user_group: SharedString = {
            let u = match detail.uid {
                Some(uid) => format!("{} ({uid})", detail.user),
                None => detail.user.to_string(),
            };
            match (&detail.group, detail.gid) {
                (Some(g), Some(gid)) => format!("{u} : {g} ({gid})").into(),
                (Some(g), None) => format!("{u} : {g}").into(),
                (None, Some(gid)) => format!("{u} : {gid}").into(),
                (None, None) => u.into(),
            }
        };
        let started_label: SharedString = match (detail.start_epoch_secs, detail.elapsed_secs) {
            (Some(epoch), Some(elapsed)) => format!(
                "{} ({})",
                format_local_timestamp(epoch),
                format_duration_secs(elapsed)
            )
            .into(),
            (Some(epoch), None) => format_local_timestamp(epoch).into(),
            (None, Some(elapsed)) => format_duration_secs(elapsed).into(),
            (None, None) => "—".into(),
        };
        let mem_detail: SharedString = {
            let mut parts = vec![
                format!("RSS {}", format_memory_kb(detail.memory.rss_kb)),
                format!("VSZ {}", format_memory_kb(detail.memory.vmsize_kb)),
            ];
            if let Some(anon) = detail.memory.rss_anon_kb {
                parts.push(format!("Anon {}", format_memory_kb(anon)));
            }
            if let Some(file) = detail.memory.rss_file_kb {
                parts.push(format!("File {}", format_memory_kb(file)));
            }
            if detail.memory.swap_kb > 0 {
                parts.push(format!("Swap {}", format_memory_kb(detail.memory.swap_kb)));
            }
            parts.join(" · ").into()
        };

        let ppid = detail.ppid;
        let parent_hint = detail.parent_name.clone();
        let parent_label: SharedString = match &detail.parent_name {
            Some(pname) => format!("{ppid} ({pname})").into(),
            None => ppid.to_string().into(),
        };

        v_flex()
            .w_full()
            .gap_2()
            .p_3()
            .rounded(cx.theme().radius)
            .bg(cx.theme().sidebar)
            .border_1()
            .border_color(cx.theme().border)
            .child(render_section_header(
                Icon::new(IconName::Info).text_color(cx.theme().muted_foreground),
                t!("monitor.detail.section_metadata").into(),
                None,
                cx,
            ))
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .p_2p5()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().background)
                    .border_1()
                    .border_color(cx.theme().border.opacity(0.65))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .child(
                                div()
                                    .w(px(88.))
                                    .flex_shrink_0()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(SharedString::from(t!("monitor.detail.field_ppid"))),
                            )
                            .child(if ppid > 0 {
                                Button::new("proc-detail-jump-ppid")
                                    .ghost()
                                    .xsmall()
                                    .label(parent_label)
                                    .tooltip(t!("monitor.detail.jump_ppid_tooltip"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.inspect_other_pid(ppid, parent_hint.clone(), true, cx);
                                    }))
                                    .into_any_element()
                            } else {
                                div()
                                    .font_family(mono.clone())
                                    .text_color(cx.theme().foreground)
                                    .child("0 (kernel)")
                                    .into_any_element()
                            }),
                    )
                    .child(render_kv_line_wide(
                        t!("monitor.detail.field_user").into(),
                        user_group,
                        true,
                        cx,
                    ))
                    .child(render_kv_line_wide(
                        t!("monitor.detail.field_started").into(),
                        started_label,
                        true,
                        cx,
                    ))
                    .child(render_kv_line_wide(
                        t!("monitor.detail.field_priority").into(),
                        format!("PR {} · NI {}", detail.priority, detail.nice).into(),
                        true,
                        cx,
                    ))
                    .child(render_kv_line_wide(
                        t!("monitor.detail.field_memory").into(),
                        mem_detail,
                        true,
                        cx,
                    )),
            )
            .when(!detail.listening_ports.is_empty(), |card| {
                card.child(
                    v_flex()
                        .w_full()
                        .gap_1p5()
                        .pt_1()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_1p5()
                                .text_xs()
                                .font_semibold()
                                .text_color(cx.theme().foreground)
                                .child(
                                    Icon::new(IconName::Network)
                                        .with_size(px(12.))
                                        .text_color(rgb(0xC586C0)),
                                )
                                .child(SharedString::from(t!("monitor.detail.listening_ports")))
                                .child(
                                    Tag::secondary()
                                        .small()
                                        .child(detail.listening_ports.len().to_string()),
                                ),
                        )
                        .child(h_flex().w_full().flex_wrap().gap_1p5().children(
                            detail.listening_ports.iter().enumerate().map(|(ix, port)| {
                                let addr = port.local_address.clone();
                                let label: SharedString =
                                    format!("{} {}", port.protocol, port.local_address).into();
                                div()
                                    .id(("proc-detail-port", ix))
                                    .cursor_pointer()
                                    .px_2()
                                    .py(px(3.))
                                    .rounded(cx.theme().radius)
                                    .bg(cx.theme().background)
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .hover(|s| s.bg(palette::surface(cx)))
                                    .text_xs()
                                    .font_family(mono.clone())
                                    .text_color(cx.theme().foreground)
                                    .tooltip(|window, cx| {
                                        Tooltip::new(SharedString::from(t!(
                                            "monitor.detail.copy_port"
                                        )))
                                        .build(window, cx)
                                    })
                                    .on_click(move |_, window, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            addr.to_string(),
                                        ));
                                        window.push_notification(
                                            SharedString::from(t!(
                                                "monitor.detail.copied_value",
                                                value => addr
                                            )),
                                            cx,
                                        );
                                    })
                                    .child(label)
                            }),
                        )),
                )
            })
    }
}

impl Render for ProcessDetailDrawer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let detail = self.detail.clone();

        v_flex()
            .id("process-detail-drawer")
            .w_full()
            .gap_3()
            .pb_4()
            .child(self.render_hero(cx))
            .children(self.render_banners(cx))
            .child(match detail {
                Some(ref detail) => v_flex()
                    .w_full()
                    .gap_3()
                    .child(self.render_resources_section(detail, cx))
                    .child(self.render_ownership_section(detail, cx))
                    .child(self.render_directories_section(detail, cx))
                    .child(self.render_arguments_section(detail, cx))
                    .child(self.render_metadata_section(detail, cx))
                    .into_any_element(),
                None if self.loading && !self.exited => {
                    self.render_loading_placeholder(cx).into_any_element()
                }
                None => div().into_any_element(),
            })
    }
}

// ─── 辅助渲染与纯函数 ───────────────────────────────────────────────────────

struct TrendChartPoint {
    label: SharedString,
    cpu: f32,
    mem_percent: f32,
    rss_kb: u64,
}

/// 把趋势采样点转成 `AreaChart` 所需序列。
///
/// 只有 1 个采样点时复制成首尾两点形成水平基线，避免刚打开抽屉前两秒图表区留空。
fn trend_chart_points(trend: &[ProcessTrendPoint]) -> Vec<TrendChartPoint> {
    if trend.is_empty() {
        return Vec::new();
    }
    if trend.len() == 1 {
        let p = trend[0];
        return vec![
            TrendChartPoint {
                label: "0".into(),
                cpu: p.cpu_percent,
                mem_percent: p.mem_percent,
                rss_kb: p.rss_kb,
            },
            TrendChartPoint {
                label: "1".into(),
                cpu: p.cpu_percent,
                mem_percent: p.mem_percent,
                rss_kb: p.rss_kb,
            },
        ];
    }
    trend
        .iter()
        .enumerate()
        .map(|(ix, p)| TrendChartPoint {
            label: ix.to_string().into(),
            cpu: p.cpu_percent,
            mem_percent: p.mem_percent,
            rss_kb: p.rss_kb,
        })
        .collect()
}

fn render_empty_chart(cx: &App) -> impl IntoElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .text_xs()
        .text_color(palette::idle(cx))
        .child(SharedString::from(t!("monitor.detail.trend_waiting")))
}

fn render_section_header(
    icon: Icon,
    title: SharedString,
    badge: Option<SharedString>,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_1p5()
        .text_xs()
        .font_semibold()
        .text_color(cx.theme().foreground)
        .child(icon.with_size(px(13.)))
        .child(title)
        .when_some(badge, |row, text| {
            row.child(Tag::secondary().small().child(text))
        })
}

fn render_kv_line(
    label: SharedString,
    value: SharedString,
    mono: bool,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .items_start()
        .gap_1p5()
        .text_xs()
        .child(
            div()
                .w(px(72.))
                .flex_shrink_0()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .when(mono, |d| d.font_family(cx.theme().mono_font_family.clone()))
                .text_color(cx.theme().foreground)
                .child(value),
        )
}

fn render_kv_line_wide(
    label: SharedString,
    value: SharedString,
    mono: bool,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .items_start()
        .gap_2()
        .text_xs()
        .child(
            div()
                .w(px(88.))
                .flex_shrink_0()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .when(mono, |d| d.font_family(cx.theme().mono_font_family.clone()))
                .text_color(cx.theme().foreground)
                .child(value),
        )
}

/// 渲染单条结构化启动参数：`argv[0]` 为程序名，`--key=value` 左右分色高亮。
fn render_arg_row(
    ix: usize,
    arg: &SharedString,
    mono: &SharedString,
    cx: &App,
) -> impl IntoElement {
    let raw = arg.as_str();
    let content: AnyElement = if ix == 0 {
        div()
            .flex_1()
            .min_w_0()
            .font_semibold()
            .text_color(rgb(0x4EC9B0))
            .child(arg.clone())
            .into_any_element()
    } else if raw.starts_with('-')
        && let Some((flag, val)) = raw.split_once('=')
    {
        h_flex()
            .flex_1()
            .min_w_0()
            .flex_wrap()
            .child(div().text_color(rgb(0x569CD6)).child(flag.to_owned()))
            .child(div().text_color(palette::idle(cx)).child("="))
            .child(
                div()
                    .text_color(cx.theme().foreground)
                    .child(val.to_owned()),
            )
            .into_any_element()
    } else if raw.starts_with('-') {
        div()
            .flex_1()
            .min_w_0()
            .text_color(rgb(0x569CD6))
            .child(arg.clone())
            .into_any_element()
    } else {
        div()
            .flex_1()
            .min_w_0()
            .text_color(cx.theme().foreground)
            .child(arg.clone())
            .into_any_element()
    };

    let copy_arg = arg.clone();
    h_flex()
        .id(("proc-detail-arg", ix))
        .cursor_pointer()
        .w_full()
        .items_start()
        .gap_2()
        .px_2()
        .py(px(3.))
        .rounded(cx.theme().radius)
        .bg(cx.theme().background.opacity(0.7))
        .hover(|s| s.bg(palette::surface(cx)))
        .text_xs()
        .font_family(mono.clone())
        .tooltip(|window, cx| {
            Tooltip::new(SharedString::from(t!("monitor.detail.copy_arg"))).build(window, cx)
        })
        .on_click(move |_, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copy_arg.to_string()));
            window.push_notification(
                SharedString::from(t!("monitor.detail.copied_value", value => copy_arg)),
                cx,
            );
        })
        .child(
            div()
                .w(px(26.))
                .flex_shrink_0()
                .text_size(px(10.))
                .text_color(palette::idle(cx))
                .child(SharedString::from(format!("[{ix}]"))),
        )
        .child(content)
}

fn state_tone(state: ProcessState, cx: &App) -> Hsla {
    match state {
        ProcessState::Running => palette::green(),
        ProcessState::Sleeping | ProcessState::Idle => rgb(0x569CD6).into(),
        ProcessState::DiskSleep | ProcessState::Stopped => palette::amber(),
        ProcessState::Zombie | ProcessState::Dead => cx.theme().danger,
        ProcessState::Unknown(_) => cx.theme().muted_foreground,
    }
}

fn state_display_label(state: ProcessState) -> SharedString {
    match state {
        ProcessState::Running => t!("monitor.detail.state_running").into(),
        ProcessState::Sleeping => t!("monitor.detail.state_sleeping").into(),
        ProcessState::DiskSleep => t!("monitor.detail.state_disk_sleep").into(),
        ProcessState::Zombie => t!("monitor.detail.state_zombie").into(),
        ProcessState::Stopped => t!("monitor.detail.state_stopped").into(),
        ProcessState::Idle => t!("monitor.detail.state_idle").into(),
        ProcessState::Dead => t!("monitor.detail.state_dead").into(),
        ProcessState::Unknown(c) => SharedString::from(c.to_string()),
    }
}

fn short_command_name(command: &str) -> SharedString {
    let first = command.split_whitespace().next().unwrap_or(command);
    // 内核线程名形如 `[kworker/0:1]`，里面的 `/` 是名称的一部分，不是文件路径。
    if first.starts_with('[') && first.ends_with(']') {
        return SharedString::from(first.to_owned());
    }
    let base = first.rsplit('/').next().unwrap_or(first);
    if base.is_empty() {
        SharedString::from(command.to_owned())
    } else {
        SharedString::from(base.to_owned())
    }
}

fn format_local_timestamp(epoch_secs: i64) -> String {
    DateTime::from_timestamp(epoch_secs, 0)
        .map(|utc| {
            utc.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| epoch_secs.to_string())
}

#[cfg(test)]
#[path = "../../tests/ui/drawers/process_detail.rs"]
mod tests;
