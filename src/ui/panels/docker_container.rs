//! 容器详情标签页（Dock 面板，视觉稿见 `design/sketches/docker_v2.html`）：
//! 概览 / 日志 / 文件 / 终端四段。
//!
//! 由右栏容器管理面板点容器行或快捷动作打开，挂在中心区作为独立标签页（可拖拽、分屏、关闭）。
//! - 顶部为一体式精炼页头（40×40 状态徽标块 + 名称/状态胶囊 + 可复制短 ID + 主次操作按钮）
//!   紧接下划线 Tab 栏；切到日志 / 文件 / 终端时，资源大卡退让为 Tab 栏右侧一行极简摘要。
//! - 概览页宽屏居中（max-width 1020px）：顶部四格实时资源卡（停机态降级为退出诊断卡），
//!   中间对称双栏（基本信息 / 端口映射 + 数据卷挂载），底部全宽环境变量卡（内联搜索 + 敏感脱敏）。
//! - 日志页采用虚拟列表 + 关键词过滤 + 仅看错误（stderr 左侧琥珀竖线）+ 时间戳降噪。
//! - 文件页单行融合面包屑与工具栏，支持按钮上传与拖入本地文件直接上传（`ExternalPaths`）。
//! - 终端页内嵌同一 SSH 会话上的容器 `docker exec -it` 窗格，附轻巧重连条。
//!
//! 面板只认 [`DockerService`]；所有异步经服务层派到 tokio runtime，流式读数丢掉 receiver 即断流。

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use futures::StreamExt;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    VirtualListScrollHandle, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    dock::{BasePanel, Panel, PanelEvent, PanelId, TabGroup},
    h_flex,
    input::{Input, InputEvent, InputState},
    progress::Progress,
    scroll::{ScrollableElement as _, Scrollbar, ScrollbarMode},
    v_flex, v_virtual_list,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, ExternalPaths,
    FocusHandle, Focusable, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    PathPromptOptions, Pixels, Render, SharedString, Size, StatefulInteractiveElement as _,
    Styled as _, Task, WeakEntity, Window, div, prelude::FluentBuilder as _, px, rgb, size,
    transparent_black,
};

use crate::docker::{
    ContainerDetail, ContainerState, ContainerStats, FileEntry, FileKind, LogLine,
};
use crate::host::Host;
use crate::service::DockerService;
use crate::ssh::SshSession;
use crate::ui::{
    dialogs::{DockerConfirmDialog, DockerInputDialog},
    panels::{PaneOrigin, SmartUploadProgress, TerminalPane, TerminalPaneEvent, TerminalPanel},
    theme::{AppIcon, palette},
};
use rust_i18n::t;

/// 日志最多攒多少行（再多丢前面的）。
const MAX_LOG_LINES: usize = 2000;
/// 日志尾部首次拉取多少行。
const LOG_TAIL: &str = "200";
/// 概览主内容最大宽度，宽屏下居中保持大方呼吸感。
const OVERVIEW_MAX_WIDTH: Pixels = px(1020.);
/// 概览端口映射行定高与虚拟列表视口上限（超出后内部滚动）。
const PORT_ROW_HEIGHT: Pixels = px(34.);
const PORT_LIST_MAX_HEIGHT: Pixels = px(204.);
/// 概览挂载卷行定高与虚拟列表视口上限。
const MOUNT_ROW_HEIGHT: Pixels = px(48.);
const MOUNT_LIST_MAX_HEIGHT: Pixels = px(240.);
/// 概览环境变量行定高与虚拟列表视口上限（独立排版根，彻底消除悬停卡顿）。
const ENV_ROW_HEIGHT: Pixels = px(32.);
const ENV_LIST_MAX_HEIGHT: Pixels = px(320.);
/// 文件行定高。
const FILE_ROW_HEIGHT: Pixels = px(38.);
const FILE_GROUP: &str = "docker-file-row";
/// 日志行定高：虚拟列表按它排位，日志再长也只画看得见的几十行。
const LOG_ROW_HEIGHT: Pixels = px(23.);

/// 容器详情标签页当前看哪一段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerDetailTab {
    Overview,
    Logs,
    Files,
    Terminal,
}

/// 容器详情标签页。
pub struct DockerContainerPanel {
    service: DockerService,
    name: SharedString,
    host: Host,
    /// 这条会话的 SSH 连接，内嵌容器终端用（Share 同一条连接）。
    session: Option<SshSession>,
    /// 终端 tab 里内嵌的窗格（首次切到终端 tab 或重连时建）。
    terminal_pane: Option<Entity<TerminalPane>>,
    detail: Option<ContainerDetail>,
    error: Option<SharedString>,
    stats: Option<ContainerStats>,
    tab: ContainerDetailTab,
    // 概览 · 端口 / 挂载 / 环境变量虚拟列表缓存
    port_scroll: VirtualListScrollHandle,
    port_sizes: Rc<Vec<Size<Pixels>>>,
    mount_scroll: VirtualListScrollHandle,
    mount_sizes: Rc<Vec<Size<Pixels>>>,
    env_search: Entity<InputState>,
    show_secrets: bool,
    env_filtered: Vec<usize>,
    env_sizes: Rc<Vec<Size<Pixels>>>,
    env_scroll: VirtualListScrollHandle,
    // 日志
    logs: Vec<LogLine>,
    log_err_count: usize,
    log_search: Entity<InputState>,
    log_errors_only: bool,
    follow: bool,
    timestamps: bool,
    log_pump: Option<Task<()>>,
    log_scroll: VirtualListScrollHandle,
    /// 通过过滤条件后的日志下标，供虚拟列表 O(1) 索引。
    log_filtered: Vec<usize>,
    /// 日志虚拟列表的行高表，长度跟着 [`Self::log_filtered`]。
    log_sizes: Rc<Vec<Size<Pixels>>>,
    // stats
    stats_pump: Option<Task<()>>,
    // 文件
    cwd: String,
    files: Vec<FileEntry>,
    file_sizes: Rc<Vec<Size<Pixels>>>,
    file_scroll: VirtualListScrollHandle,
    files_loading: bool,
    files_error: Option<SharedString>,
    focus_handle: FocusHandle,
    /// 挂进 Dock 后所在的标签组（关自己用）。
    group: Option<WeakEntity<TabGroup>>,
    /// 打开本标签页的那条终端会话（宿主标签），右栏与助手靠它认回主机。
    host_tab: Option<WeakEntity<TerminalPanel>>,
}

impl DockerContainerPanel {
    /// 建一个详情标签页并立刻开始读详情 / stats，按 `initial_tab` 落到对应子页。
    pub fn new(
        service: DockerService,
        name: SharedString,
        host: Host,
        session: Option<SshSession>,
        initial_tab: ContainerDetailTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let env_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("docker.detail.env.search")));
        cx.subscribe(&env_search, |this, _, _: &InputEvent, cx| {
            this.rebuild_env_rows(cx);
        })
        .detach();

        let log_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("docker.logs.search")));
        cx.subscribe(&log_search, |this, _, _: &InputEvent, cx| {
            this.rebuild_log_rows(cx);
        })
        .detach();

        let mut this = Self {
            service,
            name,
            host,
            session,
            terminal_pane: None,
            detail: None,
            error: None,
            stats: None,
            tab: initial_tab,
            port_scroll: VirtualListScrollHandle::new(),
            port_sizes: Rc::new(Vec::new()),
            mount_scroll: VirtualListScrollHandle::new(),
            mount_sizes: Rc::new(Vec::new()),
            env_search,
            show_secrets: false,
            env_filtered: Vec::new(),
            env_sizes: Rc::new(Vec::new()),
            env_scroll: VirtualListScrollHandle::new(),
            logs: Vec::new(),
            log_err_count: 0,
            log_search,
            log_errors_only: false,
            follow: true,
            timestamps: true,
            log_pump: None,
            log_scroll: VirtualListScrollHandle::new(),
            log_filtered: Vec::new(),
            log_sizes: Rc::new(Vec::new()),
            stats_pump: None,
            cwd: "/".to_owned(),
            files: Vec::new(),
            file_sizes: Rc::new(Vec::new()),
            file_scroll: VirtualListScrollHandle::new(),
            files_loading: false,
            files_error: None,
            focus_handle: cx.focus_handle(),
            group: None,
            host_tab: None,
        };
        this.load_detail(cx);
        this.start_stats(window, cx);
        match initial_tab {
            ContainerDetailTab::Overview => {}
            ContainerDetailTab::Logs => this.start_logs(window, cx),
            ContainerDetailTab::Files => this.load_files(cx),
            ContainerDetailTab::Terminal => this.ensure_terminal(window, cx),
        }
        this
    }

    /// 建内嵌容器终端：在同一条 SSH 连接上另开窗格并自动打进 `docker exec -it`。
    fn ensure_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal_pane.is_some() {
            return;
        }
        let Some(session) = self.session.clone() else {
            return;
        };
        let pane = TerminalPane::new(self.host.clone(), PaneOrigin::Share(session), window, cx);
        let quoted = crate::docker::path::shell_quote(&self.name);
        let cmd = format!(
            "docker exec -it {quoted} sh -c 'command -v bash >/dev/null 2>&1 && exec bash || exec sh'"
        );
        pane.update(cx, |pane, cx| {
            pane.set_file_links_enabled(false);
            pane.set_pending_line(cmd, cx);
        });
        cx.subscribe_in(
            &pane,
            window,
            |this, pane, event: &TerminalPaneEvent, window, cx| match event {
                TerminalPaneEvent::Notify(message) => {
                    window.push_notification(message.clone(), cx);
                }
                TerminalPaneEvent::DropLocalFiles(paths) => {
                    this.smart_upload_to_terminal(pane.clone(), paths.clone(), window, cx);
                }
                _ => {}
            },
        )
        .detach();
        self.terminal_pane = Some(pane);
    }

    /// 容器终端智能拖入：把本地文件/目录经 Docker archive 上传进容器当前目录，
    /// 成功后将 POSIX 转义后的容器内路径插入光标位置。
    fn smart_upload_to_terminal(
        &mut self,
        pane: Entity<TerminalPane>,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        let service = self.service.clone();
        let container_name = self.name.clone();
        let candidates = pane.read(cx).directory_candidates(cx);
        let fallback_dir = self
            .detail
            .as_ref()
            .map(|d| d.working_dir.trim().to_owned())
            .filter(|dir| dir.starts_with('/'))
            .unwrap_or_else(|| "/".to_owned());

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let on_cancel: Rc<dyn Fn()> = {
            let flag = cancel_flag.clone();
            Rc::new(move || {
                flag.store(true, Ordering::SeqCst);
            })
        };
        let total_items = paths.len();
        let first_name = paths
            .first()
            .and_then(|p| p.file_name())
            .map(|n| SharedString::from(n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| SharedString::from(t!("terminal.upload_preparing").to_string()));
        pane.update(cx, |pane, cx| {
            pane.set_smart_upload(
                Some(SmartUploadProgress {
                    current_index: 1,
                    total_items,
                    name: first_name.clone(),
                    target_dir: None,
                    transferred: 0,
                    total_bytes: 0,
                    bytes_per_sec: 0,
                    queued_batches: 0,
                    on_cancel: on_cancel.clone(),
                }),
                cx,
            );
        });

        let pane_weak = pane.downgrade();
        cx.spawn_in(window, async move |this, cx| {
            // 优先验证终端上报的绝对目录，均不成立时退回容器工作目录或 `/`。
            let mut target_dir = fallback_dir;
            for candidate in &candidates {
                if cancel_flag.load(Ordering::SeqCst) {
                    break;
                }
                if candidate.starts_with('/')
                    && service.list_files(&container_name, candidate).await.is_ok()
                {
                    target_dir = crate::docker::path::normalize(candidate);
                    break;
                }
            }
            if cancel_flag.load(Ordering::SeqCst) {
                let _ = this.update_in(cx, |_, window, cx| {
                    let _ = pane_weak.update(cx, |pane, cx| pane.set_smart_upload(None, cx));
                    window.push_notification(t!("terminal.drop_upload_cancelled").to_string(), cx);
                });
                return;
            }

            let target_label = SharedString::from(target_dir.clone());
            let _ = pane_weak.update(cx, |pane, cx| {
                pane.set_smart_upload(
                    Some(SmartUploadProgress {
                        current_index: 1,
                        total_items,
                        name: first_name,
                        target_dir: Some(target_label),
                        transferred: 0,
                        total_bytes: 0,
                        bytes_per_sec: 0,
                        queued_batches: 0,
                        on_cancel,
                    }),
                    cx,
                );
            });

            let names: Vec<String> = paths
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .collect();
            let result = service.upload(&container_name, paths, &target_dir).await;

            let _ = this.update_in(cx, |this, window, cx| {
                let _ = pane_weak.update(cx, |pane, cx| pane.set_smart_upload(None, cx));
                if cancel_flag.load(Ordering::SeqCst) {
                    window.push_notification(t!("terminal.drop_upload_cancelled").to_string(), cx);
                    return;
                }
                match result {
                    Ok(()) => {
                        let remote_paths: Vec<String> = names
                            .iter()
                            .map(|name| crate::docker::path::join(&target_dir, name))
                            .collect();
                        if let Some(text) = crate::sftp::path::shell_join(&remote_paths) {
                            let _ = pane_weak.update(cx, |pane, cx| pane.insert_text(&text, cx));
                        }
                        let msg = match names.as_slice() {
                            [single] => t!(
                                "terminal.drop_upload_done_single",
                                name => single,
                                dir => target_dir,
                            )
                            .to_string(),
                            many => t!(
                                "terminal.drop_upload_done_batch",
                                count => many.len(),
                                dir => target_dir,
                            )
                            .to_string(),
                        };
                        window.push_notification(msg, cx);
                        if this.cwd == target_dir {
                            this.load_files(cx);
                        }
                    }
                    Err(error) => {
                        window.push_notification(
                            t!("terminal.drop_upload_failed", error => format!("{error:#}"))
                                .to_string(),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    /// 丢掉旧窗格重新建立容器 Shell。
    fn reconnect_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.terminal_pane = None;
        self.ensure_terminal(window, cx);
        cx.notify();
    }

    /// 记下打开本标签页的宿主终端标签（挂进 Dock 时由宿主设置）。
    pub(crate) fn set_host_tab(&mut self, tab: WeakEntity<TerminalPanel>) {
        self.host_tab = Some(tab);
    }

    /// 宿主终端标签的弱句柄；右栏 / 助手据此认回那台主机。
    pub(crate) fn host_tab(&self) -> Option<WeakEntity<TerminalPanel>> {
        self.host_tab.clone()
    }

    /// 关掉自己这个标签页（帧末摘除，避免订阅回调里重入）。
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = PanelId::from(cx.entity_id());
        let Some(group) = self.group.clone() else {
            return;
        };
        window.defer(cx, move |_, cx| {
            _ = group.update(cx, |group, cx| group.close_panel(panel, cx));
        });
    }

    fn running(&self) -> bool {
        self.detail
            .as_ref()
            .map(|d| d.state.is_running())
            .unwrap_or(false)
    }

    fn stopped(&self) -> bool {
        self.detail
            .as_ref()
            .map(|d| d.state.is_stopped())
            .unwrap_or(false)
    }

    // ─── 数据流 ─────────────────────────────────────────────────────────────

    fn load_detail(&mut self, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let name = self.name.clone();
        cx.spawn(async move |this, cx| {
            let result = service.inspect(&name).await;
            this.update(cx, |this, cx| match result {
                Ok(detail) => {
                    if detail.state.is_stopped() {
                        this.stats = None;
                    }
                    this.detail = Some(detail);
                    this.error = None;
                    this.rebuild_detail_lists(cx);
                }
                Err(error) => {
                    this.error = Some(SharedString::from(format!("{error:#}")));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// 详情拉回来后一次性建好端口 / 挂载 / 环境变量的虚拟列表尺寸与筛选缓存。
    fn rebuild_detail_lists(&mut self, cx: &mut Context<Self>) {
        if let Some(detail) = self.detail.as_ref() {
            self.port_sizes = Rc::new(vec![size(px(0.), PORT_ROW_HEIGHT); detail.ports.len()]);
            self.mount_sizes = Rc::new(vec![size(px(0.), MOUNT_ROW_HEIGHT); detail.mounts.len()]);
        } else {
            self.port_sizes = Rc::new(Vec::new());
            self.mount_sizes = Rc::new(Vec::new());
        }
        self.rebuild_env_rows(cx);
    }

    /// 仅在详情更新或环境变量搜索词变更时重算筛选下标与虚拟列表行高，悬停零分配。
    fn rebuild_env_rows(&mut self, cx: &mut Context<Self>) {
        let query = self.env_search.read(cx).value().trim().to_lowercase();
        self.env_filtered = match self.detail.as_ref() {
            Some(detail) => detail
                .env
                .iter()
                .enumerate()
                .filter(|(_, (k, v))| {
                    query.is_empty()
                        || k.to_lowercase().contains(&query)
                        || v.to_lowercase().contains(&query)
                })
                .map(|(ix, _)| ix)
                .collect(),
            None => Vec::new(),
        };
        self.env_sizes = Rc::new(vec![size(px(0.), ENV_ROW_HEIGHT); self.env_filtered.len()]);
        cx.notify();
    }

    fn start_stats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let name = self.name.clone();
        self.stats_pump = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(mut rx) = service.stats(&name).await else {
                return;
            };
            while let Some(item) = rx.next().await {
                let Ok(stats) = item else { continue };
                if this
                    .update_in(cx, |this, _, cx| {
                        this.stats = Some(stats);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        }));
    }

    fn start_logs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.log_pump = None;
        self.logs.clear();
        self.log_err_count = 0;
        self.log_filtered.clear();
        self.log_sizes = Rc::new(Vec::new());
        let service = self.service.clone();
        let name = self.name.clone();
        let follow = self.follow;
        let timestamps = self.timestamps;
        self.log_pump = Some(cx.spawn_in(window, async move |this, cx| {
            let Ok(mut rx) = service.logs(&name, follow, LOG_TAIL, timestamps).await else {
                return;
            };
            while let Some(item) = rx.next().await {
                let Ok(line) = item else { continue };
                if this
                    .update_in(cx, |this, _, cx| {
                        this.push_log(line, cx);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        }));
    }

    fn push_log(&mut self, line: LogLine, cx: &App) {
        if line.stderr {
            self.log_err_count += 1;
        }
        self.logs.push(line);
        if self.logs.len() > MAX_LOG_LINES {
            let excess = self.logs.len() - MAX_LOG_LINES;
            for dropped in self.logs.drain(..excess) {
                if dropped.stderr {
                    self.log_err_count = self.log_err_count.saturating_sub(1);
                }
            }
            self.recompute_log_filter(cx);
        } else {
            // 增量快路径：只校验刚进来的这一行，流式日志 O(1) 追平。
            let ix = self.logs.len() - 1;
            let added = &self.logs[ix];
            let query = self.log_search.read(cx).value().trim().to_lowercase();
            let matches_err = !self.log_errors_only || added.stderr;
            let matches_query = query.is_empty() || added.text.to_lowercase().contains(&query);
            if matches_err && matches_query {
                self.log_filtered.push(ix);
                self.log_sizes =
                    Rc::new(vec![size(px(0.), LOG_ROW_HEIGHT); self.log_filtered.len()]);
            }
        }
    }

    fn recompute_log_filter(&mut self, cx: &App) {
        let query = self.log_search.read(cx).value().trim().to_lowercase();
        self.log_filtered = filter_log_indices(&self.logs, &query, self.log_errors_only);
        self.log_sizes = Rc::new(vec![size(px(0.), LOG_ROW_HEIGHT); self.log_filtered.len()]);
    }

    fn rebuild_log_rows(&mut self, cx: &mut Context<Self>) {
        self.recompute_log_filter(cx);
        cx.notify();
    }

    fn load_files(&mut self, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let name = self.name.clone();
        let cwd = self.cwd.clone();
        self.files_loading = true;
        self.files_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = service.list_files(&name, &cwd).await;
            this.update(cx, |this, cx| {
                this.files_loading = false;
                match result {
                    Ok(files) => {
                        this.file_sizes = Rc::new(vec![size(px(0.), FILE_ROW_HEIGHT); files.len()]);
                        this.files = files;
                    }
                    Err(error) => this.files_error = Some(SharedString::from(format!("{error:#}"))),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_tab(&mut self, tab: ContainerDetailTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        match tab {
            ContainerDetailTab::Logs => self.start_logs(window, cx),
            ContainerDetailTab::Files => {
                self.log_pump = None;
                self.load_files(cx);
            }
            ContainerDetailTab::Terminal => {
                self.log_pump = None;
                if !self.stopped() {
                    self.ensure_terminal(window, cx);
                }
            }
            ContainerDetailTab::Overview => self.log_pump = None,
        }
        cx.notify();
    }

    fn navigate(&mut self, dir: String, cx: &mut Context<Self>) {
        self.cwd = dir;
        self.file_scroll = VirtualListScrollHandle::new();
        self.load_files(cx);
    }

    // ─── 容器生命周期动作 ───────────────────────────────────────────────────

    fn reload_after_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_detail(cx);
        self.start_stats(window, cx);
        if self.tab == ContainerDetailTab::Files {
            self.load_files(cx);
        }
    }

    fn act_stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.entity().downgrade();
        let name = self.name.clone();
        let body = SharedString::from(t!("docker.confirm.stop.body", name => name));
        DockerConfirmDialog::open(
            SharedString::from(t!("docker.confirm.stop.title")),
            body,
            None,
            false,
            Rc::new(move |_force, window, cx| {
                panel
                    .update(cx, |this, cx| {
                        let service = this.service.clone();
                        let name = this.name.clone();
                        cx.spawn_in(window, async move |this, cx| {
                            let result = service.stop(&name, 10).await;
                            this.update_in(cx, |this, window, cx| {
                                this.notify_result(result, t!("docker.action.stop"), cx);
                                this.terminal_pane = None;
                                this.stats = None;
                                this.reload_after_action(window, cx);
                            })
                            .ok();
                        })
                        .detach();
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    fn act_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let name = self.name.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = service.restart(&name, 10).await;
            this.update_in(cx, |this, window, cx| {
                this.notify_result(result, t!("docker.action.restart"), cx);
                this.reload_after_action(window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn act_start(&mut self, attach_terminal: bool, window: &mut Window, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let name = self.name.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = service.start(&name).await;
            this.update_in(cx, |this, window, cx| {
                let ok = result.is_ok();
                this.notify_result(result, t!("docker.action.start"), cx);
                this.reload_after_action(window, cx);
                if ok && attach_terminal {
                    this.tab = ContainerDetailTab::Terminal;
                    this.reconnect_terminal(window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn act_delete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.entity().downgrade();
        let name = self.name.clone();
        let running = self.running();
        let body = SharedString::from(t!("docker.confirm.remove_container.body", name => name));
        let force_label =
            running.then(|| SharedString::from(t!("docker.confirm.remove_container.force")));
        DockerConfirmDialog::open(
            SharedString::from(t!("docker.confirm.remove_container.title")),
            body,
            force_label,
            true,
            Rc::new(move |force, window, cx| {
                panel
                    .update(cx, |this, cx| {
                        let service = this.service.clone();
                        let name = this.name.clone();
                        cx.spawn_in(window, async move |this, cx| {
                            let result = service.remove(&name, force, false).await;
                            this.update_in(cx, |this, window, cx| match result {
                                Ok(()) => {
                                    window.push_notification(
                                        SharedString::from(
                                            t!("docker.notify.deleted", name => name),
                                        ),
                                        cx,
                                    );
                                    this.close(window, cx);
                                }
                                Err(error) => {
                                    this.notify_result(Err(error), t!("docker.action.remove"), cx)
                                }
                            })
                            .ok();
                        })
                        .detach();
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    fn notify_result(
        &mut self,
        result: anyhow::Result<()>,
        action: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let action: SharedString = action.into();
        if let Err(error) = result {
            self.error = Some(SharedString::from(t!(
                "docker.notify.action_failed",
                action => action,
                error => format!("{error:#}"),
            )));
            cx.notify();
        }
    }

    // ─── 文件动作（含按钮上传与本地文件拖入上传） ───────────────────────────

    fn file_download(&mut self, entry: FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from(t!("docker.download.title"))),
        });
        let service = self.service.clone();
        let name = self.name.clone();
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(dir) = paths.into_iter().next() else {
                return;
            };
            let result = service.download(&name, &entry.path, dir).await;
            this.update_in(cx, |_, window, cx| match result {
                Ok(path) => window.push_notification(
                    SharedString::from(t!("docker.notify.downloaded", path => path.display())),
                    cx,
                ),
                Err(error) => window.push_notification(
                    SharedString::from(t!(
                        "docker.notify.action_failed",
                        action => t!("docker.files.download"),
                        error => format!("{error:#}")
                    )),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    fn file_upload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some(SharedString::from(t!("docker.upload.title"))),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.upload_paths(paths, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// 按钮选文件与外部文件拖入共用这条上传路径：打包成 tar 归档直传当前容器目录。
    fn upload_paths(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let service = self.service.clone();
        let name = self.name.clone();
        let cwd = self.cwd.clone();
        let count = paths.len();
        cx.spawn_in(window, async move |this, cx| {
            let result = service.upload(&name, paths, &cwd).await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(()) => {
                    window.push_notification(
                        SharedString::from(t!("docker.notify.uploaded", count => count)),
                        cx,
                    );
                    this.load_files(cx);
                }
                Err(error) => window.push_notification(
                    SharedString::from(t!(
                        "docker.notify.action_failed",
                        action => t!("docker.files.upload"),
                        error => format!("{error:#}")
                    )),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    fn file_mkdir(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.entity().downgrade();
        let cwd = self.cwd.clone();
        DockerInputDialog::open(
            SharedString::from(t!("docker.files.mkdir.title")),
            SharedString::from(t!("docker.files.mkdir.placeholder")),
            SharedString::default(),
            Rc::new(move |folder, _window, cx| {
                panel
                    .update(cx, |this, cx| {
                        let service = this.service.clone();
                        let name = this.name.clone();
                        let target = crate::docker::path::join(&cwd, &folder);
                        cx.spawn(async move |this, cx| {
                            let result = service.mkdir(&name, &target).await;
                            this.update(cx, |this, cx| {
                                this.notify_result(result, t!("docker.files.mkdir"), cx);
                                this.load_files(cx);
                            })
                            .ok();
                        })
                        .detach();
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    fn file_rename(&mut self, entry: FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.entity().downgrade();
        let parent = crate::docker::path::parent(&entry.path);
        DockerInputDialog::open(
            SharedString::from(t!("docker.files.rename.title")),
            SharedString::from(t!("docker.files.rename.placeholder")),
            entry.name.clone(),
            Rc::new(move |new_name, _window, cx| {
                panel
                    .update(cx, |this, cx| {
                        let service = this.service.clone();
                        let name = this.name.clone();
                        let from = entry.path.to_string();
                        let to = crate::docker::path::join(&parent, &new_name);
                        cx.spawn(async move |this, cx| {
                            let result = service.rename(&name, &from, &to).await;
                            this.update(cx, |this, cx| {
                                this.notify_result(result, t!("docker.files.rename"), cx);
                                this.load_files(cx);
                            })
                            .ok();
                        })
                        .detach();
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    fn file_delete(&mut self, entry: FileEntry, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.entity().downgrade();
        let body = SharedString::from(t!("docker.files.confirm_delete.body", name => entry.name));
        let target = entry.path.to_string();
        DockerConfirmDialog::open(
            SharedString::from(t!("docker.files.confirm_delete.title")),
            body,
            None,
            true,
            Rc::new(move |_force, _window, cx| {
                panel
                    .update(cx, |this, cx| {
                        let service = this.service.clone();
                        let name = this.name.clone();
                        let target = target.clone();
                        cx.spawn(async move |this, cx| {
                            let result = service.delete(&name, &target).await;
                            this.update(cx, |this, cx| {
                                this.notify_result(result, t!("docker.files.delete"), cx);
                                this.load_files(cx);
                            })
                            .ok();
                        })
                        .detach();
                    })
                    .ok();
            }),
            window,
            cx,
        );
    }

    fn copy_logs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self
            .log_filtered
            .iter()
            .filter_map(|&ix| self.logs.get(ix))
            .map(|l| l.text.as_ref())
            .collect::<Vec<_>>()
            .join("");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        window.push_notification(SharedString::from(t!("docker.notify.copied")), cx);
    }

    // ─── 渲染：页头与一体式 Tab 栏 ──────────────────────────────────────────

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let detail = self.detail.clone();
        let state = detail.as_ref().map(|d| d.state);
        let running = state.map(|s| s.is_running()).unwrap_or(false);
        let stopped = state.map(|s| s.is_stopped()).unwrap_or(false);
        let exit_code = detail.as_ref().and_then(|d| d.exit_code);
        let dot = state
            .map(|s| state_dot(s, exit_code, cx))
            .unwrap_or_else(|| palette::idle(cx));
        let avatar_color = match state {
            Some(ContainerState::Running | ContainerState::Restarting) => palette::teal(),
            Some(ContainerState::Paused) => palette::amber(),
            Some(ContainerState::Exited) if exit_code.unwrap_or(0) != 0 => palette::amber(),
            Some(ContainerState::Dead) => cx.theme().danger,
            _ => palette::idle(cx),
        };
        let badge = badge_text(detail.as_ref());
        let image = detail.as_ref().map(|d| d.image.clone());
        let short_id = detail.as_ref().map(|d| d.id.clone());
        let full_id = detail.as_ref().map(|d| d.full_id.clone());

        h_flex()
            .flex_shrink_0()
            .w_full()
            .px(px(28.))
            .pt(px(18.))
            .pb(px(14.))
            .items_center()
            .justify_between()
            .gap(px(16.))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(13.))
                    // 40×40 状态徽标块
                    .child(
                        div()
                            .relative()
                            .size(px(40.))
                            .flex_shrink_0()
                            .rounded(px(10.))
                            .bg(card_bg(cx))
                            .border_1()
                            .border_color(cx.theme().border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(AppIcon::Docker)
                                    .with_size(px(20.))
                                    .text_color(avatar_color),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .right(px(-3.))
                                    .bottom(px(-3.))
                                    .size(px(11.))
                                    .rounded_full()
                                    .border_2()
                                    .border_color(cx.theme().background)
                                    .bg(dot),
                            ),
                    )
                    // 标题 + 元信息行
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(3.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_size(px(17.))
                                            .font_semibold()
                                            .text_color(cx.theme().foreground)
                                            .child(self.name.clone()),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .h(px(22.))
                                            .px(px(9.))
                                            .items_center()
                                            .gap(px(5.))
                                            .rounded_full()
                                            .bg(dot.opacity(0.13))
                                            .text_size(px(11.5))
                                            .font_medium()
                                            .text_color(dot)
                                            .child(div().size(px(6.)).rounded_full().bg(dot))
                                            .child(badge),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .min_w_0()
                                    .text_size(px(12.))
                                    .text_color(palette::idle(cx))
                                    .child(div().flex_shrink_0().child(self.host.name.clone()))
                                    .when_some(image, |this, img| {
                                        this.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(
                                                    cx.theme().muted_foreground.opacity(0.45),
                                                )
                                                .child("·"),
                                        )
                                        .child(
                                            div().min_w_0().max_w(px(280.)).truncate().child(img),
                                        )
                                    })
                                    .when_some(short_id.zip(full_id), |this, (sid, fid)| {
                                        let hover_bg = card_hover_bg(cx);
                                        let fg = cx.theme().foreground;
                                        this.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(
                                                    cx.theme().muted_foreground.opacity(0.45),
                                                )
                                                .child("·"),
                                        )
                                        .child(
                                            h_flex()
                                                .id("docker-header-copy-id")
                                                .flex_shrink_0()
                                                .items_center()
                                                .gap(px(4.))
                                                .px(px(6.))
                                                .py(px(2.))
                                                .rounded(px(5.))
                                                .bg(palette::surface(cx))
                                                .hover(move |s| s.bg(hover_bg).text_color(fg))
                                                .cursor_pointer()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_size(px(11.5))
                                                .child(sid)
                                                .child(Icon::new(IconName::Copy).with_size(px(11.)))
                                                .on_click(cx.listener(move |_, _, window, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(fid.to_string()),
                                                    );
                                                    window.push_notification(
                                                        SharedString::from(t!(
                                                            "docker.notify.copied"
                                                        )),
                                                        cx,
                                                    );
                                                })),
                                        )
                                    }),
                            ),
                    ),
            )
            // 主次分明的顶部操作组（30px 舒展高度，重启/停止柔和卡片描边，删除常态静默悬停柔红）
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .when(running, |this| {
                        this.child(
                            header_action_button(
                                "docker-detail-restart",
                                Icon::new(AppIcon::RefreshCw),
                                t!("docker.action.restart"),
                                ActionStyle::Outline,
                                cx,
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.act_restart(window, cx)),
                            ),
                        )
                        .child(
                            header_action_button(
                                "docker-detail-stop",
                                Icon::new(AppIcon::Square),
                                t!("docker.action.stop"),
                                ActionStyle::Outline,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, window, cx| this.act_stop(window, cx))),
                        )
                    })
                    .when(stopped, |this| {
                        this.child(
                            header_action_button(
                                "docker-detail-start",
                                Icon::new(IconName::Play),
                                t!("docker.action.start"),
                                ActionStyle::Primary,
                                cx,
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.act_start(false, window, cx)
                                }),
                            ),
                        )
                    })
                    .child(
                        header_action_button(
                            "docker-detail-delete",
                            Icon::new(AppIcon::Trash),
                            t!("docker.action.remove"),
                            ActionStyle::SubtleDanger,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| this.act_delete(window, cx))),
                    ),
            )
            .into_any_element()
    }

    /// 一体式下划线 Tab 栏：左侧四段导航，非概览页右侧静默展示精简实时资源摘要。
    fn render_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let show_mini_stats = self.tab != ContainerDetailTab::Overview && self.stats.is_some();
        let mini_stats = self.stats;

        h_flex()
            .flex_shrink_0()
            .h(px(38.))
            .px(px(28.))
            .items_stretch()
            .justify_between()
            .gap(px(16.))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .items_stretch()
                    .gap(px(4.))
                    .child(self.tab_button(
                        "docker-detail-tab-overview",
                        Icon::new(IconName::LayoutDashboard),
                        t!("docker.detail.overview"),
                        ContainerDetailTab::Overview,
                        cx,
                    ))
                    .child(self.tab_button(
                        "docker-detail-tab-logs",
                        Icon::new(IconName::FileText),
                        t!("docker.detail.logs"),
                        ContainerDetailTab::Logs,
                        cx,
                    ))
                    .child(self.tab_button(
                        "docker-detail-tab-files",
                        Icon::new(IconName::Folder),
                        t!("docker.detail.files"),
                        ContainerDetailTab::Files,
                        cx,
                    ))
                    .child(self.tab_button(
                        "docker-detail-tab-terminal",
                        Icon::new(AppIcon::Terminal),
                        t!("docker.detail.terminal"),
                        ContainerDetailTab::Terminal,
                        cx,
                    )),
            )
            .when(show_mini_stats, |this| {
                let s = mini_stats.unwrap_or_default();
                let hover = palette::surface(cx);
                this.child(
                    h_flex()
                        .id("docker-detail-mini-stats")
                        .self_center()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(14.))
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(6.))
                        .hover(move |style| style.bg(hover))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(palette::idle(cx))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.set_tab(ContainerDetailTab::Overview, window, cx)
                        }))
                        .child(mini_stat_pair(
                            t!("docker.stats.cpu"),
                            format!("{:.1}%", s.cpu_percent),
                            cx,
                        ))
                        .child(mini_stat_pair(
                            t!("docker.stats.mem"),
                            human_size(s.mem_used),
                            cx,
                        ))
                        .child(mini_stat_pair(
                            t!("docker.stats.pids"),
                            s.pids.to_string(),
                            cx,
                        )),
                )
            })
            .into_any_element()
    }

    fn tab_button(
        &self,
        id: &'static str,
        icon: Icon,
        label: impl Into<SharedString>,
        tab: ContainerDetailTab,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let on = self.tab == tab;
        let fg = cx.theme().foreground;
        h_flex()
            .id(id)
            .relative()
            .h_full()
            .px(px(12.))
            .items_center()
            .gap(px(6.))
            .text_size(px(13.))
            .font_medium()
            .text_color(if on { fg } else { palette::idle(cx) })
            .hover(move |style| style.text_color(fg))
            .cursor_pointer()
            .child(icon.with_size(px(14.)))
            .child(label.into())
            .when(on, |this| {
                this.child(
                    div()
                        .absolute()
                        .left(px(6.))
                        .right(px(6.))
                        .bottom_0()
                        .h(px(2.))
                        .rounded_t(px(2.))
                        .bg(palette::blue()),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| this.set_tab(tab, window, cx)))
    }

    // ─── Tab 1: 概览（宽屏居中双栏卡片流） ───────────────────────────────────

    fn render_overview(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(detail) = self.detail.clone() else {
            return div()
                .p_6()
                .text_sm()
                .text_color(palette::idle(cx))
                .child("…")
                .into_any_element();
        };

        let top_strip = self.render_metrics_or_stopped(&detail, cx);
        let basic_card = self.render_basic_card(&detail, cx);
        let ports_card = self.render_ports_card(&detail, cx);
        let mounts_card = self.render_mounts_card(&detail, cx);
        let env_card = self.render_env_card(&detail, cx);

        // 外层使用块级 div + 自带滚动条，避免内容尺寸的嵌套 v_flex 导致整页重复排版。
        div()
            .id("docker-overview-scroll")
            .size_full()
            .overflow_y_scrollbar()
            .child(
                div()
                    .w_full()
                    .max_w(OVERVIEW_MAX_WIDTH + px(56.))
                    .mx_auto()
                    .px(px(28.))
                    .pt(px(20.))
                    .pb(px(36.))
                    .child(div().mb(px(16.)).child(top_strip))
                    .child(
                        h_flex()
                            .w_full()
                            .mb(px(16.))
                            .items_start()
                            .gap(px(14.))
                            .child(div().flex_1().min_w_0().child(basic_card))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().mb(px(14.)).child(ports_card))
                                    .child(mounts_card),
                            ),
                    )
                    .child(env_card),
            )
            .into_any_element()
    }

    fn render_metrics_or_stopped(
        &self,
        detail: &ContainerDetail,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if detail.state.is_stopped() {
            let nonzero = detail.exit_code.unwrap_or(0) != 0;
            let code = detail.exit_code.unwrap_or(0);
            let title = if nonzero {
                SharedString::from(t!("docker.detail.stopped.exited_nonzero", code => code))
            } else {
                SharedString::from(t!("docker.detail.stopped.title"))
            };
            return h_flex()
                .w_full()
                .px(px(18.))
                .py(px(14.))
                .rounded(px(9.))
                .bg(card_bg(cx))
                .border_1()
                .border_color(cx.theme().border)
                .items_center()
                .justify_between()
                .gap(px(16.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .size(px(34.))
                                .flex_shrink_0()
                                .rounded(px(8.))
                                .bg(if nonzero {
                                    palette::amber().opacity(0.14)
                                } else {
                                    palette::surface(cx)
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::new(if nonzero {
                                        IconName::TriangleAlert
                                    } else {
                                        IconName::Square
                                    })
                                    .with_size(px(16.))
                                    .text_color(if nonzero {
                                        palette::amber()
                                    } else {
                                        palette::idle(cx)
                                    }),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_semibold()
                                        .text_color(cx.theme().foreground)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(palette::idle(cx))
                                        .child(SharedString::from(t!(
                                            "docker.detail.stopped.desc"
                                        ))),
                                ),
                        ),
                )
                .child(
                    toolbar_action_button(
                        "docker-overview-start",
                        Icon::new(IconName::Play),
                        t!("docker.detail.start_container"),
                        true,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.act_start(false, window, cx))),
                )
                .into_any_element();
        }

        let stats = self.stats;
        let cpu = stats.map(|s| s.cpu_percent).unwrap_or(0.0);
        let cpu_display = stats
            .map(|s| format!("{:.1}%", s.cpu_percent))
            .unwrap_or_else(|| "—".to_owned());
        let mem_pct = stats
            .map(|s| memory_percent(s.mem_used, s.mem_limit))
            .unwrap_or(0.0);
        let mem_used = stats
            .map(|s| human_size(s.mem_used))
            .unwrap_or_else(|| "—".to_owned());
        let mem_limit = stats
            .map(|s| human_size(s.mem_limit))
            .unwrap_or_else(|| "—".to_owned());
        let net_tx = stats
            .map(|s| human_size(s.net_tx))
            .unwrap_or_else(|| "—".to_owned());
        let net_rx = stats
            .map(|s| human_size(s.net_rx))
            .unwrap_or_else(|| "—".to_owned());
        let pids = stats
            .map(|s| s.pids.to_string())
            .unwrap_or_else(|| "—".to_owned());
        let uptime = human_uptime(detail.started_at);

        h_flex()
            .w_full()
            .gap(px(12.))
            // 1. CPU
            .child(
                metric_card_shell(cx)
                    .child(metric_head(
                        t!("docker.stats.cpu"),
                        t!("docker.stats.realtime"),
                        cx,
                    ))
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(18.))
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(cpu_display),
                    )
                    .child(
                        Progress::new("docker-stat-cpu-bar")
                            .value((cpu as f32).clamp(0., 100.))
                            .color(palette::teal())
                            .h(px(4.)),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette::idle(cx))
                            .child(SharedString::from(
                                if detail.state == ContainerState::Paused {
                                    t!("docker.stats.paused_hint")
                                } else {
                                    t!("docker.stats.steady")
                                },
                            )),
                    ),
            )
            // 2. 内存
            .child(
                metric_card_shell(cx)
                    .child(metric_head(
                        t!("docker.stats.mem"),
                        if stats.is_some() {
                            format!("{mem_pct:.1}%")
                        } else {
                            "—".to_owned()
                        },
                        cx,
                    ))
                    .child(
                        h_flex()
                            .items_baseline()
                            .gap(px(5.))
                            .min_w_0()
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(18.))
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(mem_used),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(11.5))
                                    .text_color(palette::idle(cx))
                                    .child(format!("/ {mem_limit}")),
                            ),
                    )
                    .child(
                        Progress::new("docker-stat-mem-bar")
                            .value(mem_pct)
                            .color(if mem_pct > 75.0 {
                                palette::amber()
                            } else {
                                palette::blue()
                            })
                            .h(px(4.)),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette::idle(cx))
                            .child(SharedString::from(t!(
                                "docker.stats.limit",
                                limit => mem_limit
                            ))),
                    ),
            )
            // 3. 网络 I/O
            .child(
                metric_card_shell(cx)
                    .child(metric_head(
                        t!("docker.stats.net"),
                        t!("docker.stats.cumulative"),
                        cx,
                    ))
                    .child(
                        v_flex()
                            .gap(px(4.))
                            .mt(px(2.))
                            .child(net_io_row(
                                format!("{} ↑", t!("docker.stats.tx")),
                                net_tx,
                                cx,
                            ))
                            .child(net_io_row(
                                format!("{} ↓", t!("docker.stats.rx")),
                                net_rx,
                                cx,
                            )),
                    ),
            )
            // 4. 进程与时长
            .child(
                metric_card_shell(cx)
                    .child(metric_head(t!("docker.stats.pids_title"), "PIDs", cx))
                    .child(
                        h_flex()
                            .items_baseline()
                            .gap(px(5.))
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(18.))
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(pids),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette::idle(cx))
                                    .child(SharedString::from(t!("docker.stats.pids_unit"))),
                            ),
                    )
                    .child(
                        div()
                            .mt(px(6.))
                            .text_size(px(11.))
                            .text_color(palette::idle(cx))
                            .child(SharedString::from(t!(
                                "docker.stats.running_for",
                                uptime => uptime
                            ))),
                    ),
            )
            .into_any_element()
    }

    fn render_basic_card(&self, detail: &ContainerDetail, cx: &mut Context<Self>) -> AnyElement {
        card_shell(cx)
            .child(card_header(t!("docker.detail.basic"), None, cx))
            .child(
                div()
                    .px(px(16.))
                    .pt(px(6.))
                    .pb(px(10.))
                    .child(kv_row_with_copy(
                        t!("docker.detail.name"),
                        detail.name.clone(),
                        Some(copy_value_button(
                            "docker-detail-copy-name",
                            detail.name.clone(),
                            SharedString::from(t!("docker.detail.copy_name")),
                            cx,
                        )),
                        false,
                        cx,
                    ))
                    .child(kv_row_with_copy(
                        t!("docker.detail.id"),
                        detail.id.clone(),
                        // 显示短 ID，复制完整 64 位 ID。
                        Some(copy_value_button(
                            "docker-detail-copy-id",
                            detail.full_id.clone(),
                            SharedString::from(t!("docker.detail.copy_id")),
                            cx,
                        )),
                        false,
                        cx,
                    ))
                    .child(kv_row_with_copy(
                        t!("docker.detail.image"),
                        detail.image.clone(),
                        Some(copy_value_button(
                            "docker-detail-copy-image",
                            detail.image.clone(),
                            SharedString::from(t!("docker.detail.copy_image")),
                            cx,
                        )),
                        false,
                        cx,
                    ))
                    .child(
                        h_flex()
                            .min_h(px(34.))
                            .py(px(5.))
                            .gap(px(12.))
                            .items_center()
                            .border_b_1()
                            .border_color(detail_hairline(cx))
                            .child(
                                div()
                                    .w(px(80.))
                                    .flex_shrink_0()
                                    .text_size(px(12.))
                                    .text_color(palette::idle(cx))
                                    .child(SharedString::from(t!("docker.detail.command"))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .bg(recessed_bg(cx))
                                    .border_1()
                                    .border_color(detail_hairline(cx))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(11.5))
                                    .text_color(cx.theme().foreground)
                                    .child(detail.command.clone()),
                            ),
                    )
                    .child(kv_row_with_copy(
                        t!("docker.detail.working_dir"),
                        if detail.working_dir.is_empty() {
                            SharedString::from("/")
                        } else {
                            detail.working_dir.clone()
                        },
                        None,
                        false,
                        cx,
                    ))
                    .child(
                        h_flex()
                            .min_h(px(34.))
                            .py(px(5.))
                            .gap(px(12.))
                            .items_center()
                            .border_b_1()
                            .border_color(detail_hairline(cx))
                            .child(
                                div()
                                    .w(px(80.))
                                    .flex_shrink_0()
                                    .text_size(px(12.))
                                    .text_color(palette::idle(cx))
                                    .child(SharedString::from(t!("docker.detail.restart_policy"))),
                            )
                            .child(
                                div()
                                    .px(px(7.))
                                    .py(px(2.))
                                    .rounded(px(5.))
                                    .bg(palette::surface(cx))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(11.))
                                    .text_color(cx.theme().foreground)
                                    .child(if detail.restart_policy.is_empty() {
                                        SharedString::from("no")
                                    } else {
                                        detail.restart_policy.clone()
                                    }),
                            ),
                    )
                    .child(kv_row_with_copy(
                        t!("docker.detail.created"),
                        SharedString::from(short_time(detail.created)),
                        None,
                        true,
                        cx,
                    )),
            )
            .into_any_element()
    }

    fn render_ports_card(&self, detail: &ContainerDetail, cx: &mut Context<Self>) -> AnyElement {
        let count = detail.ports.len();
        let body: AnyElement = if count == 0 {
            div()
                .px(px(16.))
                .py(px(14.))
                .text_size(px(12.))
                .text_color(palette::idle(cx))
                .child(SharedString::from(t!("docker.detail.ports.empty")))
                .into_any_element()
        } else {
            let list_h = capped_list_height(count, PORT_ROW_HEIGHT, PORT_LIST_MAX_HEIGHT);
            let sizes = self.port_sizes.clone();
            div()
                .id("docker-ports-vlist-shell")
                .relative()
                .w_full()
                .h(list_h + px(12.))
                .child(
                    v_virtual_list(
                        cx.entity(),
                        "docker-port-rows",
                        sizes,
                        |this, visible, _, cx| {
                            visible.map(|ix| this.render_port_row(ix, cx)).collect()
                        },
                    )
                    .size_full()
                    .py(px(6.))
                    .track_scroll(&self.port_scroll),
                )
                .vertical_scrollbar(&self.port_scroll)
                .into_any_element()
        };

        card_shell(cx)
            .child(card_header(t!("docker.detail.ports"), Some(count), cx))
            .child(body)
            .into_any_element()
    }

    fn render_port_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(detail) = self.detail.as_ref() else {
            return div().h(PORT_ROW_HEIGHT).into_any_element();
        };
        let Some(p) = detail.ports.get(ix) else {
            return div().h(PORT_ROW_HEIGHT).into_any_element();
        };
        let is_last = ix + 1 == detail.ports.len();
        let published = p.host_port != 0;
        let host_addr = SharedString::from(format!("{}:{}", p.host_ip, p.host_port));
        let hover = card_hover_bg(cx);

        h_flex()
            .id(SharedString::from(format!("docker-port-row-{ix}")))
            .h(PORT_ROW_HEIGHT)
            .w_full()
            .px(px(16.))
            .items_center()
            .gap(px(8.))
            .hover(move |s| s.bg(hover))
            .when(!is_last, |this| {
                this.border_b_1().border_color(detail_hairline(cx))
            })
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(px(12.))
            .when(published, |this| {
                this.child(
                    div()
                        .text_color(cx.theme().foreground)
                        .child(host_addr.clone()),
                )
                .child(div().text_color(palette::idle(cx)).child("→"))
                .child(
                    div()
                        .text_color(cx.theme().foreground.opacity(0.82))
                        .child(p.container_port.to_string()),
                )
                .child(
                    div()
                        .px(px(5.))
                        .py(px(1.5))
                        .rounded(px(4.))
                        .bg(palette::surface(cx))
                        .text_size(px(10.5))
                        .text_color(palette::idle(cx))
                        .child(p.protocol.clone()),
                )
                .child(div().flex_1())
                .child(lightweight_copy_icon(
                    SharedString::from(format!("docker-port-copy-{ix}")),
                    host_addr,
                    cx,
                ))
            })
            .when(!published, |this| {
                this.child(div().text_color(palette::idle(cx)).child(format!(
                    "{}/{} · {}",
                    p.container_port,
                    p.protocol,
                    t!("docker.detail.ports.unpublished")
                )))
            })
            .into_any_element()
    }

    fn render_mounts_card(&self, detail: &ContainerDetail, cx: &mut Context<Self>) -> AnyElement {
        let count = detail.mounts.len();
        let body: AnyElement = if count == 0 {
            div()
                .px(px(16.))
                .py(px(14.))
                .text_size(px(12.))
                .text_color(palette::idle(cx))
                .child(SharedString::from(t!("docker.detail.mounts.empty")))
                .into_any_element()
        } else {
            let list_h = capped_list_height(count, MOUNT_ROW_HEIGHT, MOUNT_LIST_MAX_HEIGHT);
            let sizes = self.mount_sizes.clone();
            div()
                .id("docker-mounts-vlist-shell")
                .relative()
                .w_full()
                .h(list_h + px(12.))
                .child(
                    v_virtual_list(
                        cx.entity(),
                        "docker-mount-rows",
                        sizes,
                        |this, visible, _, cx| {
                            visible.map(|ix| this.render_mount_row(ix, cx)).collect()
                        },
                    )
                    .size_full()
                    .py(px(6.))
                    .track_scroll(&self.mount_scroll),
                )
                .vertical_scrollbar(&self.mount_scroll)
                .into_any_element()
        };

        card_shell(cx)
            .child(card_header(t!("docker.detail.mounts"), Some(count), cx))
            .child(body)
            .into_any_element()
    }

    fn render_mount_row(&self, ix: usize, cx: &App) -> AnyElement {
        let Some(detail) = self.detail.as_ref() else {
            return div().h(MOUNT_ROW_HEIGHT).into_any_element();
        };
        let Some(m) = detail.mounts.get(ix) else {
            return div().h(MOUNT_ROW_HEIGHT).into_any_element();
        };
        let is_last = ix + 1 == detail.mounts.len();
        let ro = m.read_only;

        h_flex()
            .h(MOUNT_ROW_HEIGHT)
            .w_full()
            .px(px(16.))
            .items_center()
            .justify_between()
            .gap(px(10.))
            .when(!is_last, |this| {
                this.border_b_1().border_color(detail_hairline(cx))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(12.))
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .child(m.destination.clone()),
                    )
                    .child(
                        div()
                            .mt(px(2.))
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(11.))
                            .text_color(palette::idle(cx))
                            .child(format!("← {}", m.source)),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(7.))
                    .py(px(2.5))
                    .rounded(px(5.))
                    .bg(if ro {
                        palette::surface(cx)
                    } else {
                        palette::teal().opacity(0.13)
                    })
                    .text_size(px(11.))
                    .text_color(if ro {
                        palette::idle(cx)
                    } else {
                        palette::teal()
                    })
                    .child(SharedString::from(if ro {
                        t!("docker.detail.readonly")
                    } else {
                        t!("docker.detail.readwrite")
                    })),
            )
            .into_any_element()
    }

    fn render_env_card(&self, detail: &ContainerDetail, cx: &mut Context<Self>) -> AnyElement {
        let total = detail.env.len();
        let shown = self.env_filtered.len();
        let show_secrets = self.show_secrets;

        let head = h_flex()
            .px(px(16.))
            .py(px(10.))
            .border_b_1()
            .border_color(detail_hairline(cx))
            .items_center()
            .justify_between()
            .gap(px(10.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(7.))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(SharedString::from(t!("docker.detail.env"))),
                    )
                    .child(
                        div()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded_full()
                            .bg(palette::surface(cx))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(11.))
                            .text_color(palette::idle(cx))
                            .child(total.to_string()),
                    ),
            )
            .when(total > 0, |this| {
                this.child(
                    h_flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div().w(px(196.)).child(
                                Input::new(&self.env_search)
                                    .xsmall()
                                    .cleanable(true)
                                    .prefix(
                                        Icon::new(IconName::Search)
                                            .with_size(px(12.))
                                            .text_color(palette::idle(cx)),
                                    )
                                    .w_full()
                                    .bg(recessed_bg(cx)),
                            ),
                        )
                        .child(
                            toolbar_action_button(
                                "docker-env-toggle-secrets",
                                Icon::new(if show_secrets {
                                    IconName::EyeOff
                                } else {
                                    IconName::Eye
                                }),
                                if show_secrets {
                                    t!("docker.detail.env.hide_secrets")
                                } else {
                                    t!("docker.detail.env.show_secrets")
                                },
                                false,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_secrets = !this.show_secrets;
                                cx.notify();
                            })),
                        ),
                )
            });

        let body: AnyElement = if total == 0 {
            div()
                .px(px(16.))
                .py(px(14.))
                .text_size(px(12.))
                .text_color(palette::idle(cx))
                .child(SharedString::from(t!("docker.detail.env.empty")))
                .into_any_element()
        } else if shown == 0 {
            div()
                .px(px(16.))
                .py(px(16.))
                .text_size(px(12.))
                .text_color(palette::idle(cx))
                .child(SharedString::from(t!("docker.detail.env.empty_filter")))
                .into_any_element()
        } else {
            let list_h = capped_list_height(shown, ENV_ROW_HEIGHT, ENV_LIST_MAX_HEIGHT);
            let sizes = self.env_sizes.clone();
            // 虚拟列表本身是独立排版根：每帧只画可视区 ~10 行，悬停零整页重排。
            div()
                .id("docker-env-vlist-shell")
                .relative()
                .w_full()
                .h(list_h)
                .child(
                    v_virtual_list(
                        cx.entity(),
                        "docker-env-rows",
                        sizes,
                        |this, visible, _, cx| {
                            visible.map(|ix| this.render_env_row(ix, cx)).collect()
                        },
                    )
                    .size_full()
                    .track_scroll(&self.env_scroll),
                )
                .vertical_scrollbar(&self.env_scroll)
                .into_any_element()
        };

        card_shell(cx).child(head).child(body).into_any_element()
    }

    /// 单行环境变量：定高 32px，轻量复制图标按钮，杜绝每行构造重型 Button/Tooltip 导致悬停卡顿。
    fn render_env_row(&self, visible_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(&env_ix) = self.env_filtered.get(visible_ix) else {
            return div().h(ENV_ROW_HEIGHT).into_any_element();
        };
        let Some((k, v)) = self.detail.as_ref().and_then(|d| d.env.get(env_ix)) else {
            return div().h(ENV_ROW_HEIGHT).into_any_element();
        };
        let is_last = visible_ix + 1 == self.env_filtered.len();
        let masked = !self.show_secrets && is_sensitive_env_key(k.as_ref());
        let hover = card_hover_bg(cx);
        let full_pair = SharedString::from(format!("{k}={v}"));

        h_flex()
            .id(SharedString::from(format!("docker-env-row-{env_ix}")))
            .h(ENV_ROW_HEIGHT)
            .w_full()
            .px(px(16.))
            .items_center()
            .gap(px(12.))
            .hover(move |s| s.bg(hover))
            .when(!is_last, |this| {
                this.border_b_1().border_color(detail_hairline(cx))
            })
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(px(12.))
            .child(
                div()
                    .w(px(210.))
                    .flex_shrink_0()
                    .truncate()
                    .text_color(palette::sky())
                    .child(k.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(if masked {
                        palette::idle(cx)
                    } else {
                        cx.theme().foreground.opacity(0.88)
                    })
                    .child(if masked {
                        SharedString::from("••••••••••••••")
                    } else {
                        v.clone()
                    }),
            )
            .child(lightweight_copy_icon(
                SharedString::from(format!("docker-env-copy-{env_ix}")),
                full_pair,
                cx,
            ))
            .into_any_element()
    }

    // ─── Tab 2: 日志（实时工作台：搜索 / 跟踪 / 时间戳 / 仅看错误） ─────────

    fn render_logs(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let err_count = self.log_err_count;
        let total = self.logs.len();
        let shown = self.log_filtered.len();

        let follow_on = self.follow;
        let ts_on = self.timestamps;
        let err_on = self.log_errors_only;

        let toolbar = h_flex()
            .flex_shrink_0()
            .h(px(46.))
            .px(px(28.))
            .items_center()
            .gap(px(8.))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div().w(px(230.)).child(
                    Input::new(&self.log_search)
                        .xsmall()
                        .cleanable(true)
                        .prefix(
                            Icon::new(IconName::Search)
                                .with_size(px(12.))
                                .text_color(palette::idle(cx)),
                        )
                        .w_full()
                        .bg(recessed_bg(cx)),
                ),
            )
            // 实时跟踪胶囊
            .child(
                h_flex()
                    .id("docker-logs-follow")
                    .h(px(27.))
                    .px(px(10.))
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if follow_on {
                        palette::green().opacity(0.45)
                    } else {
                        cx.theme().border
                    })
                    .bg(if follow_on {
                        palette::green().opacity(0.12)
                    } else {
                        card_bg(cx)
                    })
                    .text_size(px(12.))
                    .font_medium()
                    .text_color(if follow_on {
                        palette::green()
                    } else {
                        palette::idle(cx)
                    })
                    .cursor_pointer()
                    .child(div().size(px(6.)).rounded_full().bg(if follow_on {
                        palette::green()
                    } else {
                        palette::idle(cx)
                    }))
                    .child(SharedString::from(t!("docker.logs.follow")))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.follow = !this.follow;
                        this.start_logs(window, cx);
                    })),
            )
            // 时间戳开关
            .child(
                h_flex()
                    .id("docker-logs-timestamps")
                    .h(px(27.))
                    .px(px(10.))
                    .items_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if ts_on {
                        palette::blue()
                    } else {
                        cx.theme().border
                    })
                    .bg(if ts_on {
                        palette::blue().opacity(0.14)
                    } else {
                        card_bg(cx)
                    })
                    .text_size(px(12.))
                    .font_medium()
                    .text_color(if ts_on {
                        cx.theme().foreground
                    } else {
                        palette::idle(cx)
                    })
                    .cursor_pointer()
                    .child(SharedString::from(t!("docker.logs.timestamps")))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.timestamps = !this.timestamps;
                        this.start_logs(window, cx);
                    })),
            )
            // 仅看错误开关
            .child(
                h_flex()
                    .id("docker-logs-errors-only")
                    .h(px(27.))
                    .px(px(10.))
                    .items_center()
                    .gap(px(6.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if err_on {
                        palette::amber().opacity(0.5)
                    } else {
                        cx.theme().border
                    })
                    .bg(if err_on {
                        palette::amber().opacity(0.13)
                    } else {
                        card_bg(cx)
                    })
                    .text_size(px(12.))
                    .font_medium()
                    .text_color(if err_on {
                        palette::amber()
                    } else {
                        palette::idle(cx)
                    })
                    .cursor_pointer()
                    .child(SharedString::from(t!("docker.logs.errors_only")))
                    .when(err_count > 0, |this| {
                        this.child(
                            div()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded_full()
                                .bg(palette::amber().opacity(0.18))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(px(10.5))
                                .text_color(palette::amber())
                                .child(err_count.to_string()),
                        )
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.log_errors_only = !this.log_errors_only;
                        this.rebuild_log_rows(cx);
                    })),
            )
            .child(div().flex_1())
            .child(
                toolbar_action_button(
                    "docker-logs-copy",
                    Icon::new(IconName::Copy),
                    t!("docker.logs.copy"),
                    false,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.copy_logs(window, cx))),
            )
            .child(
                toolbar_action_button(
                    "docker-logs-clear",
                    Icon::new(IconName::Close),
                    t!("docker.logs.clear"),
                    false,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.logs.clear();
                    this.log_err_count = 0;
                    this.log_filtered.clear();
                    this.log_sizes = Rc::new(Vec::new());
                    cx.notify();
                })),
            );

        // 贴底才自动跟到底，往上翻看旧日志时不强拽回底部。
        let at_bottom = log_at_bottom(self.log_scroll.offset().y, self.log_scroll.max_offset().y);
        if self.follow && at_bottom {
            self.log_scroll.scroll_to_bottom();
        }

        let sizes = self.log_sizes.clone();
        let empty_filtered = total > 0 && shown == 0;

        v_flex()
            .size_full()
            .child(toolbar)
            .child(
                div()
                    .id("docker-logs-body")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(recessed_bg(cx))
                    .when(empty_filtered, |this| {
                        this.child(
                            div()
                                .px(px(28.))
                                .py(px(28.))
                                .text_size(px(12.))
                                .text_color(palette::idle(cx))
                                .child(SharedString::from(t!("docker.logs.empty_filter"))),
                        )
                    })
                    .when(!empty_filtered, |this| {
                        this.child(
                            v_virtual_list(
                                cx.entity(),
                                "docker-log-rows",
                                sizes,
                                |this, visible, _, cx| {
                                    visible.map(|ix| this.render_log_row(ix, cx)).collect()
                                },
                            )
                            .size_full()
                            .py(px(8.))
                            .track_scroll(&self.log_scroll),
                        )
                        .child(
                            Scrollbar::vertical(&self.log_scroll)
                                .id("docker-logs-scrollbar")
                                .mode(ScrollbarMode::Always),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(30.))
                    .px(px(28.))
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .text_size(px(11.5))
                    .text_color(palette::idle(cx))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().size(px(6.)).rounded_full().bg(if follow_on {
                                palette::green()
                            } else {
                                palette::idle(cx)
                            }))
                            .child(SharedString::from(if follow_on {
                                t!("docker.logs.stream_connected", max => MAX_LOG_LINES)
                            } else {
                                t!("docker.logs.paused")
                            })),
                    )
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(SharedString::from(t!(
                                "docker.logs.showing",
                                shown => shown,
                                total => total
                            ))),
                    ),
            )
            .into_any_element()
    }

    /// 单行日志：定高 23px，时间戳降噪弱色，stderr 左侧 3px 琥珀高亮竖线。
    fn render_log_row(&mut self, visible_ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(&log_ix) = self.log_filtered.get(visible_ix) else {
            return div().h(LOG_ROW_HEIGHT).into_any_element();
        };
        let Some(line) = self.logs.get(log_ix) else {
            return div().h(LOG_ROW_HEIGHT).into_any_element();
        };
        let text = line.text.trim_end_matches(['\r', '\n']);
        let (ts, msg) = if self.timestamps {
            split_log_timestamp(text)
        } else {
            (None, text)
        };
        let is_err = line.stderr;

        h_flex()
            .h(LOG_ROW_HEIGHT)
            .w_full()
            .pl(px(25.))
            .pr(px(28.))
            .items_center()
            .gap(px(12.))
            .border_l(px(3.))
            .border_color(if is_err {
                palette::amber()
            } else {
                transparent_black()
            })
            .when(is_err, |this| this.bg(palette::amber().opacity(0.05)))
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(px(12.))
            .when_some(ts, |this, ts| {
                this.child(
                    div()
                        .flex_shrink_0()
                        .text_color(cx.theme().muted_foreground.opacity(0.6))
                        .child(ts),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(if is_err {
                        palette::amber()
                    } else {
                        cx.theme().foreground.opacity(0.88)
                    })
                    .child(SharedString::from(msg.to_owned())),
            )
            .into_any_element()
    }

    // ─── Tab 3: 文件（融合单行顶栏 + 按钮上传 + 本地文件拖入上传） ──────────

    fn render_files(&self, cx: &mut Context<Self>) -> AnyElement {
        let stopped = self.stopped();
        let at_root = self.cwd == "/";
        let crumbs: Vec<String> = self
            .cwd
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();

        // 融合单行顶栏：左面包屑 + 右动作按钮
        let mut crumb_bar = h_flex()
            .min_w_0()
            .items_center()
            .gap(px(2.))
            .overflow_hidden();
        let hover_bg = card_hover_bg(cx);
        let fg = cx.theme().foreground;
        crumb_bar = crumb_bar.child(
            div()
                .id("docker-crumb-root")
                .px(px(7.))
                .py(px(4.))
                .rounded(px(5.))
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(12.5))
                .when(at_root, |this| {
                    this.bg(palette::surface(cx)).font_medium().text_color(fg)
                })
                .when(!at_root, |this| {
                    this.text_color(palette::idle(cx))
                        .hover(move |s| s.bg(hover_bg).text_color(fg))
                })
                .cursor_pointer()
                .child("/")
                .on_click(cx.listener(|this, _, _, cx| this.navigate("/".to_owned(), cx))),
        );
        let mut acc = String::new();
        let total_crumbs = crumbs.len();
        for (idx, crumb) in crumbs.into_iter().enumerate() {
            acc = format!("{acc}/{crumb}");
            let target = acc.clone();
            let is_last = idx + 1 == total_crumbs;
            crumb_bar = crumb_bar
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(cx.theme().muted_foreground.opacity(0.5))
                        .child("›"),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("docker-crumb-{target}")))
                        .px(px(7.))
                        .py(px(4.))
                        .rounded(px(5.))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(12.5))
                        .when(is_last, |this| {
                            this.bg(palette::surface(cx)).font_medium().text_color(fg)
                        })
                        .when(!is_last, |this| {
                            this.text_color(palette::idle(cx))
                                .hover(move |s| s.bg(hover_bg).text_color(fg))
                        })
                        .cursor_pointer()
                        .child(crumb)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.navigate(target.clone(), cx)),
                        ),
                );
        }

        let toolbar = h_flex()
            .flex_shrink_0()
            .h(px(46.))
            .px(px(28.))
            .items_center()
            .gap(px(8.))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                toolbar_icon_button(
                    "docker-files-parent",
                    Icon::new(IconName::ArrowUp),
                    t!("docker.files.parent"),
                    cx,
                )
                .disabled(at_root)
                .on_click(cx.listener(|this, _, _, cx| {
                    let parent = crate::docker::path::parent(&this.cwd);
                    this.navigate(parent, cx);
                })),
            )
            .child(crumb_bar)
            .child(div().flex_1())
            .child(
                toolbar_action_button(
                    "docker-files-mkdir",
                    Icon::new(IconName::Plus),
                    t!("docker.files.mkdir"),
                    false,
                    cx,
                )
                .disabled(stopped)
                .on_click(cx.listener(|this, _, window, cx| this.file_mkdir(window, cx))),
            )
            .child(
                toolbar_action_button(
                    "docker-files-upload",
                    Icon::new(AppIcon::Upload),
                    t!("docker.files.upload"),
                    true,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.file_upload(window, cx))),
            )
            .child(
                toolbar_icon_button(
                    "docker-files-refresh",
                    Icon::new(AppIcon::RefreshCw),
                    t!("docker.files.refresh"),
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.load_files(cx))),
            );

        let header = h_flex()
            .flex_shrink_0()
            .h(px(32.))
            .px(px(28.))
            .items_center()
            .gap(px(12.))
            .border_b_1()
            .border_color(cx.theme().border)
            .text_size(px(11.))
            .font_medium()
            .text_color(cx.theme().muted_foreground.opacity(0.7))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(SharedString::from(t!("docker.files.col_name"))),
            )
            .child(
                div()
                    .w(px(86.))
                    .flex_shrink_0()
                    .text_right()
                    .child(SharedString::from(t!("docker.files.col_size"))),
            )
            .child(
                div()
                    .w(px(138.))
                    .flex_shrink_0()
                    .child(SharedString::from(t!("docker.files.col_modified"))),
            )
            .child(
                div()
                    .w(px(98.))
                    .flex_shrink_0()
                    .child(SharedString::from(t!("docker.files.col_mode"))),
            )
            .child(
                div()
                    .w(px(92.))
                    .flex_shrink_0()
                    .text_right()
                    .child(SharedString::from(t!("docker.files.col_actions"))),
            );

        let file_sizes = self.file_sizes.clone();
        let has_files = !self.files.is_empty();
        let drop_label = SharedString::from(t!("docker.files.drop_overlay", dir => self.cwd));

        // 虚拟列表 + 滚动条，同时支持拖入本地文件/目录直接上传到当前容器目录
        let list_zone = div()
            .id("docker-files-list-zone")
            .relative()
            .flex_1()
            .min_h_0()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                let items: Vec<PathBuf> = paths.0.iter().cloned().collect();
                this.upload_paths(items, window, cx);
            }))
            .when(self.files_loading, |this| {
                this.child(
                    div()
                        .px(px(28.))
                        .py(px(16.))
                        .text_xs()
                        .text_color(palette::idle(cx))
                        .child("…"),
                )
            })
            .when_some(self.files_error.clone(), |this, error| {
                this.child(
                    div()
                        .px(px(28.))
                        .py(px(16.))
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(error),
                )
            })
            .when(
                !self.files_loading && self.files_error.is_none() && !has_files,
                |this| {
                    this.child(
                        div()
                            .px(px(28.))
                            .py(px(24.))
                            .text_xs()
                            .text_color(palette::idle(cx))
                            .child(SharedString::from(t!("docker.files.empty"))),
                    )
                },
            )
            .when(
                !self.files_loading && self.files_error.is_none() && has_files,
                |this| {
                    this.child(
                        v_virtual_list(
                            cx.entity(),
                            "docker-file-rows",
                            file_sizes,
                            |this, visible, _, cx| {
                                visible.map(|ix| this.render_file_row(ix, cx)).collect()
                            },
                        )
                        .size_full()
                        .py(px(4.))
                        .track_scroll(&self.file_scroll),
                    )
                    .vertical_scrollbar(&self.file_scroll)
                },
            )
            // 拖入文件悬停反馈覆盖层（on_drop 统一由外层 list_zone 接一次，避免冒泡重复上传）
            .child(
                div()
                    .id("docker-files-drop-overlay")
                    .absolute()
                    .inset(px(12.))
                    .rounded(px(10.))
                    .bg(cx.theme().background.opacity(0.92))
                    .border_2()
                    .border_dashed()
                    .border_color(palette::teal())
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .invisible()
                    .drag_over::<ExternalPaths>(|style, _, _, _| style.visible())
                    .child(
                        Icon::new(AppIcon::Upload)
                            .with_size(px(24.))
                            .text_color(palette::teal()),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .child(drop_label),
                    ),
            );

        let footer = h_flex()
            .flex_shrink_0()
            .h(px(30.))
            .px(px(28.))
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(cx.theme().border)
            .text_size(px(11.5))
            .text_color(palette::idle(cx))
            .child(SharedString::from(format!(
                "{} · {}",
                t!("docker.files.items", count => self.files.len()),
                t!("docker.files.drop_hint")
            )))
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(SharedString::from(self.cwd.clone())),
            );

        v_flex()
            .size_full()
            .child(toolbar)
            .when(stopped, |this| {
                this.child(
                    h_flex()
                        .flex_shrink_0()
                        .px(px(28.))
                        .py(px(9.))
                        .items_center()
                        .gap(px(8.))
                        .bg(palette::amber().opacity(0.11))
                        .border_b_1()
                        .border_color(palette::amber().opacity(0.22))
                        .text_size(px(12.))
                        .text_color(palette::amber())
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .with_size(px(14.))
                                .flex_shrink_0(),
                        )
                        .child(SharedString::from(t!("docker.files.stopped_hint"))),
                )
            })
            .child(header)
            .child(list_zone)
            .child(footer)
            .into_any_element()
    }

    fn render_file_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(entry) = self.files.get(ix) else {
            return div().h(FILE_ROW_HEIGHT).into_any_element();
        };
        let stopped = self.stopped();
        let is_dir = entry.kind == FileKind::Dir;
        let icon = match entry.kind {
            FileKind::Dir => Icon::new(IconName::Folder)
                .with_size(px(15.))
                .text_color(palette::coral()),
            FileKind::Symlink => Icon::new(IconName::ExternalLink)
                .with_size(px(15.))
                .text_color(palette::sky()),
            _ => Icon::new(IconName::File)
                .with_size(px(15.))
                .text_color(palette::idle(cx)),
        };
        let path = entry.path.to_string();
        let entry_for_download = entry.clone();
        let entry_for_rename = entry.clone();
        let entry_for_delete = entry.clone();
        let name = entry.name.clone();
        let link = entry.link_target.clone();
        let hover_bg = card_hover_bg(cx);

        h_flex()
            .id(SharedString::from(format!("docker-file-{}", entry.path)))
            .group(FILE_GROUP)
            .h(FILE_ROW_HEIGHT)
            .w_full()
            .px(px(28.))
            .items_center()
            .gap(px(12.))
            .when(is_dir, |this| this.cursor_pointer())
            .hover(move |style| style.bg(hover_bg))
            .on_click(cx.listener(move |this, _, _, cx| {
                if is_dir {
                    this.navigate(path.clone(), cx);
                }
            }))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(9.))
                    .child(icon.flex_shrink_0())
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.5))
                            .text_color(cx.theme().foreground)
                            .child(name),
                    )
                    .when(!link.is_empty(), |this| {
                        this.child(
                            div()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(px(11.))
                                .text_color(palette::idle(cx))
                                .child(format!("→ {link}")),
                        )
                    }),
            )
            .child(
                div()
                    .w(px(86.))
                    .flex_shrink_0()
                    .text_right()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(11.5))
                    .text_color(palette::idle(cx))
                    .child(if is_dir {
                        "—".to_owned()
                    } else {
                        human_size(entry.size)
                    }),
            )
            .child(
                div()
                    .w(px(138.))
                    .flex_shrink_0()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(11.5))
                    .text_color(palette::idle(cx))
                    .child(short_time(entry.mtime)),
            )
            .child(
                div()
                    .w(px(98.))
                    .flex_shrink_0()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(11.5))
                    .text_color(cx.theme().muted_foreground.opacity(0.65))
                    .child(entry.mode.clone()),
            )
            .child(
                h_flex()
                    .w(px(92.))
                    .flex_shrink_0()
                    .justify_end()
                    .gap(px(2.))
                    .invisible()
                    .group_hover(FILE_GROUP, |style| style.visible())
                    .child(
                        Button::new(SharedString::from(format!("docker-file-dl-{}", entry.path)))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(AppIcon::Download).with_size(px(13.)))
                            .tooltip(t!("docker.files.download"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.file_download(entry_for_download.clone(), window, cx);
                            })),
                    )
                    .when(!stopped, |this| {
                        this.child(
                            Button::new(SharedString::from(format!(
                                "docker-file-rn-{}",
                                entry.path
                            )))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(AppIcon::Pencil).with_size(px(13.)))
                            .tooltip(t!("docker.files.rename"))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.file_rename(entry_for_rename.clone(), window, cx);
                                },
                            )),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "docker-file-rm-{}",
                                entry.path
                            )))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(AppIcon::Trash).with_size(px(13.)))
                            .tooltip(t!("docker.files.delete"))
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.file_delete(entry_for_delete.clone(), window, cx);
                                },
                            )),
                        )
                    }),
            )
            .into_any_element()
    }

    // ─── Tab 4: 终端（沉浸式容器 Shell + 轻巧重连条） ────────────────────────

    fn render_terminal(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.stopped() && self.terminal_pane.is_none() {
            let name = self.name.clone();
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .p_6()
                .child(
                    div()
                        .size(px(44.))
                        .rounded(px(12.))
                        .bg(palette::surface(cx))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(AppIcon::Terminal)
                                .with_size(px(22.))
                                .text_color(palette::idle(cx)),
                        ),
                )
                .child(
                    div()
                        .text_size(px(14.))
                        .font_semibold()
                        .text_color(cx.theme().foreground)
                        .child(SharedString::from(t!("docker.terminal.stopped_title"))),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette::idle(cx))
                        .child(SharedString::from(t!(
                            "docker.terminal.stopped_desc",
                            name => name
                        ))),
                )
                .child(
                    header_action_button(
                        "docker-terminal-start-connect",
                        Icon::new(IconName::Play),
                        t!("docker.terminal.start_and_connect"),
                        ActionStyle::Primary,
                        cx,
                    )
                    .mt(px(4.))
                    .on_click(cx.listener(|this, _, window, cx| this.act_start(true, window, cx))),
                )
                .into_any_element();
        }

        match self.terminal_pane.clone() {
            Some(pane) => v_flex()
                .size_full()
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .h(px(34.))
                        .px(px(20.))
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.))
                                .child(div().size(px(6.)).rounded_full().bg(palette::green()))
                                .child(
                                    div()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_size(px(11.5))
                                        .text_color(cx.theme().foreground.opacity(0.85))
                                        .child(format!("docker exec -it {}", self.name)),
                                )
                                .child(
                                    div()
                                        .px(px(6.))
                                        .py(px(1.5))
                                        .rounded(px(4.))
                                        .bg(palette::surface(cx))
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .text_size(px(10.5))
                                        .text_color(palette::idle(cx))
                                        .child("bash / sh"),
                                ),
                        )
                        .child(
                            toolbar_action_button(
                                "docker-terminal-reconnect",
                                Icon::new(AppIcon::RefreshCw),
                                t!("docker.terminal.reconnect"),
                                false,
                                cx,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| this.reconnect_terminal(window, cx),
                            )),
                        ),
                )
                .child(div().flex_1().min_h_0().w_full().child(pane))
                .into_any_element(),
            None => v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(10.))
                .child(
                    div()
                        .size(px(44.))
                        .rounded(px(12.))
                        .bg(palette::surface(cx))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(AppIcon::Docker)
                                .with_size(px(22.))
                                .text_color(palette::idle(cx)),
                        ),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(palette::idle(cx))
                        .child(SharedString::from(t!("terminal.forwards_need_ssh"))),
                )
                .into_any_element(),
        }
    }
}

// ─── 表面、按钮与卡片辅助 ───────────────────────────────────────────────────

#[derive(Clone, Copy)]
enum ActionStyle {
    Primary,
    Outline,
    SubtleDanger,
}

fn brand_primary_variant(cx: &App) -> ButtonCustomVariant {
    let hover = if cx.theme().mode.is_dark() {
        rgb(0x1574d8).into()
    } else {
        rgb(0x0a55a6).into()
    };
    ButtonCustomVariant::new(cx)
        .color(palette::blue())
        .foreground(palette::on_accent())
        .hover(hover)
        .active(palette::blue())
}

fn outline_card_variant(cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .color(card_bg(cx))
        .foreground(cx.theme().foreground.opacity(0.88))
        .hover(card_hover_bg(cx))
        .active(card_hover_bg(cx))
}

fn subtle_danger_variant(cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .color(transparent_black())
        .foreground(palette::idle(cx))
        .hover(cx.theme().danger.opacity(0.13))
        .active(cx.theme().danger.opacity(0.22))
}

/// 页头主操作钮（30px 高、12px 左右留白、7px 圆角，严格对齐视觉稿比例）。
///
/// 注意：[`Button`] 自身已在根节点注册了 `.hover(...)`，外部绝不能再对 `Button` 调 `.hover`，
/// 否则 GPUI 会触发 `hover style already set` panic；悬停底色统一交给 `ButtonCustomVariant`，
/// 悬停文字变色挂在内层占满按钮宽高的 `h_flex` 上。
fn header_action_button(
    id: &'static str,
    icon: Icon,
    label: impl Into<SharedString>,
    style: ActionStyle,
    cx: &App,
) -> Button {
    let label: SharedString = label.into();
    let (variant, bordered, hover_fg) = match style {
        ActionStyle::Primary => (brand_primary_variant(cx), false, None),
        ActionStyle::Outline => (outline_card_variant(cx), true, Some(cx.theme().foreground)),
        ActionStyle::SubtleDanger => (subtle_danger_variant(cx), true, Some(cx.theme().danger)),
    };
    let border = cx.theme().border;
    Button::new(id)
        .custom(variant)
        .h(px(30.))
        .px_0()
        .rounded(px(7.))
        .when(bordered, |this| this.border_1().border_color(border))
        .child(
            h_flex()
                .size_full()
                .px(px(12.))
                .items_center()
                .justify_center()
                .gap(px(6.))
                .text_size(px(12.5))
                .font_medium()
                .when_some(hover_fg, |this, fg| this.hover(move |s| s.text_color(fg)))
                .child(icon.with_size(px(13.)))
                .child(label),
        )
}

/// 二级工具栏按钮（28px 高、11px 左右留白、6px 圆角；主钮用品牌蓝实底白字）。
fn toolbar_action_button(
    id: &'static str,
    icon: Icon,
    label: impl Into<SharedString>,
    primary: bool,
    cx: &App,
) -> Button {
    let label: SharedString = label.into();
    let variant = if primary {
        brand_primary_variant(cx)
    } else {
        outline_card_variant(cx)
    };
    let border = cx.theme().border;
    let hover_fg = (!primary).then(|| cx.theme().foreground);
    Button::new(id)
        .custom(variant)
        .h(px(28.))
        .px_0()
        .rounded(px(6.))
        .when(!primary, |this| this.border_1().border_color(border))
        .child(
            h_flex()
                .size_full()
                .px(px(11.))
                .items_center()
                .justify_center()
                .gap(px(6.))
                .text_size(px(12.))
                .font_medium()
                .when_some(hover_fg, |this, fg| this.hover(move |s| s.text_color(fg)))
                .child(icon.with_size(px(13.)))
                .child(label),
        )
}

/// 工具栏方正描边图标钮（28×28、6px 圆角，视觉对齐「新建目录 / 上传 / 刷新」整排节奏）。
fn toolbar_icon_button(
    id: &'static str,
    icon: Icon,
    tooltip: impl Into<SharedString>,
    cx: &App,
) -> Button {
    let border = cx.theme().border;
    let fg_hover = cx.theme().foreground;
    Button::new(id)
        .custom(outline_card_variant(cx))
        .w(px(28.))
        .h(px(28.))
        .px_0()
        .rounded(px(6.))
        .border_1()
        .border_color(border)
        .tooltip(tooltip)
        .child(
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .hover(move |s| s.text_color(fg_hover))
                .child(icon.with_size(px(13.5))),
        )
}

fn card_bg(cx: &App) -> Hsla {
    cx.theme()
        .background
        .blend(cx.theme().sidebar_accent.opacity(0.28))
}

fn card_hover_bg(cx: &App) -> Hsla {
    cx.theme()
        .background
        .blend(cx.theme().sidebar_accent.opacity(0.5))
}

fn recessed_bg(cx: &App) -> Hsla {
    cx.theme().sidebar
}

fn detail_hairline(cx: &App) -> Hsla {
    cx.theme().border.opacity(0.6)
}

/// 卡片外壳使用普通块级 `div()` 而非 `v_flex()`，少一层内容尺寸 flex 排布（120fps 关键）。
fn card_shell(cx: &App) -> gpui_kit::Div {
    div()
        .w_full()
        .rounded(px(9.))
        .bg(card_bg(cx))
        .border_1()
        .border_color(cx.theme().border)
        .overflow_hidden()
}

fn card_header(title: impl Into<SharedString>, count: Option<usize>, cx: &App) -> impl IntoElement {
    h_flex()
        .px(px(16.))
        .py(px(11.))
        .border_b_1()
        .border_color(detail_hairline(cx))
        .items_center()
        .gap(px(7.))
        .child(
            div()
                .text_size(px(12.5))
                .font_semibold()
                .text_color(cx.theme().foreground)
                .child(title.into()),
        )
        .when_some(count, |this, n| {
            this.child(
                div()
                    .px(px(7.))
                    .py(px(2.))
                    .rounded_full()
                    .bg(palette::surface(cx))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(11.))
                    .text_color(palette::idle(cx))
                    .child(n.to_string()),
            )
        })
}

fn metric_card_shell(cx: &App) -> gpui_kit::Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .px(px(15.))
        .py(px(13.))
        .gap(px(6.))
        .rounded(px(9.))
        .bg(card_bg(cx))
        .border_1()
        .border_color(cx.theme().border)
}

fn metric_head(
    left: impl Into<SharedString>,
    right: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(11.5))
                .text_color(palette::idle(cx))
                .child(left.into()),
        )
        .child(
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(11.))
                .text_color(cx.theme().muted_foreground.opacity(0.65))
                .child(right.into()),
        )
}

fn net_io_row(label: String, value: String, cx: &App) -> impl IntoElement {
    h_flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(11.5))
                .text_color(palette::idle(cx))
                .child(label),
        )
        .child(
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(12.5))
                .font_medium()
                .text_color(cx.theme().foreground)
                .child(value),
        )
}

fn mini_stat_pair(label: impl Into<SharedString>, value: String, cx: &App) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap(px(5.))
        .child(div().child(label.into()))
        .child(
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .font_medium()
                .text_color(cx.theme().foreground.opacity(0.88))
                .child(value),
        )
}

fn kv_row_with_copy(
    key: impl Into<SharedString>,
    value: SharedString,
    button: Option<Button>,
    is_last: bool,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .min_h(px(34.))
        .py(px(5.))
        .items_center()
        .gap(px(12.))
        .when(!is_last, |this| {
            this.border_b_1().border_color(detail_hairline(cx))
        })
        .child(
            div()
                .w(px(80.))
                .flex_shrink_0()
                .text_size(px(12.))
                .text_color(palette::idle(cx))
                .child(key.into()),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(12.))
                .text_color(cx.theme().foreground)
                .child(value),
        )
        .when_some(button, |this, btn| {
            this.child(div().flex_shrink_0().child(btn))
        })
        .child(div().flex_1())
}

fn copy_value_button(
    id: &'static str,
    value: SharedString,
    tooltip: SharedString,
    cx: &mut Context<DockerContainerPanel>,
) -> Button {
    copy_value_button_dyn(SharedString::from(id), value, tooltip, cx)
}

fn copy_value_button_dyn(
    id: SharedString,
    value: SharedString,
    tooltip: SharedString,
    cx: &mut Context<DockerContainerPanel>,
) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .icon(Icon::new(IconName::Copy).with_size(px(12.)))
        .tooltip(tooltip)
        .on_click(cx.listener(move |_, _, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(value.to_string()));
            window.push_notification(SharedString::from(t!("docker.notify.copied")), cx);
        }))
}

/// 轻量行内复制图标按钮：纯 `div` + `Icon`，不注册重型 Tooltip 与多态 Button 树，
/// 用于环境变量/端口等列表行内，确保鼠标快速扫过列表 120fps 零卡顿。
fn lightweight_copy_icon(
    id: SharedString,
    value: SharedString,
    cx: &mut Context<DockerContainerPanel>,
) -> impl IntoElement {
    let hover_bg = palette::surface_strong(cx);
    let fg = cx.theme().foreground;
    div()
        .id(id)
        .size(px(24.))
        .flex_shrink_0()
        .rounded(px(5.))
        .flex()
        .items_center()
        .justify_center()
        .text_color(palette::idle(cx))
        .hover(move |s| s.bg(hover_bg).text_color(fg))
        .cursor_pointer()
        .child(Icon::new(IconName::Copy).with_size(px(12.)))
        .on_click(cx.listener(move |_, _, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(value.to_string()));
            window.push_notification(SharedString::from(t!("docker.notify.copied")), cx);
        }))
}

/// 计算卡片内嵌虚拟列表的视口高度：条目少时紧贴内容不留空洞，多时封顶出滚动条。
fn capped_list_height(count: usize, row_height: Pixels, max_height: Pixels) -> Pixels {
    let total = px(f32::from(row_height) * count as f32);
    if total < max_height {
        total
    } else {
        max_height
    }
}

// ─── 纯逻辑辅助（均在 src/tests/ui/panels/docker_container.rs 单测覆盖） ──────

/// 滚动视图是否已经贴在底部。
///
/// gpui 的滚动 offset 非正（往下滚越来越负），贴底时正好是 `-max_offset`；
/// 留 2px 容差吸收排版取整。服务详情的日志页也用它。
pub(super) fn log_at_bottom(offset_y: Pixels, max_offset_y: Pixels) -> bool {
    offset_y <= px(2.) - max_offset_y
}

/// 内存占用百分比（0.0..=100.0），限额为 0 时安全返回 0。
fn memory_percent(used: u64, limit: u64) -> f32 {
    if limit == 0 {
        return 0.0;
    }
    ((used as f64 / limit as f64) * 100.0).clamp(0.0, 100.0) as f32
}

/// 环境变量名是否属于敏感凭据（默认在概览页遮罩，一键可显露）。
fn is_sensitive_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    [
        "SECRET",
        "TOKEN",
        "PASSWORD",
        "PASSWD",
        "API_KEY",
        "PRIVATE_KEY",
        "ACCESS_KEY",
    ]
    .iter()
    .any(|needle| upper.contains(needle))
}

/// 按关键词（小写）与「仅错误」筛选日志下标。
fn filter_log_indices(logs: &[LogLine], query_lower: &str, errors_only: bool) -> Vec<usize> {
    logs.iter()
        .enumerate()
        .filter(|(_, line)| !errors_only || line.stderr)
        .filter(|(_, line)| {
            query_lower.is_empty() || line.text.to_lowercase().contains(query_lower)
        })
        .map(|(ix, _)| ix)
        .collect()
}

/// 从带 Docker RFC3339 时间戳前缀的日志行里抽出 `HH:MM:SS` 短时间戳与正文。
/// 例：`"2026-12-07T13:40:02.123456789Z GET /health"` -> `(Some("13:40:02"), "GET /health")`。
fn split_log_timestamp(line: &str) -> (Option<SharedString>, &str) {
    let Some((head, rest)) = line.split_once(' ') else {
        return (None, line);
    };
    let Some((_, time_part)) = head.split_once('T') else {
        return (None, line);
    };
    if time_part.len() >= 8 && time_part.as_bytes()[2] == b':' && time_part.as_bytes()[5] == b':' {
        (Some(SharedString::from(time_part[..8].to_owned())), rest)
    } else {
        (None, line)
    }
}

/// 状态点 / 药丸的颜色：运行绿、暂停/异常退出琥珀、死红、其余灰。
fn state_dot(state: ContainerState, exit_code: Option<i64>, cx: &App) -> Hsla {
    match state {
        ContainerState::Running | ContainerState::Restarting => palette::green(),
        ContainerState::Paused => palette::amber(),
        ContainerState::Dead => cx.theme().danger,
        ContainerState::Exited if exit_code.unwrap_or(0) != 0 => palette::amber(),
        _ => palette::idle(cx),
    }
}

/// 状态药丸文字：运行中带运行时长，退出带退出码，其余为状态名。
fn badge_text(detail: Option<&ContainerDetail>) -> String {
    let Some(d) = detail else {
        return "…".to_owned();
    };
    let label = state_label(d.state);
    match d.state {
        ContainerState::Running | ContainerState::Restarting => {
            format!("{label} · {}", human_uptime(d.started_at))
        }
        ContainerState::Exited => format!("{label} ({})", d.exit_code.unwrap_or(0)),
        _ => label,
    }
}

fn state_label(state: ContainerState) -> String {
    match state {
        ContainerState::Created => t!("docker.state.created").to_string(),
        ContainerState::Running => t!("docker.state.running").to_string(),
        ContainerState::Paused => t!("docker.state.paused").to_string(),
        ContainerState::Restarting => t!("docker.state.restarting").to_string(),
        ContainerState::Removing => t!("docker.state.removing").to_string(),
        ContainerState::Exited => t!("docker.state.exited").to_string(),
        ContainerState::Dead => t!("docker.state.dead").to_string(),
        ContainerState::Stopping => t!("docker.state.stopping").to_string(),
        ContainerState::Unknown => t!("docker.state.unknown").to_string(),
    }
}

/// 启动至今的精炼时长（如 `"3d 14h"` / `"5h 12m"` / `"18m"` / `"42s"`）。
fn human_uptime(started_at: i64) -> String {
    if started_at <= 0 {
        return "—".to_owned();
    }
    let now = chrono::Utc::now().timestamp();
    let secs = (now - started_at).max(0);
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    } else {
        let d = secs / 86400;
        let h = (secs % 86400) / 3600;
        if h == 0 {
            format!("{d}d")
        } else {
            format!("{d}d {h}h")
        }
    }
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn short_time(unix: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(unix, 0) {
        chrono::LocalResult::Single(time) => time.format("%Y-%m-%d %H:%M").to_string(),
        _ => "—".to_owned(),
    }
}

impl Render for DockerContainerPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content: AnyElement = match self.tab {
            ContainerDetailTab::Overview => self.render_overview(cx),
            ContainerDetailTab::Logs => self.render_logs(cx),
            ContainerDetailTab::Files => self.render_files(cx),
            ContainerDetailTab::Terminal => self.render_terminal(cx),
        };

        v_flex()
            .size_full()
            .gap_0()
            .track_focus(&self.focus_handle)
            .bg(cx.theme().background)
            .child(self.render_header(cx))
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    h_flex()
                        .flex_shrink_0()
                        .px(px(28.))
                        .py(px(7.))
                        .items_center()
                        .gap(px(8.))
                        .bg(cx.theme().danger.opacity(0.1))
                        .border_y_1()
                        .border_color(cx.theme().danger.opacity(0.25))
                        .text_size(px(12.))
                        .text_color(cx.theme().danger)
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .with_size(px(13.))
                                .flex_shrink_0(),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(error)),
                )
            })
            .child(self.render_tabs(cx))
            // 内容区必须是确定的 flex 项（真实 div + flex_1 + min_h_0），
            // 否则 AnyElement 的 flex_1 不生效、各段撑破面板且滚不动。
            .child(
                div()
                    .id("docker-detail-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(content),
            )
    }
}

impl EventEmitter<PanelEvent> for DockerContainerPanel {}

impl Focusable for DockerContainerPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl BasePanel for DockerContainerPanel {
    fn panel_name(&self) -> &'static str {
        "DockerContainerPanel"
    }

    fn on_added_to(
        &mut self,
        group: WeakEntity<TabGroup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.group = Some(group);
        cx.focus_self(window);
        cx.notify();
    }
}

impl Panel for DockerContainerPanel {
    /// 标签页的样子：Docker 图标 + 容器名 + 关闭按钮。
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .items_center()
            .gap_1p5()
            .child(
                Icon::new(AppIcon::Docker)
                    .with_size(px(13.))
                    .flex_shrink_0()
                    .text_color(palette::teal()),
            )
            .child(div().min_w_0().truncate().child(self.name.clone()))
            .child(
                Button::new("docker-container-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(t!("docker.detail.close"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close(window, cx);
                    })),
            )
    }

    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        Some(super::SessionGroupPanel::tab_bar_create_button(
            cx.entity_id(),
            cx,
        ))
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

#[cfg(test)]
#[path = "../../tests/ui/panels/docker_container.rs"]
mod tests;
