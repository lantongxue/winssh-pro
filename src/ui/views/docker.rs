//! 右栏容器管理面板（`DockerView`，视觉稿见 `design/sketches/docker_v2.html`）。
//!
//! 整栏落在单一通透的 `sidebar` 底色上，自上而下四段：极简无底边标题行、
//! 下划线主导航（容器 / 镜像，Swarm Manager 自动浮现服务 / 节点）、一体化搜索与
//! 无边框轻筛选区、圆角定高列表、以及 30px 底部轻盈状态栏。
//!
//! 跟着中心区活动的 SSH 会话走，视图实体常驻在终端标签页里：连上时宿主
//! [`DockerView::bind`] 把 [`DockerService`] 接进来，右栏看着这一页时起 3s 一跳
//! 的心跳拉列表，收起就停。界面只认服务层，不知道 russh / bollard / tar 的存在。
//!
//! 单击容器行在中心区打开详情标签页；悬停只露安全高频操作（运行态：终端 / 日志 / `⋯`；
//! 停机态：启动 / 日志 / `⋯`），停止与删除收进 `⋯` 菜单与右键菜单，避免滑过误触。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    VirtualListScrollHandle, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    menu::ContextMenuExt as _,
    scroll::ScrollableElement as _,
    v_flex, v_virtual_list,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, EventEmitter, Hsla,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels, Render,
    SharedString, Size, StatefulInteractiveElement as _, Styled as _, Task, Window, div,
    prelude::FluentBuilder as _, px, rgb, size, transparent_black,
};

use crate::docker::{
    ConnectError, ContainerState, ContainerSummary, EngineInfo, ImageSummary, NodeAvailability,
    NodeRole, NodeSummary, PortMapping, ServiceMode, ServiceSummary, SwarmStatus,
};
use crate::host::Host;
use crate::service::DockerService;
use crate::ssh::SshSession;
use crate::ui::{
    Workspace,
    dialogs::{DockerConfirmDialog, DockerPullDialog},
    menus::{DockerContainerAction, DockerContainerActionHandler, DockerContainerMenu},
    panels::{ContainerDetailTab, DockerContainerPanel, DockerNodePanel, DockerServicePanel},
    theme::{AppIcon, palette},
    views::right_collapse_button,
};
use rust_i18n::t;

/// 列表多久拉一次。只在右栏看着这一页时跑。
const REFRESH: std::time::Duration = std::time::Duration::from_secs(3);
/// 顶部标题栏高度（无下边框，直接衔接导航栏）。
const HEADER_HEIGHT: Pixels = px(40.);
/// 一级下划线导航栏高度。
const NAV_HEIGHT: Pixels = px(32.);
/// 底部状态栏高度。
const FOOTER_HEIGHT: Pixels = px(30.);
/// 标题与工具按钮图标尺寸。
const ICON: Pixels = px(14.);
/// 容器行定高（两行排版，舒展易点）。
const ROW_HEIGHT: Pixels = px(58.);
/// 镜像行定高。
const IMAGE_ROW_HEIGHT: Pixels = px(54.);
/// 服务行定高。
const SERVICE_ROW_HEIGHT: Pixels = px(58.);
/// 节点行定高。
const NODE_ROW_HEIGHT: Pixels = px(56.);
/// 虚拟列表行间呼吸缝。
const ROW_GAP: Pixels = px(2.);
/// 行内悬停动作组名。
const ROW_GROUP: &str = "docker-row";

/// 虚拟列表里缓存的一行（四个子页统一走同一套定高虚拟滚动）。
enum DockerRow {
    Container(ContainerSummary),
    Image(ImageSummary),
    Service(ServiceSummary),
    Node(NodeSummary),
}

impl DockerRow {
    fn slot_height(&self) -> Pixels {
        match self {
            Self::Container(_) => ROW_HEIGHT + ROW_GAP,
            Self::Image(_) => IMAGE_ROW_HEIGHT + ROW_GAP,
            Self::Service(_) => SERVICE_ROW_HEIGHT + ROW_GAP,
            Self::Node(_) => NODE_ROW_HEIGHT + ROW_GAP,
        }
    }
}

/// Docker 页往外发的事件。宿主（终端面板）接住：通知弹出来、详情挂进中心区。
pub enum DockerViewEvent {
    Notify(SharedString),
    /// 点容器行建好的详情面板，交给宿主挂成中心区标签页。
    OpenDetail(Entity<DockerContainerPanel>),
    /// 点服务行建好的服务详情面板。
    OpenService(Entity<DockerServicePanel>),
    /// 点节点行建好的节点详情面板。
    OpenNode(Entity<DockerNodePanel>),
}

impl EventEmitter<DockerViewEvent> for DockerView {}

/// 右栏 Docker 页当前看哪一段。服务 / 节点仅 Swarm Manager 时出现。
#[derive(Clone, Copy, PartialEq, Eq)]
enum DockerTab {
    Containers,
    Images,
    Services,
    Nodes,
}

impl DockerTab {
    fn search_placeholder(self) -> SharedString {
        match self {
            Self::Containers => t!("docker.search.placeholder"),
            Self::Images => t!("docker.search.images_placeholder"),
            Self::Services => t!("docker.search.services_placeholder"),
            Self::Nodes => t!("docker.search.nodes_placeholder"),
        }
        .into()
    }
}

/// 容器列表的状态筛子。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ContainerFilter {
    All,
    Running,
    Stopped,
}

/// 右栏里的 Docker 容器管理视图。
pub struct DockerView {
    host: Host,
    service: Option<DockerService>,
    engine: Option<EngineInfo>,
    error: Option<ConnectError>,
    containers: Vec<ContainerSummary>,
    images: Vec<ImageSummary>,
    services: Vec<ServiceSummary>,
    nodes: Vec<NodeSummary>,
    swarm: SwarmStatus,
    tab: DockerTab,
    filter: ContainerFilter,
    /// 服务按栈筛（空串=全部）。
    stack_filter: SharedString,
    /// 节点按角色筛（空串=全部 / manager / worker）。
    node_filter: SharedString,
    /// 最近在中心区打开详情的容器名，用于在列表里标出柔和选中态。
    selected_container: Option<SharedString>,
    /// 经过筛选与排序后的虚拟列表缓存行，只在数据/筛子变化时重建，悬停零重算。
    rows: Vec<DockerRow>,
    /// 与 [`Self::rows`] 一一对应的行高表，交给 `v_virtual_list` 算滚动区间。
    row_sizes: Rc<Vec<Size<Pixels>>>,
    list_scroll: VirtualListScrollHandle,
    search: Entity<InputState>,
    refresh: Option<Task<()>>,
    /// 这条会话的 SSH 连接，传给详情标签页内嵌容器终端用。
    session: Option<SshSession>,
}

impl DockerView {
    pub(crate) fn new(
        host: Host,
        service: Option<DockerService>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(DockerTab::Containers.search_placeholder())
        });
        cx.subscribe(&search, |this, _, _: &InputEvent, cx| this.rebuild_rows(cx))
            .detach();
        Self {
            host,
            service,
            engine: None,
            error: None,
            containers: Vec::new(),
            images: Vec::new(),
            services: Vec::new(),
            nodes: Vec::new(),
            swarm: SwarmStatus::default(),
            tab: DockerTab::Containers,
            filter: ContainerFilter::All,
            stack_filter: SharedString::default(),
            node_filter: SharedString::default(),
            selected_container: None,
            rows: Vec::new(),
            row_sizes: Rc::new(Vec::new()),
            list_scroll: VirtualListScrollHandle::new(),
            search,
            refresh: None,
            session: None,
        }
    }

    /// 会话连上了：接进服务与连接，清掉旧状态，立刻拉一次。
    pub(crate) fn bind(
        &mut self,
        host: Host,
        service: DockerService,
        session: SshSession,
        cx: &mut Context<Self>,
    ) {
        self.host = host;
        self.service = Some(service);
        self.session = Some(session);
        self.engine = None;
        self.error = None;
        self.containers.clear();
        self.images.clear();
        self.services.clear();
        self.nodes.clear();
        self.swarm = SwarmStatus::default();
        self.selected_container = None;
        self.rebuild_rows(cx);
        self.kick(cx);
    }

    /// 重拨期间摘掉旧连接，不让详情页继续拿已断开的连接开容器终端。
    pub(crate) fn unbind(&mut self, cx: &mut Context<Self>) {
        self.service = None;
        self.session = None;
        self.engine = None;
        self.error = None;
        self.containers.clear();
        self.images.clear();
        self.services.clear();
        self.nodes.clear();
        self.swarm = SwarmStatus::default();
        self.selected_container = None;
        self.rebuild_rows(cx);
    }

    /// 右栏开始 / 停止看这一页。看着时起心跳，不看就丢掉。
    pub(crate) fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible == self.refresh.is_some() {
            return;
        }
        self.refresh = visible.then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    if this.update(cx, |this, cx| this.kick(cx)).is_err() {
                        return;
                    }
                    cx.background_executor().timer(REFRESH).await;
                }
            })
        });
        if visible {
            self.kick(cx);
        }
        cx.notify();
    }

    /// 拉一次引擎信息 + 当前段的数据。失败按 [`ConnectError`] 落到错误态。
    fn kick(&mut self, cx: &mut Context<Self>) {
        let Some(service) = self.service.clone() else {
            return;
        };
        let tab = self.tab;
        cx.spawn(async move |this, cx| {
            enum Fetched {
                Containers(Vec<ContainerSummary>),
                Images(Vec<ImageSummary>),
                Services(Vec<ServiceSummary>),
                Nodes(Vec<NodeSummary>),
                Failed,
            }
            let engine = service.connect().await;
            let swarm = match &engine {
                Ok(_) => service.swarm_status().await.unwrap_or_default(),
                Err(_) => SwarmStatus::default(),
            };
            let data = match (&engine, tab) {
                (Ok(_), DockerTab::Containers) => match service.list_containers().await {
                    Ok(list) => Fetched::Containers(list),
                    Err(_) => Fetched::Failed,
                },
                (Ok(_), DockerTab::Images) => match service.list_images().await {
                    Ok(list) => Fetched::Images(list),
                    Err(_) => Fetched::Failed,
                },
                (Ok(_), DockerTab::Services) => match service.list_services().await {
                    Ok(list) => Fetched::Services(list),
                    Err(_) => Fetched::Failed,
                },
                (Ok(_), DockerTab::Nodes) => match service.list_nodes().await {
                    Ok(list) => Fetched::Nodes(list),
                    Err(_) => Fetched::Failed,
                },
                (Err(_), _) => Fetched::Failed,
            };
            this.update(cx, |this, cx| {
                match engine {
                    Ok(info) => {
                        this.engine = Some(info);
                        this.error = None;
                    }
                    Err(error) => {
                        this.error = Some(error);
                        this.engine = None;
                    }
                }
                this.swarm = swarm;
                if !this.swarm.manager && matches!(this.tab, DockerTab::Services | DockerTab::Nodes)
                {
                    this.tab = DockerTab::Containers;
                }
                match data {
                    Fetched::Containers(list) => this.containers = list,
                    Fetched::Images(list) => this.images = list,
                    Fetched::Services(list) => this.services = list,
                    Fetched::Nodes(list) => this.nodes = list,
                    Fetched::Failed => {}
                }
                this.rebuild_rows(cx);
            })
            .ok();
        })
        .detach();
    }

    fn set_tab(&mut self, tab: DockerTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.list_scroll = VirtualListScrollHandle::new();
        self.search.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.set_placeholder(tab.search_placeholder(), window, cx);
        });
        self.rebuild_rows(cx);
        self.kick(cx);
    }

    /// 根据当前 Tab、筛子与搜索词重建虚拟列表行快照与定高表。
    fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let rows: Vec<DockerRow> = match self.tab {
            DockerTab::Containers => self
                .filtered_containers(cx)
                .into_iter()
                .map(DockerRow::Container)
                .collect(),
            DockerTab::Images => self
                .filtered_images(cx)
                .into_iter()
                .map(DockerRow::Image)
                .collect(),
            DockerTab::Services => self
                .filtered_services(cx)
                .into_iter()
                .map(DockerRow::Service)
                .collect(),
            DockerTab::Nodes => self
                .filtered_nodes(cx)
                .into_iter()
                .map(DockerRow::Node)
                .collect(),
        };
        self.row_sizes = Rc::new(
            rows.iter()
                .map(|row| size(px(0.), row.slot_height()))
                .collect(),
        );
        self.rows = rows;
        cx.notify();
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(ix) else {
            return div().into_any_element();
        };
        let slot_h = row.slot_height();
        let inner = match row {
            DockerRow::Container(c) => self.render_container_row(c, cx),
            DockerRow::Image(i) => self.render_image_row(i, cx),
            DockerRow::Service(s) => self.render_service_row(s, cx),
            DockerRow::Node(n) => self.render_node_row(n, cx),
        };
        div()
            .w_full()
            .h(slot_h)
            .pb(ROW_GAP)
            .child(inner)
            .into_any_element()
    }

    fn query(&self, cx: &App) -> String {
        self.search.read(cx).value().trim().to_lowercase()
    }

    fn filtered_containers(&self, cx: &App) -> Vec<ContainerSummary> {
        let query = self.query(cx);
        let mut containers: Vec<ContainerSummary> = self
            .containers
            .iter()
            .filter(|c| match self.filter {
                ContainerFilter::All => true,
                ContainerFilter::Running => {
                    c.state.is_running() || c.state == ContainerState::Paused
                }
                ContainerFilter::Stopped => c.state.is_stopped(),
            })
            .filter(|c| {
                query.is_empty()
                    || c.name.to_lowercase().contains(&query)
                    || c.image.to_lowercase().contains(&query)
                    || c.ports
                        .iter()
                        .any(|p| p.host_port.to_string().contains(&query))
            })
            .cloned()
            .collect();
        // 运行中排前面，暂停次之，已停止垫底；同一档保持 Docker 返回顺序。
        containers.sort_by_key(|c| match c.state {
            ContainerState::Running | ContainerState::Restarting => 0,
            ContainerState::Paused => 1,
            _ => 2,
        });
        containers
    }

    fn filtered_images(&self, cx: &App) -> Vec<ImageSummary> {
        let query = self.query(cx);
        self.images
            .iter()
            .filter(|i| {
                query.is_empty()
                    || i.tags.iter().any(|tag| tag.to_lowercase().contains(&query))
                    || i.id.to_lowercase().contains(&query)
            })
            .cloned()
            .collect()
    }

    fn filtered_services(&self, cx: &App) -> Vec<ServiceSummary> {
        let query = self.query(cx);
        self.services
            .iter()
            .filter(|s| self.stack_filter.is_empty() || s.stack == self.stack_filter)
            .filter(|s| {
                query.is_empty()
                    || s.name.to_lowercase().contains(&query)
                    || s.image.to_lowercase().contains(&query)
                    || s.stack.to_lowercase().contains(&query)
            })
            .cloned()
            .collect()
    }

    fn filtered_nodes(&self, cx: &App) -> Vec<NodeSummary> {
        let query = self.query(cx);
        self.nodes
            .iter()
            .filter(|n| match self.node_filter.as_ref() {
                "manager" => n.role == NodeRole::Manager,
                "worker" => n.role == NodeRole::Worker,
                _ => true,
            })
            .filter(|n| {
                query.is_empty()
                    || n.hostname.to_lowercase().contains(&query)
                    || n.addr.to_lowercase().contains(&query)
            })
            .cloned()
            .collect()
    }

    fn service_stacks(&self) -> Vec<SharedString> {
        let mut stacks: Vec<SharedString> = Vec::new();
        for s in &self.services {
            if !stacks.iter().any(|x| x == &s.stack) {
                stacks.push(s.stack.clone());
            }
        }
        stacks
    }

    // ─── 动作 ───────────────────────────────────────────────────────────────

    fn open_service(
        &mut self,
        id: SharedString,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = self.service.clone() else {
            return;
        };
        let panel = cx.new(|cx| DockerServicePanel::new(service, id, name, window, cx));
        cx.emit(DockerViewEvent::OpenService(panel));
    }

    fn open_node(
        &mut self,
        id: SharedString,
        hostname: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = self.service.clone() else {
            return;
        };
        let panel = cx.new(|cx| DockerNodePanel::new(service, id, hostname, window, cx));
        cx.emit(DockerViewEvent::OpenNode(panel));
    }

    fn act_node_availability(
        &mut self,
        id: SharedString,
        hostname: SharedString,
        target: NodeAvailability,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let service = self.service.clone();
        let host_for_apply = hostname.clone();
        let apply = Rc::new(move |_force: bool, _window: &mut Window, cx: &mut App| {
            let Some(service) = service.clone() else {
                return;
            };
            let id = id.clone();
            let hostname = host_for_apply.clone();
            view.update(cx, |_this, cx| {
                cx.spawn(async move |this, cx| {
                    let result = service.set_node_availability(&id, target).await;
                    this.update(cx, |this, cx| {
                        if let Err(e) = result {
                            cx.emit(DockerViewEvent::Notify(SharedString::from(format!(
                                "{e:#}"
                            ))));
                        } else {
                            cx.emit(DockerViewEvent::Notify(SharedString::from(t!(
                                "docker.notify.availability",
                                name => hostname,
                                availability => target.as_str(),
                            ))));
                        }
                        this.kick(cx);
                    })
                    .ok();
                })
                .detach();
            })
            .ok();
        });
        if target == NodeAvailability::Drain {
            let body = SharedString::from(t!("docker.confirm.drain.body", name => hostname));
            DockerConfirmDialog::open(
                SharedString::from(t!("docker.confirm.drain.title")),
                body,
                None,
                false,
                apply,
                window,
                cx,
            );
        } else {
            apply(false, window, cx);
        }
    }

    /// 供外部（如进程详情里的所属容器卡片）直接打开指定容器的详情标签页。
    pub(crate) fn open_container_detail(
        &mut self,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_detail(name, ContainerDetailTab::Overview, window, cx);
    }

    fn open_detail(
        &mut self,
        name: SharedString,
        initial_tab: ContainerDetailTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = self.service.clone() else {
            return;
        };
        self.selected_container = Some(name.clone());
        let host = self.host.clone();
        let session = self.session.clone();
        let panel = cx.new(|cx| {
            DockerContainerPanel::new(service, name, host, session, initial_tab, window, cx)
        });
        cx.emit(DockerViewEvent::OpenDetail(panel));
        cx.notify();
    }

    fn start(&mut self, name: SharedString, cx: &mut Context<Self>) {
        self.run_action(
            name.clone(),
            t!("docker.action.start"),
            cx,
            move |service, name| Box::pin(async move { service.start(&name).await }),
        );
    }

    fn restart(&mut self, name: SharedString, cx: &mut Context<Self>) {
        self.run_action(
            name.clone(),
            t!("docker.action.restart"),
            cx,
            move |service, name| Box::pin(async move { service.restart(&name, 10).await }),
        );
    }

    fn stop(&mut self, name: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.entity().downgrade();
        let body = SharedString::from(t!("docker.confirm.stop.body", name => name));
        let target = name.clone();
        DockerConfirmDialog::open(
            SharedString::from(t!("docker.confirm.stop.title")),
            body,
            None,
            false,
            Rc::new(move |_force, _window, cx| {
                view.update(cx, |this, cx| {
                    this.run_action(
                        target.clone(),
                        t!("docker.action.stop"),
                        cx,
                        move |service, name| Box::pin(async move { service.stop(&name, 10).await }),
                    );
                })
                .ok();
            }),
            window,
            cx,
        );
    }

    fn remove_container(
        &mut self,
        name: SharedString,
        running: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let body = SharedString::from(t!("docker.confirm.remove_container.body", name => name));
        let force_label =
            running.then(|| SharedString::from(t!("docker.confirm.remove_container.force")));
        let target = name.clone();
        DockerConfirmDialog::open(
            SharedString::from(t!("docker.confirm.remove_container.title")),
            body,
            force_label,
            true,
            Rc::new(move |force, _window, cx| {
                view.update(cx, |this, cx| {
                    this.run_action(
                        target.clone(),
                        t!("docker.action.remove"),
                        cx,
                        move |service, name| {
                            Box::pin(async move { service.remove(&name, force, false).await })
                        },
                    );
                })
                .ok();
            }),
            window,
            cx,
        );
    }

    fn remove_image(
        &mut self,
        id: SharedString,
        label: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let body = SharedString::from(t!("docker.confirm.remove_image.body", name => label));
        DockerConfirmDialog::open(
            SharedString::from(t!("docker.confirm.remove_image.title")),
            body,
            None,
            true,
            Rc::new(move |_force, _window, cx| {
                view.update(cx, |this, cx| {
                    this.run_action(
                        id.clone(),
                        t!("docker.action.remove"),
                        cx,
                        move |service, name| {
                            Box::pin(async move { service.remove_image(&name, false).await })
                        },
                    );
                })
                .ok();
            }),
            window,
            cx,
        );
    }

    fn run_action(
        &mut self,
        name: SharedString,
        action: impl Into<SharedString>,
        cx: &mut Context<Self>,
        work: impl FnOnce(
            DockerService,
            SharedString,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = anyhow::Result<()>> + Send>,
        > + Send
        + 'static,
    ) {
        let Some(service) = self.service.clone() else {
            return;
        };
        let action: SharedString = action.into();
        cx.spawn(async move |this, cx| {
            let outcome = work(service, name.clone()).await;
            this.update(cx, |this, cx| {
                if let Err(error) = outcome {
                    cx.emit(DockerViewEvent::Notify(SharedString::from(t!(
                        "docker.notify.action_failed",
                        action => action,
                        error => format!("{error:#}"),
                    ))));
                }
                this.kick(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn open_pull(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(service) = self.service.clone() else {
            return;
        };
        let view = cx.entity().downgrade();
        DockerPullDialog::open(
            service,
            Rc::new(move |_window, cx| {
                view.update(cx, |this, cx| this.kick(cx)).ok();
            }),
            window,
            cx,
        );
    }

    fn copy_fix(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(
            "sudo usermod -aG docker $USER".to_owned(),
        ));
        window.push_notification(SharedString::from(t!("docker.notify.copied")), cx);
    }

    fn handle_container_menu_action(
        &mut self,
        name: SharedString,
        full_id: SharedString,
        running: bool,
        action: &DockerContainerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            DockerContainerAction::Start => self.start(name, cx),
            DockerContainerAction::Restart => self.restart(name, cx),
            DockerContainerAction::Stop => self.stop(name, window, cx),
            DockerContainerAction::CopyName => {
                cx.write_to_clipboard(ClipboardItem::new_string(name.to_string()));
                window.push_notification(SharedString::from(t!("docker.notify.copied")), cx);
            }
            DockerContainerAction::CopyId => {
                cx.write_to_clipboard(ClipboardItem::new_string(full_id.to_string()));
                window.push_notification(SharedString::from(t!("docker.notify.copied")), cx);
            }
            DockerContainerAction::Remove => self.remove_container(name, running, window, cx),
        }
    }

    // ─── 渲染 ───────────────────────────────────────────────────────────────

    /// 极简无底边标题行：Docker 图标 + 标题 + 主机名轻标签 + 刷新 / 收起。
    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let connected = self.service.is_some() && self.error.is_none();
        h_flex()
            .flex_shrink_0()
            .h(HEADER_HEIGHT)
            .pl(px(14.))
            .pr(px(10.))
            .items_center()
            .gap(px(8.))
            .child(
                Icon::new(AppIcon::Docker)
                    .with_size(px(16.))
                    .flex_shrink_0()
                    .text_color(palette::teal()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(13.5))
                    .font_semibold()
                    .text_color(cx.theme().sidebar_foreground)
                    .child(SharedString::from(t!("docker.view.title"))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(palette::idle(cx))
                    .child(self.host.name.clone()),
            )
            .child(
                Button::new("docker-refresh")
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(AppIcon::RefreshCw).with_size(ICON))
                    .tooltip(t!("docker.files.refresh"))
                    .disabled(!connected)
                    .on_click(cx.listener(|this, _, _, cx| this.kick(cx))),
            )
            .child(
                right_collapse_button()
                    .on_click(|_, window, cx| Workspace::collapse_session_tools(window, cx)),
            )
            .into_any_element()
    }

    /// 极简下划线主导航：单机为「容器 / 镜像」，Swarm Manager 追加「服务 / 节点 + Swarm 轻标」。
    fn render_nav(&self, cx: &mut Context<Self>) -> AnyElement {
        let swarm_tip = SharedString::from(t!(
            "docker.swarm.badge",
            nodes => self.swarm.nodes,
            managers => self.swarm.managers,
        ));
        h_flex()
            .flex_shrink_0()
            .h(NAV_HEIGHT)
            .px(px(12.))
            .items_stretch()
            .gap(px(4.))
            .border_b_1()
            .border_color(hairline(cx))
            .child(self.nav_tab(
                "docker-tab-containers",
                t!("docker.tab.containers"),
                self.containers.len(),
                self.tab == DockerTab::Containers,
                DockerTab::Containers,
                cx,
            ))
            .child(self.nav_tab(
                "docker-tab-images",
                t!("docker.tab.images"),
                self.images.len(),
                self.tab == DockerTab::Images,
                DockerTab::Images,
                cx,
            ))
            .when(self.swarm.manager, |this| {
                this.child(self.nav_tab(
                    "docker-tab-services",
                    t!("docker.tab.services"),
                    self.services.len(),
                    self.tab == DockerTab::Services,
                    DockerTab::Services,
                    cx,
                ))
                .child(self.nav_tab(
                    "docker-tab-nodes",
                    t!("docker.tab.nodes"),
                    self.nodes.len(),
                    self.tab == DockerTab::Nodes,
                    DockerTab::Nodes,
                    cx,
                ))
                .child(div().flex_1())
                .child(
                    div()
                        .id("docker-swarm-pill")
                        .self_center()
                        .flex_shrink_0()
                        .px(px(7.))
                        .py(px(3.))
                        .rounded_full()
                        .bg(palette::teal().opacity(0.13))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(10.5))
                        .font_medium()
                        .text_color(palette::teal())
                        .tooltip(move |window, cx| {
                            gpui_kit::component::tooltip::Tooltip::new(swarm_tip.clone())
                                .build(window, cx)
                        })
                        .child("Swarm"),
                )
            })
            .into_any_element()
    }

    fn nav_tab(
        &self,
        id: &'static str,
        label: impl Into<SharedString>,
        count: usize,
        on: bool,
        tab: DockerTab,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let fg = cx.theme().sidebar_foreground;
        h_flex()
            .id(id)
            .relative()
            .flex_shrink_0()
            .h_full()
            .px(px(8.))
            .items_center()
            .gap(px(5.))
            .text_size(px(12.5))
            .font_medium()
            .text_color(if on { fg } else { palette::idle(cx) })
            .hover(move |style| style.text_color(fg))
            .cursor_pointer()
            .child(label.into())
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(10.5))
                    .text_color(if on {
                        palette::idle(cx)
                    } else {
                        cx.theme().muted_foreground.opacity(0.55)
                    })
                    .child(count.to_string()),
            )
            .when(on, |this| {
                this.child(
                    div()
                        .absolute()
                        .left(px(4.))
                        .right(px(4.))
                        .bottom_0()
                        .h(px(2.))
                        .rounded_t(px(2.))
                        .bg(palette::blue()),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| this.set_tab(tab, window, cx)))
    }

    /// 搜索框 ＋ 极轻无边框次级条（与主体同底色，仅底缘 1px 细线分隔列表）。
    fn render_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let subrow: AnyElement = match self.tab {
            DockerTab::Containers => {
                let running = self
                    .containers
                    .iter()
                    .filter(|c| c.state.is_running() || c.state == ContainerState::Paused)
                    .count();
                let stopped = self
                    .containers
                    .iter()
                    .filter(|c| c.state.is_stopped())
                    .count();
                h_flex()
                    .items_center()
                    .gap(px(3.))
                    .child(self.filter_pill(
                        "docker-filter-all",
                        t!("docker.filter.all"),
                        self.containers.len(),
                        self.filter == ContainerFilter::All,
                        cx.listener(|this, _, _, cx| {
                            this.filter = ContainerFilter::All;
                            this.rebuild_rows(cx);
                        }),
                        cx,
                    ))
                    .child(self.filter_pill(
                        "docker-filter-running",
                        t!("docker.filter.running"),
                        running,
                        self.filter == ContainerFilter::Running,
                        cx.listener(|this, _, _, cx| {
                            this.filter = ContainerFilter::Running;
                            this.rebuild_rows(cx);
                        }),
                        cx,
                    ))
                    .child(self.filter_pill(
                        "docker-filter-stopped",
                        t!("docker.filter.stopped"),
                        stopped,
                        self.filter == ContainerFilter::Stopped,
                        cx.listener(|this, _, _, cx| {
                            this.filter = ContainerFilter::Stopped;
                            this.rebuild_rows(cx);
                        }),
                        cx,
                    ))
                    .into_any_element()
            }
            DockerTab::Images => {
                let total: u64 = self.images.iter().map(|i| i.size).sum();
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        Button::new("docker-pull")
                            .custom(brand_primary_variant(cx))
                            .h(px(26.))
                            .px(px(10.))
                            .rounded(px(6.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(5.))
                                    .text_size(px(12.))
                                    .font_medium()
                                    .child(Icon::new(IconName::Plus).with_size(px(12.)))
                                    .child(SharedString::from(t!("docker.pull.title"))),
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_pull(window, cx)),
                            ),
                    )
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(11.))
                            .text_color(palette::idle(cx))
                            .child(SharedString::from(t!(
                                "docker.images.total_size",
                                size => human_size(total)
                            ))),
                    )
                    .into_any_element()
            }
            DockerTab::Services => {
                let stacks = self.service_stacks();
                let mut bar = h_flex().items_center().gap(px(3.)).flex_wrap();
                bar = bar.child(self.filter_pill(
                    "docker-stack-all",
                    t!("docker.filter.all"),
                    self.services.len(),
                    self.stack_filter.is_empty(),
                    cx.listener(|this, _, _, cx| {
                        this.stack_filter = SharedString::default();
                        this.rebuild_rows(cx);
                    }),
                    cx,
                ));
                for stack in stacks {
                    let label = if stack.is_empty() {
                        SharedString::from(t!("docker.stack.none"))
                    } else {
                        stack.clone()
                    };
                    let count = self.services.iter().filter(|s| s.stack == stack).count();
                    let id = SharedString::from(format!(
                        "docker-stack-{}",
                        if stack.is_empty() {
                            "_none"
                        } else {
                            stack.as_ref()
                        }
                    ));
                    let target = stack.clone();
                    bar = bar.child(self.filter_pill(
                        id,
                        label,
                        count,
                        self.stack_filter == stack,
                        cx.listener(move |this, _, _, cx| {
                            this.stack_filter = target.clone();
                            this.rebuild_rows(cx);
                        }),
                        cx,
                    ));
                }
                bar.into_any_element()
            }
            DockerTab::Nodes => {
                let managers = self
                    .nodes
                    .iter()
                    .filter(|n| n.role == NodeRole::Manager)
                    .count();
                let workers = self
                    .nodes
                    .iter()
                    .filter(|n| n.role == NodeRole::Worker)
                    .count();
                h_flex()
                    .items_center()
                    .gap(px(3.))
                    .child(self.filter_pill(
                        "docker-node-all",
                        t!("docker.filter.all"),
                        self.nodes.len(),
                        self.node_filter.is_empty(),
                        cx.listener(|this, _, _, cx| {
                            this.node_filter = SharedString::default();
                            this.rebuild_rows(cx);
                        }),
                        cx,
                    ))
                    .child(self.filter_pill(
                        "docker-node-manager",
                        t!("docker.filter.manager"),
                        managers,
                        self.node_filter.as_ref() == "manager",
                        cx.listener(|this, _, _, cx| {
                            this.node_filter = SharedString::from("manager");
                            this.rebuild_rows(cx);
                        }),
                        cx,
                    ))
                    .child(self.filter_pill(
                        "docker-node-worker",
                        t!("docker.filter.worker"),
                        workers,
                        self.node_filter.as_ref() == "worker",
                        cx.listener(|this, _, _, cx| {
                            this.node_filter = SharedString::from("worker");
                            this.rebuild_rows(cx);
                        }),
                        cx,
                    ))
                    .into_any_element()
            }
        };

        v_flex()
            .flex_shrink_0()
            .px(px(12.))
            .pt(px(10.))
            .pb(px(9.))
            .gap(px(8.))
            .border_b_1()
            .border_color(hairline(cx))
            .child(
                Input::new(&self.search)
                    .small()
                    .cleanable(true)
                    .prefix(
                        Icon::new(IconName::Search)
                            .with_size(px(13.))
                            .text_color(palette::idle(cx)),
                    )
                    .w_full()
                    .bg(palette::surface(cx)),
            )
            .child(subrow)
            .into_any_element()
    }

    /// 无边框轻量筛选胶囊：选中态用柔和实色胶囊替代生硬蓝框。
    fn filter_pill(
        &self,
        id: impl Into<gpui_kit::ElementId>,
        label: impl Into<SharedString>,
        count: usize,
        selected: bool,
        on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> impl IntoElement {
        let fg = cx.theme().sidebar_foreground;
        let idle = palette::idle(cx);
        let selected_bg = row_selected_bg(cx);
        let hover_bg = palette::surface(cx);
        h_flex()
            .id(id)
            .h(px(24.))
            .px(px(9.))
            .items_center()
            .gap(px(5.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |this| this.bg(selected_bg).text_color(fg))
            .when(!selected, |this| {
                this.text_color(idle)
                    .hover(move |style| style.bg(hover_bg).text_color(fg))
            })
            .text_size(px(12.))
            .font_medium()
            .child(label.into())
            .child(
                div()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(10.5))
                    .text_color(if selected {
                        idle
                    } else {
                        cx.theme().muted_foreground.opacity(0.55)
                    })
                    .child(count.to_string()),
            )
            .on_click(on_click)
    }

    fn render_container_row(&self, c: &ContainerSummary, cx: &mut Context<Self>) -> AnyElement {
        let name = c.name.clone();
        let dot = state_color(c.state, c.exit_code, cx);
        let running = c.state.is_running();
        let stopped = c.state.is_stopped();
        let selected = self.selected_container.as_ref() == Some(&c.name);
        let hover_bg = row_hover_bg(cx);
        let selected_bg = row_selected_bg(cx);
        let action_bg = if selected { selected_bg } else { hover_bg };

        let compact = compact_status(c.state, &c.status, c.exit_code);
        let warn_status = c.state == ContainerState::Paused
            || (c.state == ContainerState::Exited && c.exit_code.unwrap_or(0) != 0);
        let port_chip = format_port_chip(&c.ports);

        let name_for_detail = name.clone();
        let name_for_start = name.clone();
        let name_for_logs = name.clone();
        let name_for_shell = name.clone();

        let view_weak = cx.entity().downgrade();
        let menu_name = name.clone();
        let menu_full_id = c.full_id.clone();
        let menu_handler: DockerContainerActionHandler = Rc::new(move |action, window, cx| {
            let name = menu_name.clone();
            let full_id = menu_full_id.clone();
            let action = *action;
            view_weak
                .update(cx, |this, cx| {
                    this.handle_container_menu_action(name, full_id, running, &action, window, cx);
                })
                .ok();
        });
        let ctx_handler = menu_handler.clone();

        let play_variant = ButtonCustomVariant::new(cx)
            .color(transparent_black())
            .foreground(palette::green())
            .hover(palette::green().opacity(0.14))
            .active(palette::green().opacity(0.22));
        let quiet_variant = ButtonCustomVariant::new(cx)
            .color(transparent_black())
            .foreground(palette::idle(cx))
            .hover(palette::surface_strong(cx))
            .active(palette::surface_strong(cx));

        div()
            .id(SharedString::from(format!("docker-container-{}", c.id)))
            .group(ROW_GROUP)
            .relative()
            .h(ROW_HEIGHT)
            .pl(px(11.))
            .pr(px(10.))
            .rounded(px(7.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(4.))
            .cursor_pointer()
            .when(selected, |this| this.bg(selected_bg))
            .when(!selected, |this| {
                this.hover(move |style| style.bg(hover_bg))
            })
            .when(selected, |this| {
                this.child(
                    div()
                        .absolute()
                        .left(px(2.))
                        .top(px(12.))
                        .bottom(px(12.))
                        .w(px(2.5))
                        .rounded_full()
                        .bg(palette::blue()),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_detail(
                    name_for_detail.clone(),
                    ContainerDetailTab::Overview,
                    window,
                    cx,
                );
            }))
            .child(
                h_flex()
                    .relative()
                    .h(px(20.))
                    .items_center()
                    .gap(px(8.))
                    .child(div().size(px(8.)).rounded_full().flex_shrink_0().bg(dot))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(if stopped {
                                cx.theme().sidebar_foreground.opacity(0.75)
                            } else {
                                cx.theme().sidebar_foreground
                            })
                            .child(name.clone()),
                    )
                    // 悬停出的安全高频动作组：实色不透明底避免透底色差，
                    // 停止与删除收进 `⋯` 菜单，滑过零误触。
                    .child(
                        h_flex()
                            .absolute()
                            .right(px(-2.))
                            .h(px(24.))
                            .items_center()
                            .gap(px(2.))
                            .pl(px(8.))
                            .rounded(px(6.))
                            .bg(action_bg)
                            .invisible()
                            .group_hover(ROW_GROUP, |style| style.visible())
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .when(running, |this| {
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "docker-row-term-{}",
                                        c.id
                                    )))
                                    .custom(quiet_variant)
                                    .xsmall()
                                    .icon(Icon::new(AppIcon::Terminal).with_size(px(13.)))
                                    .tooltip(t!("docker.action.terminal"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.open_detail(
                                            name_for_shell.clone(),
                                            ContainerDetailTab::Terminal,
                                            window,
                                            cx,
                                        );
                                    })),
                                )
                            })
                            .when(stopped, |this| {
                                this.child(
                                    Button::new(SharedString::from(format!(
                                        "docker-row-start-{}",
                                        c.id
                                    )))
                                    .custom(play_variant)
                                    .xsmall()
                                    .icon(Icon::new(IconName::Play).with_size(px(13.)))
                                    .tooltip(t!("docker.action.start"))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.start(name_for_start.clone(), cx);
                                    })),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!(
                                    "docker-row-logs-{}",
                                    c.id
                                )))
                                .custom(quiet_variant)
                                .xsmall()
                                .icon(Icon::new(IconName::FileText).with_size(px(13.)))
                                .tooltip(t!("docker.action.logs"))
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.open_detail(
                                            name_for_logs.clone(),
                                            ContainerDetailTab::Logs,
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                DockerContainerMenu::new(
                                    SharedString::from(format!("docker-row-more-{}", c.id)),
                                    running,
                                    stopped,
                                )
                                .transparent()
                                .on_action(
                                    move |action, window, cx| menu_handler(action, window, cx),
                                ),
                            ),
                    )
                    // 常态右侧精简状态；悬停时隐去让动作组平滑覆盖。
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(11.))
                            .text_color(if warn_status {
                                palette::amber()
                            } else {
                                palette::idle(cx)
                            })
                            .group_hover(ROW_GROUP, |style| style.invisible())
                            .child(compact),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .pl(px(16.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(palette::idle(cx))
                            .child(c.image.clone()),
                    )
                    .when_some(port_chip, |this, ports| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .bg(palette::surface(cx))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(px(10.5))
                                .text_color(palette::idle(cx))
                                .child(ports),
                        )
                    }),
            )
            .context_menu(DockerContainerMenu::items(
                running,
                stopped,
                Some(ctx_handler),
            ))
            .into_any_element()
    }

    fn render_image_row(&self, image: &ImageSummary, cx: &mut Context<Self>) -> AnyElement {
        let (repo, tag) = split_image_tag(image);
        let full_label = image
            .tags
            .first()
            .cloned()
            .unwrap_or_else(|| SharedString::from("<none>:<none>"));
        let id = image.full_id.clone();
        let hover_bg = row_hover_bg(cx);
        let in_use = image.containers > 0;
        let usage_text = if in_use {
            SharedString::from(t!("docker.images.used_by", count => image.containers))
        } else {
            SharedString::from(t!("docker.images.unused"))
        };
        let delete_tip = if in_use {
            SharedString::from(t!("docker.images.in_use_tooltip"))
        } else {
            SharedString::from(t!("docker.action.remove"))
        };

        let danger_variant = ButtonCustomVariant::new(cx)
            .color(transparent_black())
            .foreground(palette::idle(cx))
            .hover(cx.theme().danger.opacity(0.14))
            .active(cx.theme().danger.opacity(0.22));

        div()
            .id(SharedString::from(format!("docker-image-{}", image.id)))
            .group(ROW_GROUP)
            .h(IMAGE_ROW_HEIGHT)
            .px(px(10.))
            .rounded(px(7.))
            .flex()
            .items_center()
            .gap(px(8.))
            .hover(move |style| style.bg(hover_bg))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_medium()
                                    .text_color(if image.dangling {
                                        palette::idle(cx)
                                    } else {
                                        cx.theme().sidebar_foreground
                                    })
                                    .child(repo),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.))
                                    .py(px(1.5))
                                    .rounded(px(4.))
                                    .bg(if image.dangling {
                                        palette::amber().opacity(0.14)
                                    } else {
                                        palette::surface(cx)
                                    })
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(10.5))
                                    .text_color(if image.dangling {
                                        palette::amber()
                                    } else {
                                        cx.theme().sidebar_foreground.opacity(0.8)
                                    })
                                    .child(tag),
                            )
                            .child(div().flex_1())
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(11.))
                                    .text_color(palette::idle(cx))
                                    .child(human_size(image.size)),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground.opacity(0.6))
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(image.id.clone()),
                            )
                            .child("·")
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .child(short_time(image.created)),
                            )
                            .child("·")
                            .child(
                                div()
                                    .text_color(if in_use {
                                        palette::teal()
                                    } else {
                                        cx.theme().muted_foreground.opacity(0.6)
                                    })
                                    .child(usage_text),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .invisible()
                    .group_hover(ROW_GROUP, |style| style.visible())
                    .child(
                        Button::new(SharedString::from(format!(
                            "docker-image-remove-{}",
                            image.id
                        )))
                        .custom(danger_variant)
                        .xsmall()
                        .icon(Icon::new(AppIcon::Trash).with_size(px(13.)))
                        .tooltip(delete_tip)
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.remove_image(id.clone(), full_label.clone(), window, cx);
                            },
                        )),
                    ),
            )
            .into_any_element()
    }

    fn render_service_row(&self, s: &ServiceSummary, cx: &mut Context<Self>) -> AnyElement {
        let id = s.id.clone();
        let name = s.name.clone();
        let id_for_open = id.clone();
        let name_for_open = name.clone();
        let id_for_scale = id.clone();
        let name_for_scale = name.clone();
        let desired_for_scale = s.desired;
        let id_for_logs = id.clone();
        let name_for_logs = name.clone();
        let id_for_remove = id.clone();
        let name_for_remove = name.clone();
        let global = s.mode == ServiceMode::Global;
        let mismatch = s.running != s.desired;
        let hover_bg = row_hover_bg(cx);
        let port_chip = format_port_chip(&s.ports);

        div()
            .id(SharedString::from(format!("docker-service-{}", s.id)))
            .group(ROW_GROUP)
            .h(SERVICE_ROW_HEIGHT)
            .px(px(10.))
            .rounded(px(7.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(4.))
            .cursor_pointer()
            .hover(move |style| style.bg(hover_bg))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_service(id_for_open.clone(), name_for_open.clone(), window, cx);
            }))
            .child(
                h_flex()
                    .relative()
                    .h(px(20.))
                    .items_center()
                    .gap(px(7.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(cx.theme().sidebar_foreground)
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.))
                            .px(px(6.))
                            .py(px(1.5))
                            .rounded(px(4.))
                            .bg(if global {
                                palette::coral().opacity(0.14)
                            } else {
                                palette::sky().opacity(0.14)
                            })
                            .text_color(if global {
                                palette::coral()
                            } else {
                                palette::sky()
                            })
                            .group_hover(ROW_GROUP, |style| style.invisible())
                            .child(SharedString::from(if global {
                                "global"
                            } else {
                                "replicated"
                            })),
                    )
                    .child(
                        h_flex()
                            .absolute()
                            .right(px(-2.))
                            .h(px(24.))
                            .items_center()
                            .gap(px(2.))
                            .pl(px(8.))
                            .rounded(px(6.))
                            .bg(hover_bg)
                            .invisible()
                            .group_hover(ROW_GROUP, |style| style.visible())
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                Button::new(SharedString::from(format!(
                                    "docker-svc-scale-{}",
                                    id_for_scale
                                )))
                                .ghost()
                                .xsmall()
                                .disabled(global)
                                .icon(Icon::new(IconName::ArrowUp).with_size(px(13.)))
                                .tooltip(t!("docker.action.scale"))
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        let Some(service) = this.service.clone() else {
                                            return;
                                        };
                                        let panel = cx.entity().downgrade();
                                        crate::ui::dialogs::DockerScaleDialog::open(
                                            service,
                                            id_for_scale.clone(),
                                            name_for_scale.clone(),
                                            desired_for_scale,
                                            Rc::new(move |_w, cx| {
                                                panel.update(cx, |this, cx| this.kick(cx)).ok();
                                            }),
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "docker-svc-logs-{}",
                                    id_for_logs
                                )))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::FileText).with_size(px(13.)))
                                .tooltip(t!("docker.detail.logs"))
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.open_service(
                                            id_for_logs.clone(),
                                            name_for_logs.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "docker-svc-rm-{}",
                                    id_for_remove
                                )))
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(AppIcon::Trash).with_size(px(13.)))
                                .tooltip(t!("docker.action.remove"))
                                .on_click(cx.listener(
                                    move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.remove_service(
                                            id_for_remove.clone(),
                                            name_for_remove.clone(),
                                            window,
                                            cx,
                                        );
                                    },
                                )),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(11.5))
                            .font_semibold()
                            .text_color(if mismatch {
                                palette::amber()
                            } else {
                                palette::green()
                            })
                            .group_hover(ROW_GROUP, |style| style.invisible())
                            .child(format!("{}/{}", s.running, s.desired)),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(palette::idle(cx))
                            .child(s.image.clone()),
                    )
                    .when_some(port_chip, |this, ports| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(4.))
                                .bg(palette::surface(cx))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(px(10.5))
                                .text_color(palette::idle(cx))
                                .child(ports),
                        )
                    }),
            )
            .into_any_element()
    }

    fn remove_service(
        &mut self,
        id: SharedString,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.entity().downgrade();
        let body = SharedString::from(t!("docker.confirm.remove_service.body", name => name));
        let target = id.clone();
        DockerConfirmDialog::open(
            SharedString::from(t!("docker.confirm.remove_service.title")),
            body,
            None,
            true,
            Rc::new(move |_force, _window, cx| {
                view.update(cx, |this, cx| {
                    let Some(service) = this.service.clone() else {
                        return;
                    };
                    let id = target.clone();
                    cx.spawn(async move |this, cx| {
                        let result = service.remove_service(&id).await;
                        this.update(cx, |this, cx| {
                            if let Err(e) = result {
                                cx.emit(DockerViewEvent::Notify(SharedString::from(format!(
                                    "{e:#}"
                                ))));
                            }
                            this.kick(cx);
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

    fn render_node_row(&self, n: &NodeSummary, cx: &mut Context<Self>) -> AnyElement {
        let id = n.id.clone();
        let hostname = n.hostname.clone();
        let id_for_open = id.clone();
        let host_for_open = hostname.clone();
        let hover_bg = row_hover_bg(cx);
        let dot = match crate::docker::node_state_tone(&n.state) {
            "ready" => palette::green(),
            "down" => cx.theme().danger,
            _ => palette::idle(cx),
        };
        let avail_color = match n.availability {
            NodeAvailability::Active => palette::teal(),
            NodeAvailability::Drain => palette::amber(),
            NodeAvailability::Pause => palette::sky(),
        };

        let mut acts = h_flex()
            .absolute()
            .right(px(-2.))
            .h(px(24.))
            .items_center()
            .gap(px(2.))
            .pl(px(8.))
            .rounded(px(6.))
            .bg(hover_bg)
            .invisible()
            .group_hover(ROW_GROUP, |style| style.visible())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        if n.availability != NodeAvailability::Active {
            let id_a = id.clone();
            let host_a = hostname.clone();
            acts = acts.child(
                Button::new(SharedString::from(format!("docker-node-act-{}", id)))
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(IconName::Play).with_size(px(13.)))
                    .tooltip(t!("docker.action.activate"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.act_node_availability(
                            id_a.clone(),
                            host_a.clone(),
                            NodeAvailability::Active,
                            window,
                            cx,
                        );
                    })),
            );
        }
        if n.availability != NodeAvailability::Pause {
            let id_p = id.clone();
            let host_p = hostname.clone();
            acts = acts.child(
                Button::new(SharedString::from(format!("docker-node-pause-{}", id)))
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(AppIcon::Pause).with_size(px(13.)))
                    .tooltip(t!("docker.action.pause"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.act_node_availability(
                            id_p.clone(),
                            host_p.clone(),
                            NodeAvailability::Pause,
                            window,
                            cx,
                        );
                    })),
            );
        }
        if n.availability != NodeAvailability::Drain {
            let id_d = id.clone();
            let host_d = hostname.clone();
            acts = acts.child(
                Button::new(SharedString::from(format!("docker-node-drain-{}", id)))
                    .ghost()
                    .xsmall()
                    .icon(Icon::new(AppIcon::ArrowDown).with_size(px(13.)))
                    .tooltip(t!("docker.action.drain"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.act_node_availability(
                            id_d.clone(),
                            host_d.clone(),
                            NodeAvailability::Drain,
                            window,
                            cx,
                        );
                    })),
            );
        }

        div()
            .id(SharedString::from(format!("docker-node-{}", n.id)))
            .group(ROW_GROUP)
            .h(NODE_ROW_HEIGHT)
            .px(px(10.))
            .rounded(px(7.))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(4.))
            .cursor_pointer()
            .hover(move |style| style.bg(hover_bg))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_node(id_for_open.clone(), host_for_open.clone(), window, cx);
            }))
            .child(
                h_flex()
                    .relative()
                    .h(px(20.))
                    .items_center()
                    .gap(px(7.))
                    .child(div().size(px(8.)).flex_shrink_0().rounded_full().bg(dot))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .font_medium()
                            .text_color(cx.theme().sidebar_foreground)
                            .child(hostname.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.))
                            .px(px(6.))
                            .py(px(1.5))
                            .rounded(px(4.))
                            .bg(if n.role == NodeRole::Manager {
                                palette::sky().opacity(0.14)
                            } else {
                                palette::surface(cx)
                            })
                            .text_color(if n.role == NodeRole::Manager {
                                palette::sky()
                            } else {
                                palette::idle(cx)
                            })
                            .group_hover(ROW_GROUP, |style| style.invisible())
                            .child(SharedString::from(match n.role {
                                NodeRole::Manager => {
                                    if n.leader {
                                        "leader"
                                    } else {
                                        "manager"
                                    }
                                }
                                NodeRole::Worker => "worker",
                            })),
                    )
                    .child(acts)
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.))
                            .px(px(6.))
                            .py(px(1.5))
                            .rounded(px(4.))
                            .bg(avail_color.opacity(0.13))
                            .text_color(avail_color)
                            .group_hover(ROW_GROUP, |style| style.invisible())
                            .child(SharedString::from(n.availability.as_str())),
                    ),
            )
            .child(
                div()
                    .pl(px(15.))
                    .truncate()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(11.))
                    .text_color(palette::idle(cx))
                    .child(format!(
                        "{} · {} vCPU · {} · {}",
                        n.engine_version,
                        n.cpus,
                        human_size(n.memory_bytes),
                        n.addr
                    )),
            )
            .into_any_element()
    }

    /// 底部 30px 轻盈状态栏：左引擎版本，右运行计数汇总。
    fn render_footer(&self, cx: &App) -> AnyElement {
        let engine = self.engine.clone();
        let running = self
            .containers
            .iter()
            .filter(|c| c.state.is_running())
            .count();
        let total = self.containers.len();
        let summary = if engine.is_none() {
            SharedString::from("—")
        } else if total == 0 {
            SharedString::from(t!("docker.engine.zero_containers"))
        } else {
            SharedString::from(t!(
                "docker.engine.running_count",
                running => running,
                total => total,
            ))
        };

        h_flex()
            .flex_shrink_0()
            .h(FOOTER_HEIGHT)
            .items_center()
            .justify_between()
            .gap_2()
            .px(px(12.))
            .border_t_1()
            .border_color(hairline(cx))
            .text_size(px(11.))
            .text_color(palette::idle(cx))
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(
                        if engine.is_some() {
                            palette::green()
                        } else {
                            palette::idle(cx)
                        },
                    ))
                    .child(div().min_w_0().truncate().child(match engine {
                        Some(info) => SharedString::from(format!(
                            "Docker {} · API {}",
                            info.version, info.api_version
                        )),
                        None => SharedString::from(t!("docker.engine.disconnected")),
                    })),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(summary),
            )
            .into_any_element()
    }

    fn render_error(&self, error: &ConnectError, cx: &mut Context<Self>) -> AnyElement {
        let (title, body, fix) = match error {
            ConnectError::NotInstalled => (
                SharedString::from(t!("docker.error.not_installed.title")),
                SharedString::from(error.to_string()),
                None,
            ),
            ConnectError::PermissionDenied => (
                SharedString::from(t!("docker.error.permission.title")),
                SharedString::from(t!("docker.error.permission.body")),
                Some(SharedString::from("sudo usermod -aG docker $USER")),
            ),
            ConnectError::Other(_) => (
                SharedString::from(t!("docker.error.other.title")),
                SharedString::from(error.to_string()),
                None,
            ),
        };
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(10.))
            .p_6()
            .child(
                div()
                    .size(px(44.))
                    .rounded(px(12.))
                    .bg(palette::amber().opacity(0.13))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .with_size(px(22.))
                            .text_color(palette::amber()),
                    ),
            )
            .child(
                div()
                    .text_size(px(13.5))
                    .font_semibold()
                    .text_color(cx.theme().sidebar_foreground)
                    .child(title),
            )
            .child(
                div()
                    .max_w(px(260.))
                    .text_xs()
                    .text_center()
                    .text_color(palette::idle(cx))
                    .child(body),
            )
            .when_some(fix, |this, fix| {
                this.child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(11.))
                        .text_color(palette::amber())
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .bg(cx.theme().background)
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(fix),
                )
            })
            .child(
                h_flex()
                    .mt(px(4.))
                    .gap(px(8.))
                    .when(matches!(error, ConnectError::PermissionDenied), |this| {
                        this.child(
                            Button::new("docker-copy-fix")
                                .custom(outline_button_variant(cx))
                                .h(px(28.))
                                .px(px(11.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(cx.theme().border)
                                .child(
                                    h_flex()
                                        .items_center()
                                        .justify_center()
                                        .gap(px(5.))
                                        .text_size(px(12.))
                                        .font_medium()
                                        .child(Icon::new(IconName::Copy).with_size(px(12.)))
                                        .child(SharedString::from(t!("docker.error.copy_fix"))),
                                )
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.copy_fix(window, cx)),
                                ),
                        )
                    })
                    .child(
                        Button::new("docker-retry")
                            .custom(brand_primary_variant(cx))
                            .h(px(28.))
                            .px(px(11.))
                            .rounded(px(6.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_center()
                                    .gap(px(5.))
                                    .text_size(px(12.))
                                    .font_medium()
                                    .child(Icon::new(AppIcon::RefreshCw).with_size(px(12.)))
                                    .child(SharedString::from(t!("docker.error.retry"))),
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(service) = this.service.clone() {
                                    cx.spawn(async move |this, cx| {
                                        service.reset().await;
                                        this.update(cx, |this, cx| this.kick(cx)).ok();
                                    })
                                    .detach();
                                }
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_empty(&self, has_query: bool, cx: &App) -> AnyElement {
        if has_query {
            return v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .p_6()
                .child(
                    div()
                        .text_xs()
                        .text_color(palette::idle(cx))
                        .child(SharedString::from(t!("docker.search.no_match"))),
                )
                .into_any_element();
        }
        let (title, body) = match self.tab {
            DockerTab::Containers => (t!("docker.empty.title"), t!("docker.empty.body")),
            DockerTab::Images => (t!("docker.images.empty.title"), t!("docker.empty.body")),
            DockerTab::Services => (t!("docker.service.empty"), t!("docker.empty.body")),
            DockerTab::Nodes => (t!("docker.node.empty"), t!("docker.empty.body")),
        };
        v_flex()
            .flex_1()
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
                        Icon::new(AppIcon::Docker)
                            .with_size(px(22.))
                            .text_color(palette::idle(cx)),
                    ),
            )
            .child(
                div()
                    .text_size(px(13.5))
                    .font_semibold()
                    .text_color(cx.theme().sidebar_foreground)
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .max_w(px(250.))
                    .text_xs()
                    .text_center()
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(body)),
            )
            .into_any_element()
    }
}

/// 品牌蓝主按钮样式（避免组件库默认 `primary` 在暗色下呈纯白黑字）。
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

fn outline_button_variant(cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .color(palette::surface(cx))
        .foreground(cx.theme().sidebar_foreground.opacity(0.88))
        .hover(row_hover_bg(cx))
        .active(row_selected_bg(cx))
}

/// 侧栏内轻细分隔线。
fn hairline(cx: &App) -> Hsla {
    cx.theme().sidebar_border.opacity(0.65)
}

/// 行悬停实色（与 `HostCard` 同一套混合公式，避免悬停动作浮层产生半透明叠加色差）。
fn row_hover_bg(cx: &App) -> Hsla {
    cx.theme()
        .sidebar
        .blend(cx.theme().sidebar_accent.opacity(0.45))
}

/// 选中行实色。
fn row_selected_bg(cx: &App) -> Hsla {
    cx.theme()
        .sidebar
        .blend(cx.theme().sidebar_accent.opacity(0.68))
}

/// 状态点的颜色：运行绿、暂停/异常退出琥珀、正常退出灰、已死红。
fn state_color(state: ContainerState, exit_code: Option<i64>, cx: &App) -> Hsla {
    match state {
        ContainerState::Running | ContainerState::Restarting => palette::green(),
        ContainerState::Paused => palette::amber(),
        ContainerState::Dead => cx.theme().danger,
        ContainerState::Exited if exit_code.unwrap_or(0) != 0 => palette::amber(),
        _ => palette::idle(cx),
    }
}

/// 把 Docker 冗长状态（如 `"Up 3 days (healthy)"` / `"Exited (137) 3 days ago"`）
/// 压缩成右缘一目了然的短文本（`"3d"` / `"Exited 137"`），不与容器名抢宽度。
fn compact_status(state: ContainerState, status: &str, exit_code: Option<i64>) -> String {
    match state {
        ContainerState::Running => compact_uptime_from_status(status)
            .unwrap_or_else(|| t!("docker.state.running").to_string()),
        ContainerState::Restarting => t!("docker.state.restarting").to_string(),
        ContainerState::Paused => t!("docker.state.paused").to_string(),
        ContainerState::Created => t!("docker.state.created").to_string(),
        ContainerState::Dead => t!("docker.state.dead").to_string(),
        ContainerState::Exited => match exit_code {
            Some(code) if code != 0 => format!("{} {code}", t!("docker.state.exited")),
            _ => t!("docker.filter.stopped").to_string(),
        },
        _ => status.to_owned(),
    }
}

/// 从 Docker 的 `"Up ..."` 状态字符串里提取简短时长（`"3d"` / `"5h"` / `"12m"` / `"<1m"`）。
fn compact_uptime_from_status(status: &str) -> Option<String> {
    let rest = status.trim().strip_prefix("Up ")?.trim();
    // 去掉尾部括号附注，如 "(healthy)" / "(Paused)"
    let core = rest.split('(').next().unwrap_or(rest).trim();
    let lower = core.to_ascii_lowercase();
    if lower.starts_with("less than") {
        return Some("<1m".to_owned());
    }
    if lower == "about a minute" {
        return Some("1m".to_owned());
    }
    if lower == "about an hour" {
        return Some("1h".to_owned());
    }
    let mut parts = lower.split_whitespace();
    let num: u64 = parts.next()?.parse().ok()?;
    let unit = parts.next()?;
    let suffix = if unit.starts_with("second") {
        "s"
    } else if unit.starts_with("minute") {
        "m"
    } else if unit.starts_with("hour") {
        "h"
    } else if unit.starts_with("day") {
        "d"
    } else if unit.starts_with("week") {
        "w"
    } else if unit.starts_with("month") {
        "mo"
    } else if unit.starts_with("year") {
        "y"
    } else {
        return None;
    };
    Some(format!("{num}{suffix}"))
}

/// 端口映射轻胶囊：按 `(host_port, container_port)` 去重（Docker 常同时报 IPv4 和 IPv6
/// 两条相同映射），只展示首条并附 `+N`，不把镜像名挤成省略号。
fn format_port_chip(ports: &[PortMapping]) -> Option<String> {
    let mut unique: Vec<(u16, u16)> = Vec::new();
    for p in ports {
        if p.host_port == 0 {
            continue;
        }
        let pair = (p.host_port, p.container_port);
        if !unique.contains(&pair) {
            unique.push(pair);
        }
    }
    let &(host, container) = unique.first()?;
    if unique.len() == 1 {
        Some(format!(":{host}→{container}"))
    } else {
        Some(format!(":{host}→{container} +{}", unique.len() - 1))
    }
}

/// 把镜像拆成 `(repo, tag)`。带端口的私有仓库地址（如 `localhost:5000/app:v1`）
/// 只认最后一个 `/` 之后的 `:`，避免把端口号误切为标签。
fn split_image_tag(image: &ImageSummary) -> (SharedString, SharedString) {
    if image.dangling || image.tags.is_empty() {
        return (
            SharedString::from("<none>"),
            SharedString::from(t!("docker.images.dangling")),
        );
    }
    let raw = image.tags[0].as_ref();
    let last_slash = raw.rfind('/');
    let tag_sep = raw
        .rfind(':')
        .filter(|&colon| last_slash.is_none_or(|slash| colon > slash));
    match tag_sep {
        Some(idx) => (
            SharedString::from(raw[..idx].to_owned()),
            SharedString::from(raw[idx + 1..].to_owned()),
        ),
        None => (
            SharedString::from(raw.to_owned()),
            SharedString::from("latest"),
        ),
    }
}

/// 字节数的人话形式（镜像大小用）。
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

/// 创建时间画成简短的本地日期。
fn short_time(unix: i64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(unix, 0) {
        chrono::LocalResult::Single(time) => time.format("%Y-%m-%d").to_string(),
        _ => "—".to_owned(),
    }
}

impl Render for DockerView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let connected = self.service.is_some();
        let header = self.render_header(cx);
        let footer = self.render_footer(cx);

        if !connected {
            return v_flex()
                .size_full()
                .bg(cx.theme().sidebar)
                .child(header)
                .child(
                    v_flex()
                        .flex_1()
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
                                    Icon::new(AppIcon::Docker)
                                        .with_size(px(22.))
                                        .text_color(palette::idle(cx)),
                                ),
                        )
                        .child(
                            div()
                                .max_w(px(240.))
                                .text_xs()
                                .text_center()
                                .text_color(palette::idle(cx))
                                .child(SharedString::from(t!("terminal.forwards_need_ssh"))),
                        ),
                )
                .child(footer);
        }

        if let Some(error) = self.error.clone() {
            return v_flex()
                .size_full()
                .bg(cx.theme().sidebar)
                .child(header)
                .child(self.render_error(&error, cx))
                .child(footer);
        }

        let nav = self.render_nav(cx);
        let controls = self.render_controls(cx);
        let has_query = !self.query(cx).is_empty();
        let empty = self.rows.is_empty();
        let row_sizes = self.row_sizes.clone();
        let list_id = match self.tab {
            DockerTab::Containers => "docker-container-rows",
            DockerTab::Images => "docker-image-rows",
            DockerTab::Services => "docker-service-rows",
            DockerTab::Nodes => "docker-node-rows",
        };

        v_flex()
            .size_full()
            .bg(cx.theme().sidebar)
            .child(header)
            .child(nav)
            .child(controls)
            .child(
                div()
                    .id("docker-list-shell")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .when(empty, |this| {
                        this.flex()
                            .flex_col()
                            .child(self.render_empty(has_query, cx))
                    })
                    .when(!empty, |this| {
                        this.child(
                            v_virtual_list(
                                cx.entity(),
                                list_id,
                                row_sizes,
                                |this, visible, _, cx| {
                                    visible.map(|ix| this.render_row(ix, cx)).collect()
                                },
                            )
                            .size_full()
                            .px(px(8.))
                            .py(px(6.))
                            .track_scroll(&self.list_scroll),
                        )
                        .vertical_scrollbar(&self.list_scroll)
                    }),
            )
            .child(footer)
    }
}

#[cfg(test)]
#[path = "../../tests/ui/views/docker.rs"]
mod tests;
