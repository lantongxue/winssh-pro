//! 远程文件差异对比的目标选择对话框（500px，与 [`super::RemoteCopyDialog`] 同构）。
//!
//! 两种使用场景共用同一只弹窗：
//! - **发起新对比**（SFTP 右键「对比差异…」）：上方展示左侧基准文件 (A)，下方三档分页
//!   选择右侧目标 (B) —— 另一台已连接会话（默认预填与左侧相同的绝对路径）、同主机其他文件、
//!   或本地文件（默认指向当前 SFTP 本地栏中的同名文件，支持系统文件选择框浏览）；
//! - **在已打开的 `FileDiffPanel` 中「更换」某一侧目标**：隐藏顶部 A 卡片，选定后把新的
//!   [`DiffFileEndpoint`] 回传给对比面板重新拉取。

use std::path::Path;
use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Colorize as _, Disableable as _, Icon, IconName, IndexPath, Sizable as _,
    StyledExt as _, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    select::{Select, SelectEvent, SelectState},
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, WeakEntity, Window, div, prelude::FluentBuilder as _, px,
};
use rust_i18n::t;

use crate::{
    assistant::SessionTarget,
    service::{EditorFileService, FileService, SftpService},
    sftp::{human_size, normalize, parent},
    ssh::{SftpLaunch, SshHandler},
    ui::{
        panels::{SftpPanel, SftpSavedHandler},
        theme::{AppIcon, palette},
    },
};

/// 参与文件差异对比的一侧身份与读写通道（支持 SFTP / FTP / S3 / WebDAV / WSL / 本地）。
#[derive(Clone)]
pub struct DiffFileEndpoint {
    pub service: EditorFileService,
    pub path: SharedString,
    pub name: SharedString,
    pub host_name: SharedString,
    pub host_address: SharedString,
    pub protocol: SharedString,
    pub is_local: bool,
    pub size: Option<u64>,
    pub modified: Option<SharedString>,
    pub session: Option<SessionTarget>,
    pub on_saved: Option<SftpSavedHandler>,
    pub owner_key: Option<SharedString>,
}

impl DiffFileEndpoint {
    /// 构建本机文件端点。
    pub fn local(path: impl Into<SharedString>, size: Option<u64>, modified: Option<SharedString>) -> Self {
        let path: SharedString = path.into();
        let name = basename(path.as_str());
        Self {
            service: EditorFileService::Local,
            path,
            name,
            host_name: SharedString::from(t!("file_diff.local_host")),
            host_address: SharedString::from("Local"),
            protocol: SharedString::from(t!("file_diff.local_host")),
            is_local: true,
            size,
            modified,
            session: None,
            on_saved: None,
            owner_key: Some(SharedString::from("local")),
        }
    }

    /// 供提示语与 Unified Patch 头部使用的 `host:path` 标识。
    pub fn display_ref(&self) -> String {
        format!("{}:{}", self.host_name, self.path)
    }

    /// 判定两个端点是否指向同一台机器上的同一份文件。
    pub fn is_same_file(&self, other: &Self) -> bool {
        if self.is_local != other.is_local {
            return false;
        }
        if self.is_local {
            return self.path == other.path;
        }
        self.owner_key.is_some()
            && self.owner_key == other.owner_key
            && normalize(self.path.as_str()) == normalize(other.path.as_str())
    }
}

/// 跨会话 / 跨目录两步对比的全局暂存基准（右键「设为对比基准」写入，对比或点「清除」清空）。
#[derive(Default)]
pub struct CompareBaseline(pub Option<DiffFileEndpoint>);

impl gpui_kit::Global for CompareBaseline {}

/// 读取当前全局对比基准（若未设置返回 `None`）。
pub fn current_compare_baseline(cx: &App) -> Option<DiffFileEndpoint> {
    cx.try_global::<CompareBaseline>()
        .and_then(|baseline| baseline.0.clone())
}

/// 更新全局对比基准并刷新所有窗口，让已打开的 SFTP 面板同步显示/收起基准提示条。
pub fn set_compare_baseline(endpoint: Option<DiffFileEndpoint>, cx: &mut App) {
    cx.set_global(CompareBaseline(endpoint));
    cx.refresh_windows();
}

/// 目标会话的文件通道：已开好的 `FileService`，或活着但尚未展开 SFTP 栏的 SSH 连接。
#[derive(Clone)]
pub enum FileCompareChannel {
    Ready(FileService),
    Connect {
        handle: std::sync::Arc<russh::client::Handle<SshHandler>>,
        launch: SftpLaunch,
    },
}

/// 一条可供对比选择的已连接会话（由 Dock 枚举，覆盖 SSH/SFTP/FTP/S3/WebDAV/WSL）。
#[derive(Clone)]
pub struct FileCompareSessionTarget {
    pub name: SharedString,
    pub login: SharedString,
    pub protocol: SharedString,
    pub channel: FileCompareChannel,
    pub session: Option<SessionTarget>,
    pub owner_key: Option<SharedString>,
    pub panel: WeakEntity<SftpPanel>,
}

/// 对话框选定目标后的回调。
pub type FileCompareHandler = Rc<dyn Fn(DiffFileEndpoint, &mut Window, &mut App)>;

/// 右侧目标的三档来源切换。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetTab {
    Session,
    SameHost,
    Local,
}

/// 弹窗用途：首次发起对比，还是在已有对比页里更换一侧。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DialogPurpose {
    NewCompare,
    ReplaceSide,
}

pub struct FileCompareDialog {
    purpose: DialogPurpose,
    /// 左侧基准文件（`NewCompare` 时显示在顶部信息卡，同时也是同主机模式的归属源）。
    source: DiffFileEndpoint,
    /// 同主机模式可用的远端通道（当 `source` 为远端文件时为 `Some`）。
    same_host_service: Option<FileService>,
    /// 其他已连接会话候选列表。
    targets: Vec<FileCompareSessionTarget>,
    labels: Vec<SharedString>,
    tab: TargetTab,
    select: Entity<SelectState<Vec<SharedString>>>,
    selected: Option<usize>,
    generation: u64,
    resolved_service: Option<FileService>,
    connecting: bool,
    session_path: Entity<InputState>,
    same_host_path: Entity<InputState>,
    local_path: Entity<InputState>,
    error: Option<SharedString>,
    on_submit: FileCompareHandler,
}

impl FileCompareDialog {
    /// 打开「发起文件差异对比」弹窗。
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        source: DiffFileEndpoint,
        targets: Vec<FileCompareSessionTarget>,
        default_local_path: SharedString,
        on_submit: FileCompareHandler,
        window: &mut Window,
        cx: &mut App,
    ) {
        Self::open_internal(
            DialogPurpose::NewCompare,
            source,
            targets,
            default_local_path,
            on_submit,
            window,
            cx,
        );
    }

    /// 打开「更换某一侧对比目标」弹窗（从 `FileDiffPanel` 的「更换」按钮触发）。
    #[allow(clippy::too_many_arguments)]
    pub fn open_replace(
        current_side: DiffFileEndpoint,
        targets: Vec<FileCompareSessionTarget>,
        default_local_path: SharedString,
        on_submit: FileCompareHandler,
        window: &mut Window,
        cx: &mut App,
    ) {
        Self::open_internal(
            DialogPurpose::ReplaceSide,
            current_side,
            targets,
            default_local_path,
            on_submit,
            window,
            cx,
        );
    }

    fn open_internal(
        purpose: DialogPurpose,
        source: DiffFileEndpoint,
        targets: Vec<FileCompareSessionTarget>,
        default_local_path: SharedString,
        on_submit: FileCompareHandler,
        window: &mut Window,
        cx: &mut App,
    ) {
        let form = cx.new(|cx| {
            Self::new(
                purpose,
                source,
                targets,
                default_local_path,
                on_submit,
                window,
                cx,
            )
        });
        form.update(cx, |this, cx| {
            if this.tab == TargetTab::Session && !this.targets.is_empty() {
                this.select_target(0, window, cx);
            }
        });
        Self::present(form, window, cx);
    }

    fn present(form: Entity<Self>, window: &mut Window, cx: &mut App) {
        let submit_form = form.clone();
        let blue = palette::blue();

        window.open_dialog(cx, move |dialog, _, cx| {
            let variant = ButtonCustomVariant::new(cx)
                .color(blue)
                .foreground(palette::on_accent())
                .hover(blue.lighten(0.08))
                .active(blue.darken(0.08));
            let submit = submit_form.clone();
            let body = submit_form.read(cx);
            let can_submit = body.can_submit();
            let purpose = body.purpose;

            dialog
                .w(px(500.))
                .title(render_header(purpose, cx))
                .child(form.clone())
                .footer(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .pt_3()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            Button::new("file-compare-cancel")
                                .ghost()
                                .label(t!("file_compare.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("file-compare-ok")
                                .custom(variant)
                                .bg(blue)
                                .rounded(cx.theme().radius)
                                .label(match purpose {
                                    DialogPurpose::NewCompare => t!("file_compare.start"),
                                    DialogPurpose::ReplaceSide => {
                                        t!("file_compare.confirm_replace")
                                    }
                                })
                                .disabled(!can_submit)
                                .on_click(move |_, window, cx| {
                                    submit.update(cx, |this, cx| this.submit(window, cx));
                                }),
                        ),
                )
        });
    }

    fn new(
        purpose: DialogPurpose,
        source: DiffFileEndpoint,
        targets: Vec<FileCompareSessionTarget>,
        default_local_path: SharedString,
        on_submit: FileCompareHandler,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let same_host_service = match &source.service {
            EditorFileService::Remote(service) => Some(service.clone()),
            EditorFileService::Local => None,
        };
        let pairs: Vec<(SharedString, SharedString)> = targets
            .iter()
            .map(|target| (target.name.clone(), target.login.clone()))
            .collect();
        let labels = unique_target_labels(&pairs);
        let select = cx.new(|cx| {
            let initial = (!labels.is_empty()).then(|| IndexPath::new(0));
            SelectState::new(labels.clone(), initial, window, cx)
        });

        // 优先落在「另一台已连接会话」（有候选时）；否则远端源落「同主机」，本地源落「本地」。
        let tab = if !targets.is_empty() {
            TargetTab::Session
        } else if same_host_service.is_some() {
            TargetTab::SameHost
        } else {
            TargetTab::Local
        };

        // 跨会话默认预填与左侧相同的路径（对比集群同名配置 1 秒直达）。
        let session_default = if source.is_local {
            format!("/{}", source.name)
        } else {
            source.path.to_string()
        };
        let session_path = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("file_compare.remote_path_placeholder"))
                .default_value(session_default)
        });

        // 同主机默认预填同目录前缀，方便敲 `.bak` 或相邻文件名。
        let same_host_default = if source.is_local {
            String::new()
        } else {
            let dir = parent(source.path.as_str());
            if dir == "/" {
                format!("/{}", source.name)
            } else {
                format!("{dir}/{}", source.name)
            }
        };
        let same_host_path = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("file_compare.remote_path_placeholder"))
                .default_value(same_host_default)
        });

        let local_path = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("file_compare.local_path_placeholder"))
                .default_value(default_local_path.to_string())
        });

        cx.subscribe_in(
            &select,
            window,
            |this, _, event: &SelectEvent<Vec<SharedString>>, window, cx| {
                if let SelectEvent::Confirm(Some(label)) = event
                    && let Some(index) = this.labels.iter().position(|known| known == label)
                {
                    this.select_target(index, window, cx);
                }
            },
        )
        .detach();

        for input in [&session_path, &same_host_path, &local_path] {
            cx.subscribe_in(input, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            })
            .detach();
        }

        Self {
            purpose,
            source,
            same_host_service,
            targets,
            labels,
            tab,
            select,
            selected: None,
            generation: 0,
            resolved_service: None,
            connecting: false,
            session_path,
            same_host_path,
            local_path,
            error: None,
            on_submit,
        }
    }

    fn can_submit(&self) -> bool {
        if self.connecting {
            return false;
        }
        match self.tab {
            TargetTab::Session => !self.targets.is_empty() && self.resolved_service.is_some(),
            TargetTab::SameHost => self.same_host_service.is_some(),
            TargetTab::Local => true,
        }
    }

    fn set_tab(&mut self, tab: TargetTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.error = None;
        if tab == TargetTab::Session
            && self.selected.is_none()
            && !self.targets.is_empty()
        {
            self.select_target(0, window, cx);
            return;
        }
        cx.notify();
    }

    fn select_target(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected == Some(index) && self.resolved_service.is_some() {
            return;
        }
        let Some(target) = self.targets.get(index).cloned() else {
            return;
        };
        self.selected = Some(index);
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.resolved_service = None;
        self.connecting = true;
        self.error = None;
        cx.notify();

        match target.channel.clone() {
            FileCompareChannel::Ready(service) => {
                self.adopt_service(target, service, window, cx);
            }
            FileCompareChannel::Connect { handle, launch } => {
                let dialog = cx.entity().downgrade();
                cx.spawn_in(window, async move |_, cx| {
                    let outcome = SftpService::connect(handle, launch).await;
                    _ = dialog.update_in(cx, |this, window, cx| {
                        if this.selected != Some(index) || this.generation != generation {
                            return;
                        }
                        match outcome {
                            Ok(service) => {
                                this.adopt_service(target, FileService::Sftp(service), window, cx)
                            }
                            Err(error) => {
                                this.connecting = false;
                                this.error = Some(SharedString::from(format!("{error:#}")));
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
        }
    }

    fn adopt_service(
        &mut self,
        target: FileCompareSessionTarget,
        service: FileService,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resolved_service = Some(service.clone());
        self.connecting = false;
        self.error = None;

        if let Some(panel) = target.panel.upgrade() {
            panel.update(cx, |panel, cx| {
                if !panel.has_channel() {
                    if let FileCompareChannel::Connect { handle, .. } = &target.channel {
                        panel.bind_session(handle.clone());
                    }
                    panel.attach(Some(service.clone()), None, window, cx);
                }
            });
        }
        cx.notify();
    }

    fn browse_local_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(t!("file_compare.browse_prompt").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(file) = paths.into_iter().next() else {
                return;
            };
            let path_str = file.to_string_lossy().to_string();
            _ = this.update_in(cx, |this, window, cx| {
                this.local_path
                    .update(cx, |input, cx| input.set_value(path_str, window, cx));
                this.error = None;
                cx.notify();
            });
        })
        .detach();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_submit() {
            return;
        }
        match self.tab {
            TargetTab::Local => {
                let raw = self.local_path.read(cx).value().trim().to_owned();
                if raw.is_empty() {
                    self.error = Some(SharedString::from(t!("file_compare.path_required")));
                    cx.notify();
                    return;
                }
                let path = Path::new(&raw);
                if !path.is_file() {
                    self.error = Some(SharedString::from(t!("file_compare.local_not_file")));
                    cx.notify();
                    return;
                }
                let meta = std::fs::metadata(path).ok();
                let size = meta.as_ref().map(|m| m.len());
                let endpoint = DiffFileEndpoint::local(raw, size, None);
                if self.purpose == DialogPurpose::NewCompare && self.source.is_same_file(&endpoint) {
                    self.error = Some(SharedString::from(t!("file_compare.same_file_error")));
                    cx.notify();
                    return;
                }
                let handler = self.on_submit.clone();
                window.close_dialog(cx);
                handler(endpoint, window, cx);
            }
            TargetTab::SameHost => {
                let Some(service) = self.same_host_service.clone() else {
                    return;
                };
                let raw = self.same_host_path.read(cx).value().trim().to_owned();
                if raw.is_empty() {
                    self.error = Some(SharedString::from(t!("file_compare.path_required")));
                    cx.notify();
                    return;
                }
                self.resolve_and_finish_remote(
                    service,
                    raw,
                    self.source.host_name.clone(),
                    self.source.host_address.clone(),
                    self.source.protocol.clone(),
                    self.source.session.clone(),
                    self.source.owner_key.clone(),
                    self.source.on_saved.clone(),
                    window,
                    cx,
                );
            }
            TargetTab::Session => {
                let Some(index) = self.selected else {
                    return;
                };
                let Some(target) = self.targets.get(index).cloned() else {
                    return;
                };
                let Some(service) = self.resolved_service.clone() else {
                    self.error = Some(SharedString::from(t!("file_compare.session_not_ready")));
                    cx.notify();
                    return;
                };
                let raw = self.session_path.read(cx).value().trim().to_owned();
                if raw.is_empty() {
                    self.error = Some(SharedString::from(t!("file_compare.path_required")));
                    cx.notify();
                    return;
                }
                let panel_weak = target.panel.clone();
                let dir_for_reload = parent(&raw);
                let on_saved: SftpSavedHandler = Rc::new(move |window, app| {
                    if let Some(panel) = panel_weak.upgrade() {
                        panel.update(app, |this, cx| {
                            this.reload_in_place(&dir_for_reload, window, cx);
                        });
                    }
                });
                self.resolve_and_finish_remote(
                    service,
                    raw,
                    target.name,
                    target.login,
                    target.protocol,
                    target.session,
                    target.owner_key,
                    Some(on_saved),
                    window,
                    cx,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_and_finish_remote(
        &mut self,
        service: FileService,
        raw: String,
        host_name: SharedString,
        host_address: SharedString,
        protocol: SharedString,
        session: Option<SessionTarget>,
        owner_key: Option<SharedString>,
        on_saved: Option<SftpSavedHandler>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.connecting = true;
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.error = None;
        cx.notify();

        let dialog = cx.entity().downgrade();
        let handler = self.on_submit.clone();
        cx.spawn_in(window, async move |_, cx| {
            let resolved = service.resolve(&raw).await;
            let normalized = normalize(&resolved);
            _ = dialog.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.connecting = false;
                let path = SharedString::from(normalized);
                let name = basename(path.as_str());
                let endpoint = DiffFileEndpoint {
                    service: EditorFileService::Remote(service),
                    path,
                    name,
                    host_name,
                    host_address,
                    protocol,
                    is_local: false,
                    size: None,
                    modified: None,
                    session,
                    on_saved,
                    owner_key,
                };
                if this.purpose == DialogPurpose::NewCompare && this.source.is_same_file(&endpoint) {
                    this.error = Some(SharedString::from(t!("file_compare.same_file_error")));
                    cx.notify();
                    return;
                }
                window.close_dialog(cx);
                handler(endpoint, window, cx);
            });
        })
        .detach();
    }

    fn render_mode_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let same_host_enabled = self.same_host_service.is_some();
        let tab_btn = |id: &'static str,
                       tab: TargetTab,
                       label: SharedString,
                       enabled: bool,
                       cx: &mut Context<Self>| {
            let active = self.tab == tab;
            div()
                .id(id)
                .flex_1()
                .h(px(28.))
                .px_2()
                .rounded(cx.theme().radius)
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .when(active, |this| {
                    this.bg(cx.theme().secondary)
                        .font_medium()
                        .text_color(cx.theme().foreground)
                })
                .when(!active && enabled, |this| {
                    this.text_color(cx.theme().muted_foreground)
                        .cursor_pointer()
                        .hover(|s| s.bg(palette::surface(cx)).text_color(cx.theme().foreground))
                })
                .when(!enabled, |this| {
                    this.text_color(palette::idle(cx)).opacity(0.45)
                })
                .when(enabled, |this| {
                    this.on_click(cx.listener(move |this, _, window, cx| {
                        this.set_tab(tab, window, cx);
                    }))
                })
                .child(label)
        };

        h_flex()
            .w_full()
            .gap_1()
            .p(px(3.))
            .rounded(cx.theme().radius)
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
            .child(tab_btn(
                "file-compare-tab-session",
                TargetTab::Session,
                SharedString::from(t!("file_compare.tab_session")),
                true,
                cx,
            ))
            .child(tab_btn(
                "file-compare-tab-same-host",
                TargetTab::SameHost,
                SharedString::from(t!("file_compare.tab_same_host")),
                same_host_enabled,
                cx,
            ))
            .child(tab_btn(
                "file-compare-tab-local",
                TargetTab::Local,
                SharedString::from(t!("file_compare.tab_local")),
                true,
                cx,
            ))
    }
}

impl Render for FileCompareDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let size_text = self.source.size.map(human_size);
        let source_icon = if self.source.is_local {
            Icon::new(AppIcon::Laptop).text_color(palette::teal())
        } else {
            Icon::new(AppIcon::Server).text_color(palette::sky())
        };

        v_flex()
            .w_full()
            .gap_3()
            .py_2()
            .when(self.purpose == DialogPurpose::NewCompare, |this| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(t!("file_compare.left_source_label"))),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_2p5()
                                .py_2()
                                .rounded(cx.theme().radius)
                                .bg(palette::surface(cx))
                                .border_1()
                                .border_color(cx.theme().border)
                                .child(
                                    h_flex()
                                        .min_w_0()
                                        .items_center()
                                        .gap_1p5()
                                        .text_xs()
                                        .child(source_icon.with_size(px(13.)).flex_shrink_0())
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .font_semibold()
                                                .text_color(cx.theme().foreground)
                                                .child(self.source.host_name.clone()),
                                        )
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_color(cx.theme().muted_foreground)
                                                .child(self.source.path.clone()),
                                        ),
                                )
                                .when_some(size_text, |row, size| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_xs()
                                            .text_color(palette::idle(cx))
                                            .child(size),
                                    )
                                }),
                        ),
                )
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(match self.purpose {
                                DialogPurpose::NewCompare => t!("file_compare.right_target_label"),
                                DialogPurpose::ReplaceSide => {
                                    t!("file_compare.replace_target_label")
                                }
                            })),
                    )
                    .child(self.render_mode_tabs(cx)),
            )
            .when(self.tab == TargetTab::Session, |this| {
                if self.targets.is_empty() {
                    this.child(
                        div()
                            .p_3()
                            .rounded(cx.theme().radius)
                            .bg(palette::surface(cx))
                            .border_1()
                            .border_color(cx.theme().border)
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(SharedString::from(t!("file_compare.no_sessions"))),
                    )
                } else {
                    this.child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(SharedString::from(t!("file_compare.session_label"))),
                            )
                            .child(Select::new(&self.select).w_full()),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(SharedString::from(t!(
                                        "file_compare.remote_path_label"
                                    ))),
                            )
                            .child(Input::new(&self.session_path).w_full())
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette::idle(cx))
                                    .child(SharedString::from(t!(
                                        "file_compare.session_path_hint"
                                    ))),
                            ),
                    )
                }
            })
            .when(self.tab == TargetTab::SameHost, |this| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(t!("file_compare.current_host_label"))),
                        )
                        .child(
                            h_flex()
                                .h(px(32.))
                                .px_2p5()
                                .gap_1p5()
                                .items_center()
                                .rounded(cx.theme().radius)
                                .bg(palette::surface(cx))
                                .border_1()
                                .border_color(cx.theme().border)
                                .text_xs()
                                .child(
                                    div()
                                        .size(px(6.))
                                        .rounded_full()
                                        .bg(palette::sky())
                                        .flex_shrink_0(),
                                )
                                .child(
                                    div()
                                        .font_medium()
                                        .text_color(cx.theme().foreground)
                                        .child(self.source.host_name.clone()),
                                )
                                .child(
                                    div()
                                        .text_color(palette::idle(cx))
                                        .child(SharedString::from(t!(
                                            "file_compare.current_host_suffix"
                                        ))),
                                ),
                        ),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(t!("file_compare.remote_path_label"))),
                        )
                        .child(Input::new(&self.same_host_path).w_full())
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette::idle(cx))
                                .child(SharedString::from(t!(
                                    "file_compare.same_host_path_hint"
                                ))),
                        ),
                )
            })
            .when(self.tab == TargetTab::Local, |this| {
                this.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(t!("file_compare.local_path_label"))),
                        )
                        .child(
                            h_flex()
                                .w_full()
                                .gap_1p5()
                                .items_center()
                                .child(div().flex_1().min_w_0().child(Input::new(&self.local_path).w_full()))
                                .child(
                                    Button::new("file-compare-browse")
                                        .outline()
                                        .small()
                                        .label(t!("file_compare.browse"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.browse_local_file(window, cx);
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette::idle(cx))
                                .child(SharedString::from(t!("file_compare.local_path_hint"))),
                        ),
                )
            })
            .when(self.connecting, |this| {
                this.child(
                    div()
                        .text_xs()
                        .text_color(palette::teal())
                        .child(SharedString::from(t!("file_compare.connecting"))),
                )
            })
            .when_some(self.error.clone(), |this, reason| {
                this.child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap_1p5()
                        .p_2()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().danger.opacity(0.12))
                        .border_1()
                        .border_color(cx.theme().danger.opacity(0.3))
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .with_size(px(12.))
                                .flex_shrink_0(),
                        )
                        .child(div().min_w_0().child(reason)),
                )
            })
    }
}

fn render_header(purpose: DialogPurpose, cx: &App) -> gpui_kit::Div {
    let (title, subtitle) = match purpose {
        DialogPurpose::NewCompare => (t!("file_compare.title"), t!("file_compare.subtitle")),
        DialogPurpose::ReplaceSide => (
            t!("file_compare.replace_title"),
            t!("file_compare.replace_subtitle"),
        ),
    };
    h_flex()
        .items_center()
        .gap_2p5()
        .child(
            div()
                .size(px(28.))
                .rounded(cx.theme().radius)
                .bg(palette::teal().opacity(0.14))
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(
                    Icon::new(AppIcon::FileDiff)
                        .with_size(px(15.))
                        .text_color(palette::teal()),
                ),
        )
        .child(
            v_flex()
                .min_w_0()
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .text_color(cx.theme().foreground)
                        .child(SharedString::from(title)),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(subtitle)),
                ),
        )
}

fn basename(path: &str) -> SharedString {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let name = trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path);
    SharedString::from(name.to_string())
}

/// 同名会话在下拉里补上登录信息与序号，确保选项标签唯一。
fn unique_target_labels(targets: &[(SharedString, SharedString)]) -> Vec<SharedString> {
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for (name, login) in targets {
        let base = if login.is_empty() {
            name.to_string()
        } else {
            format!("{name}  ({login})")
        };
        *counts.entry(base).or_default() += 1;
    }
    let mut seen = std::collections::HashMap::<String, usize>::new();
    targets
        .iter()
        .map(|(name, login)| {
            let base = if login.is_empty() {
                name.to_string()
            } else {
                format!("{name}  ({login})")
            };
            if counts.get(&base).copied().unwrap_or(0) <= 1 {
                SharedString::from(base)
            } else {
                let n = seen.entry(base.clone()).or_default();
                *n += 1;
                SharedString::from(format!("{base} #{n}"))
            }
        })
        .collect()
}
