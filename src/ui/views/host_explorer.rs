//! 主机视图：侧边栏里管理主机的那一块，按分组浏览、搜索并打开主机。
//!
//! 整栏落在单一的 `sidebar` 底色上，自上而下四段：极简无底边标题行、
//! 搜索 ＋ 无边框协议筛选条、定高虚拟列表、底部 30px 轻盈状态栏。
//! 仅在搜索区下沿与状态栏上沿各画一条 1px 细分隔线，告别早先四段频繁换底、
//! 双层底边框与巨型实心蓝按钮带来的割裂与视觉压迫。
//!
//! 协议筛选条只在主机表里真有 2 种及以上协议时才画；超出宽度的协议自动折叠进
//! 右端 `+N ▾` 下拉，绝不横向硬截断。
//!
//! 列表是一个按行记尺寸的虚拟列表：首组分组头 30px、后续分组头 38px（含 8px
//! 组间呼吸缝）、展开后的主机行 47px（[`HostCard`] 46px ＋ 1px 缝），行高全部
//! 定死以保持 120fps 虚拟滚动。
//!
//! 面板内搜索绑在 `HostExplorer` 上下文的 ⌘F / Ctrl+F 上（[`FocusSearch`]），
//! ⌘K 不在这儿抢 —— 它是全局命令面板的键位。
//!
//! 卡片可以拖：拖到别的卡片上是排序（一条蓝线画出它会落在哪儿），拖到分组头上
//! 是移动到那个分组的末尾。顺序就是 [`HostGroup::hosts`] 的顺序，所以拖动改的是
//! 数据本身，不是一层显示用的排序。

use std::{collections::HashSet, rc::Rc};

use gpui_kit::component::{
    ActiveTheme as _, Colorize as _, Icon, IconName, Sizable as _, StyledExt as _,
    VirtualListScrollHandle, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariant, ButtonVariants as _},
    dialog::DialogButtonProps,
    dock::{DockArea, DockPlacement, InsertTarget, PaneRef, PanelId, panel_handle},
    h_flex,
    input::{Input, InputEvent, InputState},
    kbd::Kbd,
    list::ListItem,
    menu::{DropdownMenu as _, PopupMenuItem},
    scroll::{ScrollableElement as _, ScrollbarAxis},
    separator::Separator,
    v_flex, v_virtual_list,
};
use gpui_kit::{
    Anchor, App, AppContext as _, ClickEvent, Context, DragMoveEvent, Entity, EntityId,
    EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Point, Render, SharedString, Size, StatefulInteractiveElement as _, Styled as _,
    WeakEntity, Window, actions, div, prelude::FluentBuilder as _, px, size, transparent_black,
};

use super::{SidebarView, collapse_button};
use crate::{
    host::{Host, HostGroup, HostKind, HostStatus},
    proxy::ProxyMode,
    service::{CredentialService, HostService},
    ui::{
        Workspace,
        cards::{HOST_CARD_HEIGHT, HostCard},
        dialogs::PersistentSessionDialog,
        menus::HostAction,
        panels::{
            DockedFtpPanel, DockedS3Panel, DockedSftpPanel, DockedWebdavPanel, EasyTierPanel,
            RdpPanel, SessionEvent, SessionGroupPanel, TerminalPanel, VncPanel,
        },
        theme::{AppIcon, palette},
        windows::HostFormWindow,
    },
};
use rust_i18n::t;

actions!(
    host_explorer,
    [
        /// 把焦点落到面板顶部的搜索框上。绑在 `HostExplorer` 上下文里，
        /// 键位见 [`crate::ui::bindings`]。
        FocusSearch,
    ]
);

/// 这个视图的按键上下文。焦点落在面板里（含搜索框）时，⌘F / Ctrl+F
/// 命中 [`FocusSearch`]；焦点在别处（终端、表格）时不沾。
pub(crate) const KEY_CONTEXT: &str = "HostExplorer";

/// 面板顶部标题行高度（无下边框，直接衔接搜索框）。
const PANEL_HEADER_HEIGHT: Pixels = px(38.);

/// 底部轻盈状态栏高度（与 Docker 视图底栏同档）。
const FOOTER_HEIGHT: Pixels = px(30.);

/// 分组头那一行的高度，也就是它悬停底色的高度。
const GROUP_ROW_HEIGHT: Pixels = px(28.);

/// 非首个分组头上方的呼吸缝，把不同分组自然隔开，不再需要分隔线。
const GROUP_TOP_GAP: Pixels = px(8.);

/// 分组头下面留给第一条主机行的缝。
const GROUP_ROW_GAP: Pixels = px(2.);

/// 一条主机行下面留给下一条的缝。
const HOST_ROW_GAP: Pixels = px(1.);

/// 分组头整行占高：首个分组不加顶部呼吸缝，其余分组上方留 8px。
fn group_row_height(is_first: bool) -> Pixels {
    let top = if is_first { px(0.) } else { GROUP_TOP_GAP };
    top + GROUP_ROW_HEIGHT + GROUP_ROW_GAP
}

/// 主机行整行占高：46px 卡片加 1px 行缝。虚拟列表靠它定高算滚动。
fn host_row_height() -> Pixels {
    HOST_CARD_HEIGHT + HOST_ROW_GAP
}

/// 筛选条最多横向平铺的协议数；超出宽度收入右端 `+N ▾` 下拉。
const MAX_INLINE_PROTOCOLS: usize = 4;
/// 需要留出 `+N ▾` 按钮时的字符预算。
const INLINE_CHAR_BUDGET: usize = 16;
/// 全部协议都不超过上限、无需 `+N ▾` 按钮时的字符预算。
const NO_OVERFLOW_CHAR_BUDGET: usize = 20;

/// 拖拽时那条插入位置线的粗细与左右留白。
const DROP_LINE: Pixels = px(2.);
const DROP_INSET: Pixels = px(8.);

/// 分组行这一片悬停区域的名字：空分组悬停时删除按钮原位替换计数靠它联动。
const GROUP_ROW_GROUP: &str = "host-explorer-group-row";

/// 分组头在被拖着的主机悬在上面时的底色。
fn drop_tint() -> gpui_kit::Hsla {
    palette::blue().opacity(0.24)
}

/// 分组头的目录文字、悬停文字与次要信息（箭头、计数）颜色。
///
/// 基于 `sidebar_foreground` 阶梯降噪，避免暗色主题下 `muted_foreground`
/// 再叠一层透明度后对比度过低、无法清晰辨认目录名称。
fn group_row_colors(cx: &App) -> (gpui_kit::Hsla, gpui_kit::Hsla, gpui_kit::Hsla) {
    let fg = cx.theme().sidebar_foreground;
    (fg.opacity(0.88), fg, fg.opacity(0.6))
}

/// 列表里的一行。
enum Row {
    /// 分组头：折叠箭头、组名、右缘齐平的计数（空分组悬停原位换删除钮）。
    ///
    /// 是否含活动会话不缓存进这里 —— 和主机卡片的在线态一样每帧从会话名册现算，
    /// 折叠分组里的会话一关，那枚绿色小点当帧就灭。
    Group {
        name: SharedString,
        count: usize,
        expanded: bool,
        is_first: bool,
        is_empty: bool,
    },
    /// 一台主机，画成一条 46px 平铺行（[`HostCard`]）。
    Host { host: Host },
}

impl Row {
    fn height(&self) -> Pixels {
        match self {
            Self::Group { is_first, .. } => group_row_height(*is_first),
            Self::Host { .. } => host_row_height(),
        }
    }
}

/// 名册上的一条会话：这个视图开出去的一个终端标签页。
///
/// 拿 [`WeakEntity`] 而不是 `Entity`：会话的正主是 Dock，名册只是"我开过它"
/// 的一份记录。拿强引用的话，标签页关掉之后这份记录还把整个面板（连着 SSH
/// 连接、SFTP 通道、监控采集）扣在内存里。
struct TrackedSession {
    /// 这条会话开在哪台主机上。
    host: SharedString,
    /// 那条标签页自己。类型由主机的 [`HostKind`] 决定 —— 名册只问它两件事：
    /// 还活着吗（`alive`）、是不是这一条（`entity_id`）。
    panel: TrackedPanel,
}

/// 名册能数得出来的那几种会话窗。一台主机是什么类型，开出来的就是哪一种
/// （见 [`HostExplorerView::open_host`]）。
enum TrackedPanel {
    Terminal(WeakEntity<TerminalPanel>),
    Sftp(WeakEntity<DockedSftpPanel>),
    Ftp(WeakEntity<DockedFtpPanel>),
    S3(WeakEntity<DockedS3Panel>),
    Webdav(WeakEntity<DockedWebdavPanel>),
    Vnc(WeakEntity<VncPanel>),
    Rdp(WeakEntity<RdpPanel>),
    EasyTier(WeakEntity<EasyTierPanel>),
}

impl TrackedPanel {
    /// 这条会话还连着吗。实体已经被回收（标签页整个关掉、没有谁报 [`SessionEvent::Ended`]）
    /// 时 `upgrade` 给回 `None`，那就是"不活着" —— 不该再点亮卡片上那颗点。
    fn alive(&self, cx: &gpui_kit::App) -> bool {
        match self {
            Self::Terminal(panel) => panel
                .upgrade()
                .is_some_and(|panel| panel.read(cx).alive(cx)),
            Self::Sftp(panel) => panel
                .upgrade()
                .is_some_and(|panel| panel.read(cx).alive(cx)),
            Self::Ftp(panel) => panel
                .upgrade()
                .is_some_and(|panel| panel.read(cx).alive(cx)),
            Self::S3(panel) => panel
                .upgrade()
                .is_some_and(|panel| panel.read(cx).alive(cx)),
            Self::Webdav(panel) => panel
                .upgrade()
                .is_some_and(|panel| panel.read(cx).alive(cx)),
            Self::Vnc(panel) => panel.upgrade().is_some_and(|panel| panel.read(cx).alive()),
            Self::Rdp(panel) => panel.upgrade().is_some_and(|panel| panel.read(cx).alive()),
            Self::EasyTier(panel) => panel.upgrade().is_some_and(|panel| panel.read(cx).alive()),
        }
    }

    /// 还抓得到那个实体吗（被回收了就没有）。`Ended` 之外的一条清理路径。
    fn exists(&self) -> bool {
        match self {
            Self::Terminal(panel) => panel.upgrade().is_some(),
            Self::Sftp(panel) => panel.upgrade().is_some(),
            Self::Ftp(panel) => panel.upgrade().is_some(),
            Self::S3(panel) => panel.upgrade().is_some(),
            Self::Webdav(panel) => panel.upgrade().is_some(),
            Self::Vnc(panel) => panel.upgrade().is_some(),
            Self::Rdp(panel) => panel.upgrade().is_some(),
            Self::EasyTier(panel) => panel.upgrade().is_some(),
        }
    }

    fn entity_id(&self) -> EntityId {
        match self {
            Self::Terminal(panel) => panel.entity_id(),
            Self::Sftp(panel) => panel.entity_id(),
            Self::Ftp(panel) => panel.entity_id(),
            Self::S3(panel) => panel.entity_id(),
            Self::Webdav(panel) => panel.entity_id(),
            Self::Vnc(panel) => panel.entity_id(),
            Self::Rdp(panel) => panel.entity_id(),
            Self::EasyTier(panel) => panel.entity_id(),
        }
    }
}

/// 正在被拖着的那台主机。
///
/// 它同时是拖拽载荷的类型标记：列表只接这一个类型，别处（比如 Dock 的标签页）
/// 拖过来的东西不会被当成主机。
#[derive(Clone)]
struct DraggedHost {
    host: Host,
}

/// 松手之后那台主机会落到哪儿。
#[derive(Clone, Debug, PartialEq, Eq)]
enum DropTarget {
    /// 插到这台主机的前面（`after` 为假）或后面，落进它所在的分组。
    Host { id: SharedString, after: bool },
    /// 放到这个分组的末尾。分组头是唯一能表达“放到最后”的落点。
    GroupEnd(SharedString),
}

/// 拖拽时跟着鼠标走的那一小块。
///
/// 只留身份那一行（名字 + 地址）：整条主机行跟着鼠标飞，会把底下的
/// 插入线和分组头一起盖住，而那两样正是这时候要看的东西。
struct HostDragPreview {
    host: Host,
    click_offset: Point<Pixels>,
}

impl Render for HostDragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .pl(self.click_offset.x + px(10.))
            .pt(self.click_offset.y + px(10.))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .px_2()
                    .py_1()
                    .rounded(cx.theme().radius)
                    .bg(palette::recessed(cx))
                    .border_1()
                    .border_color(palette::blue())
                    .shadow_md()
                    .text_sm()
                    // 跟卡片里的名字同一档字重（见 HostCard::render_body）。
                    .font_medium()
                    .text_color(cx.theme().sidebar_foreground)
                    .child(self.host.name.clone())
                    .child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .font_normal()
                            .text_color(palette::idle(cx))
                            .child(SharedString::from(self.host.address())),
                    ),
            )
    }
}

/// 列表的筛选条件，对应搜索框下面那一排片。选中哪一片，列表就只显示那一部分。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostFilter {
    /// 全部主机。
    All,
    /// 只看某一种协议的主机，仍按分组归类。
    Kind(HostKind),
}

impl HostFilter {
    fn admits(self, host: &Host) -> bool {
        match self {
            Self::All => true,
            Self::Kind(kind) => host.kind == kind,
        }
    }
}

/// 主机表里出现过的协议及各自数量，按 [`HostKind::ALL`] 的顺序 —— 筛选条的顺序因此
/// 固定，不随哪台主机先建而跳。一台都没有的协议不出现。
fn present_kind_counts(groups: &[HostGroup]) -> Vec<(HostKind, usize)> {
    HostKind::ALL
        .into_iter()
        .filter_map(|kind| {
            let count = groups
                .iter()
                .flat_map(|group| &group.hosts)
                .filter(|host| host.kind == kind)
                .count();
            (count > 0).then_some((kind, count))
        })
        .collect()
}

/// 主机表里出现过的协议（不含计数），按 [`HostKind::ALL`] 排序。
fn present_kinds(groups: &[HostGroup]) -> Vec<HostKind> {
    present_kind_counts(groups)
        .into_iter()
        .map(|(kind, _)| kind)
        .collect()
}

/// 把协议列表拆成「横向平铺」与「收入右端 `+N ▾` 下拉」两段。
///
/// 窄侧边栏里横向滚动会把最后一个协议切半截；按数量上限与标签字符预算拆分后，
/// 常见 2–4 种协议直接平铺不出现下拉，再多就优雅折叠进菜单，永不硬截断。
fn partition_protocol_kinds(
    kinds: &[(HostKind, usize)],
) -> (&[(HostKind, usize)], &[(HostKind, usize)]) {
    let total_chars: usize = kinds
        .iter()
        .map(|(kind, _)| kind.label().chars().count())
        .sum();
    if kinds.len() <= MAX_INLINE_PROTOCOLS && total_chars <= NO_OVERFLOW_CHAR_BUDGET {
        return (kinds, &[]);
    }

    let mut split = 0;
    let mut used_chars = 0;
    for (kind, _) in kinds {
        let len = kind.label().chars().count();
        if split >= MAX_INLINE_PROTOCOLS {
            break;
        }
        if split >= 2 && used_chars + len > INLINE_CHAR_BUDGET {
            break;
        }
        used_chars += len;
        split += 1;
    }

    kinds.split_at(split)
}

/// 视图往外发的请求。列表自己能办的（增删改、开终端、拖排序）都在视图里办完了，
/// 剩下这两件是纯布局意图：收起整个侧边栏、打开新建对话框由宿主代劳。
#[derive(Clone, Debug)]
pub enum HostExplorerEvent {
    /// 收起整个侧边栏。
    Collapse,
    /// 新建一台主机。
    NewHost,
    /// 分组快照换了（首次加载完成或重新读库）。欢迎页靠它刷新主机列表。
    HostsChanged,
    /// 活跃会话集合或最近打开顺序变了。欢迎页靠它同步活跃指示点。
    SessionsChanged,
}

pub struct HostExplorerView {
    /// 主机服务的入口。列表里的 `groups` 只是数据库的一份快照，
    /// 所有写操作都先经服务层落库，再由 [`Self::reload`] 把快照换回来。
    service: HostService,
    /// 保险箱服务。这个视图自己一条凭据都不显示，它只在开主机表单之前
    /// 去取一份列表 —— 表单里那个"从保险箱选取"要铺的就是它。
    credentials: CredentialService,
    groups: Vec<HostGroup>,
    /// 这个视图开出去的那些终端标签页，卡片上的会话点就是从这儿数出来的。
    ///
    /// 存的是"开过哪些会话"，而不是"哪些主机亮着" —— 一台主机可以同时开好几条
    /// 会话，关掉其中一条不该让那颗点灭。每条会话到底还活着没有，问它自己
    /// （[`TerminalPanel::alive`]）；关掉的那条会由它报一声 [`SessionEvent::Ended`]
    /// 从这里划掉。
    sessions: Vec<TrackedSession>,
    /// 本次运行期间最近打开过的主机 id（最新在前），供欢迎页「最近」列表排序。
    recent_host_ids: Vec<SharedString>,
    /// 当前选中的协议筛选条件。
    filter: HostFilter,
    /// 是否仅显示当前有活动会话的主机（底部状态栏「● N 已连接」切换）。
    live_only: bool,
    /// 用户手动收起的分组，重建列表时保留他的选择。
    collapsed: HashSet<SharedString>,
    /// 当前正在看的主机。卡片靠它显示选中态。
    selected: Option<SharedString>,
    /// 正在被拖着的那台主机。原位上那张卡片靠它画成“正在搬走”的样子。
    dragging: Option<SharedString>,
    /// 拖拽过程中记下的落点，只在指针停在某张卡片上时有值 ——
    /// 分组头那个落点由 `drag_over` 直接画，不用记。
    drop_target: Option<DropTarget>,
    rows: Vec<Row>,
    /// 每一行的尺寸，交给虚拟列表算滚动，和 `rows` 一一对应。
    row_sizes: Rc<Vec<Size<Pixels>>>,
    scroll_handle: VirtualListScrollHandle,
    search: Entity<InputState>,
    dock_area: WeakEntity<DockArea>,
    focus_handle: FocusHandle,
}

impl HostExplorerView {
    pub fn new(
        service: HostService,
        credentials: CredentialService,
        dock_area: WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("host_explorer.search_placeholder"))
        });
        cx.subscribe(&search, |this, _, _: &InputEvent, cx| this.rebuild_rows(cx))
            .detach();

        // 数据库是正本，第一份快照由下面的异步加载取回来。开机先给一份空表。
        let mut this = Self {
            service,
            credentials,
            groups: Vec::new(),
            sessions: Vec::new(),
            recent_host_ids: Vec::new(),
            filter: HostFilter::All,
            live_only: false,
            collapsed: HashSet::new(),
            selected: None,
            dragging: None,
            drop_target: None,
            rows: Vec::new(),
            row_sizes: Rc::new(Vec::new()),
            scroll_handle: VirtualListScrollHandle::new(),
            search,
            dock_area,
            focus_handle: cx.focus_handle(),
        };
        this.rebuild_rows(cx);
        this.load_initially(window, cx);
        this.serve_network_joins(window, cx);
        this
    }

    /// 搭一个带着现成快照的视图，不碰真库、不派异步加载，供 GPUI 无头画法测试使用。
    #[cfg(test)]
    fn from_snapshot(
        service: HostService,
        credentials: CredentialService,
        groups: Vec<HostGroup>,
        dock_area: WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("host_explorer.search_placeholder"))
        });
        cx.subscribe(&search, |this, _, _: &InputEvent, cx| this.rebuild_rows(cx))
            .detach();

        let mut this = Self {
            service,
            credentials,
            groups,
            sessions: Vec::new(),
            recent_host_ids: Vec::new(),
            filter: HostFilter::All,
            live_only: false,
            collapsed: HashSet::new(),
            selected: None,
            dragging: None,
            drop_target: None,
            rows: Vec::new(),
            row_sizes: Rc::new(Vec::new()),
            scroll_handle: VirtualListScrollHandle::new(),
            search,
            dock_area,
            focus_handle: cx.focus_handle(),
        };
        this.rebuild_rows(cx);
        this
    }

    /// 接下"替我加入那张网"的请求（见 [`crate::easytier::portal`]）。
    ///
    /// 经组网的主机第一次打开时，[`Self::open_host`] 自己先把网加入了；这条
    /// 通道兜的是之后的每一次重新拨号 —— 会话标签页上点"重新连接"、分屏再拨
    /// 一条 —— 那时候网可能已经退了，而拨号那一侧开不了标签页。
    fn serve_network_joins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use futures::StreamExt as _;

        let (launcher, mut requests) = futures::channel::mpsc::unbounded();
        crate::easytier::portal::set_launcher(launcher);
        cx.spawn_in(window, async move |this, cx| {
            while let Some(network) = requests.next().await {
                let served =
                    this.update_in(cx, |this, window, cx| match this.network_host(&network) {
                        Some(host) => {
                            this.join_network(&host, window, cx);
                            this.rebuild_rows(cx);
                        }
                        None => crate::easytier::portal::fail(
                            network,
                            t!("easytier.portal_missing").into(),
                        ),
                    });
                if served.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// 当前的分组列表，供新建主机对话框读取（跳板机候选、分组归属）。
    pub fn groups(&self) -> &[HostGroup] {
        &self.groups
    }

    /// 开机后的第一份快照。设计稿里分组默认收起：数据到齐时把所有分组
    /// 收起来，先给一份紧凑的总览，展开哪一组交给用户；之后的 [`Self::reload`]
    /// 保持用户自己的展开选择，不再碰 `collapsed`。
    fn load_initially(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let service = self.service.clone();
        cx.spawn_in(window, async move |this, cx| {
            let groups = service.load_groups().await.unwrap_or_default();
            this.update_in(cx, |this, _, cx| {
                this.groups = groups;
                this.collapsed = this.groups.iter().map(|group| group.name.clone()).collect();
                this.rebuild_rows(cx);
                cx.emit(HostExplorerEvent::HostsChanged);
            })
            .ok();
        })
        .detach();
    }

    /// 从服务层重读分组与主机，刷新列表。所有写操作完成后都走这里 ——
    /// 界面自己不改数据，数据库才是正本。
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let service = self.service.clone();
        cx.spawn_in(window, async move |this, cx| {
            let groups = service.load_groups().await;
            this.update_in(cx, |this, window, cx| match groups {
                Ok(groups) => {
                    this.groups = groups;
                    this.rebuild_rows(cx);
                    cx.emit(HostExplorerEvent::HostsChanged);
                }
                Err(error) => window.push_notification(
                    t!("host_explorer.load_failed", error => format!("{error:#}")),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    /// 新建落库之后的收尾：重读列表，展开目标分组并选中新主机，
    /// 让“新建”这个操作有看得见的结果。正筛着别的协议的话回到“全部”，
    /// 不然新主机被筛掉了，看上去像没建成。
    pub fn host_created(
        &mut self,
        host: Host,
        group: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reload(window, cx);
        self.collapsed.remove(&group);
        self.live_only = false;
        if !self.filter.admits(&host) {
            self.filter = HostFilter::All;
        }
        self.select_host(&host, cx);
    }

    /// 编辑落库之后的收尾：重读列表，右侧的信息面板跟上新值。
    pub fn host_updated(&mut self, host: Host, window: &mut Window, cx: &mut Context<Self>) {
        self.reload(window, cx);
        self.select_host(&host, cx);
    }

    /// 删除落库之后的收尾：选中还指着它的话先清掉，再重读列表。
    pub fn host_deleted(&mut self, id: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.as_ref() == Some(id) {
            self.selected = None;
        }
        self.reload(window, cx);
    }

    fn set_filter(&mut self, filter: HostFilter, cx: &mut Context<Self>) {
        if self.filter == filter {
            return;
        }

        self.filter = filter;
        self.rebuild_rows(cx);
    }

    fn toggle_live_only(&mut self, cx: &mut Context<Self>) {
        self.live_only = !self.live_only;
        self.rebuild_rows(cx);
    }

    fn reset_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.filter = HostFilter::All;
        self.live_only = false;
        self.rebuild_rows(cx);
    }

    fn toggle_group(&mut self, name: &SharedString, cx: &mut Context<Self>) {
        if !self.collapsed.remove(name) {
            self.collapsed.insert(name.clone());
        }
        self.rebuild_rows(cx);
    }

    /// 一键展开或收起全部分组：只要还有收起着的分组就全部展开，否则全部收起。
    fn toggle_all_groups(&mut self, cx: &mut Context<Self>) {
        if !self.collapsed.is_empty() {
            self.collapsed.clear();
        } else {
            self.collapsed = self.groups.iter().map(|group| group.name.clone()).collect();
        }
        self.rebuild_rows(cx);
    }

    /// 单击：把这台主机作为当前选中对象。
    fn select_host(&mut self, host: &Host, cx: &mut Context<Self>) {
        self.selected = Some(host.id.clone());
        cx.notify();
    }

    /// 本次运行期间最近打开过的主机 id（最新在前）。
    pub fn recent_host_ids(&self) -> &[SharedString] {
        &self.recent_host_ids
    }

    fn record_recent(&mut self, host_id: &SharedString) {
        if host_id.is_empty() {
            return;
        }
        self.recent_host_ids.retain(|id| id != host_id);
        self.recent_host_ids.insert(0, host_id.clone());
        self.recent_host_ids.truncate(20);
    }

    /// 当前所有有活跃会话的主机 id 集合。欢迎页靠它点亮活跃指示点。
    pub fn live_host_ids(&self, cx: &App) -> HashSet<SharedString> {
        self.sessions
            .iter()
            .filter(|session| session.panel.alive(cx))
            .map(|session| session.host.clone())
            .collect()
    }

    /// 打开一台主机：在中心区新开一个终端标签页。
    /// 列表里双击是这条路，命令面板选中一台主机也是。
    pub fn open_host(&mut self, host: &Host, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.open_host_returns(host, None, window, cx);
    }

    /// 打开一条指定名称的服务器端 tmux 持久化终端。
    pub fn open_persistent_host(
        &mut self,
        host: &Host,
        session: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let _ = self.open_host_returns(host, Some(session), window, cx);
    }

    /// 已有活跃会话就直接切到那一扇标签页，否则照 [`Self::open_host`] 新开一扇。
    /// 欢迎页点击最近列表里的活跃主机走这条路，不重复拨号。
    pub fn focus_or_open_host(&mut self, host: &Host, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dock_area) = self.dock_area.upgrade() {
            let existing = self.sessions.iter().find_map(|session| {
                if session.host != host.id || !session.panel.alive(cx) {
                    return None;
                }
                let id = PanelId::from(session.panel.entity_id());
                dock_area.read(cx).panel(id).is_some().then_some(id)
            });
            if let Some(id) = existing {
                self.select_host(host, cx);
                self.record_recent(&host.id);
                dock_area.update(cx, |area, cx| area.select_panel(id, window, cx));
                cx.emit(HostExplorerEvent::SessionsChanged);
                return;
            }
        }
        self.open_host(host, window, cx);
    }

    /// 直接以独立 SFTP 面板打开一台 SSH/SFTP 主机的远端文件。
    pub fn open_host_sftp(&mut self, host: &Host, window: &mut Window, cx: &mut Context<Self>) {
        self.select_host(host, cx);
        self.record_recent(&host.id);
        if let Some(network) = self.network_of(host) {
            self.join_network(&network, window, cx);
        }
        let panel = DockedSftpPanel::new(host.clone(), self.dock_area.clone(), window, cx);
        self.track_panel(host.id.clone(), &panel, TrackedPanel::Sftp, window, cx);
        let handle = panel_handle(panel);
        _ = self.dock_area.update(cx, |area, cx| {
            area.add_panel_view(handle, DockPlacement::Center, None, window, cx);
        });
        self.rebuild_rows(cx);
        cx.emit(HostExplorerEvent::SessionsChanged);
    }

    /// 按主机 id 在中心区打开一台已保存的 SSH 主机，并返回新开的 [`TerminalPanel`] 实体，
    /// 供智能助手的 `host_connection_ask` 确认后自动打开会话并订阅其连接就绪事件。
    pub fn open_ssh_host_by_id(
        &mut self,
        host_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TerminalPanel>> {
        let host = self
            .groups
            .iter()
            .flat_map(|group| group.hosts.iter())
            .find(|host| host.id.as_ref() == host_id && host.kind == HostKind::Ssh)?
            .clone();
        self.select_host(&host, cx);
        if let Some(network) = self.network_of(&host) {
            self.join_network(&network, window, cx);
        }
        let panel = TerminalPanel::new(
            host.clone(),
            self.service.clone(),
            self.dock_area.clone(),
            window,
            cx,
        );
        self.record_recent(&host.id);
        self.track_panel(host.id.clone(), &panel, TrackedPanel::Terminal, window, cx);
        let handle = panel_handle(panel.clone());
        _ = self.dock_area.update(cx, |area, cx| {
            area.add_panel_view(handle, DockPlacement::Center, None, window, cx);
        });
        self.rebuild_rows(cx);
        cx.emit(HostExplorerEvent::SessionsChanged);
        Some(panel)
    }

    /// 创建一条已登记进名册、准备直接归入 [`SessionGroupPanel`] 的 SSH 终端。
    ///
    /// 与 [`Self::open_ssh_host_by_id`] 的差别在于**不先挂独立标签到 Dock**，
    /// 避免在界面上闪出一扇多余的独立标签页；归入会话组后绿色活跃点与退出清理照常生效。
    pub fn create_grouped_ssh_session(
        &mut self,
        host_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<TerminalPanel>> {
        let host = self
            .groups
            .iter()
            .flat_map(|group| group.hosts.iter())
            .find(|host| host.id.as_ref() == host_id && host.kind == HostKind::Ssh)?
            .clone();
        if let Some(network) = self.network_of(&host) {
            self.join_network(&network, window, cx);
        }
        let panel = TerminalPanel::new(
            host.clone(),
            self.service.clone(),
            self.dock_area.clone(),
            window,
            cx,
        );
        panel.update(cx, |s, cx| s.set_grouped(true, cx));
        self.track_panel(host.id.clone(), &panel, TrackedPanel::Terminal, window, cx);
        self.rebuild_rows(cx);
        Some(panel)
    }

    /// 把左侧某一个主机分组内的全部 SSH 主机一键以会话组形式打开。
    ///
    /// 若其中某台主机已经在中心区开着独立 SSH 标签，则直接原地吸纳进组（不断线、
    /// 不重复拨号）；其余未打开的 SSH 主机当场拨号并归入同一组。
    pub fn open_group_as_session_group(
        &mut self,
        group_name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dock_area) = self.dock_area.upgrade() else {
            return;
        };
        let ssh_hosts: Vec<Host> = self
            .groups
            .iter()
            .find(|group| group.name.as_ref() == group_name)
            .map(|group| {
                group
                    .hosts
                    .iter()
                    .filter(|host| host.kind == HostKind::Ssh)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        if ssh_hosts.is_empty() {
            return;
        }

        let standalone = SessionGroupPanel::standalone_ssh_tabs_in(&dock_area, cx);
        let mut used_standalone = HashSet::new();
        let mut sessions = Vec::with_capacity(ssh_hosts.len());
        for host in ssh_hosts {
            if let Some(existing) = standalone.iter().find(|tab| {
                tab.read(cx).host().id == host.id && !used_standalone.contains(&tab.entity_id())
            }) {
                used_standalone.insert(existing.entity_id());
                sessions.push(existing.clone());
            } else if let Some(panel) =
                self.create_grouped_ssh_session(host.id.as_ref(), window, cx)
            {
                sessions.push(panel);
            }
        }
        let _ = SessionGroupPanel::create_in_dock(
            Some(SharedString::from(group_name.to_owned())),
            sessions,
            false,
            &dock_area,
            window,
            cx,
        );
    }

    /// 该主机分组里包含多少台 SSH 主机（决定分组头是否提供「整组打开为会话组」按钮）。
    fn group_ssh_count(&self, name: &SharedString) -> usize {
        self.groups
            .iter()
            .find(|group| &group.name == name)
            .map(|group| {
                group
                    .hosts
                    .iter()
                    .filter(|host| host.kind == HostKind::Ssh)
                    .count()
            })
            .unwrap_or(0)
    }

    /// [`Self::open_host`] 的本体，把新开的那一扇的 id 交回来。
    ///
    /// 只有"复制会话"要它：新标签页得摆到源标签页右边，光有 `()` 认不出是哪一扇。
    fn open_host_returns(
        &mut self,
        host: &Host,
        persistent_session: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<PanelId> {
        self.select_host(host, cx);
        self.record_recent(&host.id);

        // 主机的类型决定开哪一扇会话窗：SSH / Telnet / 串口都进终端面板
        //（字节流同一套），底下协议在 [`crate::ui::panels::TerminalPane::dial`]
        // 里分派；VNC / RDP 各进自己的远端桌面；EasyTier 进组网状态面板。
        //
        // 组网主机只开一扇：它说的是"本机在不在这张网里"，第二扇只会是一个
        // 同名实例去抢同一个 SOCKS5 端口。已经开着就翻到前面，退出了的顺手
        // 重新加入（[`Self::join_network`]）。
        if host.kind == HostKind::EasyTier {
            let panel = self.join_network(host, window, cx);
            let id = PanelId::from(panel.entity_id());
            _ = self
                .dock_area
                .update(cx, |area, cx| area.select_panel(id, window, cx));
            self.rebuild_rows(cx);
            return Some(id);
        }
        // 代理选了"经组网"的主机：先把那张网加入（没开就开它的标签页），再开
        // 这台主机自己的会话 —— 后开的在前面，用户看到的是他点的那一台。会话
        // 那边的拨号在 [`crate::easytier::portal`] 等网就绪。那台组网主机已经
        // 删掉了的话这里什么也不做，拨号那一步会把话说清楚。
        if let Some(network) = self.network_of(host) {
            self.join_network(&network, window, cx);
        }
        // 这个入口只对 SSH 菜单开放。保留协议检查，避免未来其它调用方误把
        // Telnet 或串口主机当成能运行 tmux 的 SSH 主机。
        let persistent_session = if host.kind == HostKind::Ssh {
            persistent_session
        } else {
            None
        };
        let panel = match host.kind {
            HostKind::Ssh | HostKind::Telnet | HostKind::Serial => {
                let panel = if let Some(session) = persistent_session {
                    TerminalPanel::new_persistent(
                        host.clone(),
                        session,
                        self.service.clone(),
                        self.dock_area.clone(),
                        window,
                        cx,
                    )
                } else {
                    TerminalPanel::new(
                        host.clone(),
                        self.service.clone(),
                        self.dock_area.clone(),
                        window,
                        cx,
                    )
                };
                self.track_panel(host.id.clone(), &panel, TrackedPanel::Terminal, window, cx);
                panel_handle(panel)
            }
            HostKind::Sftp => {
                let panel = DockedSftpPanel::new(host.clone(), self.dock_area.clone(), window, cx);
                self.track_panel(host.id.clone(), &panel, TrackedPanel::Sftp, window, cx);
                panel_handle(panel)
            }
            HostKind::Ftp => {
                let panel = DockedFtpPanel::new(host.clone(), self.dock_area.clone(), window, cx);
                self.track_panel(host.id.clone(), &panel, TrackedPanel::Ftp, window, cx);
                panel_handle(panel)
            }
            HostKind::S3 => {
                let panel = DockedS3Panel::new(host.clone(), self.dock_area.clone(), window, cx);
                self.track_panel(host.id.clone(), &panel, TrackedPanel::S3, window, cx);
                panel_handle(panel)
            }
            HostKind::Webdav => {
                let panel =
                    DockedWebdavPanel::new(host.clone(), self.dock_area.clone(), window, cx);
                self.track_panel(host.id.clone(), &panel, TrackedPanel::Webdav, window, cx);
                panel_handle(panel)
            }
            HostKind::Vnc => {
                let panel = VncPanel::new(host.clone(), self.dock_area.clone(), window, cx);
                self.track_panel(host.id.clone(), &panel, TrackedPanel::Vnc, window, cx);
                panel_handle(panel)
            }
            HostKind::Rdp => {
                let panel = RdpPanel::new(host.clone(), self.dock_area.clone(), window, cx);
                self.track_panel(host.id.clone(), &panel, TrackedPanel::Rdp, window, cx);
                panel_handle(panel)
            }
            // 上面已经由 [`Self::join_network`] 开过、返回了。
            HostKind::EasyTier => return None,
        };
        // 交给 Dock 之前先记下 id：`Arc<dyn PanelView>` 进去之后，
        // "刚开的是哪一扇"就只剩这一个数了。
        let id = panel.panel_id(cx);
        _ = self.dock_area.update(cx, |area, cx| {
            area.add_panel_view(panel, DockPlacement::Center, None, window, cx);
        });

        self.rebuild_rows(cx);
        cx.emit(HostExplorerEvent::SessionsChanged);
        Some(id)
    }

    /// 复制会话：照着这条会话再开一扇 —— 同一条主机记录、重新拨一条连接。
    ///
    /// 走 [`Self::open_host`] 而不是自己造一个面板：名册要记上这一条（卡片上
    /// 那颗会话点才数得到它），代理选了"经组网"的主机也要先把网拉起来。
    /// 开出来的标签页摆在源标签页右边。
    fn duplicate_session(&mut self, source: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self
            .sessions
            .iter()
            .find(|session| session.panel.entity_id() == source)
        else {
            return;
        };
        // 这一声只有终端标签页会报（见 [`SessionEvent::Duplicate`]），别的类型
        // 进来是逻辑错误，当没听见。
        let TrackedPanel::Terminal(panel) = &panel.panel else {
            return;
        };
        let Some(panel) = panel.upgrade() else {
            return;
        };
        // 库里那份是正本（开会话之后用户可能改过配置）；记录被删了才退回
        // 面板手上那一份 —— 照旧能再拨一次，只是配置停在开会话那一刻。
        let host = panel.read(cx).host().clone();
        let host = self
            .host(&host.id)
            .map(|(_, host)| host.clone())
            .unwrap_or(host);
        let Some(duplicate) = self.open_host_returns(&host, None, window, cx) else {
            return;
        };
        self.place_after(PanelId::from(source), duplicate, window, cx);
    }

    /// 把 `panel` 挪到 `source` 右边 —— "复制"出来的那一份就该挨着原件，
    /// 而不是排到标签条末尾去。落地方式与 SFTP 编辑器那次"开在宿主旁边"
    /// （`sftp_editor::open_after_host`）同一条：先让 Dock 把它收下（落在第一个
    /// 标签组的末尾），再按源标签页的位置挪。
    fn place_after(
        &self,
        source: PanelId,
        panel: PanelId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(area) = self.dock_area.upgrade() else {
            return;
        };
        area.update(cx, |area, cx| {
            // 源标签页已经不在了（关掉了之类）就按 Dock 自己的落点来，不再挪。
            let target = area.layout(DockPlacement::Center).and_then(|tree| {
                let node = tree.find_panel_node(source)?;
                let PaneRef::Tabs { panels, .. } = tree.find_node(node)?.kind() else {
                    return None;
                };
                let ix = panels.iter().position(|held| *held == source)?;
                Some(InsertTarget::Tabs {
                    node,
                    ix: Some(ix + 1),
                    activate: true,
                })
            });
            if let Some(target) = target {
                area.move_panel(panel, target, window, cx);
            }
        });
    }

    /// 把本机接进一张网：那台组网主机已经开着一扇就交给它（退出了的重新加入、
    /// 正在退出的退完再进，见 [`EasyTierPanel::reopen`]），没开就新开一扇。
    /// 不动选中、不记"最近" —— 替别的主机加入时，用户要看的不是它。
    fn join_network(
        &mut self,
        network: &Host,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<EasyTierPanel> {
        if let Some(existing) = self.easytier_panel(&network.id) {
            existing.update(cx, |panel, cx| panel.reopen(network.clone(), cx));
            return existing;
        }
        let panel = EasyTierPanel::new(network.clone(), self.dock_area.clone(), window, cx);
        self.track_panel(
            network.id.clone(),
            &panel,
            TrackedPanel::EasyTier,
            window,
            cx,
        );
        let handle = panel_handle(panel.clone());
        _ = self.dock_area.update(cx, |area, cx| {
            area.add_panel_view(handle, DockPlacement::Center, None, window, cx);
        });
        panel
    }

    /// 这台主机经哪一张网去连（代理选了"经组网"、那台组网主机还在）。
    ///
    /// 配了跳板机的 SSH / SFTP 主机实际是从最外层跳板机拨出，所以先沿跳板链找到
    /// 最外层那一跳，再看它是不是走 EasyTier 组网。
    fn network_of(&self, host: &Host) -> Option<Host> {
        let entry = if matches!(host.kind, HostKind::Ssh | HostKind::Sftp)
            && crate::host::normalize_jump_host_id(host.jump_host_id.as_deref()).is_some()
        {
            let chain = crate::host::resolve_jump_chain(host, |id| {
                self.groups
                    .iter()
                    .flat_map(|group| &group.hosts)
                    .find(|candidate| candidate.id.as_ref() == id)
            })
            .ok()?;
            chain.into_iter().next().unwrap_or_else(|| host.clone())
        } else {
            host.clone()
        };
        match entry.proxy.mode {
            ProxyMode::EasyTier => self.network_host(&entry.proxy.network),
            _ => None,
        }
    }

    /// 这个 id 的那台组网主机。不是组网主机的不算 —— 一台主机换了连接类型，
    /// 指着它的那些"经组网"就指空了。
    fn network_host(&self, id: &SharedString) -> Option<Host> {
        self.host(id)
            .map(|(_, host)| host)
            .filter(|host| host.kind == HostKind::EasyTier)
            .cloned()
    }

    /// 名册上这台组网主机还开着的那一扇（关掉了、被回收了的不算）。
    fn easytier_panel(&self, host: &SharedString) -> Option<Entity<EasyTierPanel>> {
        self.sessions
            .iter()
            .find_map(|session| match &session.panel {
                TrackedPanel::EasyTier(panel) if &session.host == host => panel.upgrade(),
                _ => None,
            })
    }

    /// 把一扇会话窗记进名册，并盯着它的存亡。
    ///
    /// 卡片上那颗会话点不是"开过就亮"：连着才亮，断了、关了就回到默认色。
    /// 断和关这两件事都由标签页自己报（[`SessionEvent`]），这里只做两件事 ——
    /// 关掉的从名册上划掉，然后重画一帧。
    ///
    /// 还有一件：会话里也能改主机那一行（命令历史里那个 shell 集成开关），
    /// 那一下绕过了这个视图直接落库。手上这份 `groups` 是快照，听见
    /// [`SessionEvent::HostChanged`] 就得回库里重读一份，不然下次从列表里
    /// 开会话，带过去的还是开关扳之前的那份主机。
    ///
    /// `wrap` 是"这扇窗在名册上算哪一种"：终端、VNC、RDP、EasyTier 几个实体
    /// 类型都在这里落成 [`TrackedPanel`]，订阅与清理只写一遍。
    fn track_panel<P>(
        &mut self,
        host: SharedString,
        panel: &Entity<P>,
        wrap: fn(WeakEntity<P>) -> TrackedPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        P: EventEmitter<SessionEvent> + 'static,
    {
        self.sessions.push(TrackedSession {
            host,
            panel: wrap(panel.downgrade()),
        });

        cx.subscribe_in(
            panel,
            window,
            |this, panel, event: &SessionEvent, window, cx| {
                this.on_session_event(panel.entity_id(), event, window, cx)
            },
        )
        .detach();
    }

    /// 名册上的一条会话报上来的那件事怎么处置。几种会话窗共用这一份。
    fn on_session_event(
        &mut self,
        closed: gpui_kit::EntityId,
        event: &SessionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SessionEvent::Ended => self
                .sessions
                .retain(|session| session.panel.entity_id() != closed),
            SessionEvent::HostChanged => self.reload(window, cx),
            SessionEvent::Duplicate => self.duplicate_session(closed, window, cx),
            SessionEvent::LivenessChanged | SessionEvent::DialFailed => {}
        }
        // 顺手清掉已经被回收的那几条：窗口整个关掉时没有谁来报 `Ended`。
        self.sessions.retain(|session| session.panel.exists());
        if self.live_only {
            self.rebuild_rows(cx);
        } else {
            cx.notify();
        }
        cx.emit(HostExplorerEvent::SessionsChanged);
    }

    /// 卡片菜单里选中的那一项。开会话是这个视图自己的事（它连着 Dock）；
    /// 增删改也是 —— 服务层就在手上，编辑开对话框、删除先问一句都在这里办。
    fn run_host_action(
        &mut self,
        action: HostAction,
        host: &Host,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            HostAction::OpenTerminal => self.open_host(host, window, cx),
            HostAction::NewPersistentSession => {
                self.open_new_persistent_session_dialog(host, window, cx)
            }
            HostAction::AttachPersistentSession(session) => {
                self.open_persistent_host(host, session, window, cx)
            }
            HostAction::EditConfig => self.edit_host(host, window, cx),
            HostAction::Duplicate => self.duplicate_host(host, window, cx),
            HostAction::Delete => self.confirm_delete(host, window, cx),
        }
    }

    fn open_new_persistent_session_dialog(
        &mut self,
        host: &Host,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let explorer = cx.entity().downgrade();
        let host_for_connect = host.clone();
        PersistentSessionDialog::open(
            Rc::new(move |session, window, cx| {
                let explorer = explorer.clone();
                let host = host_for_connect.clone();
                window
                    .spawn(cx, async move |cx| {
                        _ = explorer.update_in(cx, |this, window, cx| {
                            this.open_persistent_host(&host, session, window, cx);
                        });
                    })
                    .detach();
            }),
            window,
            cx,
        );
    }

    /// 新建一台主机：空表单，提交后由 [`Self::host_created`] 收尾。
    pub fn new_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_host_form(None, window, cx);
    }

    /// 以预填草稿新建主机（欢迎页速连框按 `⌘↵` 或点保存时使用）。
    pub fn new_host_prefilled(
        &mut self,
        prefill: Host,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let credentials = self.credentials.clone();
        let service = self.service.clone();
        cx.spawn_in(window, async move |this, cx| {
            let vault = credentials.load_all().await.unwrap_or_default();
            _ = this.update_in(cx, |this, _window, cx| {
                let groups = this.groups.clone();
                HostFormWindow::open_prefilled(service, cx.entity(), &groups, prefill, &vault, cx);
            });
        })
        .detach();
    }

    /// 编辑一台主机：表单对话框按现有配置预填，提交后由 [`Self::host_updated`]
    /// 收尾。分组名从自己的快照里取 —— 它不在 [`Host`] 上。
    fn edit_host(&mut self, host: &Host, window: &mut Window, cx: &mut Context<Self>) {
        let Some((group, _)) = self.host(&host.id) else {
            return;
        };
        let group = group.name.clone();
        self.open_host_form(Some((host.clone(), group)), window, cx);
    }

    /// 开主机表单。
    ///
    /// 先把保险箱读一遍再弹：表单里"从保险箱选取"那个下拉的内容在它构造的
    /// 那一刻就定死了，弹出来之后再补进去是补不上的。读不出来（库挂了）
    /// 就当保险箱是空的，那个下拉整个不画 —— 一张少了取用入口的表单，
    /// 总比一张开不出来的表单强。
    ///
    /// 分组也在这儿取好交进去，不由表单自己去 `host_explorer` 里读：
    /// 这个方法多半是在主机视图自己的回调里调起来的（卡片菜单里的"编辑"
    /// 就是），那时候它正被租出去 —— 见 [`HostFormWindow::open`]。
    fn open_host_form(
        &mut self,
        editing: Option<(Host, SharedString)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let credentials = self.credentials.clone();
        let service = self.service.clone();
        cx.spawn_in(window, async move |this, cx| {
            let vault = credentials.load_all().await.unwrap_or_default();
            _ = this.update_in(cx, |this, _window, cx| {
                let groups = this.groups.clone();
                HostFormWindow::open(service, cx.entity(), &groups, editing, &vault, cx);
            });
        })
        .detach();
    }

    /// 照着一台主机再建一台：服务层里复制一份，选中那份副本。
    fn duplicate_host(&mut self, host: &Host, window: &mut Window, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let id = host.id.clone();
        let name = host.name.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = service.duplicate_host(&id).await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(copy) => {
                    this.reload(window, cx);
                    this.select_host(&copy, cx);
                }
                Err(error) => window.push_notification(
                    t!(
                        "host_explorer.duplicate_failed",
                        name => name,
                        error => format!("{error:#}"),
                    ),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    /// 删除前问一句。确认框是组件库现成的 [`AlertDialog`]，
    /// 会丢东西的动作配危险色的按钮。
    fn confirm_delete(&mut self, host: &Host, window: &mut Window, cx: &mut Context<Self>) {
        let service = self.service.clone();
        let explorer = cx.weak_entity();
        let id = host.id.clone();
        let name = host.name.clone();

        window.open_alert_dialog(cx, move |alert, _, _| {
            // 外壳闭包是 `Fn`，弹一次搭一次：捕获的工作对象在这里各自复制一份，
            // 才能挪进“删除”那个会消费它们的回调里。
            let service = service.clone();
            let explorer = explorer.clone();
            let id = id.clone();
            alert
                .title(t!("host_explorer.delete_title"))
                .description(SharedString::from(t!(
                    "host_explorer.delete_confirm",
                    name => name,
                )))
                .confirm()
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(t!("host_explorer.delete"))
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text(t!("host_explorer.cancel"))
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    let service = service.clone();
                    let explorer = explorer.clone();
                    let id = id.clone();
                    // 删除是异步的：确认框先收起，删完再刷新列表，失败弹通知。
                    window
                        .spawn(cx, async move |cx| {
                            let result = service.delete_host(&id).await;
                            explorer
                                .update_in(cx, |explorer, window, cx| match result {
                                    Ok(()) => explorer.host_deleted(&id, window, cx),
                                    Err(error) => window.push_notification(
                                        t!(
                                            "host_explorer.delete_failed",
                                            error => format!("{error:#}"),
                                        ),
                                        cx,
                                    ),
                                })
                                .ok();
                        })
                        .detach();
                    // 返回真：确认框收起，无论删没删成 —— 删不成已经有通知了。
                    true
                })
        });
    }

    /// 删除一个分组。组里还有主机时不动手：先把话说明白，主机挪走或删掉之后
    /// 分组才删得掉 —— 删分组不该连主机一起带走。空分组交给服务层删。
    fn delete_group(&mut self, name: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let Some(group) = self.groups.iter().find(|group| &group.name == name) else {
            return;
        };
        if !group.hosts.is_empty() {
            window.push_notification(
                t!(
                    "host_explorer.group_not_empty",
                    name => name,
                    count => group.hosts.len(),
                ),
                cx,
            );
            return;
        }

        let service = self.service.clone();
        let name = name.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = service.delete_group(&name).await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(()) => {
                    this.collapsed.remove(&name);
                    this.reload(window, cx);
                }
                Err(error) => window.push_notification(
                    t!("host_explorer.delete_group_failed", error => format!("{error:#}")),
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    /// 拖拽经过某一行时记下落点。
    ///
    /// 每一行都会收到所有的拖拽移动事件，不管指针在不在自己身上（`on_drag_move`
    /// 是这么设计的），所以“不在我身上”只能清掉我自己记的那一份 —— 无条件清空
    /// 会把别的行刚记下的落点抹掉，抹与记谁先谁后还取决于行的绘制顺序。
    fn track_drop(
        &mut self,
        id: &SharedString,
        event: &DragMoveEvent<DraggedHost>,
        cx: &mut Context<Self>,
    ) {
        // 谁在被拖，从载荷里读。每一行都会收到这个事件，所以随便哪一行记下来
        // 都是同一个答案 —— 原位那张卡片靠它画成“正在搬走”的样子。
        let dragged = event.drag(cx).host.id.clone();
        if self.dragging.as_ref() != Some(&dragged) {
            self.dragging = Some(dragged.clone());
            cx.notify();
        }

        let mine = matches!(&self.drop_target, Some(DropTarget::Host { id: at, .. }) if at == id);

        // 拖着一台主机悬在它自己身上不是落点：那一下松手什么也不会变。
        if !event.bounds.contains(&event.event.position) || &dragged == id {
            if mine {
                self.drop_target = None;
                cx.notify();
            }
            return;
        }

        // 上半张卡插到它前面，下半张插到它后面 —— 这样最后一个位置也够得着。
        let target = DropTarget::Host {
            id: id.clone(),
            after: event.event.position.y > event.bounds.center().y,
        };
        if self.drop_target.as_ref() != Some(&target) {
            self.drop_target = Some(target);
            cx.notify();
        }
    }

    /// 把一台主机移到落点：跨分组就是“移动到那个分组”，同分组就是排序。
    /// 顺序先改 [`HostGroup::hosts`] 本身（拖完的结果就是数据的样子），
    /// 再整体写回服务层 —— 下一次启动还是这个样子。
    fn move_host(
        &mut self,
        id: &SharedString,
        target: &DropTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dragging = None;
        self.drop_target = None;

        let Some((from_group, from_ix)) = self.locate(id) else {
            return;
        };
        let Some((to_group, to_ix)) = self.resolve(target) else {
            return;
        };

        let host = self.groups[from_group].hosts.remove(from_ix);
        // 落点是按移动前的下标算的，从同一个分组里先抽掉一台，它就往前挪了一位。
        let to_ix = match from_group == to_group && from_ix < to_ix {
            true => to_ix - 1,
            false => to_ix,
        };
        let hosts = &mut self.groups[to_group].hosts;
        let to_ix = to_ix.min(hosts.len());
        hosts.insert(to_ix, host);

        // 落进一个收起的分组就把它展开：不然这台主机看着像是被拖没了。
        let name = self.groups[to_group].name.clone();
        self.collapsed.remove(&name);

        // 顺序先落在内存里（拖完的结果就是数据的样子），再异步写回服务层；
        // 写不回去就把正本重读回来，别让内存和数据库各执一词。
        let service = self.service.clone();
        let layout = self.groups.clone();
        self.rebuild_rows(cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = service.persist_layout(&layout).await {
                let message = SharedString::from(
                    t!("host_explorer.save_order_failed", error => format!("{error:#}")),
                );
                this.update_in(cx, |this, window, cx| {
                    window.push_notification(message, cx);
                    this.reload(window, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    /// 一台主机现在待在哪儿：(分组下标, 组内下标)。
    fn locate(&self, id: &SharedString) -> Option<(usize, usize)> {
        self.groups
            .iter()
            .enumerate()
            .find_map(|(group_ix, group)| {
                group
                    .hosts
                    .iter()
                    .position(|host| &host.id == id)
                    .map(|host_ix| (group_ix, host_ix))
            })
    }

    /// 落点换算成插入位置：(分组下标, 插到组内第几位)。
    fn resolve(&self, target: &DropTarget) -> Option<(usize, usize)> {
        match target {
            DropTarget::Host { id, after } => {
                let (group_ix, host_ix) = self.locate(id)?;
                Some((group_ix, host_ix + usize::from(*after)))
            }
            DropTarget::GroupEnd(name) => {
                let group_ix = self.groups.iter().position(|group| &group.name == name)?;
                Some((group_ix, self.groups[group_ix].hosts.len()))
            }
        }
    }

    /// 按 id 找回一台主机，连同它所属的分组 —— 过滤时分组名也参与匹配。
    fn host(&self, id: &SharedString) -> Option<(&HostGroup, &Host)> {
        self.groups.iter().find_map(|group| {
            group
                .hosts
                .iter()
                .find(|host| &host.id == id)
                .map(|host| (group, host))
        })
    }

    fn is_host_live(&self, id: &SharedString, cx: &App) -> bool {
        self.sessions
            .iter()
            .filter(|session| &session.host == id)
            .any(|session| session.panel.alive(cx))
    }

    fn total_hosts(&self) -> usize {
        self.groups.iter().map(|group| group.hosts.len()).sum()
    }

    fn live_host_count(&self, cx: &App) -> usize {
        self.groups
            .iter()
            .flat_map(|group| &group.hosts)
            .filter(|host| self.is_host_live(&host.id, cx))
            .count()
    }

    fn group_has_live(&self, name: &SharedString, cx: &App) -> bool {
        self.groups
            .iter()
            .find(|group| &group.name == name)
            .is_some_and(|group| {
                group
                    .hosts
                    .iter()
                    .any(|host| self.is_host_live(&host.id, cx))
            })
    }

    /// 这台主机此刻的运行时状态，每帧现算。
    ///
    /// `connected` 的意思是"这台机器上还有活着的会话"：名册里属于它的那几条，
    /// 有一条还连着就算。**不留一份点亮过的记录** —— 会话断在什么时候、标签页
    /// 什么时候被关掉，都不是这个视图能预先知道的事，只有每次问一遍才不会
    /// 留下一颗永远亮着的点。
    ///
    /// `latency_ms` 还是 `None`：延迟要等连接层往这边推探测结果，见
    /// [`HostStatus::latency_ms`]。没有读数时卡片整段不画。
    fn status(&self, id: &SharedString, cx: &App) -> HostStatus {
        HostStatus {
            connected: self.is_host_live(id, cx),
            latency_ms: None,
        }
    }

    fn query(&self, cx: &App) -> String {
        self.search.read(cx).value().trim().to_lowercase()
    }

    fn matches(host: &Host, group: &HostGroup, query: &str) -> bool {
        if query.is_empty() {
            return true;
        }

        // 支持显式按标签前缀过滤，如 "tag:k8s"、"tag: k8s"、"tag：k8s"、"#k8s"
        if let Some(tag_query) = query
            .strip_prefix("tag:")
            .or_else(|| query.strip_prefix("tag："))
            .or_else(|| query.strip_prefix('#'))
        {
            let tag_query = tag_query.trim();
            if tag_query.is_empty() {
                return !host.tags.is_empty();
            }
            return host
                .tags
                .iter()
                .any(|tag| tag.to_lowercase().contains(tag_query));
        }

        host.name.to_lowercase().contains(query)
            || host.address().to_lowercase().contains(query)
            || group.name.to_lowercase().contains(query)
            || host
                .tags
                .iter()
                .any(|tag| tag.to_lowercase().contains(query))
    }

    fn is_narrowed(&self, cx: &App) -> bool {
        !self.query(cx).is_empty() || self.filter != HostFilter::All || self.live_only
    }

    /// 按当前的过滤词、协议筛选与活动会话开关重建整个列表。
    /// 搜索或仅看活动会话时全部展开，清空后回到用户自己的展开状态。
    fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        // 正筛着的那种协议最后一台被删掉或改了协议，它的片就没了 —— 回到“全部”，
        // 不然列表空着、却没有一片是选中的。
        if let HostFilter::Kind(kind) = self.filter
            && !present_kinds(&self.groups).contains(&kind)
        {
            self.filter = HostFilter::All;
        }

        let query = self.query(cx);
        let searching = !query.is_empty();
        // 筛着某种协议或活动会话时，一台都不剩的分组和搜索时一样不出现。
        let narrowed = searching || self.filter != HostFilter::All || self.live_only;
        let mut rows = Vec::new();
        let mut group_seen = 0usize;

        for group in &self.groups {
            let hosts: Vec<&Host> = group
                .hosts
                .iter()
                .filter(|host| {
                    self.filter.admits(host)
                        && (!self.live_only || self.is_host_live(&host.id, cx))
                        && Self::matches(host, group, &query)
                })
                .collect();
            // 平时空分组要留着 —— 它是能往里拖东西的落点，拖空了的分组也得有地方拖回去。
            if hosts.is_empty() && narrowed {
                continue;
            }

            let expanded = searching || self.live_only || !self.collapsed.contains(&group.name);
            rows.push(Row::Group {
                name: group.name.clone(),
                count: hosts.len(),
                expanded,
                is_first: group_seen == 0,
                is_empty: group.hosts.is_empty(),
            });
            group_seen += 1;

            if !expanded {
                continue;
            }
            for host in hosts {
                rows.push(Row::Host { host: host.clone() });
            }
        }

        self.row_sizes = Rc::new(
            rows.iter()
                .map(|row| size(px(0.), row.height()))
                .collect::<Vec<_>>(),
        );
        self.rows = rows;
        cx.notify();
    }

    /// 标题行：极简无底边，直接衔接下方搜索框；右端收纳「新建 ＋」「全部分组开合」「收起」。
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .flex_shrink_0()
            .h(PANEL_HEADER_HEIGHT)
            .pl(px(12.))
            .pr(px(10.))
            .gap(px(6.))
            .items_center()
            .child(
                Icon::new(SidebarView::Hosts.icon())
                    .with_size(px(15.))
                    .flex_shrink_0()
                    .text_color(palette::teal()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_semibold()
                    .child(SidebarView::Hosts.label()),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(2.))
                    .child(
                        Button::new("host-explorer-header-new")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Plus)
                            .tooltip(t!("host_explorer.new_host"))
                            .accessibility_id(t!("host_explorer.new_host"))
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(HostExplorerEvent::NewHost)),
                            ),
                    )
                    .child(
                        Button::new("host-explorer-new-session-group")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(AppIcon::Layers))
                            .tooltip(t!("session_group.new_tooltip"))
                            .accessibility_id(t!("session_group.new"))
                            .on_click(|_, window, cx| {
                                Workspace::open_new_session_group_dialog(Vec::new(), window, cx);
                            }),
                    )
                    .child(
                        Button::new("host-explorer-toggle-groups")
                            .ghost()
                            .xsmall()
                            .icon(IconName::ChevronsUpDown)
                            .tooltip(t!("host_explorer.toggle_groups"))
                            .accessibility_id(t!("host_explorer.toggle_groups"))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_all_groups(cx))),
                    )
                    .child(
                        collapse_button().on_click(
                            cx.listener(|_, _, _, cx| cx.emit(HostExplorerEvent::Collapse)),
                        ),
                    ),
            )
    }

    /// 搜索框 ＋ 无边框轻量协议筛选条。
    /// 仅 1 种协议时自动隐藏筛选条；协议较多时超出预算的部分收入右端 `+N ▾` 下拉，永不硬截断。
    fn render_filters(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query_empty = self.query(cx).is_empty();

        v_flex()
            .flex_shrink_0()
            .px(px(10.))
            .pt(px(2.))
            .pb(px(8.))
            .gap(px(7.))
            .child(
                Input::new(&self.search)
                    .small()
                    .cleanable(true)
                    .prefix(
                        Icon::new(IconName::Search)
                            .with_size(px(13.))
                            .text_color(palette::idle(cx)),
                    )
                    .when(query_empty, |this| {
                        this.when_some(
                            Kbd::binding_for_action(&FocusSearch, Some(KEY_CONTEXT), window),
                            |this, kbd| this.suffix(kbd.text_xs()),
                        )
                    })
                    .w_full()
                    .bg(palette::surface(cx)),
            )
            .children(self.render_protocol_bar(cx))
    }

    /// 无边框协议筛选条：选中态用柔和浅底色胶囊替代生硬蓝框。
    fn render_protocol_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let kinds = present_kind_counts(&self.groups);
        if kinds.len() <= 1 {
            return None;
        }

        let (inline, overflow) = partition_protocol_kinds(&kinds);
        let mut pills = Vec::with_capacity(inline.len() + 1);
        pills.push(self.render_filter_pill(
            0,
            HostFilter::All,
            SharedString::from(t!("host_explorer.filter_all")),
            cx,
        ));
        for (ix, (kind, _)) in inline.iter().enumerate() {
            pills.push(self.render_filter_pill(ix + 1, HostFilter::Kind(*kind), kind.label(), cx));
        }

        let overflow_trigger = (!overflow.is_empty()).then(|| {
            let active_in_overflow = overflow
                .iter()
                .find_map(|(kind, _)| (self.filter == HostFilter::Kind(*kind)).then_some(*kind));
            let label = match active_in_overflow {
                Some(kind) => kind.label(),
                None => SharedString::from(format!("+{}", overflow.len())),
            };
            let selected = active_in_overflow.is_some();
            let items: Vec<(HostKind, usize)> = overflow.to_vec();
            let active_filter = self.filter;
            let explorer = cx.weak_entity();

            let variant = self.filter_pill_variant(selected, cx);
            div().ml_auto().flex_shrink_0().child(
                Button::new("host-explorer-filter-more")
                    .custom(variant)
                    .xsmall()
                    .compact()
                    .h(px(22.))
                    .px(px(7.))
                    .rounded(px(5.))
                    .label(label)
                    .dropdown_caret(true)
                    .tooltip(t!("host_explorer.more_protocols"))
                    .accessibility_id(t!("host_explorer.more_protocols"))
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                        menu = menu.min_w(px(132.));
                        for &(kind, count) in &items {
                            let is_selected = active_filter == HostFilter::Kind(kind);
                            let name = kind.label();
                            let explorer = explorer.clone();
                            menu = menu.item(
                                PopupMenuItem::element(move |_, cx| {
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap_3()
                                        .child(name.clone())
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(palette::idle(cx))
                                                .child(SharedString::from(count.to_string())),
                                        )
                                })
                                .checked(is_selected)
                                .on_click(move |_, _, cx| {
                                    explorer
                                        .update(cx, |this, cx| {
                                            this.set_filter(HostFilter::Kind(kind), cx);
                                        })
                                        .ok();
                                }),
                            );
                        }
                        menu
                    }),
            )
        });

        Some(
            h_flex()
                .id("host-explorer-filters")
                .w_full()
                .items_center()
                .gap(px(2.))
                .children(pills)
                .children(overflow_trigger),
        )
    }

    fn filter_pill_variant(&self, selected: bool, cx: &App) -> ButtonCustomVariant {
        if selected {
            ButtonCustomVariant::new(cx)
                .color(palette::surface_strong(cx))
                .foreground(cx.theme().sidebar_foreground)
                .hover(palette::surface_strong(cx))
                .active(palette::surface_strong(cx))
        } else {
            ButtonCustomVariant::new(cx)
                .color(transparent_black())
                .foreground(palette::idle(cx))
                .hover(palette::surface(cx))
                .active(palette::surface_strong(cx))
        }
    }

    fn render_filter_pill(
        &self,
        ix: usize,
        filter: HostFilter,
        label: SharedString,
        cx: &mut Context<Self>,
    ) -> Button {
        let selected = self.filter == filter;
        let variant = self.filter_pill_variant(selected, cx);

        Button::new(("host-explorer-filter", ix))
            .custom(variant)
            .xsmall()
            .compact()
            .h(px(22.))
            .px(px(8.))
            .rounded(px(5.))
            .label(label)
            .on_click(cx.listener(move |this, _, _, cx| this.set_filter(filter, cx)))
    }

    /// 极简分组头：去掉冗余文件夹图标与右侧隐形占位，计数紧贴右缘对齐；
    /// 收起且含活动会话时在计数旁亮一枚 5px 绿色点；仅空分组悬停时原位换出删除按钮。
    fn render_group_row(
        &self,
        ix: usize,
        name: SharedString,
        count: usize,
        expanded: bool,
        is_first: bool,
        is_empty: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let toggled = name.clone();
        let dropped = name.clone();
        let show_live_dot = !expanded && self.group_has_live(&name, cx);
        let ssh_count = self.group_ssh_count(&name);
        let can_open_group = !is_empty && ssh_count >= 2;
        let has_hover_action = is_empty || can_open_group;
        let (label_color, label_hover_color, meta_color) = group_row_colors(cx);

        let row = ListItem::new(("group", ix))
            .w_full()
            .h(GROUP_ROW_HEIGHT)
            .px(px(8.))
            .rounded(px(6.))
            .group(GROUP_ROW_GROUP)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.))
                    .items_center()
                    .child(
                        Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .with_size(px(12.))
                        .flex_shrink_0()
                        .text_color(meta_color),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_medium()
                            .text_color(label_color)
                            .group_hover(GROUP_ROW_GROUP, move |style| {
                                style.text_color(label_hover_color)
                            })
                            .child(name),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_shrink_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .when(has_hover_action, |this| {
                                        this.group_hover(GROUP_ROW_GROUP, |style| style.invisible())
                                    })
                                    .when(show_live_dot, |this| {
                                        this.child(
                                            div()
                                                .flex_shrink_0()
                                                .size(px(5.))
                                                .rounded_full()
                                                .bg(palette::green()),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(11.))
                                            .text_color(meta_color)
                                            .child(SharedString::from(count.to_string())),
                                    ),
                            )
                            .when(is_empty, |this| {
                                this.child(
                                    div()
                                        .absolute()
                                        .right(px(-4.))
                                        .top_0()
                                        .bottom_0()
                                        .flex()
                                        .items_center()
                                        .invisible()
                                        .group_hover(GROUP_ROW_GROUP, |style| style.visible())
                                        .child(self.render_group_delete(&toggled, cx)),
                                )
                            })
                            .when(can_open_group, |this| {
                                this.child(
                                    div()
                                        .absolute()
                                        .right(px(-4.))
                                        .top_0()
                                        .bottom_0()
                                        .flex()
                                        .items_center()
                                        .invisible()
                                        .group_hover(GROUP_ROW_GROUP, |style| style.visible())
                                        .child(self.render_group_open_session_group(
                                            &toggled, ssh_count, cx,
                                        )),
                                )
                            }),
                    ),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(&toggled, cx)))
            .drag_over::<DraggedHost>(|style, _, _, _| style.bg(drop_tint()))
            .on_drop(cx.listener(move |this, dragged: &DraggedHost, window, cx| {
                let id = dragged.host.id.clone();
                this.move_host(&id, &DropTarget::GroupEnd(dropped.clone()), window, cx);
            }));

        div()
            .w_full()
            .h(group_row_height(is_first))
            .when(!is_first, |this| this.pt(GROUP_TOP_GAP))
            .pb(GROUP_ROW_GAP)
            .child(row)
    }

    /// 含 2+ 台 SSH 主机的分组悬停时原位显形的「整组打开为会话组」按钮。
    fn render_group_open_session_group(
        &self,
        name: &SharedString,
        ssh_count: usize,
        cx: &mut Context<Self>,
    ) -> Button {
        let opened = name.clone();
        let tooltip: SharedString =
            t!("session_group.open_folder_as_group", count => ssh_count).into();

        Button::new(SharedString::from(format!(
            "host-explorer-group-open-session-group:{name}"
        )))
        .ghost()
        .xsmall()
        .icon(Icon::new(AppIcon::Layers).text_color(palette::teal()))
        .tooltip(tooltip.clone())
        .accessibility_id(tooltip)
        .on_click(cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.open_group_as_session_group(opened.as_ref(), window, cx);
        }))
    }

    /// 空分组悬停时原位显形的删除按钮，不推歪分组计数。
    fn render_group_delete(&self, name: &SharedString, cx: &mut Context<Self>) -> Button {
        let deleted = name.clone();

        Button::new(SharedString::from(format!(
            "host-explorer-group-delete:{name}"
        )))
        .ghost()
        .xsmall()
        .icon(Icon::new(AppIcon::Trash).text_color(cx.theme().danger))
        .tooltip(t!("host_explorer.delete_group"))
        .accessibility_id(t!("host_explorer.delete_group"))
        .on_click(cx.listener(move |this, _, window, cx| {
            // 这一击只删分组，不再冒泡成分组头上的开合。
            cx.stop_propagation();
            this.delete_group(&deleted, window, cx);
        }))
    }

    /// 一台主机：全宽对齐（与分组头共享左右边界），不额外叠加缩进挤窄地址列。
    fn render_host_row(&self, ix: usize, host: &Host, cx: &mut Context<Self>) -> impl IntoElement {
        // 会话点这一帧的答案现算，见 [`Self::status`]。
        let status = self.status(&host.id, cx);
        let selected = self.selected.as_ref() == Some(&host.id);
        let dragging = cx.has_active_drag() && self.dragging.as_ref() == Some(&host.id);
        let clicked = host.clone();
        let actioned = host.clone();
        let dragged = host.clone();
        let tracked = host.id.clone();
        let dropped = host.id.clone();

        div()
            .id(("host-row", ix))
            .relative()
            .w_full()
            .h(host_row_height())
            .pb(HOST_ROW_GAP)
            .on_drag(
                DraggedHost { host: dragged },
                |dragged, click_offset, _, cx| {
                    let host = dragged.host.clone();
                    cx.new(|_| HostDragPreview { host, click_offset })
                },
            )
            .on_drag_move(
                cx.listener(move |this, event: &DragMoveEvent<DraggedHost>, _, cx| {
                    this.track_drop(&tracked, event, cx);
                }),
            )
            .on_drop(cx.listener(move |this, dragged: &DraggedHost, window, cx| {
                let target = this.drop_target.clone().unwrap_or(DropTarget::Host {
                    id: dropped.clone(),
                    after: false,
                });
                let id = dragged.host.id.clone();
                this.move_host(&id, &target, window, cx);
            }))
            .children(self.render_drop_line(&host.id, cx))
            .child(
                HostCard::new(("host", ix), host.clone(), status)
                    .selected(selected)
                    .dragging(dragging)
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        if event.click_count() >= 2 {
                            this.open_host(&clicked, window, cx);
                        } else {
                            this.select_host(&clicked, cx);
                        }
                    }))
                    .on_action(cx.listener(move |this, action: &HostAction, window, cx| {
                        this.run_host_action(action.clone(), &actioned, window, cx);
                    })),
            )
    }

    /// 插入位置那条线：画在卡片的上沿或下沿，线在哪儿松手后主机就落在哪儿。
    fn render_drop_line(&self, id: &SharedString, cx: &App) -> Option<impl IntoElement> {
        if !cx.has_active_drag() {
            return None;
        }

        let DropTarget::Host { id: at, after } = self.drop_target.as_ref()? else {
            return None;
        };
        if at != id {
            return None;
        }

        Some(
            div()
                .absolute()
                .left(DROP_INSET)
                .right(DROP_INSET)
                .h(DROP_LINE)
                .rounded_full()
                .bg(palette::blue())
                .map(|this| match after {
                    true => this.bottom_0(),
                    false => this.top_0(),
                }),
        )
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        match &self.rows[ix] {
            Row::Group {
                name,
                count,
                expanded,
                is_first,
                is_empty,
            } => self
                .render_group_row(
                    ix,
                    name.clone(),
                    *count,
                    *expanded,
                    *is_first,
                    *is_empty,
                    cx,
                )
                .into_any_element(),
            Row::Host { host } => self.render_host_row(ix, host, cx).into_any_element(),
        }
    }

    /// 空列表引导态：首次无主机时给「＋ 新建主机」，筛选命中为空时给「重置筛选」。
    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let narrowed = self.is_narrowed(cx);
        let blue = palette::blue();
        let primary_variant = ButtonCustomVariant::new(cx)
            .color(blue)
            .foreground(palette::on_accent())
            .hover(blue.lighten(0.08))
            .active(blue.darken(0.08));

        v_flex()
            .w_full()
            .pt(px(48.))
            .px(px(20.))
            .items_center()
            .gap(px(8.))
            .child(
                if narrowed {
                    Icon::new(IconName::Search)
                } else {
                    Icon::new(AppIcon::Server)
                }
                .with_size(px(20.))
                .text_color(palette::idle(cx).opacity(0.65)),
            )
            .child(
                div()
                    .text_xs()
                    .text_center()
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(if narrowed {
                        t!("host_explorer.no_match")
                    } else {
                        t!("host_explorer.empty_hosts")
                    })),
            )
            .when(narrowed, |this| {
                this.child(
                    div()
                        .text_size(px(11.))
                        .text_center()
                        .text_color(palette::idle(cx).opacity(0.7))
                        .child(SharedString::from(t!("host_explorer.no_match_hint"))),
                )
                .child(
                    div().pt(px(4.)).child(
                        Button::new("host-explorer-reset-filters")
                            .outline()
                            .small()
                            .label(t!("host_explorer.reset_filters"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reset_filters(window, cx);
                            })),
                    ),
                )
            })
            .when(!narrowed, |this| {
                this.child(
                    div().pt(px(4.)).child(
                        Button::new("host-explorer-empty-new")
                            .custom(primary_variant)
                            .bg(blue)
                            .small()
                            .rounded(cx.theme().radius)
                            .icon(IconName::Plus)
                            .label(t!("host_explorer.new_host"))
                            .on_click(
                                cx.listener(|_, _, _, cx| cx.emit(HostExplorerEvent::NewHost)),
                            ),
                    ),
                )
            })
    }

    fn render_list(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.rows.is_empty();

        div()
            .flex_1()
            .min_h_0()
            .when(empty, |this| this.child(self.render_empty(cx)))
            .when(!empty, |this| {
                this.child(
                    v_flex()
                        .id("host-explorer-rows")
                        .relative()
                        .size_full()
                        .child(
                            v_virtual_list(
                                cx.entity(),
                                "rows",
                                self.row_sizes.clone(),
                                |this, visible_range, _, cx| {
                                    visible_range.map(|ix| this.render_row(ix, cx)).collect()
                                },
                            )
                            .track_scroll(&self.scroll_handle)
                            .px(px(6.))
                            .py(px(6.)),
                        )
                        .scrollbar(&self.scroll_handle, ScrollbarAxis::Vertical),
                )
            })
    }

    /// 底部 30px 轻盈状态栏（与 Docker 视图同档）：
    /// 左侧展示活动会话数（可点击一键过滤）与总台数，右侧留一枚轻盈的「＋ 新建」。
    fn render_footer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.total_hosts();
        let live = self.live_host_count(cx);
        let show_live = live > 0 || self.live_only;

        let live_variant = if self.live_only {
            ButtonCustomVariant::new(cx)
                .color(palette::green().opacity(0.14))
                .foreground(cx.theme().sidebar_foreground)
                .hover(palette::green().opacity(0.2))
                .active(palette::green().opacity(0.25))
        } else {
            ButtonCustomVariant::new(cx)
                .color(transparent_black())
                .foreground(palette::idle(cx))
                .hover(palette::surface(cx))
                .active(palette::surface_strong(cx))
        };

        let add_variant = ButtonCustomVariant::new(cx)
            .color(transparent_black())
            .foreground(palette::idle(cx))
            .hover(palette::surface(cx))
            .active(palette::surface_strong(cx));

        h_flex()
            .flex_shrink_0()
            .h(FOOTER_HEIGHT)
            .pl(px(10.))
            .pr(px(8.))
            .items_center()
            .justify_between()
            .gap(px(6.))
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap(px(5.))
                    .when(show_live, |this| {
                        this.child(
                            Button::new("host-explorer-live-filter")
                                .custom(live_variant)
                                .xsmall()
                                .compact()
                                .h(px(20.))
                                .px(px(6.))
                                .rounded(px(5.))
                                .tooltip(t!("host_explorer.status_connected_tooltip"))
                                .accessibility_id(t!("host_explorer.status_connected_tooltip"))
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_live_only(cx)))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .size(px(6.))
                                                .rounded_full()
                                                .bg(palette::green()),
                                        )
                                        .child(div().text_size(px(11.)).child(SharedString::from(
                                            t!(
                                                "host_explorer.status_connected",
                                                count => live
                                            ),
                                        ))),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette::idle(cx).opacity(0.5))
                                .child("·"),
                        )
                    })
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(palette::idle(cx))
                            .child(SharedString::from(t!(
                                "host_explorer.status_total",
                                count => total
                            ))),
                    ),
            )
            .child(
                Button::new("host-explorer-new-host")
                    .custom(add_variant)
                    .xsmall()
                    .compact()
                    .h(px(22.))
                    .px(px(6.))
                    .rounded(px(5.))
                    .icon(Icon::new(IconName::Plus).with_size(px(12.)))
                    .label(t!("host_explorer.status_add"))
                    .tooltip(t!("host_explorer.new_host"))
                    .accessibility_id(t!("host_explorer.new_host"))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(HostExplorerEvent::NewHost))),
            )
    }
}

impl EventEmitter<HostExplorerEvent> for HostExplorerView {}

impl Focusable for HostExplorerView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for HostExplorerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("host-explorer")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            // ⌘F / Ctrl+F：焦点落到面板搜索框上。终端里的 ⌘F 不受影响。
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                let handle = this.search.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }))
            .size_full()
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().sidebar_foreground)
            .child(self.render_header(cx))
            .child(self.render_filters(window, cx))
            .child(Separator::horizontal().color(cx.theme().sidebar_border.opacity(0.6)))
            .child(self.render_list(cx))
            .child(Separator::horizontal().color(cx.theme().sidebar_border.opacity(0.6)))
            .child(self.render_footer(cx))
    }
}

#[cfg(test)]
#[path = "../../tests/ui/views/host_explorer.rs"]
mod tests;
