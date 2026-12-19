//! 智能助手面板 V2：多主机绑定 · 会话彻底解耦 · 类 Gemini 侧边会话管理。
//!
//! 相比旧版「1 对话绑 1 主机 + 切终端 Tab 强制切对话 + 运行中锁死切换 + 顶栏下拉」：
//! - **多主机（0..N 台）**：单条会话可绑定 0 台（纯对话 / 仅本机）、1 台或多台已打开的
//!   SSH 会话；支持**主动勾选**（顶栏下方多主机条 + `Popover` 勾选已打开会话）与
//!   **AI 对话中动态询问**（`select_hosts` 内联多选卡片）两种方式。
//! - **彻底解耦 + 后台并发运行**：切换中心区终端标签页**不再**切换 Agent 会话；
//!   运行态下沉为按会话 id 索引的 [`ActiveRun`] 表，某会话正在执行或等待审批时，仍可
//!   自由切到其他会话或新建会话，互不阻塞。
//! - **类 Gemini 侧边会话管理（形态 A）**：窄栏（<560px，含默认 380px）从左侧滑出
//!   256px 抽屉＋遮罩（选完自动收起，不挤压对话正文）；拉宽至 ≥560px 或点「切换双栏」
//!   自动展开为常驻双栏。每条会话标题正下方直接展示该会话绑定的主机胶囊与在线态。
//! - **新建会话默认预勾当前激活终端**：点「＋ 发起新会话」默认预勾中心区当前活动
//!   SSH 终端（无活跃远端终端则 0 台纯对话），用户可随时点 `×` 或在勾选弹层取消。
//! - **多主机批量审批**：支持单次批量命令（`hosts: [...]`）与并发/顺序多机命令的
//!   「全部批准（N 台）」。

mod cards;
mod host_bar;
mod sidebar;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, ThemeStyled as _,
    WindowExt as _,
    attachment::{
        Attachment, AttachmentActions, AttachmentGroup, AttachmentMedia, AttachmentStatus,
    },
    button::{Button, ButtonVariants as _},
    dock::{BasePanel, DockArea, DockEvent, Panel, PanelEvent},
    h_flex,
    input::{InputEvent, InputState, Textarea, TextareaState},
    scroll::ScrollableElement as _,
    spinner::Spinner,
    text::TextViewState,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Axis, ClipboardEntry, ClipboardItem, Context, Entity,
    EntityId, EventEmitter, FocusHandle, Focusable, FollowMode, InteractiveElement as _,
    IntoElement, ListAlignment, ListState, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window, canvas,
    div, linear_color_stop, linear_gradient, list, prelude::FluentBuilder as _, px, relative, rems,
};
use rust_i18n::t;

use crate::assistant::{
    self, AgentEvent, ApprovalDecision, BoundHost, CatalogHost, ChatImage, ChatMessage, ChatRole,
    CommandStatus, Conversation, HostConnectionCandidate, HostConnectionOutcome, HostPool,
    HostSummary, MessageBody, ModelTarget, Proposal, RunInput, SessionTarget, ThinkingEffort,
    TransferCard, TransferUpdate, Turn, TurnOutput, config as assistant_config,
    image::looks_like_image,
};
use crate::service::{AssistantService, AssistantTransfer};
use crate::ui::Workspace;
use crate::ui::elements::{SmoothListElement, SmoothScrollState, is_list_scrolled_up};
use crate::ui::menus::{
    ExecutionMode, ExecutionModeMenu, ModelGroup, ModelMenu, ThinkingEffortMenu,
};
use crate::ui::panels::{ActiveCenterPanel, OpenTerminalSession, SessionEvent, TerminalPanel};
use crate::ui::theme::{AppIcon, palette};
use crate::ui::views::{GUTTER, HEADER_HEIGHT, right_collapse_button};
use crate::ui::windows::{LlmConfigWindow, persist_assistant_config};

use cards::{
    BoundContext, Disclosure, is_step_body, preview_on_hover, render_message, reply_footers,
};
use sidebar::SidebarFilter;

/// 面板达到此宽度（560px）自动进入 Gemini 宽屏常驻双栏；低于此宽度走滑出抽屉（形态 A）。
const WIDE_SIDEBAR_THRESHOLD: Pixels = px(560.);
/// 宽屏双栏时左侧会话栏宽度。
pub(super) const SIDEBAR_WIDE_WIDTH: Pixels = px(228.);
/// 窄栏抽屉滑出时的宽度。
pub(super) const SIDEBAR_DRAWER_WIDTH: Pixels = px(256.);

/// 标题栏上对话名最多展示的字符数。
const TITLE_CHARS: usize = 24;
/// 带进一场运行的历史上限（用户/助手文字消息条数）。
const HISTORY_LIMIT: usize = 20;
/// 命令卡片展开输出上限（字符数）。
pub(super) const OUTPUT_DISPLAY_CHARS: usize = 1_200;

/// 调试边界表选择器常量（供 UI 自动化测试定位）。
const CONVERSATION_MENU_SELECTOR: &str = "assistant-conversation-menu";
pub(super) const COPY_SELECTOR: &str = "assistant-copy";
pub(super) const CARD_HEAD_SELECTOR: &str = "assistant-card-head";
pub(super) const CARD_OUTPUT_SELECTOR: &str = "assistant-card-output";
pub(super) const REASONING_HEAD_SELECTOR: &str = "assistant-reasoning-head";
pub(super) const REASONING_BODY_SELECTOR: &str = "assistant-reasoning-body";
const JUMP_TO_LATEST_SELECTOR: &str = "assistant-jump-to-latest";
pub(super) const SPEED_SELECTOR: &str = "assistant-speed";
pub(super) const MODEL_SELECTOR: &str = "assistant-model-name";
const DRAFT_REMOVE_SELECTOR: &str = "assistant-draft-remove";

/// 消息列表上下预渲染区高度。
const TRANSCRIPT_OVERDRAW: Pixels = px(400.);
const COMPOSER_MIN_ROWS: usize = 2;
const COMPOSER_MAX_ROWS: usize = 7;
const SEND_BUTTON_SIZE: Pixels = px(22.);
const STOP_ICON_BOX: Pixels = px(16.);
pub(super) const WRITE_PREVIEW_LINES: usize = 8;
const MAX_DRAFTS: usize = 5;
const DRAFT_THUMB: Pixels = px(40.);
pub(super) const MESSAGE_THUMB: Pixels = px(44.);
pub(super) const PREVIEW_EDGE: f32 = 360.;

/// 一件等着用户答复的事（单机/多机命令、传输或本机操作）。
struct PendingApproval {
    sessions: Vec<SharedString>,
    proposal: Proposal,
    respond: Option<oneshot::Sender<ApprovalDecision>>,
}

/// 自动连接单台未连接主机时的等待上限（留足时间给首次主机密钥信任确认框）。
const HOST_ASK_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// 自动打开一台未连接主机时的实时拨号状态。
#[derive(Clone)]
pub(super) enum DialStatus {
    Connecting,
    Connected(Option<SessionTarget>),
    Failed(SharedString),
}

/// 一张 `host_connection_ask` 卡片所处的阶段。
pub(super) enum HostAskPhase {
    /// 等待用户勾选目标主机并确认。
    Selecting,
    /// 用户已确认，正在自动打开未连接主机的 SSH 会话并等待连接就绪。
    Connecting {
        statuses: Vec<(SharedString, SharedString, DialStatus)>,
        _watchers: Vec<Subscription>,
        _timeout: Option<Task<()>>,
    },
}

/// 尝试自动打开一台已保存 SSH 主机的结果。
#[cfg_attr(not(test), allow(dead_code))]
enum OpenHostAttempt {
    /// 已经立即具备可用连接句柄。
    Ready(SessionTarget),
    /// 已在中心区打开终端标签页，正在后台异步拨号连接。
    Dialing(Entity<TerminalPanel>),
    /// 找不到该主机配置或无法打开会话。
    Failed(SharedString),
}

/// 一张等着用户勾选确认或正在自动连接主机的 `host_connection_ask` 卡片。
pub(super) struct PendingHostConnectionAsk {
    pub(super) reason: SharedString,
    pub(super) candidates: Vec<HostConnectionCandidate>,
    pub(super) recommended: HashSet<SharedString>,
    pub(super) selected: HashSet<SharedString>,
    pub(super) phase: HostAskPhase,
    pub(super) auto_opened: HashSet<SharedString>,
    respond: Option<oneshot::Sender<HostConnectionOutcome>>,
}

/// 一次正在搬的传输：它那张卡片在第几行，搬到哪儿了。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct LiveTransfer {
    pub index: usize,
    pub transferred: u64,
    pub total: u64,
}

/// 输入行上一张等着随下一条提问发出去的图。
struct Draft {
    id: SharedString,
    image: Option<ChatImage>,
}

/// 一张要贴上来的图从哪儿来。
enum Incoming {
    Bytes(Vec<u8>),
    File(PathBuf),
}

/// 正在流式写入的正文或思考片段。
struct Streaming {
    index: usize,
    text: String,
}

/// 单条会话正在进行的运行态（可位于前台或后台，互不锁死）。
struct ActiveRun {
    pool: HostPool,
    run_model: SharedString,
    messages: Vec<ChatMessage>,
    streaming: Option<Streaming>,
    reasoning: Option<Streaming>,
    transfers: HashMap<u64, LiveTransfer>,
    approvals: VecDeque<PendingApproval>,
    host_selection: Option<PendingHostConnectionAsk>,
    cancel: Arc<AtomicBool>,
    abort: Option<tokio::task::AbortHandle>,
    _task: Option<Task<()>>,
}

impl ActiveRun {
    fn new(
        pool: HostPool,
        run_model: SharedString,
        messages: Vec<ChatMessage>,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        Self {
            pool,
            run_model,
            messages,
            streaming: None,
            reasoning: None,
            transfers: HashMap::new(),
            approvals: VecDeque::new(),
            host_selection: None,
            cancel,
            abort: None,
            _task: None,
        }
    }
}

/// 按消息 id 持有的 Markdown 视图状态缓存。
struct CachedTextView {
    state: Entity<TextViewState>,
    parsed_fp: (usize, u64),
    _observer: Subscription,
}

fn source_fingerprint(source: &str) -> (usize, u64) {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in source.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    (source.len(), hash)
}

pub struct AssistantPanel {
    service: AssistantService,
    dock_area: WeakEntity<DockArea>,
    /// 当前窗口中心区所有已打开且存活的 SSH 会话（供多选绑定、执行与读终端使用）。
    open_sessions: Vec<OpenTerminalSession>,
    /// 中心区此刻聚焦的终端主机 id：仅用于「新建会话默认预勾」「当前终端筛选」「＋当前终端」，
    /// **绝不**在切换终端标签页时自动切换 Agent 会话。
    active_terminal_host_id: Option<SharedString>,
    /// 已订阅存活事件的终端实体 id 集合，避免布局微动时反复重订。
    watched_terminals: Vec<EntityId>,
    _liveness: Vec<Subscription>,
    _layout: Option<Subscription>,
    /// 全部会话快照（置顶在前、最近更新在前），跨主机统一管理。
    conversations: Vec<Conversation>,
    /// 当前正在查看的会话 id；`None` = 尚未发出第一句的空白新会话。
    active: Option<SharedString>,
    /// 空白新会话（`active == None`）的主机勾选草稿：新建时默认预勾当前激活终端，
    /// 允许用户手动取消进入 0 主机纯对话，或继续增选多台。
    draft_hosts: Vec<BoundHost>,
    /// 按会话 id 隔离的并发运行态表：支持后台持续运行与自由切换会话。
    runs: HashMap<SharedString, ActiveRun>,
    model_id: SharedString,
    effort: Option<ThinkingEffort>,
    /// 当前正在查看的那条会话的消息视图快照。
    messages: Vec<ChatMessage>,
    expanded: HashSet<SharedString>,
    list_state: ListState,
    smooth_scroll: SmoothScrollState,
    text_views: HashMap<SharedString, CachedTextView>,
    composer: Entity<TextareaState>,
    drafts: Vec<Draft>,
    _composer_subscription: Subscription,
    sidebar: bool,
    /// 类 Gemini 侧边会话栏开合态（形态 A）。
    drawer_open: bool,
    /// 最近量到的面板像素宽度，用于跨越 560px 自动切换「滑出抽屉 ↔ 常驻双栏」。
    last_width: Pixels,
    sidebar_search: Entity<InputState>,
    _search_subscription: Subscription,
    sidebar_filter: SidebarFilter,
    host_picker_open: bool,
    /// 启动时加载会话列表的异步任务；随面板释放自动取消，避免悬空前景任务。
    _reload_conversations_task: Option<Task<()>>,
    /// 切到空闲会话时读取历史消息的任务；再次切换或面板释放时取消旧读取。
    _load_messages_task: Option<Task<()>>,
    #[cfg(test)]
    catalog_override: Option<Vec<CatalogHost>>,
    #[cfg(test)]
    open_host_hook: Option<Rc<dyn Fn(&str, &mut Window, &mut App) -> OpenHostAttempt>>,
}

impl EventEmitter<PanelEvent> for AssistantPanel {}

impl Focusable for AssistantPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.composer.read(cx).focus_handle(cx)
    }
}

impl AssistantPanel {
    pub fn new(
        service: AssistantService,
        dock_area: WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::build(service, dock_area, window, cx);
        this.refresh_open_sessions(window, cx);
        this.precheck_active_terminal_for_draft();
        this.sync_composer_placeholder(window, cx);
        this.reload_all_conversations(window, cx);
        this
    }

    #[cfg(test)]
    fn from_snapshot(
        service: AssistantService,
        dock_area: WeakEntity<DockArea>,
        messages: Vec<ChatMessage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self::build(service, dock_area, window, cx);
        this.refresh_open_sessions(window, cx);
        this.precheck_active_terminal_for_draft();
        this.set_messages(messages, cx);
        this.sync_composer_placeholder(window, cx);
        this
    }

    fn build(
        service: AssistantService,
        dock_area: WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let list_state = ListState::new(0, ListAlignment::Top, TRANSCRIPT_OVERDRAW).measure_all();
        list_state.set_follow_mode(FollowMode::Tail);
        let weak_panel = cx.weak_entity();
        list_state.set_scroll_handler(move |_, _, cx| {
            let weak_panel = weak_panel.clone();
            cx.defer(move |cx| {
                let _ = weak_panel.update(cx, |_, cx| cx.notify());
            });
        });

        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t!("assistant.composer_pure_chat"))
                .submit_on_enter(true)
                .auto_grow(COMPOSER_MIN_ROWS, COMPOSER_MAX_ROWS)
        });
        let _composer_subscription = cx.subscribe_in(
            &composer,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { shift: false, .. } = event {
                    this.send(window, cx);
                }
            },
        );

        let sidebar_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(t!("assistant.sidebar_search")));
        let _search_subscription = cx.subscribe(&sidebar_search, |_, _, _: &InputEvent, cx| {
            cx.notify();
        });

        // 中心区布局一动就刷新已打开会话清单与连接句柄 —— 但绝不切换当前 Agent 会话！
        let _layout = dock_area.upgrade().map(|area| {
            cx.subscribe_in(&area, window, |this, _, event: &DockEvent, window, cx| {
                if matches!(event, DockEvent::LayoutChanged) {
                    this.refresh_open_sessions(window, cx);
                }
            })
        });

        let config = assistant_config::global();
        Self {
            service,
            dock_area,
            open_sessions: Vec::new(),
            active_terminal_host_id: None,
            watched_terminals: Vec::new(),
            _liveness: Vec::new(),
            _layout,
            conversations: Vec::new(),
            active: None,
            draft_hosts: Vec::new(),
            runs: HashMap::new(),
            model_id: config.default_model.into(),
            effort: config.default_effort,
            messages: Vec::new(),
            expanded: HashSet::new(),
            list_state,
            smooth_scroll: SmoothScrollState::new(),
            text_views: HashMap::new(),
            composer,
            drafts: Vec::new(),
            _composer_subscription,
            sidebar: false,
            drawer_open: false,
            last_width: px(380.),
            sidebar_search,
            _search_subscription,
            sidebar_filter: SidebarFilter::All,
            host_picker_open: false,
            _reload_conversations_task: None,
            _load_messages_task: None,
            #[cfg(test)]
            catalog_override: None,
            #[cfg(test)]
            open_host_hook: None,
        }
    }

    pub(crate) fn set_sidebar_mode(&mut self, on: bool) {
        self.sidebar = on;
    }

    /// 面板此刻是否处于宽屏常驻双栏档（≥560px）。
    pub(super) fn is_wide(&self) -> bool {
        self.last_width >= WIDE_SIDEBAR_THRESHOLD
    }

    /// 当前正在查看的会话是否正在运行中。
    pub(super) fn is_active_running(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|id| self.runs.contains_key(id))
    }

    /// 当前正在查看的会话对应的运行态（若有）。
    fn active_run(&self) -> Option<&ActiveRun> {
        self.active.as_ref().and_then(|id| self.runs.get(id))
    }

    /// 当前正在查看的会话绑定的主机列表（0..N 台）。
    pub(super) fn active_bound_hosts(&self) -> Vec<BoundHost> {
        match &self.active {
            Some(id) => self
                .conversations
                .iter()
                .find(|chat| &chat.id == id)
                .map(|chat| chat.hosts.clone())
                .unwrap_or_default(),
            None => self.draft_hosts.clone(),
        }
    }

    /// 当前会话绑定的主机里此刻在线（已打开连接）的台数。
    fn active_online_bound_count(&self) -> usize {
        let bound = self.active_bound_hosts();
        bound
            .iter()
            .filter(|h| self.open_sessions.iter().any(|s| s.target.id == h.id))
            .count()
    }

    /// 当前会话绑定的主机里此刻已关闭 / 未打开的主机名列表（仅用于温和提醒，不阻塞发送）。
    fn active_offline_bound_names(&self) -> Vec<SharedString> {
        self.active_bound_hosts()
            .into_iter()
            .filter(|h| !self.open_sessions.iter().any(|s| s.target.id == h.id))
            .map(|h| h.name)
            .collect()
    }

    // ─── 已打开会话清单（与 Agent 当前会话解耦） ─────────────────────────────

    /// 扫描中心区所有已打开且存活的 SSH 会话，刷新 `open_sessions` 与各运行态的 `HostPool`。
    ///
    /// **严格解耦**：此方法永不修改 `self.active`，切换终端标签页绝不会切走 Agent 对话。
    fn refresh_open_sessions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(area) = self.dock_area.upgrade() else {
            return;
        };
        let (sessions, terminals) = ActiveCenterPanel::all_open_sessions(&area, cx);
        let active_term = ActiveCenterPanel::in_center(&area, window, cx)
            .and_then(|panel| panel.session_target(cx))
            .map(|target| target.id);

        // 只在中心区终端实体清单真变了才重订存活事件，避免拖动分隔条时无谓重订。
        let term_ids: Vec<EntityId> = terminals.iter().map(Entity::entity_id).collect();
        if self.watched_terminals != term_ids {
            self._liveness = terminals
                .iter()
                .map(|panel| {
                    cx.subscribe_in(
                        panel,
                        window,
                        |this, _, event: &SessionEvent, window, cx| {
                            if event == &SessionEvent::LivenessChanged {
                                this.refresh_open_sessions(window, cx);
                            }
                        },
                    )
                })
                .collect();
            self.watched_terminals = term_ids;
        }

        let before_ids: Vec<SharedString> = self
            .open_sessions
            .iter()
            .map(|s| s.target.id.clone())
            .collect();
        let after_ids: Vec<SharedString> = sessions.iter().map(|s| s.target.id.clone()).collect();
        let active_changed = self.active_terminal_host_id != active_term;

        self.open_sessions = sessions;
        self.active_terminal_host_id = active_term;

        // 同步刷新所有正在运行中会话的主机池（包括可用会话列表与重连后的最新句柄）。
        self.sync_all_run_pools();

        if before_ids != after_ids || active_changed {
            self.sync_composer_placeholder(window, cx);
            cx.notify();
        }
    }

    /// 把最新已打开会话（与离线已绑定主机）同步进每一条正在运行的 `HostPool`。
    fn sync_all_run_pools(&self) {
        let available: Vec<HostSummary> = self
            .open_sessions
            .iter()
            .map(|s| s.target.summary())
            .collect();
        for (conv_id, run) in &self.runs {
            run.pool.set_available(available.clone());
            let bound_hosts = self
                .conversations
                .iter()
                .find(|chat| &chat.id == conv_id)
                .map(|chat| chat.hosts.as_slice())
                .unwrap_or(&[]);
            let live = self.resolve_live_targets(bound_hosts);
            let offline = resolve_offline_bound(bound_hosts, &live);
            run.pool.set_bound(live);
            run.pool.set_offline_bound(offline);
        }
    }

    /// 读取 WinSSH Pro 当前全部已保存 SSH 主机摘要（供 `list_hosts` 与 `host_connection_ask`）。
    fn discover_ssh_catalog(&self, window: &Window, cx: &App) -> Vec<CatalogHost> {
        #[cfg(test)]
        if let Some(catalog) = &self.catalog_override {
            return catalog.clone();
        }
        Workspace::ssh_catalog(window, cx)
    }

    /// 自动在中心区打开一台已保存的 SSH 主机（经 `HostExplorerView::open_ssh_host_by_id`）。
    fn open_ssh_host_for_ask(
        &self,
        host_id: &str,
        window: &mut Window,
        cx: &mut App,
    ) -> OpenHostAttempt {
        #[cfg(test)]
        if let Some(hook) = &self.open_host_hook {
            return hook(host_id, window, cx);
        }
        match Workspace::open_ssh_host(host_id, window, cx) {
            Some(panel) => match panel.read(cx).session_target(cx) {
                Some(target) => OpenHostAttempt::Ready(target),
                None => OpenHostAttempt::Dialing(panel),
            },
            None => OpenHostAttempt::Failed(t!("assistant.host_ask_open_failed").into()),
        }
    }

    fn resolve_live_targets(&self, hosts: &[BoundHost]) -> Vec<SessionTarget> {
        hosts
            .iter()
            .filter_map(|bound| {
                self.open_sessions
                    .iter()
                    .find(|s| s.target.id == bound.id && !s.target.handle.is_closed())
                    .map(|s| s.target.clone())
            })
            .collect()
    }

    /// 新建空白会话时默认预勾当前激活终端（若无活跃远端终端则保持 0 台纯对话）。
    fn precheck_active_terminal_for_draft(&mut self) {
        self.draft_hosts.clear();
        if let Some(active_id) = &self.active_terminal_host_id
            && let Some(sess) = self
                .open_sessions
                .iter()
                .find(|s| &s.target.id == active_id)
        {
            self.draft_hosts.push(BoundHost::new(
                sess.target.id.clone(),
                sess.target.name.clone(),
            ));
        }
    }

    // ─── 主机绑定修改（主动勾选 / 解绑 / AI 询问确认） ────────────────────────

    /// 勾选或取消勾选单台主机（供主机选择弹层点击）。
    pub(super) fn toggle_bound_host(
        &mut self,
        host: BoundHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut hosts = self.active_bound_hosts();
        if let Some(pos) = hosts.iter().position(|h| h.id == host.id) {
            hosts.remove(pos);
        } else {
            hosts.push(host);
        }
        self.set_active_hosts(hosts, window, cx);
    }

    /// 点主机胶囊上的 `×` 直接解绑这台主机。
    pub(super) fn unbind_host(
        &mut self,
        host_id: &SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut hosts = self.active_bound_hosts();
        hosts.retain(|h| &h.id != host_id);
        self.set_active_hosts(hosts, window, cx);
    }

    /// 把中心区当前激活的终端拉进当前会话（若尚未在列）。
    pub(super) fn bind_active_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(active_id) = self.active_terminal_host_id.clone() else {
            return;
        };
        let Some(sess) = self.open_sessions.iter().find(|s| s.target.id == active_id) else {
            return;
        };
        let mut hosts = self.active_bound_hosts();
        if !hosts.iter().any(|h| h.id == active_id) {
            hosts.push(BoundHost::new(
                sess.target.id.clone(),
                sess.target.name.clone(),
            ));
            self.set_active_hosts(hosts, window, cx);
        }
    }

    /// 整体替换当前正在查看的会话（或空白草稿）的绑定主机集合。
    pub(super) fn set_active_hosts(
        &mut self,
        hosts: Vec<BoundHost>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.active.clone() {
            self.set_conversation_hosts(&id, hosts, cx);
        } else {
            self.draft_hosts = hosts;
        }
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    /// 更新指定会话 id 的绑定主机并落库，同时刷新对应运行态的 `HostPool`。
    fn set_conversation_hosts(
        &mut self,
        conv_id: &SharedString,
        hosts: Vec<BoundHost>,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = self.conversations.iter_mut().find(|c| &c.id == conv_id) {
            chat.hosts = hosts.clone();
        }
        if let Some(run) = self.runs.get(conv_id) {
            let live = self.resolve_live_targets(&hosts);
            let offline = resolve_offline_bound(&hosts, &live);
            run.pool.set_bound(live);
            run.pool.set_offline_bound(offline);
        }
        let service = self.service.clone();
        let id = conv_id.clone();
        crate::db::runtime().spawn(async move {
            if let Err(error) = service.set_conversation_hosts(&id, &hosts).await {
                log::warn!("对话绑定主机存不下去：{error:#}");
            }
        });
        cx.notify();
    }

    // ─── 对话加载与侧边栏多会话管理 ──────────────────────────────────────────

    /// 启动时一次性加载全部历史对话（跨主机统一列表），默认打开最近一条。
    fn reload_all_conversations(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let service = self.service.clone();
        self._reload_conversations_task = Some(cx.spawn_in(window, async move |this, cx| {
            let conversations = match service.list_conversations().await {
                Ok(conversations) => conversations,
                Err(error) => {
                    log::warn!("助手对话列表读不出来：{error:#}");
                    return;
                }
            };
            let latest = conversations.first().map(|chat| chat.id.clone());
            let messages = match &latest {
                Some(id) => service.messages(id).await.unwrap_or_default(),
                None => Vec::new(),
            };
            _ = this.update_in(cx, |this, window, cx| {
                this.conversations = conversations;
                // 若启动这一拍用户还没发消息也没切会话，自动打开最近一条。
                if this.active.is_none() && this.messages.is_empty() && this.runs.is_empty() {
                    if let Some(id) = latest {
                        this.adopt_conversation(&id);
                        this.active = Some(id);
                        this.set_messages(messages, cx);
                    }
                    this.sync_composer_placeholder(window, cx);
                }
                cx.notify();
            });
        }));
    }

    /// 新开一段空白会话：不因其他会话在跑而禁点；默认预勾当前激活终端，允许取消。
    pub(super) fn new_conversation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._load_messages_task = None;
        self.active = None;
        self.host_picker_open = false;
        self.adopt_defaults();
        self.precheck_active_terminal_for_draft();
        self.set_messages(Vec::new(), cx);
        if !self.is_wide() {
            self.drawer_open = false;
        }
        self.sync_composer_placeholder(window, cx);
        let handle = self.composer.focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    /// 切到另一段会话（运行中的会话照常允许切走或切回，互不锁死！）。
    pub(super) fn open_conversation(
        &mut self,
        id: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active.as_ref() == Some(&id) {
            if !self.is_wide() {
                self.drawer_open = false;
                cx.notify();
            }
            return;
        }
        self.host_picker_open = false;
        self.adopt_conversation(&id);
        self.active = Some(id.clone());
        if !self.is_wide() {
            self.drawer_open = false;
        }

        // 若目标会话此刻正在后台运行，直接无缝接管它的实时内存消息流与待审批/待选主机卡片！
        if let Some(run) = self.runs.get(&id) {
            self._load_messages_task = None;
            let live_messages = run.messages.clone();
            self.set_messages(live_messages, cx);
            self.sync_composer_placeholder(window, cx);
            return;
        }

        // 空闲历史会话：从库里读消息。
        self.set_messages(Vec::new(), cx);
        self.sync_composer_placeholder(window, cx);
        let service = self.service.clone();
        self._load_messages_task = Some(cx.spawn_in(window, async move |this, cx| {
            let messages = service.messages(&id).await.unwrap_or_default();
            _ = this.update_in(cx, |this, window, cx| {
                // 等库的这一拍里用户又切走了、或该会话已经跑起来了就别覆盖。
                if this.active.as_ref() == Some(&id) && !this.runs.contains_key(&id) {
                    this.set_messages(messages, cx);
                    this.sync_composer_placeholder(window, cx);
                }
            });
        }));
    }

    /// 置顶 / 取消置顶指定会话。
    pub(super) fn toggle_pin_conversation(&mut self, id: SharedString, cx: &mut Context<Self>) {
        let Some(chat) = self.conversations.iter_mut().find(|c| c.id == id) else {
            return;
        };
        chat.pinned = !chat.pinned;
        let pinned = chat.pinned;
        let service = self.service.clone();
        crate::db::runtime().spawn(async move {
            if let Err(error) = service.set_conversation_pinned(&id, pinned).await {
                log::warn!("会话置顶存不下去：{error:#}");
            }
        });
        cx.notify();
    }

    /// 删掉指定会话（如果它正在后台跑，先中止运行再清理）。
    pub(super) fn delete_conversation_by_id(
        &mut self,
        id: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(mut run) = self.runs.remove(&id) {
            run.cancel.store(true, Ordering::Relaxed);
            if let Some(abort) = run.abort.take() {
                abort.abort();
            }
        }
        self.conversations.retain(|chat| chat.id != id);
        if self.active.as_ref() == Some(&id) {
            self.active = None;
            self.adopt_defaults();
            self.precheck_active_terminal_for_draft();
            self.set_messages(Vec::new(), cx);
            self.sync_composer_placeholder(window, cx);
        }
        let service = self.service.clone();
        crate::db::runtime().spawn(async move {
            if let Err(error) = service.delete_conversation(&id).await {
                log::warn!("助手对话删不掉：{error:#}");
            }
        });
        cx.notify();
    }

    fn apply_conversation_title(
        &mut self,
        id: &SharedString,
        title: SharedString,
        cx: &mut Context<Self>,
    ) {
        if let Some(chat) = self.conversations.iter_mut().find(|chat| &chat.id == id) {
            chat.title = title;
            cx.notify();
        }
    }

    fn start_title_generation(
        &self,
        id: SharedString,
        target: ModelTarget,
        excerpt: String,
        cx: &mut Context<Self>,
    ) {
        let service = self.service.clone();
        cx.spawn(async move |this, cx| {
            let title = match crate::db::run(assistant::generate_title(target, excerpt)).await {
                Ok(Some(title)) => title,
                Ok(None) => return,
                Err(error) => {
                    log::debug!("自动生成对话标题失败（保留默认标题）：{error:#}");
                    return;
                }
            };
            if let Err(error) = service.rename_conversation(&id, &title).await {
                log::debug!("对话自动标题回写跳过：{error:#}");
                return;
            }
            _ = this.update(cx, |this, cx| {
                this.apply_conversation_title(&id, title.into(), cx);
            });
        })
        .detach();
    }

    /// 同步输入框占位文案，反映 0 / 1 / N 台主机或运行态。
    fn sync_composer_placeholder(&self, window: &mut Window, cx: &mut Context<Self>) {
        let bound = self.active_bound_hosts();
        let placeholder: SharedString = if self.is_active_running() {
            t!("assistant.composer_running").into()
        } else if bound.is_empty() {
            t!("assistant.composer_pure_chat").into()
        } else if bound.len() == 1 {
            t!("assistant.composer_on_host", host => bound[0].name).into()
        } else {
            t!(
                "assistant.composer_multi_host",
                count => bound.len(),
                first => bound[0].name
            )
            .into()
        };
        self.composer.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx)
        });
    }

    fn fill_starter(&mut self, prompt: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |input, cx| {
            input.set_value(prompt, window, cx);
        });
        let handle = self.composer.focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    /// 将终端命令块作为一次新的提问直接发送给助手。
    pub(crate) fn ask_command_block(
        &mut self,
        command: SharedString,
        output: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_open_sessions(window, cx);
        self.bind_active_terminal(window, cx);
        let prompt: SharedString = format!(
            "{}\n\n{}\n```sh\n{}\n```\n\n{}\n```text\n{}\n```",
            t!("assistant.command_block_prompt"),
            t!("assistant.command_block_command"),
            command,
            t!("assistant.command_block_output"),
            output,
        )
        .into();
        self.composer.update(cx, |input, cx| {
            input.set_value(prompt, window, cx);
        });
        self.send(window, cx);
    }

    // ─── 消息快照与虚拟列表 ──────────────────────────────────────────────────

    fn set_messages(&mut self, messages: Vec<ChatMessage>, cx: &mut Context<Self>) {
        let count = messages.len();
        self.messages = messages;
        self.expanded.clear();
        self.text_views.clear();
        self.smooth_scroll.cancel();
        for idx in 0..count {
            if self.messages[idx].role == ChatRole::Assistant
                && let MessageBody::Text { text, .. } = &self.messages[idx].body
                && !text.is_empty()
            {
                let id = self.messages[idx].id.clone();
                let text = text.clone();
                self.ensure_text_view(&id, &text, cx);
            }
        }
        self.list_state.reset(count);
        self.list_state.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    fn ensure_text_view(
        &mut self,
        id: &SharedString,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        if let Some(entry) = self.text_views.get(id) {
            return entry.state.clone();
        }
        let state = cx.new(|cx| TextViewState::markdown(text, cx));
        let parsed_fp = source_fingerprint(state.read(cx).rendered_text().source());
        let msg_id = id.clone();
        let observer = cx.observe(&state, move |this, tv, cx| {
            this.on_text_view_changed(&msg_id, &tv, cx);
        });
        self.text_views.insert(
            id.clone(),
            CachedTextView {
                state: state.clone(),
                parsed_fp,
                _observer: observer,
            },
        );
        state
    }

    fn on_text_view_changed(
        &mut self,
        id: &SharedString,
        tv: &Entity<TextViewState>,
        cx: &mut Context<Self>,
    ) {
        let fp = source_fingerprint(tv.read(cx).rendered_text().source());
        let Some(entry) = self.text_views.get_mut(id) else {
            return;
        };
        if entry.parsed_fp == fp {
            return;
        }
        entry.parsed_fp = fp;
        if let Some(index) = self.messages.iter().position(|message| &message.id == id) {
            self.remeasure(index, cx);
        }
    }

    fn toggle_card(&mut self, id: &SharedString, index: usize, cx: &mut Context<Self>) {
        if !self.expanded.remove(id) {
            self.expanded.insert(id.clone());
        }
        self.remeasure(index, cx);
    }

    fn push_visible_message(&mut self, message: ChatMessage, cx: &mut Context<Self>) {
        let index = self.messages.len();
        if message.role == ChatRole::Assistant
            && let MessageBody::Text { text, .. } = &message.body
            && !text.is_empty()
        {
            self.ensure_text_view(&message.id, text, cx);
        }
        self.messages.push(message);
        self.list_state.splice(index..index, 1);
        let start = index.saturating_sub(1);
        self.list_state.remeasure_items(start..index + 1);
        if self.list_state.is_following_tail() {
            self.smooth_scroll.cancel();
        }
        cx.notify();
    }

    /// 往指定会话（前台或后台）追加一条消息。
    fn push_run_message(
        &mut self,
        conv_id: &SharedString,
        message: ChatMessage,
        cx: &mut Context<Self>,
    ) {
        if let Some(run) = self.runs.get_mut(conv_id) {
            run.messages.push(message.clone());
        }
        if self.active.as_ref() == Some(conv_id) {
            self.push_visible_message(message, cx);
        } else {
            cx.notify();
        }
    }

    fn scroll_to_end(&mut self, cx: &mut Context<Self>) {
        self.smooth_scroll.cancel();
        self.list_state.set_follow_mode(FollowMode::Tail);
        self.list_state.scroll_to_end();
        cx.notify();
    }

    fn local_id() -> SharedString {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        format!("local-{}", COUNTER.fetch_add(1, Ordering::Relaxed)).into()
    }

    // ─── 按会话隔离的流式输出与传输进度 ─────────────────────────────────────

    fn stream_delta_for(&mut self, conv_id: &SharedString, delta: &str, cx: &mut Context<Self>) {
        let is_active = self.active.as_ref() == Some(conv_id);
        let Some(run) = self.runs.get_mut(conv_id) else {
            return;
        };

        if let Some(streaming) = run.streaming.as_mut() {
            streaming.text.push_str(delta);
            let index = streaming.index;
            let text = SharedString::from(streaming.text.as_str());
            if let Some(message) = run.messages.get_mut(index) {
                message.body = MessageBody::text(text.clone());
            }
            if is_active {
                let mut msg_id = None;
                if let Some(message) = self.messages.get_mut(index) {
                    msg_id = Some(message.id.clone());
                    message.body = MessageBody::text(text.clone());
                }
                if let Some(id) = msg_id {
                    if let Some(entry) = self.text_views.get(&id) {
                        let tv = entry.state.clone();
                        tv.update(cx, |state, cx| state.push_str(delta, cx));
                    } else {
                        self.ensure_text_view(&id, &text, cx);
                        self.remeasure(index, cx);
                    }
                }
                cx.notify();
            }
            return;
        }

        if delta.trim().is_empty() {
            return;
        }
        let message = ChatMessage {
            id: Self::local_id(),
            role: ChatRole::Assistant,
            body: MessageBody::text(delta.to_owned()),
        };
        let index = run.messages.len();
        run.messages.push(message.clone());
        run.streaming = Some(Streaming {
            index,
            text: delta.to_owned(),
        });
        if is_active {
            self.push_visible_message(message, cx);
        }
    }

    fn reasoning_delta_for(&mut self, conv_id: &SharedString, delta: &str, cx: &mut Context<Self>) {
        let is_active = self.active.as_ref() == Some(conv_id);
        let Some(run) = self.runs.get_mut(conv_id) else {
            return;
        };

        if let Some(reasoning) = run.reasoning.as_mut() {
            reasoning.text.push_str(delta);
            let index = reasoning.index;
            let text = SharedString::from(reasoning.text.as_str());
            if let Some(message) = run.messages.get_mut(index) {
                message.body = MessageBody::Reasoning { text: text.clone() };
            }
            if is_active {
                let mut is_open = false;
                if let Some(message) = self.messages.get_mut(index) {
                    is_open = self.expanded.contains(&message.id);
                    message.body = MessageBody::Reasoning { text };
                }
                if is_open {
                    self.remeasure(index, cx);
                } else {
                    cx.notify();
                }
            }
            return;
        }

        if delta.trim().is_empty() {
            return;
        }
        let message = ChatMessage {
            id: Self::local_id(),
            role: ChatRole::Assistant,
            body: MessageBody::Reasoning {
                text: delta.to_owned().into(),
            },
        };
        let index = run.messages.len();
        run.messages.push(message.clone());
        run.reasoning = Some(Streaming {
            index,
            text: delta.to_owned(),
        });
        if is_active {
            self.push_visible_message(message, cx);
        }
    }

    fn end_turn_for(
        &mut self,
        conv_id: &SharedString,
        output: Option<TurnOutput>,
        cx: &mut Context<Self>,
    ) -> Vec<MessageBody> {
        let is_active = self.active.as_ref() == Some(conv_id);
        let mut finished = Vec::new();

        let (run_model, reasoning_slot, stream_slot) = {
            let Some(run) = self.runs.get_mut(conv_id) else {
                return finished;
            };
            (
                run.run_model.clone(),
                run.reasoning.take(),
                run.streaming.take(),
            )
        };

        // 1. 收尾思考段
        let canonical_reasoning = output
            .as_ref()
            .map(|o| o.reasoning.clone())
            .filter(|t| !t.trim().is_empty());
        match reasoning_slot {
            Some(slot) => {
                let body = MessageBody::Reasoning {
                    text: canonical_reasoning.unwrap_or(slot.text).into(),
                };
                if let Some(run) = self.runs.get_mut(conv_id)
                    && let Some(msg) = run.messages.get_mut(slot.index)
                {
                    msg.body = body.clone();
                }
                if is_active {
                    let mut is_open = false;
                    if let Some(msg) = self.messages.get_mut(slot.index) {
                        msg.body = body.clone();
                        is_open = self.expanded.contains(&msg.id);
                    }
                    if is_open {
                        self.remeasure(slot.index, cx);
                    } else {
                        cx.notify();
                    }
                }
                finished.push(body);
            }
            None => {
                if let Some(text) = canonical_reasoning {
                    let body = MessageBody::Reasoning { text: text.into() };
                    self.push_run_message(
                        conv_id,
                        ChatMessage {
                            id: Self::local_id(),
                            role: ChatRole::Assistant,
                            body: body.clone(),
                        },
                        cx,
                    );
                    finished.push(body);
                }
            }
        }

        // 2. 收尾正文段
        let body = match output {
            Some(output) => (!output.text.trim().is_empty())
                .then(|| MessageBody::reply(output.text, output.tokens_per_sec)),
            None => stream_slot
                .as_ref()
                .filter(|slot| !slot.text.trim().is_empty())
                .map(|slot| MessageBody::text(slot.text.clone())),
        }
        .map(|body| match run_model.is_empty() {
            true => body,
            false => body.with_model(run_model),
        });

        match (stream_slot, body) {
            (Some(slot), Some(body)) => {
                if let Some(run) = self.runs.get_mut(conv_id)
                    && let Some(msg) = run.messages.get_mut(slot.index)
                {
                    msg.body = body.clone();
                }
                if is_active {
                    let mut updated = None;
                    if let Some(msg) = self.messages.get_mut(slot.index) {
                        msg.body = body.clone();
                        if let MessageBody::Text { text, .. } = &msg.body
                            && !text.is_empty()
                        {
                            updated = Some((msg.id.clone(), text.clone()));
                        }
                    }
                    if let Some((id, text)) = updated {
                        if let Some(entry) = self.text_views.get(&id) {
                            let tv = entry.state.clone();
                            tv.update(cx, |state, cx| state.set_text(&text, cx));
                        } else {
                            self.ensure_text_view(&id, &text, cx);
                        }
                    }
                    self.remeasure(slot.index, cx);
                }
                finished.push(body);
            }
            (Some(slot), None) => {
                if let Some(run) = self.runs.get_mut(conv_id)
                    && slot.index < run.messages.len()
                {
                    run.messages.remove(slot.index);
                }
                if is_active {
                    self.remove_visible_message(slot.index, cx);
                }
            }
            (None, Some(body)) => {
                self.push_run_message(
                    conv_id,
                    ChatMessage {
                        id: Self::local_id(),
                        role: ChatRole::Assistant,
                        body: body.clone(),
                    },
                    cx,
                );
                finished.push(body);
            }
            (None, None) => {}
        }

        finished
    }

    fn remove_visible_message(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.messages.len() {
            return;
        }
        let removed = self.messages.remove(index);
        self.expanded.remove(&removed.id);
        self.text_views.remove(&removed.id);
        self.list_state.splice(index..index + 1, 0);
        let new_len = self.messages.len();
        if new_len > 0 {
            let lo = index.saturating_sub(1).min(new_len - 1);
            let hi = (index + 1).min(new_len);
            self.list_state.remeasure_items(lo..hi);
        }
        cx.notify();
    }

    fn remeasure(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.messages.len() {
            self.list_state.remeasure_items(index..index + 1);
        }
        cx.notify();
    }

    fn transfer_update_for(
        &mut self,
        conv_id: &SharedString,
        update: TransferUpdate,
        cx: &mut Context<Self>,
    ) -> Option<MessageBody> {
        let is_active = self.active.as_ref() == Some(conv_id);
        match update {
            TransferUpdate::Started { id, card } => {
                let message = ChatMessage {
                    id: Self::local_id(),
                    role: ChatRole::Assistant,
                    body: MessageBody::Transfer(card),
                };
                if let Some(run) = self.runs.get_mut(conv_id) {
                    let index = run.messages.len();
                    run.transfers.insert(
                        id,
                        LiveTransfer {
                            index,
                            ..Default::default()
                        },
                    );
                    run.messages.push(message.clone());
                }
                if is_active {
                    self.push_visible_message(message, cx);
                }
                None
            }
            TransferUpdate::Progress {
                id,
                transferred,
                total,
            } => {
                if let Some(run) = self.runs.get_mut(conv_id)
                    && let Some(live) = run.transfers.get_mut(&id)
                {
                    live.transferred = transferred;
                    live.total = total;
                    if is_active {
                        cx.notify();
                    }
                }
                None
            }
            TransferUpdate::Finished { id, card } => {
                let live = self.runs.get_mut(conv_id)?.transfers.remove(&id)?;
                let body = MessageBody::Transfer(card);
                if let Some(run) = self.runs.get_mut(conv_id)
                    && let Some(msg) = run.messages.get_mut(live.index)
                {
                    msg.body = body.clone();
                }
                if is_active {
                    if let Some(msg) = self.messages.get_mut(live.index) {
                        msg.body = body.clone();
                    }
                    self.remeasure(live.index, cx);
                }
                Some(body)
            }
        }
    }

    fn abandon_transfers_for(&mut self, conv_id: &SharedString, cx: &mut Context<Self>) {
        let is_active = self.active.as_ref() == Some(conv_id);
        let indices: Vec<usize> = match self.runs.get_mut(conv_id) {
            Some(run) => run
                .transfers
                .drain()
                .map(|(_, live)| {
                    if let Some(MessageBody::Transfer(card)) =
                        run.messages.get_mut(live.index).map(|m| &mut m.body)
                    {
                        card.status = CommandStatus::Failed;
                    }
                    live.index
                })
                .collect(),
            None => Vec::new(),
        };
        if is_active && !indices.is_empty() {
            for index in indices {
                if let Some(MessageBody::Transfer(card)) =
                    self.messages.get_mut(index).map(|m| &mut m.body)
                {
                    card.status = CommandStatus::Failed;
                }
            }
            cx.notify();
        }
    }

    // ─── 模型与思考强度 ─────────────────────────────────────────────────────

    fn adopt_defaults(&mut self) {
        let config = assistant_config::global();
        self.model_id = config.default_model.into();
        self.effort = config.default_effort;
    }

    fn adopt_conversation(&mut self, id: &SharedString) {
        match self.conversations.iter().find(|chat| &chat.id == id) {
            Some(chat) if !chat.model_id.is_empty() => {
                self.model_id = chat.model_id.clone();
                self.effort = chat.effort;
            }
            _ => self.adopt_defaults(),
        }
    }

    fn choose_model(&mut self, model_id: SharedString, cx: &mut Context<Self>) {
        let config = assistant_config::global();
        let effort = match config.find_model(&model_id) {
            Some((_, model)) => model.effort(self.effort).or(self.effort),
            None => self.effort,
        };
        self.choose(model_id, effort, cx);
    }

    fn choose(
        &mut self,
        model_id: SharedString,
        effort: Option<ThinkingEffort>,
        cx: &mut Context<Self>,
    ) {
        self.model_id = model_id.clone();
        self.effort = effort;

        let mut config = assistant_config::global();
        if config.default_model != model_id.as_ref() || config.default_effort != effort {
            config.default_model = model_id.to_string();
            config.default_effort = effort;
            persist_assistant_config(config, cx);
        }

        if let Some(id) = self.active.clone() {
            if let Some(chat) = self.conversations.iter_mut().find(|chat| chat.id == id) {
                chat.model_id = model_id.clone();
                chat.effort = effort;
            }
            let service = self.service.clone();
            crate::db::runtime().spawn(async move {
                if let Err(error) = service.set_conversation_model(&id, &model_id, effort).await {
                    log::warn!("对话的模型存不下去：{error:#}");
                }
            });
        }
        cx.notify();
    }

    // ─── 贴图 ───────────────────────────────────────────────────────────────

    fn attach(&mut self, incoming: Vec<Incoming>, window: &mut Window, cx: &mut Context<Self>) {
        if incoming.is_empty() {
            return;
        }
        let vision = assistant_config::global()
            .target(&self.model_id, self.effort)
            .is_some_and(|target| target.vision);
        if !vision {
            window.push_notification(t!("assistant.vision_off"), cx);
            return;
        }
        let room = MAX_DRAFTS.saturating_sub(self.drafts.len());
        if incoming.len() > room {
            window.push_notification(t!("assistant.too_many_images", count => MAX_DRAFTS), cx);
        }

        for source in incoming.into_iter().take(room) {
            let id = Self::local_id();
            self.drafts.push(Draft {
                id: id.clone(),
                image: None,
            });
            let prepare = cx.background_spawn(async move {
                match source {
                    Incoming::Bytes(bytes) => ChatImage::prepare(&bytes),
                    Incoming::File(path) => ChatImage::open(&path),
                }
            });
            cx.spawn_in(window, async move |this, cx| {
                let result = prepare.await;
                _ = this.update_in(cx, |this, window, cx| {
                    this.prepared(&id, result, window, cx);
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn prepared(
        &mut self,
        id: &SharedString,
        result: anyhow::Result<ChatImage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.drafts.iter().position(|draft| &draft.id == id) else {
            return;
        };
        match result {
            Ok(image) => self.drafts[index].image = Some(image),
            Err(error) => {
                self.drafts.remove(index);
                window.push_notification(
                    t!("assistant.image_failed", error => format!("{error:#}")),
                    cx,
                );
            }
        }
        cx.notify();
    }

    fn remove_draft(&mut self, id: &SharedString, cx: &mut Context<Self>) {
        self.drafts.retain(|draft| &draft.id != id);
        cx.notify();
    }

    fn paste_into_composer(
        &mut self,
        item: &ClipboardItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let has_text = item.entries().iter().any(
            |entry| matches!(entry, ClipboardEntry::String(string) if !string.text.is_empty()),
        );
        if has_text {
            return false;
        }
        let images = clipboard_images(item);
        if images.is_empty() {
            return false;
        }
        self.attach(images, window, cx);
        true
    }

    // ─── 读指定主机终端 & 执行模式 ──────────────────────────────────────────

    fn read_terminal_for(&self, host_id: &str, lines: usize, cx: &App) -> Option<String> {
        let session = self
            .open_sessions
            .iter()
            .find(|s| s.target.id.as_ref() == host_id)?;
        session.panel.as_ref()?.read(cx).recent_output(lines, cx)
    }

    fn set_execution_mode(mode: ExecutionMode, window: &mut Window, cx: &mut App) {
        let mut config = assistant_config::global();
        if config.auto_execute == mode.is_auto() {
            return;
        }
        config.auto_execute = mode.is_auto();
        persist_assistant_config(config, cx);
        window.refresh();
    }

    // ─── 发送与并发运行引擎 ──────────────────────────────────────────────────

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_active_running() {
            return;
        }
        let prompt = self.composer.read(cx).value().trim().to_string();
        if prompt.is_empty() && self.drafts.is_empty() {
            return;
        }

        let config = assistant_config::global();
        let Some(((_, model), target)) = config
            .resolve_model(&self.model_id)
            .zip(config.target(&self.model_id, self.effort))
            .filter(|(_, target)| target.ready())
        else {
            window.push_notification(t!("assistant.not_configured"), cx);
            return;
        };
        let model_id = SharedString::from(model.id.clone());
        let effort = target.effort;
        let title_target = config.title_target(&model_id);
        if !self.drafts.is_empty() {
            if !target.vision {
                window.push_notification(t!("assistant.vision_off"), cx);
                return;
            }
            if self.drafts.iter().any(|draft| draft.image.is_none()) {
                window.push_notification(t!("assistant.image_preparing"), cx);
                return;
            }
        }
        let images: Vec<ChatImage> = self
            .drafts
            .drain(..)
            .filter_map(|draft| draft.image)
            .collect();
        self.composer
            .update(cx, |input, cx| input.set_value("", window, cx));

        // 刷一遍当前窗口所有活跃会话句柄（不切换 Agent 会话！）。
        self.refresh_open_sessions(window, cx);

        let turns: Vec<Turn> = self
            .messages
            .iter()
            .filter_map(|message| match &message.body {
                MessageBody::Text { text, images, .. } => Some(Turn {
                    role: message.role,
                    text: text.to_string(),
                    images: images.clone(),
                }),
                MessageBody::Reasoning { .. }
                | MessageBody::Command { .. }
                | MessageBody::Transfer { .. }
                | MessageBody::HostBinding { .. } => None,
            })
            .collect();
        let start = turns.len().saturating_sub(HISTORY_LIMIT);
        let history = turns[start..].to_vec();

        let body = MessageBody::Text {
            text: prompt.clone().into(),
            images: images.clone(),
            tokens_per_sec: None,
            model: None,
        };
        let user_msg = ChatMessage {
            id: Self::local_id(),
            role: ChatRole::User,
            body: body.clone(),
        };
        self.push_visible_message(user_msg, cx);

        // 若是空白新会话，立刻分配稳定 id 并挂入列表（零主机或已勾选多主机皆可）。
        let is_new = self.active.is_none();
        let conv_id = match self.active.clone() {
            Some(id) => id,
            None => {
                let id = AssistantService::new_conversation_id();
                let hosts = self.draft_hosts.clone();
                let initial_title: SharedString = first_line_preview(&prompt);
                let now: SharedString = chrono::Local::now()
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
                    .into();
                self.conversations.insert(
                    0,
                    Conversation {
                        id: id.clone(),
                        title: initial_title,
                        hosts,
                        pinned: false,
                        updated_at: now,
                        model_id: model_id.clone(),
                        effort,
                    },
                );
                self.active = Some(id.clone());
                id
            }
        };

        let bound_hosts = self.active_bound_hosts();
        let pool = HostPool::default();
        let live_targets = self.resolve_live_targets(&bound_hosts);
        let offline_bound = resolve_offline_bound(&bound_hosts, &live_targets);
        pool.set_bound(live_targets);
        pool.set_offline_bound(offline_bound);
        pool.set_available(
            self.open_sessions
                .iter()
                .map(|s| s.target.summary())
                .collect(),
        );
        pool.set_catalog(self.discover_ssh_catalog(window, cx));

        let cancel = Arc::new(AtomicBool::new(false));
        let run_model: SharedString = target.model.clone().into();
        let mut active_run = ActiveRun::new(
            pool.clone(),
            run_model,
            self.messages.clone(),
            cancel.clone(),
        );

        let service = self.service.clone();
        let (events_tx, mut events_rx) = mpsc::unbounded();
        let run_conv_id = conv_id.clone();

        let task = cx.spawn_in(window, async move |this, cx| {
            let mut title_after_reply = false;
            let mut persisted = !is_new;

            if is_new {
                let prompt_for_title = prompt.clone();
                let title_target_now = (!prompt_for_title.trim().is_empty())
                    .then(|| title_target.clone())
                    .flatten();
                title_after_reply = prompt_for_title.trim().is_empty();

                match service
                    .create_conversation_with_id(
                        run_conv_id.clone(),
                        &prompt,
                        &bound_hosts,
                        &model_id,
                        effort,
                    )
                    .await
                {
                    Ok(chat) => {
                        persisted = true;
                        _ = this.update(cx, |this, cx| {
                            if let Some(slot) =
                                this.conversations.iter_mut().find(|c| c.id == chat.id)
                            {
                                slot.title = chat.title.clone();
                                slot.updated_at = chat.updated_at.clone();
                            }
                            if let Some(target) = title_target_now {
                                this.start_title_generation(
                                    run_conv_id.clone(),
                                    target,
                                    prompt_for_title,
                                    cx,
                                );
                            }
                            cx.notify();
                        });
                    }
                    Err(error) => {
                        log::warn!("助手对话建不了档，这一场只跑不存：{error:#}");
                    }
                }
            }

            if persisted
                && let Err(error) = service
                    .append_message(&run_conv_id, ChatRole::User, body)
                    .await
            {
                log::warn!("用户消息存不下去：{error:#}");
            }

            let run_handle = crate::db::runtime().spawn(assistant::run(RunInput {
                target,
                pool,
                history,
                prompt,
                images,
                events: events_tx,
                cancel,
                transfer: Arc::new(AssistantTransfer),
            }));
            let abort = run_handle.abort_handle();
            let attached = this.update(cx, |this, _| {
                if let Some(run) = this.runs.get_mut(&run_conv_id) {
                    run.abort = Some(abort);
                }
            });
            if attached.is_err() {
                run_handle.abort();
                return;
            }

            let save = async |finished: Vec<MessageBody>| {
                if !persisted {
                    return;
                }
                for body in finished {
                    if let Err(error) = service
                        .append_message(&run_conv_id, ChatRole::Assistant, body)
                        .await
                    {
                        log::warn!("助手消息存不下去：{error:#}");
                    }
                }
            };

            while let Some(event) = events_rx.next().await {
                let (role, body) = match event {
                    AgentEvent::ReasoningDelta(delta) => {
                        if this
                            .update(cx, |this, cx| {
                                this.reasoning_delta_for(&run_conv_id, &delta, cx)
                            })
                            .is_err()
                        {
                            return;
                        }
                        continue;
                    }
                    AgentEvent::TextDelta(delta) => {
                        if this
                            .update(cx, |this, cx| {
                                this.stream_delta_for(&run_conv_id, &delta, cx)
                            })
                            .is_err()
                        {
                            return;
                        }
                        continue;
                    }
                    AgentEvent::TurnEnd(output) => {
                        let title_excerpt = (title_after_reply && !output.text.trim().is_empty())
                            .then(|| output.text.clone());
                        let Ok(finished) = this.update(cx, |this, cx| {
                            if let (Some(target), Some(excerpt)) =
                                (title_target.clone(), title_excerpt)
                            {
                                title_after_reply = false;
                                this.start_title_generation(
                                    run_conv_id.clone(),
                                    target,
                                    excerpt,
                                    cx,
                                );
                            }
                            this.end_turn_for(&run_conv_id, Some(output), cx)
                        }) else {
                            return;
                        };
                        save(finished).await;
                        continue;
                    }
                    AgentEvent::Command {
                        session,
                        command,
                        output,
                        ok,
                    } => (
                        ChatRole::Assistant,
                        MessageBody::Command {
                            command: command.into(),
                            session,
                            output: output.into(),
                            status: if ok {
                                CommandStatus::Ok
                            } else {
                                CommandStatus::Failed
                            },
                        },
                    ),
                    AgentEvent::Transfer(update) => {
                        let Ok(finished) = this.update(cx, |this, cx| {
                            this.transfer_update_for(&run_conv_id, update, cx)
                        }) else {
                            return;
                        };
                        if let Some(body) = finished {
                            save(vec![body]).await;
                        }
                        continue;
                    }
                    AgentEvent::Approval(request) => {
                        let alive = this.update(cx, |this, cx| {
                            if let Some(run) = this.runs.get_mut(&run_conv_id) {
                                run.approvals.push_back(PendingApproval {
                                    sessions: request.sessions,
                                    proposal: request.proposal,
                                    respond: Some(request.respond),
                                });
                            }
                            cx.notify();
                        });
                        if alive.is_err() {
                            return;
                        }
                        continue;
                    }
                    AgentEvent::ReadTerminal(request) => {
                        let output = this.read_with(cx, |this, cx| {
                            this.read_terminal_for(&request.host_id, request.lines, cx)
                        });
                        let Ok(output) = output else {
                            return;
                        };
                        _ = request.respond.send(output);
                        continue;
                    }
                    AgentEvent::DiscoverHosts(respond) => {
                        let catalog = this.update_in(cx, |this, window, cx| {
                            this.refresh_open_sessions(window, cx);
                            let catalog = this.discover_ssh_catalog(window, cx);
                            for run in this.runs.values() {
                                run.pool.set_catalog(catalog.clone());
                            }
                            catalog
                        });
                        let Ok(catalog) = catalog else {
                            return;
                        };
                        _ = respond.send(catalog);
                        continue;
                    }
                    AgentEvent::HostConnectionAsk(request) => {
                        let alive = this.update(cx, |this, cx| {
                            let recommended: HashSet<SharedString> =
                                request.recommended.into_iter().collect();
                            let selected = recommended.clone();
                            let mut candidates = request.candidates;
                            // 推荐主机置顶，其余维持「已连接 → 离线已绑 → 已保存未连接」顺序。
                            candidates.sort_by_key(|c| {
                                (!recommended.contains(&c.id), !c.connected, !c.bound)
                            });
                            if let Some(run) = this.runs.get_mut(&run_conv_id) {
                                run.host_selection = Some(PendingHostConnectionAsk {
                                    reason: request.reason,
                                    candidates,
                                    recommended,
                                    selected,
                                    phase: HostAskPhase::Selecting,
                                    auto_opened: HashSet::new(),
                                    respond: Some(request.respond),
                                });
                            }
                            cx.notify();
                        });
                        if alive.is_err() {
                            return;
                        }
                        continue;
                    }
                };
                if persisted
                    && let Err(error) = service
                        .append_message(&run_conv_id, role, body.clone())
                        .await
                {
                    log::warn!("助手消息存不下去：{error:#}");
                }
                if this
                    .update(cx, |this, cx| {
                        this.push_run_message(
                            &run_conv_id,
                            ChatMessage {
                                id: Self::local_id(),
                                role,
                                body,
                            },
                            cx,
                        );
                    })
                    .is_err()
                {
                    return;
                }
            }

            let leftover = this
                .update(cx, |this, cx| this.end_turn_for(&run_conv_id, None, cx))
                .unwrap_or_default();
            save(leftover).await;

            let failure = match run_handle.await {
                Ok(Ok(())) => None,
                Ok(Err(error)) => Some(format!("{error:#}")),
                Err(join_error) if join_error.is_cancelled() => None,
                Err(join_error) => Some(join_error.to_string()),
            };
            _ = this.update_in(cx, |this, window, cx| {
                this.abandon_transfers_for(&run_conv_id, cx);
                if let Some(reason) = failure {
                    this.push_run_message(
                        &run_conv_id,
                        ChatMessage {
                            id: Self::local_id(),
                            role: ChatRole::Assistant,
                            body: MessageBody::text(t!("assistant.run_failed", error => reason)),
                        },
                        cx,
                    );
                }
                this.runs.remove(&run_conv_id);
                if this.active.as_ref() == Some(&run_conv_id) {
                    this.remeasure(this.messages.len().saturating_sub(1), cx);
                    this.sync_composer_placeholder(window, cx);
                }
                cx.notify();
            });
        });

        active_run._task = Some(task);
        self.runs.insert(conv_id, active_run);
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    /// 停止当前正在查看的这一场运行（不影响后台其他会话）。
    fn stop_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.active.clone() else {
            return;
        };
        let Some(run) = self.runs.get_mut(&id) else {
            return;
        };
        run.cancel.store(true, Ordering::Relaxed);
        if let Some(abort) = run.abort.take() {
            abort.abort();
        }
        run.approvals.clear();
        run.host_selection = None;
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    /// 审批答复：支持拒绝、单条批准、以及「全部批准（N 台）」。
    pub(super) fn decide_approval(
        &mut self,
        approve: bool,
        approve_all: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(conv_id) = self.active.clone() else {
            return;
        };
        let Some(mut pending) = self
            .runs
            .get_mut(&conv_id)
            .and_then(|run| run.approvals.pop_front())
        else {
            return;
        };

        if approve {
            if let Some(respond) = pending.respond.take() {
                _ = respond.send(ApprovalDecision::Approve {
                    approve_all_for_run: approve_all,
                });
            }
            // 点「全部批准（N 台）」时，顺带批掉队列里排着的其他远端命令待审项
            // （绝不绕过本地写入或 SFTP 传输的安全审核）。
            if approve_all && let Some(run) = self.runs.get_mut(&conv_id) {
                let mut kept = VecDeque::new();
                while let Some(mut item) = run.approvals.pop_front() {
                    if matches!(item.proposal, Proposal::Command(_)) {
                        if let Some(respond) = item.respond.take() {
                            _ = respond.send(ApprovalDecision::Approve {
                                approve_all_for_run: true,
                            });
                        }
                    } else {
                        kept.push_back(item);
                    }
                }
                run.approvals = kept;
            }
            cx.notify();
            return;
        }

        if let Some(respond) = pending.respond.take() {
            _ = respond.send(ApprovalDecision::Deny);
        }

        let denied_bodies: Vec<MessageBody> = match pending.proposal {
            Proposal::Command(command) => {
                let sessions = if pending.sessions.is_empty() {
                    vec![SharedString::default()]
                } else {
                    pending.sessions
                };
                sessions
                    .into_iter()
                    .map(|session| MessageBody::Command {
                        command: command.clone().into(),
                        session,
                        output: SharedString::default(),
                        status: CommandStatus::Denied,
                    })
                    .collect()
            }
            Proposal::Transfer(request) => vec![MessageBody::Transfer(TransferCard::planned(
                pending.sessions.into_iter().next().unwrap_or_default(),
                &request,
                CommandStatus::Denied,
            ))],
            Proposal::Local(review) => vec![MessageBody::Command {
                command: review.action.describe().into(),
                session: pending.sessions.into_iter().next().unwrap_or_default(),
                output: SharedString::default(),
                status: CommandStatus::Denied,
            }],
            Proposal::LocalShell(command) => vec![MessageBody::Command {
                command: command.describe().into(),
                session: pending.sessions.into_iter().next().unwrap_or_default(),
                output: SharedString::default(),
                status: CommandStatus::Denied,
            }],
        };

        for body in denied_bodies {
            let service = self.service.clone();
            let id = conv_id.clone();
            let record = body.clone();
            crate::db::runtime().spawn(async move {
                if let Err(error) = service
                    .append_message(&id, ChatRole::Assistant, record)
                    .await
                {
                    log::warn!("拒绝记录存不下去：{error:#}");
                }
            });
            self.push_run_message(
                &conv_id,
                ChatMessage {
                    id: Self::local_id(),
                    role: ChatRole::Assistant,
                    body,
                },
                cx,
            );
        }
        cx.notify();
    }

    // ─── AI 内联 `host_connection_ask` 卡片与自动连接编排 ────────────────────

    pub(super) fn toggle_pending_host_selection(
        &mut self,
        host_id: &SharedString,
        cx: &mut Context<Self>,
    ) {
        let Some(conv_id) = self.active.as_ref() else {
            return;
        };
        if let Some(run) = self.runs.get_mut(conv_id)
            && let Some(sel) = run.host_selection.as_mut()
            && matches!(sel.phase, HostAskPhase::Selecting)
        {
            if !sel.selected.remove(host_id) {
                sel.selected.insert(host_id.clone());
            }
            cx.notify();
        }
    }

    /// 响应 `host_connection_ask` 卡片的「暂不连接」或「确认并连接 / 确认绑定」：
    /// 选中主机里尚无活跃连接者将自动在中心区打开 SSH 会话、订阅就绪事件并在连上后自动绑定。
    pub(super) fn confirm_pending_host_connection(
        &mut self,
        confirm: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conv_id) = self.active.clone() else {
            return;
        };

        // 用户选择跳过 / 取消：直接收走卡片并通知工具继续纯对话。
        if !confirm {
            let Some(mut selection) = self
                .runs
                .get_mut(&conv_id)
                .and_then(|run| run.host_selection.take())
            else {
                return;
            };
            self.record_host_binding_trace(&conv_id, Vec::new(), cx);
            if let Some(respond) = selection.respond.take() {
                _ = respond.send(HostConnectionOutcome {
                    skipped: true,
                    ..Default::default()
                });
            }
            self.sync_composer_placeholder(window, cx);
            cx.notify();
            return;
        }

        // 先刷新一遍活跃会话表，免得用户在弹卡片期间刚手动连上某台主机而重复开新标签。
        self.refresh_open_sessions(window, cx);

        let chosen: Vec<HostConnectionCandidate> = {
            let Some(run) = self.runs.get(&conv_id) else {
                return;
            };
            let Some(sel) = run.host_selection.as_ref() else {
                return;
            };
            if !matches!(sel.phase, HostAskPhase::Selecting) {
                return;
            }
            sel.candidates
                .iter()
                .filter(|c| sel.selected.contains(&c.id))
                .cloned()
                .collect()
        };

        if chosen.is_empty() {
            return;
        }

        let mut statuses: Vec<(SharedString, SharedString, DialStatus)> =
            Vec::with_capacity(chosen.len());
        let mut auto_opened: HashSet<SharedString> = HashSet::new();
        let mut watchers: Vec<Subscription> = Vec::new();

        for candidate in chosen {
            if let Some(existing) = self
                .open_sessions
                .iter()
                .find(|s| s.target.id == candidate.id && !s.target.handle.is_closed())
            {
                statuses.push((
                    candidate.id,
                    candidate.name,
                    DialStatus::Connected(Some(existing.target.clone())),
                ));
                continue;
            }

            // 未连接主机：自动在中心区打开 SSH 会话并订阅其存活/失败/关闭事件！
            auto_opened.insert(candidate.id.clone());
            match self.open_ssh_host_for_ask(&candidate.id, window, cx) {
                OpenHostAttempt::Ready(target) => {
                    statuses.push((
                        candidate.id,
                        candidate.name,
                        DialStatus::Connected(Some(target)),
                    ));
                }
                OpenHostAttempt::Dialing(panel) => {
                    let watch_conv = conv_id.clone();
                    let watch_host = candidate.id.clone();
                    let sub = cx.subscribe_in(
                        &panel,
                        window,
                        move |this, panel, event: &SessionEvent, window, cx| match event {
                            SessionEvent::LivenessChanged => {
                                if let Some(target) = panel.read(cx).session_target(cx) {
                                    this.on_host_ask_dial_update(
                                        &watch_conv,
                                        &watch_host,
                                        DialStatus::Connected(Some(target)),
                                        window,
                                        cx,
                                    );
                                }
                            }
                            SessionEvent::DialFailed => {
                                this.on_host_ask_dial_update(
                                    &watch_conv,
                                    &watch_host,
                                    DialStatus::Failed(t!("assistant.host_ask_dial_failed").into()),
                                    window,
                                    cx,
                                );
                            }
                            SessionEvent::Ended => {
                                this.on_host_ask_dial_update(
                                    &watch_conv,
                                    &watch_host,
                                    DialStatus::Failed(t!("assistant.host_ask_tab_closed").into()),
                                    window,
                                    cx,
                                );
                            }
                            SessionEvent::HostChanged | SessionEvent::Duplicate => {}
                        },
                    );
                    watchers.push(sub);
                    statuses.push((candidate.id, candidate.name, DialStatus::Connecting));
                }
                OpenHostAttempt::Failed(reason) => {
                    statuses.push((candidate.id, candidate.name, DialStatus::Failed(reason)));
                }
            }
        }

        if let Some(run) = self.runs.get_mut(&conv_id)
            && let Some(sel) = run.host_selection.as_mut()
        {
            sel.auto_opened = auto_opened;
        }

        let any_connecting = statuses
            .iter()
            .any(|(_, _, status)| matches!(status, DialStatus::Connecting));
        if !any_connecting {
            self.finish_host_connection_ask(&conv_id, statuses, window, cx);
            return;
        }

        // 有未完成拨号的主机：卡片切到「正在自动连接」实时进度态并挂超时守护。
        let timeout_conv = conv_id.clone();
        let timeout = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(HOST_ASK_CONNECT_TIMEOUT)
                .await;
            _ = this.update_in(cx, |this, window, cx| {
                this.settle_remaining_host_ask(
                    &timeout_conv,
                    t!("assistant.host_ask_timeout").into(),
                    window,
                    cx,
                );
            });
        });

        if let Some(run) = self.runs.get_mut(&conv_id)
            && let Some(sel) = run.host_selection.as_mut()
        {
            sel.phase = HostAskPhase::Connecting {
                statuses,
                _watchers: watchers,
                _timeout: Some(timeout),
            };
        }
        cx.notify();
    }

    /// 用户在自动连接等待态点「跳过未完成」/「取消等待」：把仍在拨号的主机标为已取消，
    /// 立刻用已连上的主机继续推进（若全未连上则向模型如实回报）。
    pub(super) fn cancel_host_connection_wait(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(conv_id) = self.active.clone() else {
            return;
        };
        self.settle_remaining_host_ask(
            &conv_id,
            t!("assistant.host_ask_wait_cancelled").into(),
            window,
            cx,
        );
    }

    fn settle_remaining_host_ask(
        &mut self,
        conv_id: &SharedString,
        reason: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let statuses = {
            let Some(run) = self.runs.get_mut(conv_id) else {
                return;
            };
            let Some(sel) = run.host_selection.as_mut() else {
                return;
            };
            let HostAskPhase::Connecting { statuses, .. } = &mut sel.phase else {
                return;
            };
            for (_, _, status) in statuses.iter_mut() {
                if matches!(status, DialStatus::Connecting) {
                    *status = DialStatus::Failed(reason.clone());
                }
            }
            statuses.clone()
        };
        self.finish_host_connection_ask(conv_id, statuses, window, cx);
    }

    fn on_host_ask_dial_update(
        &mut self,
        conv_id: &SharedString,
        host_id: &SharedString,
        next_status: DialStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settled = {
            let Some(run) = self.runs.get_mut(conv_id) else {
                return;
            };
            let Some(sel) = run.host_selection.as_mut() else {
                return;
            };
            let HostAskPhase::Connecting { statuses, .. } = &mut sel.phase else {
                return;
            };
            let Some((_, _, slot)) = statuses.iter_mut().find(|(id, _, _)| id == host_id) else {
                return;
            };
            if !matches!(slot, DialStatus::Connecting) {
                return;
            }
            *slot = next_status;
            let all_done = statuses
                .iter()
                .all(|(_, _, s)| !matches!(s, DialStatus::Connecting));
            all_done.then(|| statuses.clone())
        };

        if let Some(statuses) = settled {
            self.finish_host_connection_ask(conv_id, statuses, window, cx);
        } else {
            cx.notify();
        }
    }

    /// 所有选中的主机全部连上或定局后收口：写入绑定关系、更新 `HostPool`、记留痕并唤醒模型继续执行。
    fn finish_host_connection_ask(
        &mut self,
        conv_id: &SharedString,
        statuses: Vec<(SharedString, SharedString, DialStatus)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refresh_open_sessions(window, cx);

        let Some(mut selection) = self
            .runs
            .get_mut(conv_id)
            .and_then(|run| run.host_selection.take())
        else {
            return;
        };

        let mut connected_hosts: Vec<BoundHost> = Vec::new();
        let mut connected_ids: Vec<SharedString> = Vec::new();
        let mut newly_connected: Vec<SharedString> = Vec::new();
        let mut failed: Vec<(SharedString, SharedString)> = Vec::new();

        for (id, name, status) in statuses {
            match status {
                DialStatus::Connected(resolved) => {
                    // 若 Dock 的 `LayoutChanged` 还没把刚连上的面板扫进 `open_sessions`，
                    // 直接补进快照，保证 `set_conversation_hosts` 立刻把活句柄灌进 `HostPool`！
                    if let Some(target) = resolved
                        && !self.open_sessions.iter().any(|s| s.target.id == target.id)
                    {
                        self.open_sessions.push(OpenTerminalSession {
                            target,
                            panel: None,
                        });
                    }
                    if selection.auto_opened.contains(&id) {
                        newly_connected.push(name.clone());
                    }
                    connected_ids.push(id.clone());
                    connected_hosts.push(BoundHost::new(id, name));
                }
                DialStatus::Failed(reason) => {
                    failed.push((name, reason));
                }
                DialStatus::Connecting => {}
            }
        }

        let connected_names: Vec<SharedString> =
            connected_hosts.iter().map(|h| h.name.clone()).collect();
        if !connected_hosts.is_empty() {
            self.set_conversation_hosts(conv_id, connected_hosts, cx);
        }
        self.sync_all_run_pools();

        if !connected_names.is_empty() {
            self.record_host_binding_trace(conv_id, connected_names, cx);
        }

        if let Some(respond) = selection.respond.take() {
            _ = respond.send(HostConnectionOutcome {
                skipped: false,
                connected_ids,
                newly_connected,
                failed,
            });
        }
        self.sync_composer_placeholder(window, cx);
        cx.notify();
    }

    fn record_host_binding_trace(
        &mut self,
        conv_id: &SharedString,
        names: Vec<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let trace_body = MessageBody::HostBinding { hosts: names };
        let service = self.service.clone();
        let id = conv_id.clone();
        let record = trace_body.clone();
        crate::db::runtime().spawn(async move {
            if let Err(error) = service
                .append_message(&id, ChatRole::Assistant, record)
                .await
            {
                log::warn!("主机绑定留痕存不下去：{error:#}");
            }
        });
        self.push_run_message(
            conv_id,
            ChatMessage {
                id: Self::local_id(),
                role: ChatRole::Assistant,
                body: trace_body,
            },
            cx,
        );
    }

    // ─── 渲染 ───────────────────────────────────────────────────────────────

    fn conversation_title(&self) -> SharedString {
        self.active
            .as_ref()
            .and_then(|id| self.conversations.iter().find(|chat| &chat.id == id))
            .map(|chat| {
                if chat.title.chars().count() > TITLE_CHARS {
                    let mut clipped: String = chat.title.chars().take(TITLE_CHARS).collect();
                    clipped.push('…');
                    clipped.into()
                } else {
                    chat.title.clone()
                }
            })
            .unwrap_or_else(|| t!("assistant.new_chat").into())
    }

    fn render_transcript(&self, cx: &mut Context<Self>) -> AnyElement {
        let running = self.is_active_running();
        if self.messages.is_empty() && !running {
            return self.render_empty_state(cx);
        }

        let messages = Rc::new(self.messages.clone());
        let expanded = Rc::new(self.expanded.clone());
        let text_views: Rc<HashMap<SharedString, Entity<TextViewState>>> = Rc::new(
            self.text_views
                .iter()
                .map(|(id, entry)| (id.clone(), entry.state.clone()))
                .collect(),
        );
        let bound_hosts = self.active_bound_hosts();
        let bound_count = bound_hosts.len();
        let single_name = (bound_count == 1).then(|| bound_hosts[0].name.clone());

        let (live, thinking): (Rc<HashMap<usize, LiveTransfer>>, Option<usize>) =
            match self.active_run() {
                Some(run) => (
                    Rc::new(
                        run.transfers
                            .values()
                            .map(|live| (live.index, *live))
                            .collect(),
                    ),
                    run.reasoning
                        .as_ref()
                        .filter(|_| run.streaming.is_none())
                        .map(|r| r.index),
                ),
                None => (Rc::new(HashMap::new()), None),
            };

        let footer = Rc::new(reply_footers(&self.messages, running));
        let this = cx.entity().downgrade();
        let scrolled_up = is_list_scrolled_up(&self.list_state);
        let fade_color = cx.theme().background;
        let tokens = cx.theme().semantic_tokens();

        let list_el = list(self.list_state.clone(), move |index, _, cx| {
            let Some(message) = messages.get(index) else {
                return div().into_any_element();
            };
            let prev = index.checked_sub(1).and_then(|i| messages.get(i));
            let disclosure = Disclosure {
                open: expanded.contains(&message.id),
                toggle: {
                    let this = this.clone();
                    let id = message.id.clone();
                    Rc::new(move |cx: &mut App| {
                        _ = this.update(cx, |this, cx| this.toggle_card(&id, index, cx));
                    })
                },
            };
            let bound_ctx = BoundContext {
                count: bound_count,
                single_name: single_name.as_ref(),
            };
            let element = render_message(
                message,
                disclosure,
                thinking == Some(index),
                footer.contains(&index),
                live.get(&index),
                &bound_ctx,
                text_views.get(&message.id),
                cx,
            );
            let is_step = is_step_body(&message.body);
            let prev_is_step = prev.is_some_and(|m| is_step_body(&m.body));
            let wrapped = if is_step {
                div()
                    .w_full()
                    .min_w_0()
                    .when(prev.is_some() && !prev_is_step, |this| this.mt(px(5.)))
                    .when(prev_is_step, |this| this.pt(px(3.)))
                    .pl(px(8.))
                    .border_l_1()
                    .border_color(cx.theme().border)
                    .child(element)
            } else {
                let top_gap = match (prev, message.role) {
                    (None, _) => px(0.),
                    (Some(_), ChatRole::User) => px(12.),
                    (Some(_), ChatRole::Assistant) => px(6.),
                };
                div().w_full().min_w_0().pt(top_gap).child(element)
            };
            div()
                .w_full()
                .min_w_0()
                .px(px(9.))
                .when(index + 1 == messages.len(), |this| this.pb_4())
                .child(wrapped)
                .into_any_element()
        })
        .size_full()
        .min_h_0();

        let smooth_list = SmoothListElement::new(
            "assistant-transcript-smooth",
            self.list_state.clone(),
            self.smooth_scroll.clone(),
            list_el,
        );

        div()
            .id("assistant-transcript")
            .relative()
            .size_full()
            .min_h_0()
            .pt_2()
            .overflow_hidden()
            .child(
                div()
                    .id("assistant-transcript-viewport")
                    .relative()
                    .size_full()
                    .min_h_0()
                    .min_w_0()
                    .child(smooth_list)
                    .when(scrolled_up, |this| {
                        this.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(rems(3.))
                                .bg(linear_gradient(
                                    180.,
                                    linear_color_stop(fade_color.opacity(0.), 0.),
                                    linear_color_stop(fade_color, 1.),
                                )),
                        )
                    })
                    .vertical_scrollbar(&self.list_state),
            )
            .when(scrolled_up, |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom(rems(1.))
                        .flex()
                        .justify_center()
                        .child(
                            Button::new("assistant-jump-to-latest")
                                .secondary()
                                .icon(IconName::ArrowDown)
                                .tooltip(t!("assistant.jump_to_latest"))
                                .rounded(cx.theme().radius_full())
                                .border_1()
                                .border_color(tokens.colors.border)
                                .bg(tokens.colors.background)
                                .text_color(tokens.colors.foreground)
                                .debug_selector(|| JUMP_TO_LATEST_SELECTOR.to_string())
                                .on_click(cx.listener(|this, _, _, cx| this.scroll_to_end(cx))),
                        ),
                )
            })
            .into_any_element()
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> AnyElement {
        let bound = self.active_bound_hosts();
        let active_term = self
            .active_terminal_host_id
            .as_ref()
            .and_then(|id| self.open_sessions.iter().find(|s| &s.target.id == id))
            .filter(|s| !bound.iter().any(|h| h.id == s.target.id))
            .map(|s| s.target.name.clone());

        let starters: [(&str, AppIcon, SharedString, SharedString); 3] = [
            (
                "starter-multi",
                AppIcon::Server,
                t!("assistant.starter_multi_inspect").into(),
                t!("assistant.starter_multi_tag").into(),
            ),
            (
                "starter-terminal",
                AppIcon::Terminal,
                t!("assistant.starter_terminal").into(),
                t!("assistant.starter_terminal_tag").into(),
            ),
            (
                "starter-resources",
                AppIcon::Activity,
                t!("assistant.starter_resources").into(),
                t!("assistant.starter_resources_tag").into(),
            ),
        ];

        v_flex()
            .size_full()
            .justify_end()
            .px(px(10.))
            .pb_2p5()
            .gap_2p5()
            .child(
                div()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(
                                Icon::new(AppIcon::Sparkles)
                                    .with_size(px(15.))
                                    .text_color(palette::teal()),
                            )
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(t!("assistant.empty_title")),
                            ),
                    )
                    .child(
                        div()
                            .mt_0p5()
                            .text_size(px(11.5))
                            .line_height(relative(1.48))
                            .text_color(cx.theme().muted_foreground)
                            .child(if bound.is_empty() {
                                t!("assistant.empty_pure_hint")
                            } else {
                                t!("assistant.empty_multi_bound_hint", count => bound.len())
                            }),
                    ),
            )
            .when_some(active_term, |this, host_name| {
                this.child(
                    h_flex().gap_1p5().child(
                        Button::new("assistant-empty-bind-cur")
                            .outline()
                            .xsmall()
                            .icon(Icon::new(AppIcon::Server))
                            .label(t!("assistant.cta_bind_current", host => host_name))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.bind_active_terminal(window, cx);
                            })),
                    ),
                )
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .pl_0p5()
                            .text_size(px(10.5))
                            .font_medium()
                            .text_color(palette::idle(cx))
                            .child(t!("assistant.starters_label")),
                    )
                    .children(starters.into_iter().map(|(id, icon, prompt, tag)| {
                        let fill = prompt.clone();
                        h_flex()
                            .id(id)
                            .h(px(28.))
                            .px_2()
                            .gap_1p5()
                            .items_center()
                            .rounded(px(5.))
                            .bg(palette::surface(cx))
                            .border_1()
                            .border_color(cx.theme().border.opacity(0.65))
                            .hover(|this| {
                                this.bg(palette::surface_strong(cx))
                                    .border_color(cx.theme().border)
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.fill_starter(fill.clone(), window, cx);
                            }))
                            .child(
                                Icon::new(icon)
                                    .with_size(px(12.))
                                    .flex_shrink_0()
                                    .text_color(palette::teal()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(cx.theme().foreground)
                                    .child(prompt),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(9.5))
                                    .text_color(palette::idle(cx))
                                    .child(tag),
                            )
                    })),
            )
            .child(
                div()
                    .px_2()
                    .py_1p5()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .text_size(px(10.5))
                    .line_height(relative(1.45))
                    .text_color(palette::idle(cx))
                    .child(t!("assistant.empty_policy")),
            )
            .into_any_element()
    }

    fn render_offline_hosts_banner(
        &self,
        offline_names: &[SharedString],
        cx: &App,
    ) -> impl IntoElement {
        let joined: String = offline_names
            .iter()
            .map(SharedString::as_ref)
            .collect::<Vec<_>>()
            .join(" · ");
        h_flex()
            .flex_shrink_0()
            .mx_2()
            .mb_1p5()
            .px_2()
            .py_1()
            .gap_1p5()
            .items_center()
            .rounded(px(5.))
            .bg(palette::coral().opacity(0.08))
            .border_1()
            .border_color(palette::coral().opacity(0.32))
            .child(
                Icon::new(IconName::TriangleAlert)
                    .with_size(px(12.))
                    .flex_shrink_0()
                    .text_color(palette::coral()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(10.5))
                    .line_height(relative(1.4))
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("assistant.offline_hosts_notice", hosts => joined)),
            )
    }

    fn render_composer(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.composer.focus_handle(cx).is_focused(window);
        let mode = ExecutionMode::from_auto(assistant_config::global().auto_execute);
        let this = cx.entity().downgrade();

        div().flex_shrink_0().px_2().pb_2().child(
            v_flex()
                .w_full()
                .gap_1()
                .px_1p5()
                .pt_1p5()
                .pb_1()
                .rounded(px(7.))
                .border_1()
                .border_color(match focused {
                    true => palette::blue(),
                    false => cx.theme().border,
                })
                .bg(palette::surface(cx))
                .when(focused, |this| this.focus_ring_style(window, cx))
                .when(!self.drafts.is_empty(), |this| {
                    this.child(self.render_drafts(cx))
                })
                .child(
                    Textarea::new(&self.composer)
                        .small()
                        .appearance(false)
                        .w_full()
                        .on_paste(move |item, window, cx| {
                            this.update(cx, |this, cx| this.paste_into_composer(item, window, cx))
                                .unwrap_or(false)
                        }),
                )
                .child(
                    h_flex()
                        .h(px(24.))
                        .gap_0p5()
                        .items_center()
                        .min_w_0()
                        .child(
                            ExecutionModeMenu::new("assistant-execution-mode", mode)
                                .on_change(Self::set_execution_mode),
                        )
                        .child(
                            div()
                                .w(px(1.))
                                .h(px(12.))
                                .mx_0p5()
                                .flex_shrink_0()
                                .bg(cx.theme().border),
                        )
                        .children(self.render_model_controls(cx))
                        .child(self.render_send_button(cx).ml_auto().flex_shrink_0()),
                ),
        )
    }

    fn render_model_controls(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let config = assistant_config::global();
        let resolved = config.resolve_model(&self.model_id);
        let groups = config
            .providers
            .iter()
            .filter(|provider| !provider.models.is_empty())
            .map(|provider| ModelGroup {
                provider: provider.display_name(),
                models: provider
                    .models
                    .iter()
                    .map(|model| (model.id.clone().into(), model.name.clone().into()))
                    .collect(),
            })
            .collect();
        let this = cx.entity().downgrade();

        let mut controls = vec![
            ModelMenu::new(
                "assistant-model",
                groups,
                resolved.map(|(_, model)| model.id.clone().into()),
            )
            .on_select({
                let this = this.clone();
                move |model_id, _, cx| {
                    _ = this.update(cx, |this, cx| this.choose_model(model_id, cx));
                }
            })
            .on_manage(|_, cx| LlmConfigWindow::open(cx))
            .into_any_element(),
        ];
        if let Some((_, model)) = resolved
            && let Some(current) = model.effort(self.effort)
        {
            let model_id = SharedString::from(model.id.clone());
            controls.push(
                ThinkingEffortMenu::new("assistant-thinking", model.efforts.clone(), current)
                    .on_change(move |effort, _, cx| {
                        let model_id = model_id.clone();
                        _ = this.update(cx, |this, cx| this.choose(model_id, Some(effort), cx));
                    })
                    .into_any_element(),
            );
        }
        controls
    }

    /// 发送键，当前会话运行中换成停止键；无绑定主机时依然完全可用（纯对话模式）。
    fn render_send_button(&self, cx: &mut Context<Self>) -> Button {
        if self.is_active_running() {
            Button::new("assistant-stop")
                .outline()
                .with_size(STOP_ICON_BOX)
                .size(SEND_BUTTON_SIZE)
                .rounded(SEND_BUTTON_SIZE / 2.)
                .icon(AppIcon::Squircle)
                .tooltip(t!("assistant.stop"))
                .on_click(cx.listener(|this, _, window, cx| this.stop_active(window, cx)))
        } else {
            Button::new("assistant-send")
                .primary()
                .with_size(SEND_BUTTON_SIZE)
                .rounded(SEND_BUTTON_SIZE / 2.)
                .icon(IconName::ArrowUp)
                .tooltip(t!("assistant.send"))
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
        }
    }

    fn render_drafts(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.drafts.len();
        h_flex()
            .w_full()
            .pb_1()
            .gap_1p5()
            .items_end()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.5))
            .child(AttachmentGroup::new("assistant-drafts").gap_1p5().children(
                self.drafts.iter().map(|draft| {
                    let remove = {
                        let id = draft.id.clone();
                        Button::new(SharedString::from(format!(
                            "assistant-draft-remove-{}",
                            draft.id
                        )))
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip(t!("assistant.remove_image"))
                        .debug_selector(|| DRAFT_REMOVE_SELECTOR.to_string())
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_draft(&id, cx)))
                    };
                    let card = Attachment::new()
                        .axis(Axis::Vertical)
                        .small()
                        .w(DRAFT_THUMB)
                        .status(match draft.image {
                            Some(_) => AttachmentStatus::Complete,
                            None => AttachmentStatus::Processing,
                        })
                        .media(match &draft.image {
                            Some(image) => AttachmentMedia::new().src(image.image()),
                            None => AttachmentMedia::new().overlay(Spinner::new().small()),
                        })
                        .actions(AttachmentActions::new().child(remove));
                    match &draft.image {
                        Some(image) => preview_on_hover(
                            SharedString::from(format!("assistant-draft-preview-{}", draft.id)),
                            image,
                            card,
                        ),
                        None => card.into_any_element(),
                    }
                }),
            ))
            .child(
                div()
                    .ml_auto()
                    .flex_shrink_0()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(10.))
                    .text_color(palette::idle(cx))
                    .child(format!("{count} / {MAX_DRAFTS}")),
            )
    }

    /// 右栏主对话区顶栏（36px）：左侧 `☰` 展开/收起 Gemini 会话栏（后台有待审批时亮微点）+
    /// 当前会话静态标题 + 右端快速新会话与收起右栏。
    fn render_sidebar_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.conversation_title();
        let has_bg_attention = !self.drawer_open && self.has_background_attention();

        h_flex()
            .flex_shrink_0()
            .h(HEADER_HEIGHT)
            .px(GUTTER)
            .gap_1()
            .items_center()
            .border_b_1()
            .border_color(cx.theme().sidebar_border)
            .child(
                div()
                    .relative()
                    .flex_shrink_0()
                    .child(
                        Button::new("assistant-toggle-drawer")
                            .ghost()
                            .xsmall()
                            .icon(IconName::PanelLeft)
                            .tooltip(t!("assistant.sidebar_toggle"))
                            .debug_selector(|| CONVERSATION_MENU_SELECTOR.to_string())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drawer_open = !this.drawer_open;
                                cx.notify();
                            })),
                    )
                    .when(has_bg_attention, |this| {
                        this.child(
                            div()
                                .absolute()
                                .top(px(2.))
                                .right(px(2.))
                                .size(px(6.))
                                .rounded_full()
                                .bg(palette::amber()),
                        )
                    }),
            )
            .child(
                Icon::new(AppIcon::Sparkles)
                    .with_size(px(14.))
                    .flex_shrink_0()
                    .text_color(palette::teal()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.5))
                    .font_semibold()
                    .text_color(cx.theme().foreground)
                    .child(title),
            )
            .child(
                Button::new("assistant-new-chat")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Plus)
                    .tooltip(t!("assistant.new_chat"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.new_conversation(window, cx);
                    })),
            )
            .child(
                right_collapse_button()
                    .on_click(|_, window, cx| Workspace::collapse_session_tools(window, cx)),
            )
    }

    /// 渲染主对话列（顶栏 + 多主机上下文绑定条 + 消息流 + 运行/审批/选主机卡片 + 输入卡）。
    fn render_chat_column(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let running = self.is_active_running();
        let (has_pending_approval, has_host_selection, show_thinking) = match self.active_run() {
            Some(run) => (
                !run.approvals.is_empty(),
                run.host_selection.is_some(),
                run.approvals.is_empty()
                    && run.host_selection.is_none()
                    && run.streaming.is_none()
                    && run.reasoning.is_none(),
            ),
            None => (false, false, false),
        };
        let offline_names = self.active_offline_bound_names();
        let online_bound_count = self.active_online_bound_count();

        let approval_el = if has_pending_approval {
            self.active_run().and_then(|run| {
                run.approvals.front().map(|front| {
                    self.render_approval(front, run.approvals.len(), online_bound_count, cx)
                        .into_any_element()
                })
            })
        } else {
            None
        };

        let host_sel_el = if has_host_selection && approval_el.is_none() {
            self.active_run().and_then(|run| {
                run.host_selection.as_ref().map(|sel| {
                    self.render_host_connection_ask_card(sel, cx)
                        .into_any_element()
                })
            })
        } else {
            None
        };

        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(cx.theme().background)
            .when(self.sidebar, |this| {
                this.child(self.render_sidebar_header(cx))
            })
            .child(self.render_host_bar(cx))
            .child(div().flex_1().min_h_0().child(self.render_transcript(cx)))
            .when(running && show_thinking, |this| {
                this.child(
                    h_flex()
                        .flex_shrink_0()
                        .gap_1p5()
                        .px_2p5()
                        .pb_1p5()
                        .items_center()
                        .text_size(px(11.))
                        .text_color(cx.theme().muted_foreground)
                        .child(Spinner::new().small())
                        .child(t!("assistant.thinking")),
                )
            })
            .when_some(approval_el, |this, el| this.child(el))
            .when_some(host_sel_el, |this, el| this.child(el))
            .when(
                !offline_names.is_empty() && !has_pending_approval && !has_host_selection,
                |this| this.child(self.render_offline_hosts_banner(&offline_names, cx)),
            )
            .child(self.render_composer(window, cx))
    }
}

impl BasePanel for AssistantPanel {
    fn panel_name(&self) -> &'static str {
        "AssistantPanel"
    }

    fn closable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for AssistantPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.conversation_title();
        h_flex()
            .items_center()
            .gap_1()
            .child(
                Button::new("assistant-dock-toggle-drawer")
                    .ghost()
                    .xsmall()
                    .icon(IconName::PanelLeft)
                    .tooltip(t!("assistant.sidebar_toggle"))
                    .debug_selector(|| CONVERSATION_MENU_SELECTOR.to_string())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.drawer_open = !this.drawer_open;
                        cx.notify();
                    })),
            )
            .child(
                Icon::new(AppIcon::Sparkles)
                    .with_size(px(14.))
                    .flex_shrink_0()
                    .text_color(palette::teal()),
            )
            .child(div().text_size(px(12.5)).font_semibold().child(title))
    }

    fn title_suffix(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<impl IntoElement> {
        assistant_config::global().auto_execute.then(|| {
            div()
                .flex_shrink_0()
                .px_1p5()
                .py_0p5()
                .rounded_sm()
                .text_xs()
                .bg(palette::amber().opacity(0.15))
                .text_color(palette::amber())
                .child(t!("assistant.auto_badge"))
        })
    }

    fn toolbar_buttons(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<Vec<Button>> {
        Some(vec![
            Button::new("assistant-new-chat")
                .icon(IconName::Plus)
                .tooltip(t!("assistant.new_chat"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.new_conversation(window, cx);
                })),
        ])
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for AssistantPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let wide = self.is_wide();
        let drawer_open = self.drawer_open;
        let weak = cx.entity().downgrade();

        // 零开销宽度探针：仅在跨越 560px 阈值（窄栏抽屉 ↔ 宽屏常驻双栏）或显着变化时通知重排。
        let width_probe = canvas(
            |bounds, _, _| bounds.size.width,
            move |_, width, _, cx| {
                if width <= px(0.) {
                    return;
                }
                _ = weak.update(cx, |this, cx| {
                    let was_wide = this.is_wide();
                    let now_wide = width >= WIDE_SIDEBAR_THRESHOLD;
                    let width_jumped = (this.last_width - width).abs() > px(24.);
                    if was_wide != now_wide {
                        this.last_width = width;
                        // 拖宽到 ≥560px 自动展开双栏；拖窄回 <560px 自动收起抽屉不遮挡正文。
                        this.drawer_open = now_wide;
                        cx.notify();
                    } else if width_jumped {
                        this.last_width = width;
                        cx.notify();
                    }
                });
            },
        )
        .size_full();

        div()
            .id("assistant-panel")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().background)
            // 底层宽度测量探针（不拦截鼠标事件）
            .child(div().absolute().inset_0().child(width_probe))
            // 主体布局：宽屏开侧栏时左右双栏并排；窄栏或收起时主对话吃满 100% 宽度
            .child(
                h_flex()
                    .size_full()
                    .when(wide && drawer_open, |this| {
                        this.child(self.render_session_sidebar(true, cx))
                    })
                    .child(self.render_chat_column(window, cx)),
            )
            // 窄栏形态 A 抽屉层：半透明遮罩（点即收起）+ 256px 左侧滑出 Gemini 会话栏
            .when(!wide && drawer_open, |this| {
                this.child(
                    div()
                        .id("assistant-drawer-backdrop")
                        .absolute()
                        .inset_0()
                        .bg(gpui_kit::black().opacity(0.45))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.drawer_open = false;
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .child(self.render_session_sidebar(false, cx)),
                )
            })
    }
}

/// 从已绑定主机集合里挑出此刻没有活着的 SSH 句柄的那一部分（离线已绑定）。
fn resolve_offline_bound(bound: &[BoundHost], live: &[SessionTarget]) -> Vec<BoundHost> {
    bound
        .iter()
        .filter(|h| !live.iter().any(|target| target.id == h.id))
        .cloned()
        .collect()
}

/// 剪贴板里能当图贴上来的东西。
fn clipboard_images(item: &ClipboardItem) -> Vec<Incoming> {
    item.entries()
        .iter()
        .flat_map(|entry| match entry {
            ClipboardEntry::Image(image) => vec![Incoming::Bytes(image.bytes().to_vec())],
            ClipboardEntry::ExternalPaths(paths) => paths
                .paths()
                .iter()
                .filter(|path| looks_like_image(path))
                .map(|path| Incoming::File(path.clone()))
                .collect(),
            ClipboardEntry::String(_) => Vec::new(),
        })
        .collect()
}

/// 新会话发第一句时先在列表里即时展示的标题预览（数据库与异步归纳回写前不空白）。
fn first_line_preview(prompt: &str) -> SharedString {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if line.is_empty() {
        return t!("assistant.untitled").into();
    }
    if line.chars().count() <= TITLE_CHARS {
        return line.to_owned().into();
    }
    let mut clipped: String = line.chars().take(TITLE_CHARS).collect();
    clipped.push('…');
    clipped.into()
}

#[cfg(test)]
#[path = "../../../tests/ui/panels/assistant.rs"]
mod tests;
