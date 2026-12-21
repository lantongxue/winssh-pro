//! SSH 会话组面板：把多台主机的 SSH 会话归入同一个中心区标签页，以类似
//! 单会话分屏的网格并排呈现，并支持一键勾选「命令广播」把任意窗格输入实时
//! 同步派发到组内全部在线且未静音的主机。
//!
//! 生命周期设计要点：
//! - 每个成员直接复用已存在的 [`TerminalPanel`] 实体（不断开原有 SSH 连接、
//!   监控采集、端口转发、Docker 与 SFTP 通道）。
//! - 移入分组前先置位 `TerminalPanel::set_grouped(true)`，避免从 Dock 摘除旧独立标签时
//!   触发 `SessionEvent::Ended`；拆出单格或解散整组时再置回 `false` 并挂回 Dock。
//! - 关闭单个成员或关闭整个会话组标签页时显式调用 `TerminalPanel::end_session`，
//!   让主机列表与智能助手及时清理存活状态。

mod broadcast;
mod distribution;
mod layout;

pub use broadcast::{CommandLineTracker, default_group_name, is_dangerous_command};
pub use layout::GroupSplitStates;

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, ResizableState, Sizable as _, StyledExt as _, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    dock::{
        BasePanel, DockArea, DockPlacement, PaneRef, Panel, PanelEvent, PanelId, TabGroup,
        panel_handle,
    },
    h_flex,
    popover::Popover,
    resizable_panel,
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
    v_flex, v_resizable,
};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, ClickEvent, Context, CursorStyle, Entity, EntityId,
    EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, Subscription, WeakEntity, Window, actions, div,
    prelude::FluentBuilder as _, px, relative,
};
use rust_i18n::t;

use crate::{
    host::Host,
    ui::{
        Workspace,
        bars::{GroupLayoutMode, SessionGroupBar, SessionStatusBar},
        dialogs::SessionGroupDialog,
        menus::{SessionGroupAction, SessionGroupMenu},
        panels::{InputInterceptor, PaneInput, TerminalGroupEvent, TerminalPanel, ToggleSftp},
        theme::{AppIcon, palette},
    },
};

actions!(
    session_group,
    [
        /// 快速切换当前会话组的命令广播开关（⌘⇧B / Ctrl+Shift+B）。
        ToggleBroadcast,
        /// 从单窗格临时最大化态还原回分屏网格（Esc；未放大时放行给终端）。
        ExitPaneZoom,
    ]
);

/// 会话组的按键上下文。包在终端窗格之外，子窗格未消费的快捷键向上冒泡到这里。
pub(crate) const KEY_CONTEXT: &str = "SessionGroup";

/// 每个分屏窗格顶部的身份条高度（定高，120fps 布局缓存友好）。
const PANE_HEADER_HEIGHT: Pixels = px(24.);

/// 底部 SFTP 跟随抽屉的初始与拖拽高度范围（与 [`TerminalPanel`] 保持一致）。
const SFTP_HEIGHT: Pixels = px(300.);
const SFTP_MIN_HEIGHT: Pixels = px(120.);
const SFTP_MAX_HEIGHT: Pixels = px(560.);

/// 组内的一名成员会话。
struct GroupMember {
    session: Entity<TerminalPanel>,
    /// 该成员是否被用户单独静音（广播开启时不向它转发，在该窗格内打字也仅作用于本机）。
    broadcast_muted: bool,
    _sub: Subscription,
}

/// 待用户二次确认的高危广播指令。
struct PendingDanger {
    source_id: EntityId,
    command: SharedString,
    input: PaneInput,
}

/// SSH 会话组面板：Dock 中心区的一个标签页。
pub struct SessionGroupPanel {
    name: SharedString,
    members: Vec<GroupMember>,
    focused: Option<EntityId>,
    zoomed: Option<EntityId>,
    broadcast: bool,
    /// 只在当前会话组生效，和命令广播、广播静音互相独立。
    distribution_enabled: bool,
    layout: GroupLayoutMode,
    splits: GroupSplitStates,
    /// 组级共享的底部 SFTP 抽屉开关：切换子窗格不改变抽屉显隐，仅把抽屉内容换挂成
    /// 当前焦点成员各自独立的 `Entity<SftpPanel>`，保证每台主机的目录/选中/传输互不串台。
    sftp_open: bool,
    sftp_resizable_state: Entity<ResizableState>,
    sftp_resizable_id: SharedString,
    line_tracker: CommandLineTracker,
    pending_danger: Option<PendingDanger>,
    scope_popover_open: bool,
    add_popover_open: bool,
    dock_area: WeakEntity<DockArea>,
    focus_handle: FocusHandle,
    /// 解散或拆空期间为真，防止 `on_removed` 误杀已经放回独立标签的会话。
    ungrouping: bool,
}

impl SessionGroupPanel {
    /// 创建一个新的 SSH 会话组面板（成员可以是已打开的独立终端或新建的终端实体）。
    pub fn new(
        name: Option<SharedString>,
        sessions: Vec<Entity<TerminalPanel>>,
        broadcast: bool,
        dock_area: WeakEntity<DockArea>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let resolved_name = name.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
            let host_names: Vec<SharedString> = sessions
                .iter()
                .map(|s| s.read(cx).host().name.clone())
                .collect();
            default_group_name(&host_names)
        });

        let initial_sftp_open = sessions.iter().any(|s| s.read(cx).is_sftp_open());

        cx.new(|cx| {
            let group_id = cx.entity_id();
            let mut this = Self {
                name: resolved_name,
                members: Vec::new(),
                focused: None,
                zoomed: None,
                broadcast,
                distribution_enabled: false,
                layout: GroupLayoutMode::Auto,
                splits: GroupSplitStates::new(cx),
                sftp_open: initial_sftp_open,
                sftp_resizable_state: cx.new(|_| ResizableState::default()),
                sftp_resizable_id: SharedString::from(format!(
                    "session-group-sftp-{}",
                    group_id.as_u64()
                )),
                line_tracker: CommandLineTracker::default(),
                pending_danger: None,
                scope_popover_open: false,
                add_popover_open: false,
                dock_area,
                focus_handle: cx.focus_handle(),
                ungrouping: false,
            };
            for session in sessions {
                this.adopt_member(session, window, cx);
            }
            this.sync_member_sftp_visibility(false, window, cx);
            this
        })
    }

    /// 中心区标签栏右侧（`…` 按钮左侧）的「新建会话组」按钮，贴合视觉稿 `tabbar-right` 落位。
    ///
    /// 通过 `Panel::title_suffix` 挂在中心区各面板上，切任意标签页时按钮始终停在标签栏最右；
    /// `owner` 用于区分分屏出来的多个中心标签组，防止多个标签栏同时渲染时元素 id 冲突。
    pub(crate) fn tab_bar_create_button(owner: EntityId, cx: &App) -> AnyElement {
        let teal = palette::teal();
        let tooltip: SharedString = t!("session_group.new_tooltip").into();
        h_flex()
            .id(("tab-bar-new-session-group", owner))
            .debug_selector(|| "tab-bar-new-session-group".to_string())
            .flex_shrink_0()
            .h(px(22.))
            .px_2()
            .gap_1p5()
            .items_center()
            .rounded(px(5.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(palette::surface(cx))
            .cursor(CursorStyle::PointingHand)
            .text_size(px(11.))
            .line_height(relative(1.))
            .font_medium()
            .text_color(cx.theme().foreground)
            .hover(move |style| {
                style
                    .border_color(teal.opacity(0.75))
                    .bg(teal.opacity(0.10))
                    .text_color(teal)
            })
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_click(|_, window, cx| {
                cx.stop_propagation();
                Workspace::open_new_session_group_dialog(Vec::new(), window, cx);
            })
            .child(
                Icon::new(AppIcon::Layers)
                    .with_size(px(12.))
                    .text_color(teal),
            )
            .child(SharedString::from(t!("session_group.new")))
            .into_any_element()
    }

    /// 列出中心区所有已打开的会话组面板。
    pub fn all_in(dock_area: &Entity<DockArea>, cx: &App) -> Vec<Entity<Self>> {
        let area = dock_area.read(cx);
        let Some(tree) = area.layout(DockPlacement::Center) else {
            return Vec::new();
        };
        let mut groups = Vec::new();
        for panel_id in tree.panels() {
            if let Some(panel) = area.panel(panel_id)
                && let Ok(group) = panel.view().downcast::<Self>()
            {
                groups.push(group);
            }
        }
        groups
    }

    /// 若中心区当前活动的标签页是一个会话组，返回它。
    pub fn active_in(
        dock_area: &Entity<DockArea>,
        window: &Window,
        cx: &App,
    ) -> Option<Entity<Self>> {
        let area = dock_area.read(cx);
        let tree = area.layout(DockPlacement::Center)?;
        let mut candidates: Vec<(bool, Entity<Self>)> = Vec::new();
        tree.root().walk(&mut |node| {
            let PaneRef::Tabs { panels, active_ix } = node.kind() else {
                return;
            };
            let Some(panel) = panels.get(active_ix).and_then(|id| area.panel(*id)) else {
                return;
            };
            if let Ok(group) = panel.view().downcast::<Self>() {
                let focused = group.read(cx).focus_handle(cx).contains_focused(window, cx);
                candidates.push((focused, group));
            }
        });
        candidates
            .iter()
            .find(|(focused, _)| *focused)
            .map(|(_, group)| group.clone())
            .or_else(|| candidates.into_iter().next().map(|(_, group)| group))
    }

    /// 列出中心区所有尚未归组的独立 SSH 终端标签页（可不断线吸纳进会话组）。
    pub fn standalone_ssh_tabs_in(
        dock_area: &Entity<DockArea>,
        cx: &App,
    ) -> Vec<Entity<TerminalPanel>> {
        let area = dock_area.read(cx);
        let Some(tree) = area.layout(DockPlacement::Center) else {
            return Vec::new();
        };
        let mut tabs = Vec::new();
        for panel_id in tree.panels() {
            if let Some(panel) = area.panel(panel_id)
                && let Ok(terminal) = panel.view().downcast::<TerminalPanel>()
                && terminal.read(cx).is_ssh_session()
            {
                tabs.push(terminal);
            }
        }
        tabs
    }

    /// 把中心区一批独立 SSH 会话或新建会话组装成新的会话组并挂进中心 Dock。
    pub fn create_in_dock(
        name: Option<SharedString>,
        sessions: Vec<Entity<TerminalPanel>>,
        broadcast: bool,
        dock_area: &Entity<DockArea>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        if sessions.is_empty() {
            return None;
        }
        // 先全部置位 grouped 并从 Dock 摘除原本作为独立标签存在的面板，不断开连接。
        for session in &sessions {
            session.update(cx, |s, cx| s.set_grouped(true, cx));
            let panel_id = PanelId::from(session.entity_id());
            let is_mounted = dock_area.read(cx).panel(panel_id).is_some();
            if is_mounted {
                dock_area.update(cx, |area, cx| {
                    area.remove_panel(session.clone(), window, cx);
                });
            }
        }
        let group = Self::new(name, sessions, broadcast, dock_area.downgrade(), window, cx);
        let handle = panel_handle(group.clone());
        dock_area.update(cx, |area, cx| {
            area.add_panel_view(handle, DockPlacement::Center, None, window, cx);
        });
        Some(group)
    }

    /// 把一条正在 Dock 中打开的独立 SSH 标签页不断线吸纳进指定会话组。
    pub fn absorb_standalone(
        group: &Entity<Self>,
        session: Entity<TerminalPanel>,
        dock_area: &Entity<DockArea>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let host_name = session.read(cx).host().name.clone();
        let group_name = group.read(cx).name.clone();
        session.update(cx, |s, cx| s.set_grouped(true, cx));
        let panel_id = PanelId::from(session.entity_id());
        if dock_area.read(cx).panel(panel_id).is_some() {
            dock_area.update(cx, |area, cx| {
                area.remove_panel(session.clone(), window, cx);
            });
        }
        group.update(cx, |this, cx| {
            this.add_member(session, window, cx);
        });
        let group_panel_id = PanelId::from(group.entity_id());
        dock_area.update(cx, |area, cx| {
            area.select_panel(group_panel_id, window, cx);
        });
        window.push_notification(
            t!("session_group.toast_joined", host => host_name, group => group_name),
            cx,
        );
    }

    // ─── 只读查询（供外部模块、AI 助手、SFTP 跨服复制、单测读取）──────────────

    pub fn name(&self) -> &SharedString {
        &self.name
    }

    pub fn member_count(&self) -> usize {
        self.members.len()
    }

    /// 组内全部成员终端实体（按排布顺序）。
    pub fn member_sessions(&self) -> Vec<Entity<TerminalPanel>> {
        self.members.iter().map(|m| m.session.clone()).collect()
    }

    /// 当前聚焦的那一名成员终端实体；聚焦记录失效时回退到首成员。
    pub fn focused_session(&self) -> Option<Entity<TerminalPanel>> {
        self.focused
            .and_then(|id| {
                self.members
                    .iter()
                    .find(|m| m.session.entity_id() == id)
                    .map(|m| m.session.clone())
            })
            .or_else(|| self.members.first().map(|m| m.session.clone()))
    }

    /// 当前参与命令广播的有效成员数（在线且未被单独静音）。
    pub fn active_broadcast_count(&self, cx: &App) -> usize {
        self.members
            .iter()
            .filter(|m| !m.broadcast_muted && m.session.read(cx).is_connected(cx))
            .count()
    }

    /// 组内当前在线的成员数。
    pub fn online_count(&self, cx: &App) -> usize {
        self.members
            .iter()
            .filter(|m| m.session.read(cx).is_connected(cx))
            .count()
    }

    // ─── 成员与状态管理 ─────────────────────────────────────────────────────

    /// 向会话组追加一名新成员并聚焦到它。
    pub fn add_member(
        &mut self,
        session: Entity<TerminalPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .members
            .iter()
            .any(|m| m.session.entity_id() == session.entity_id())
        {
            self.focus_member(session.entity_id(), window, cx);
            return;
        }
        self.adopt_member(session.clone(), window, cx);
        self.splits.reset(cx);
        self.zoomed = None;
        self.focus_member(session.entity_id(), window, cx);
        cx.notify();
    }

    fn adopt_member(
        &mut self,
        session: Entity<TerminalPanel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let member_id = session.entity_id();
        let weak_group = cx.entity().downgrade();
        let guard: InputInterceptor = Rc::new(move |input, cx| {
            let Some(group) = weak_group.upgrade() else {
                return false;
            };
            group.update(cx, |this, cx| {
                this.intercept_member_input(member_id, input, cx)
            })
        });
        session.update(cx, |s, cx| {
            s.set_grouped(true, cx);
            s.set_pane_input_guard(Some(guard), cx);
        });

        let sub = cx.subscribe_in(&session, window, Self::on_member_event);
        self.members.push(GroupMember {
            session,
            broadcast_muted: false,
            _sub: sub,
        });
        if self.focused.is_none() {
            self.focused = Some(member_id);
        }
    }

    fn on_member_event(
        &mut self,
        member: &Entity<TerminalPanel>,
        event: &TerminalGroupEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source_id = member.entity_id();
        match event {
            TerminalGroupEvent::Input(input) => {
                self.handle_member_input(source_id, input, cx);
            }
            TerminalGroupEvent::Updated => {
                self.sync_focused_from_window(window, cx);
                cx.notify();
            }
            TerminalGroupEvent::CloseRequested => {
                self.close_member(source_id, window, cx);
            }
            TerminalGroupEvent::CloseSftp => {
                self.set_sftp_open(false, window, cx);
            }
            TerminalGroupEvent::OpenSftp => {
                self.set_sftp_open(true, window, cx);
            }
            TerminalGroupEvent::SetSftpHeight(height) => {
                let state = self.sftp_resizable_state.clone();
                state.update(cx, |state, cx| state.resize_panel(1, *height, window, cx));
            }
        }
    }

    /// 窗格即将把回车或含换行粘贴发进本地终端前的拦截检查：
    /// 若广播开启且至少有 1 台其它在线未静音目标，且整行命中高危命令规则，先暂扣执行并弹出确认条。
    ///
    /// 注意：本方法由发起方 [`TerminalPane`] 在 `on_key_down` / `paste_clipboard`
    /// 更新期间同步调用，**绝对不能读取 `source_id` 对应的 `TerminalPane`**，否则触发
    /// GPUI 的 `cannot read TerminalPane while it is already being updated` panic。
    fn intercept_member_input(
        &mut self,
        source_id: EntityId,
        input: &PaneInput,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.broadcast {
            return false;
        }
        let Some(source) = self
            .members
            .iter()
            .find(|m| m.session.entity_id() == source_id)
        else {
            return false;
        };
        if source.broadcast_muted {
            return false;
        }
        let has_other_target = self.members.iter().any(|m| {
            m.session.entity_id() != source_id
                && !m.broadcast_muted
                && m.session.read(cx).is_connected(cx)
        });
        if !has_other_target {
            return false;
        }
        let Some(cmd) = self.line_tracker.preview_submitted_command(input) else {
            return false;
        };
        if !is_dangerous_command(&cmd) {
            return false;
        }
        self.pending_danger = Some(PendingDanger {
            source_id,
            command: SharedString::from(cmd),
            input: input.clone(),
        });
        cx.notify();
        true
    }

    /// 成员收到已放行的用户输入后，若处于广播态且来源未静音，同步重放到其余在线未静音成员。
    fn handle_member_input(
        &mut self,
        source_id: EntityId,
        input: &PaneInput,
        cx: &mut Context<Self>,
    ) {
        self.line_tracker.observe(input);

        if !self.broadcast {
            return;
        }
        let source_muted = self
            .members
            .iter()
            .find(|m| m.session.entity_id() == source_id)
            .is_some_and(|m| m.broadcast_muted);
        if source_muted {
            return;
        }

        let targets: Vec<Entity<TerminalPanel>> = self
            .members
            .iter()
            .filter(|m| {
                m.session.entity_id() != source_id
                    && !m.broadcast_muted
                    && m.session.read(cx).is_connected(cx)
            })
            .map(|m| m.session.clone())
            .collect();

        for target in targets {
            target.update(cx, |panel, cx| panel.apply_broadcast_input(input, cx));
        }
    }

    /// 命令片段视图发来一行命令：开启广播且焦点未静音时同步执行到所有在线未静音成员，
    /// 否则只在当前焦点成员执行（同样经过高危指令确认保护）。
    pub fn run_line(&mut self, cmd: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focused) = self.focused_session() else {
            return;
        };
        let focused_id = focused.entity_id();
        let focused_muted = self
            .members
            .iter()
            .find(|m| m.session.entity_id() == focused_id)
            .is_some_and(|m| m.broadcast_muted);
        let input = PaneInput::Line(SharedString::from(cmd.to_owned()));

        if self.broadcast && !focused_muted {
            if self.active_broadcast_count(cx) >= 2 && is_dangerous_command(cmd) {
                self.pending_danger = Some(PendingDanger {
                    source_id: focused_id,
                    command: SharedString::from(cmd.trim().to_owned()),
                    input,
                });
                cx.notify();
                return;
            }
            let targets: Vec<Entity<TerminalPanel>> = self
                .members
                .iter()
                .filter(|m| !m.broadcast_muted && m.session.read(cx).is_connected(cx))
                .map(|m| m.session.clone())
                .collect();
            for target in targets {
                target.update(cx, |panel, cx| panel.apply_broadcast_input(&input, cx));
            }
        } else {
            focused.update(cx, |panel, cx| panel.apply_broadcast_input(&input, cx));
        }
        self.focus_member(focused_id, window, cx);
    }

    pub fn set_broadcast(
        &mut self,
        enabled: bool,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        if self.broadcast == enabled {
            return;
        }
        self.broadcast = enabled;
        self.line_tracker.clear();
        if !enabled {
            self.pending_danger = None;
        }
        if let Some(window) = window {
            let msg = if enabled {
                t!(
                    "session_group.toast_broadcast_on",
                    active => self.active_broadcast_count(cx),
                    total => self.members.len()
                )
            } else {
                t!("session_group.toast_broadcast_off")
            };
            window.push_notification(msg, cx);
        }
        cx.notify();
    }

    fn toggle_broadcast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = !self.broadcast;
        self.set_broadcast(next, Some(window), cx);
    }

    #[cfg(test)]
    pub fn set_member_muted(&mut self, member_id: EntityId, muted: bool, cx: &mut Context<Self>) {
        if let Some(member) = self
            .members
            .iter_mut()
            .find(|m| m.session.entity_id() == member_id)
        {
            member.broadcast_muted = muted;
            self.line_tracker.clear();
            cx.notify();
        }
    }

    fn toggle_member_muted(&mut self, member_id: EntityId, cx: &mut Context<Self>) {
        if let Some(member) = self
            .members
            .iter_mut()
            .find(|m| m.session.entity_id() == member_id)
        {
            member.broadcast_muted = !member.broadcast_muted;
            self.line_tracker.clear();
            cx.notify();
        }
    }

    fn unmute_all_online(&mut self, cx: &mut Context<Self>) {
        for member in &mut self.members {
            if member.session.read(cx).is_connected(cx) {
                member.broadcast_muted = false;
            }
        }
        cx.notify();
    }

    pub fn set_layout(&mut self, layout: GroupLayoutMode, cx: &mut Context<Self>) {
        if self.layout == layout && self.zoomed.is_none() {
            return;
        }
        self.layout = layout;
        self.zoomed = None;
        self.splits.reset(cx);
        cx.notify();
    }

    fn toggle_zoom(&mut self, member_id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        if self.zoomed == Some(member_id) {
            self.zoomed = None;
        } else {
            self.zoomed = Some(member_id);
            self.focus_member(member_id, window, cx);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn is_sftp_open(&self) -> bool {
        self.sftp_open
    }

    /// 展开或收起会话组共享的底部 SFTP 抽屉。
    ///
    /// 开关归会话组统一持有，切换焦点小窗时抽屉保持原状并无缝切换为当前焦点主机的
    /// `Entity<SftpPanel>`；手动展开时聚焦 SFTP，收起时把键盘焦点交回当前焦点终端。
    pub fn set_sftp_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.sftp_open == open {
            return;
        }
        self.sftp_open = open;
        self.sync_member_sftp_visibility(open, window, cx);
        if !open && let Some(focused) = self.focused_session() {
            focused.update(cx, |s, cx| s.focus_primary(window, cx));
        }
        cx.notify();
    }

    fn toggle_sftp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = !self.sftp_open;
        self.set_sftp_open(next, window, cx);
    }

    /// 让当前焦点成员的 `SftpPanel` 处于可见态（首次展开自动列目录/懒开提权通道），
    /// 其余隐藏成员的 `open` 标记置假以暂停不必要的 `follow_cwd`，但各自目录、选中、
    /// 滚动位置与在途传输完全保留。
    fn sync_member_sftp_visibility(
        &self,
        focus_active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for member in &self.members {
            let visible = self.sftp_open && Some(member.session.entity_id()) == self.focused;
            let focus = visible && focus_active;
            member.session.update(cx, |s, cx| {
                s.sync_sftp_in_group(visible, focus, window, cx);
            });
        }
    }

    fn focus_member(&mut self, member_id: EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let changed = self.focused != Some(member_id);
        self.focused = Some(member_id);
        if changed {
            self.line_tracker.clear();
            self.sync_member_sftp_visibility(false, window, cx);
        }
        if let Some(member) = self
            .members
            .iter()
            .find(|m| m.session.entity_id() == member_id)
        {
            let session = member.session.clone();
            session.update(cx, |s, cx| s.focus_primary(window, cx));
        }
        if changed {
            window.defer(cx, |window, cx| {
                Workspace::sync_session_tools(window, cx);
            });
            cx.notify();
        }
    }

    /// 根据窗口当前真实焦点同步 `self.focused`（用户直接点了终端网格内部时触发）。
    fn sync_focused_from_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let detected = self
            .members
            .iter()
            .find(|m| m.session.read(cx).contains_focused(window, cx))
            .map(|m| m.session.entity_id());
        if let Some(id) = detected
            && self.focused != Some(id)
        {
            self.focused = Some(id);
            self.line_tracker.clear();
            self.sync_member_sftp_visibility(false, window, cx);
            window.defer(cx, |window, cx| {
                Workspace::sync_session_tools(window, cx);
            });
        }
    }

    /// 把某个成员拆出为外层独立标签页（不断开 SSH 连接）。
    pub fn detach_member(
        &mut self,
        member_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pos) = self
            .members
            .iter()
            .position(|m| m.session.entity_id() == member_id)
        else {
            return;
        };
        let was_focused = self.focused == Some(member_id);
        let inherit_sftp = self.sftp_open && was_focused;
        let removed = self.members.remove(pos);
        removed.session.update(cx, |s, cx| {
            s.set_standalone_sftp_open(inherit_sftp);
            s.set_grouped(false, cx);
        });
        if was_focused {
            self.focused = self.members.first().map(|m| m.session.entity_id());
            self.sync_member_sftp_visibility(false, window, cx);
        }
        if self.zoomed == Some(member_id) {
            self.zoomed = None;
        }
        self.splits.reset(cx);

        let dock_area = self.dock_area.clone();
        let detached = removed.session;
        let close_self = self.members.is_empty();
        if close_self {
            self.ungrouping = true;
        }
        let self_panel = cx.entity().clone();
        window.defer(cx, move |window, cx| {
            if let Some(area) = dock_area.upgrade() {
                area.update(cx, |area, cx| {
                    area.add_panel_view(
                        panel_handle(detached),
                        DockPlacement::Center,
                        None,
                        window,
                        cx,
                    );
                    if close_self {
                        area.remove_panel(self_panel, window, cx);
                    }
                });
            }
            Workspace::sync_session_tools(window, cx);
        });
        cx.notify();
    }

    /// 关闭并断开组内单个成员；若已经是最后一个成员则一并关掉会话组标签页。
    pub fn close_member(
        &mut self,
        member_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pos) = self
            .members
            .iter()
            .position(|m| m.session.entity_id() == member_id)
        else {
            return;
        };
        let removed = self.members.remove(pos);
        removed.session.update(cx, |s, cx| s.end_session(cx));
        if self.focused == Some(member_id) {
            self.focused = self.members.first().map(|m| m.session.entity_id());
            if !self.members.is_empty() {
                self.sync_member_sftp_visibility(false, window, cx);
            }
        }
        if self.zoomed == Some(member_id) {
            self.zoomed = None;
        }
        self.splits.reset(cx);

        if self.members.is_empty() {
            self.close_self(window, cx);
        } else {
            window.defer(cx, |window, cx| {
                Workspace::sync_session_tools(window, cx);
            });
            cx.notify();
        }
    }

    /// 解散整个会话组：把全部成员还原为独立标签页（全部不断线），再摘除本组标签。
    pub fn ungroup_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ungrouping = true;
        let members = std::mem::take(&mut self.members);
        let count = members.len();
        let focused_id = self.focused;
        let sftp_open = self.sftp_open;
        let sessions: Vec<Entity<TerminalPanel>> = members
            .into_iter()
            .map(|m| {
                let inherit = sftp_open && Some(m.session.entity_id()) == focused_id;
                m.session.update(cx, |s, cx| {
                    s.set_standalone_sftp_open(inherit);
                    s.set_grouped(false, cx);
                });
                m.session
            })
            .collect();

        let dock_area = self.dock_area.clone();
        let self_panel = cx.entity().clone();
        window.defer(cx, move |window, cx| {
            if let Some(area) = dock_area.upgrade() {
                area.update(cx, |area, cx| {
                    for session in sessions {
                        area.add_panel_view(
                            panel_handle(session),
                            DockPlacement::Center,
                            None,
                            window,
                            cx,
                        );
                    }
                    area.remove_panel(self_panel, window, cx);
                });
            }
            window.push_notification(t!("session_group.toast_ungrouped", count => count), cx);
            Workspace::sync_session_tools(window, cx);
        });
        cx.notify();
    }

    fn close_self(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dock_area) = self.dock_area.upgrade() else {
            return;
        };
        let panel = cx.entity().clone();
        window.defer(cx, move |window, cx| {
            _ = dock_area.update(cx, |area, cx| area.remove_panel(panel, window, cx));
        });
    }

    fn reconnect_offline_members(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let offline: Vec<Entity<TerminalPanel>> = self
            .members
            .iter()
            .filter(|m| {
                let s = m.session.read(cx);
                s.can_reconnect() && !s.is_connected(cx)
            })
            .map(|m| m.session.clone())
            .collect();
        for session in offline {
            session.update(cx, |s, cx| s.reconnect_session(window, cx));
        }
        cx.notify();
    }

    fn clear_all_members(&mut self, cx: &mut Context<Self>) {
        let sessions = self.member_sessions();
        for session in sessions {
            session.update(cx, |s, cx| s.clear_active(cx));
        }
    }

    fn handle_menu_action(
        &mut self,
        action: &SessionGroupAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            SessionGroupAction::Rename => {
                let weak = cx.entity().downgrade();
                let current = self.name.clone();
                SessionGroupDialog::open_rename(
                    current,
                    Rc::new(move |new_name, _, cx| {
                        _ = weak.update(cx, |this, cx| {
                            this.name = new_name;
                            cx.notify();
                        });
                    }),
                    window,
                    cx,
                );
            }
            SessionGroupAction::ReconnectOffline => self.reconnect_offline_members(window, cx),
            SessionGroupAction::ClearAll => self.clear_all_members(cx),
            SessionGroupAction::Ungroup => self.ungroup_all(window, cx),
            SessionGroupAction::CloseGroup => self.close_self(window, cx),
        }
    }

    // ─── 高危广播指令二次确认处理 ───────────────────────────────────────────

    fn cancel_danger(&mut self, cx: &mut Context<Self>) {
        self.pending_danger = None;
        cx.notify();
    }

    fn confirm_danger_focused_only(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_danger.take() else {
            return;
        };
        self.line_tracker.clear();
        let is_enter_key = matches!(&pending.input, PaneInput::KeyDown(k) if k.key == "enter");
        let others: Vec<Entity<TerminalPanel>> = self
            .members
            .iter()
            .filter(|m| {
                m.session.entity_id() != pending.source_id
                    && !m.broadcast_muted
                    && m.session.read(cx).is_connected(cx)
            })
            .map(|m| m.session.clone())
            .collect();
        // 如果是回车前拦截，其它机器提示符上已经敲了同一段字，顺手发 Ctrl+C 清行避免残留。
        if is_enter_key {
            let cancel = PaneInput::Bytes(Arc::from(b"\x03".as_slice()));
            for other in others {
                other.update(cx, |s, cx| s.apply_broadcast_input(&cancel, cx));
            }
        }
        if let Some(source) = self
            .members
            .iter()
            .find(|m| m.session.entity_id() == pending.source_id)
            .map(|m| m.session.clone())
        {
            source.update(cx, |s, cx| s.apply_broadcast_input(&pending.input, cx));
        }
        cx.notify();
    }

    fn confirm_danger_all(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_danger.take() else {
            return;
        };
        self.line_tracker.clear();
        let targets: Vec<Entity<TerminalPanel>> = self
            .members
            .iter()
            .filter(|m| !m.broadcast_muted && m.session.read(cx).is_connected(cx))
            .map(|m| m.session.clone())
            .collect();
        for target in targets {
            target.update(cx, |s, cx| s.apply_broadcast_input(&pending.input, cx));
        }
        cx.notify();
    }

    // ─── 快捷键 Action ──────────────────────────────────────────────────────

    fn on_toggle_broadcast(
        &mut self,
        _: &ToggleBroadcast,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_broadcast(window, cx);
        cx.stop_propagation();
    }

    fn on_toggle_sftp(&mut self, _: &ToggleSftp, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_sftp(window, cx);
        cx.stop_propagation();
    }

    fn on_exit_pane_zoom(&mut self, _: &ExitPaneZoom, _: &mut Window, cx: &mut Context<Self>) {
        if self.zoomed.is_some() {
            self.zoomed = None;
            cx.notify();
            cx.stop_propagation();
        } else {
            // 未放大时放行给底层终端（vim / shell 的 Esc 照常生效）。
            cx.propagate();
        }
    }

    // ─── 渲染：浮层（广播目标勾选 / 添加会话）────────────────────────────────

    fn render_scope_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = self.active_broadcast_count(cx);
        let total = self.members.len();
        let on = self.broadcast;
        let amber = palette::amber();
        let weak = cx.entity().downgrade();
        let weak_open = weak.clone();

        let trigger_label: SharedString = format!("{active}/{total}").into();
        let tooltip: SharedString = t!("session_group.broadcast_scope_tooltip").into();
        let trigger_fg = if on { amber } else { palette::idle(cx) };
        let trigger_hover = if on {
            amber.opacity(0.22)
        } else {
            palette::surface_strong(cx)
        };

        let mut trigger_style = StyleRefinement::default();
        trigger_style.size.height = Some(px(22.).into());

        Popover::new("session-group-broadcast-scope")
            .anchor(Anchor::TopRight)
            .trigger_style(trigger_style)
            .open(self.scope_popover_open)
            .on_open_change(move |open, _, cx| {
                let open = *open;
                _ = weak_open.update(cx, |this, cx| {
                    this.scope_popover_open = open;
                    cx.notify();
                });
            })
            .trigger(
                Button::new("session-group-scope-trigger")
                    .xsmall()
                    .h(px(22.))
                    .px_1p5()
                    .py_0()
                    .rounded_none()
                    .custom(
                        ButtonCustomVariant::new(cx)
                            .color(gpui_kit::transparent_black())
                            .foreground(trigger_fg)
                            .hover(trigger_hover)
                            .active(trigger_hover),
                    )
                    .tooltip(tooltip)
                    .child(
                        h_flex()
                            .debug_selector(|| "session-group-scope-content".to_string())
                            .h_full()
                            .items_center()
                            .justify_center()
                            .gap_0p5()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(11.))
                            .line_height(relative(1.))
                            .text_color(trigger_fg)
                            .child(
                                div()
                                    .debug_selector(|| "session-group-scope-text".to_string())
                                    .child(trigger_label),
                            )
                            .child(
                                Icon::new(IconName::ChevronDown)
                                    .with_size(px(10.))
                                    .text_color(trigger_fg),
                            ),
                    ),
            )
            .content(move |_, _, cx| {
                let Some(group) = weak.upgrade() else {
                    return div().into_any_element();
                };
                let rows: Vec<(EntityId, SharedString, SharedString, bool, bool)> = {
                    let read = group.read(cx);
                    read.members
                        .iter()
                        .map(|m| {
                            let panel = m.session.read(cx);
                            let host = panel.host();
                            let login = SharedString::from(host.address());
                            (
                                m.session.entity_id(),
                                host.name.clone(),
                                login,
                                panel.is_connected(cx),
                                m.broadcast_muted,
                            )
                        })
                        .collect()
                };
                let group_all = group.clone();
                let amber = palette::amber();

                v_flex()
                    .w(px(268.))
                    .gap_1p5()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .pb_1()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Icon::new(AppIcon::Radio)
                                            .with_size(px(13.))
                                            .text_color(amber),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(cx.theme().foreground)
                                            .child(SharedString::from(t!(
                                                "session_group.broadcast_scope_title"
                                            ))),
                                    ),
                            )
                            .child(
                                Button::new("session-group-scope-select-all")
                                    .ghost()
                                    .xsmall()
                                    .label(t!("session_group.broadcast_select_all"))
                                    .on_click(move |_, _, cx| {
                                        group_all.update(cx, |this, cx| {
                                            this.unmute_all_online(cx);
                                        });
                                    }),
                            ),
                    )
                    .child(v_flex().gap_1().children(rows.into_iter().enumerate().map(
                        |(ix, (member_id, name, login, connected, muted))| {
                            let receiving = connected && !muted;
                            let group_item = group.clone();
                            let badge_label: SharedString = if !connected {
                                t!("session_group.broadcast_chip_offline").into()
                            } else if muted {
                                t!("session_group.broadcast_chip_muted").into()
                            } else {
                                t!("session_group.broadcast_receiving").into()
                            };

                            h_flex()
                                .id(("session-group-scope-row", ix))
                                .w_full()
                                .items_center()
                                .gap_2()
                                .px_1p5()
                                .py_1()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(if receiving {
                                    amber.opacity(0.45)
                                } else {
                                    cx.theme().border.opacity(0.6)
                                })
                                .bg(if receiving {
                                    amber.opacity(0.10)
                                } else {
                                    palette::surface(cx)
                                })
                                .when(connected, |this| {
                                    this.cursor(CursorStyle::PointingHand)
                                        .hover(|s| s.bg(palette::surface_strong(cx)))
                                        .on_click(move |_, _, cx| {
                                            group_item.update(cx, |this, cx| {
                                                this.toggle_member_muted(member_id, cx);
                                            });
                                        })
                                })
                                .when(!connected, |this| this.opacity(0.55))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .size(px(13.))
                                        .rounded(px(3.))
                                        .border_1()
                                        .border_color(if receiving {
                                            amber
                                        } else {
                                            palette::idle(cx)
                                        })
                                        .when(receiving, |b| {
                                            b.bg(amber).child(
                                                Icon::new(IconName::Check)
                                                    .with_size(px(9.))
                                                    .text_color(cx.theme().background),
                                            )
                                        }),
                                )
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_xs()
                                                .font_medium()
                                                .text_color(cx.theme().foreground)
                                                .child(name),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .font_family(cx.theme().mono_font_family.clone())
                                                .text_size(px(10.))
                                                .text_color(palette::idle(cx))
                                                .child(login),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded(px(4.))
                                        .text_size(px(10.))
                                        .bg(if receiving {
                                            amber.opacity(0.16)
                                        } else {
                                            palette::recessed(cx)
                                        })
                                        .text_color(if !connected {
                                            palette::coral()
                                        } else if receiving {
                                            amber
                                        } else {
                                            palette::idle(cx)
                                        })
                                        .child(badge_label),
                                )
                        },
                    )))
                    .into_any_element()
            })
            .into_any_element()
    }

    fn render_add_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let weak = cx.entity().downgrade();
        let weak_open = weak.clone();

        Popover::new("session-group-add-popover")
            .anchor(Anchor::TopRight)
            .open(self.add_popover_open)
            .on_open_change(move |open, _, cx| {
                let open = *open;
                _ = weak_open.update(cx, |this, cx| {
                    this.add_popover_open = open;
                    cx.notify();
                });
            })
            .trigger(
                Button::new("session-group-add-trigger")
                    .ghost()
                    .xsmall()
                    .icon(
                        Icon::new(IconName::Plus)
                            .with_size(px(12.))
                            .text_color(palette::teal()),
                    )
                    .label(t!("session_group.add_session"))
                    .tooltip(t!("session_group.add_session_tooltip")),
            )
            .content(move |_, window, cx| {
                let Some(group) = weak.upgrade() else {
                    return div().into_any_element();
                };
                let dock_area = group.read(cx).dock_area.upgrade();
                let existing_host_ids: HashSet<SharedString> = group
                    .read(cx)
                    .members
                    .iter()
                    .map(|m| m.session.read(cx).host().id.clone())
                    .collect();

                let standalone: Vec<Entity<TerminalPanel>> = dock_area
                    .as_ref()
                    .map(|area| Self::standalone_ssh_tabs_in(area, cx))
                    .unwrap_or_default();
                let standalone_host_ids: HashSet<SharedString> = standalone
                    .iter()
                    .map(|t| t.read(cx).host().id.clone())
                    .collect();

                let saved_hosts: Vec<(SharedString, Host)> =
                    Workspace::ssh_hosts_with_groups(window, cx)
                        .into_iter()
                        .filter(|(_, host)| {
                            !existing_host_ids.contains(&host.id)
                                && !standalone_host_ids.contains(&host.id)
                        })
                        .collect();

                let empty = standalone.is_empty() && saved_hosts.is_empty();

                v_flex()
                    .w(px(300.))
                    .gap_2()
                    .child(
                        div()
                            .pb_1()
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .text_xs()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(SharedString::from(t!("session_group.add_popover_title"))),
                    )
                    .child(
                        div().w_full().max_h(px(260.)).overflow_y_scrollbar().child(
                            v_flex()
                                .w_full()
                                .gap_1()
                                .pr_1()
                                .when(!standalone.is_empty(), |list| {
                                    list.child(
                                        div()
                                            .text_size(px(10.5))
                                            .font_medium()
                                            .text_color(palette::idle(cx))
                                            .child(SharedString::from(t!(
                                                "session_group.add_open_section"
                                            ))),
                                    )
                                    .children(
                                        standalone.into_iter().enumerate().map(|(ix, tab)| {
                                            let host = tab.read(cx).host().clone();
                                            let login = SharedString::from(host.address());
                                            let group_clone = group.clone();
                                            let dock_clone = dock_area.clone();
                                            h_flex()
                                                .id(("session-group-add-open", ix))
                                                .w_full()
                                                .items_center()
                                                .gap_2()
                                                .px_2()
                                                .py_1()
                                                .rounded(px(6.))
                                                .cursor(CursorStyle::PointingHand)
                                                .hover(|s| s.bg(palette::surface_strong(cx)))
                                                .on_click(move |_, window, cx| {
                                                    group_clone.update(cx, |this, _| {
                                                        this.add_popover_open = false;
                                                    });
                                                    if let Some(area) = dock_clone.as_ref() {
                                                        Self::absorb_standalone(
                                                            &group_clone,
                                                            tab.clone(),
                                                            area,
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                })
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .size(px(6.))
                                                        .rounded_full()
                                                        .bg(palette::green()),
                                                )
                                                .child(
                                                    v_flex()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .text_xs()
                                                                .font_medium()
                                                                .text_color(cx.theme().foreground)
                                                                .child(host.name),
                                                        )
                                                        .child(
                                                            div()
                                                                .truncate()
                                                                .font_family(
                                                                    cx.theme()
                                                                        .mono_font_family
                                                                        .clone(),
                                                                )
                                                                .text_size(px(10.))
                                                                .text_color(palette::idle(cx))
                                                                .child(login),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .px_1p5()
                                                        .py_0p5()
                                                        .rounded(px(4.))
                                                        .bg(palette::teal().opacity(0.14))
                                                        .text_size(px(10.))
                                                        .text_color(palette::teal())
                                                        .child(SharedString::from(t!(
                                                            "session_group.add_absorb_badge"
                                                        ))),
                                                )
                                        }),
                                    )
                                })
                                .when(!saved_hosts.is_empty(), |list| {
                                    list.child(
                                        div()
                                            .pt_1()
                                            .text_size(px(10.5))
                                            .font_medium()
                                            .text_color(palette::idle(cx))
                                            .child(SharedString::from(t!(
                                                "session_group.add_saved_section"
                                            ))),
                                    )
                                    .children(
                                        saved_hosts.into_iter().enumerate().map(
                                            |(ix, (folder, host))| {
                                                let host_id = host.id.clone();
                                                let login = SharedString::from(format!(
                                                    "{} · {}",
                                                    host.address(),
                                                    folder
                                                ));
                                                let group_clone = group.clone();
                                                h_flex()
                                                    .id(("session-group-add-saved", ix))
                                                    .w_full()
                                                    .items_center()
                                                    .gap_2()
                                                    .px_2()
                                                    .py_1()
                                                    .rounded(px(6.))
                                                    .cursor(CursorStyle::PointingHand)
                                                    .hover(|s| s.bg(palette::surface_strong(cx)))
                                                    .on_click(move |_, window, cx| {
                                                        group_clone.update(cx, |this, _| {
                                                            this.add_popover_open = false;
                                                        });
                                                        if let Some(session) =
                                                            Workspace::create_grouped_ssh_session(
                                                                host_id.as_ref(),
                                                                window,
                                                                cx,
                                                            )
                                                        {
                                                            group_clone.update(cx, |this, cx| {
                                                                this.add_member(
                                                                    session, window, cx,
                                                                );
                                                            });
                                                        }
                                                    })
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .size(px(6.))
                                                            .rounded_full()
                                                            .bg(palette::idle(cx)),
                                                    )
                                                    .child(
                                                        v_flex()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .child(
                                                                div()
                                                                    .truncate()
                                                                    .text_xs()
                                                                    .font_medium()
                                                                    .text_color(
                                                                        cx.theme().foreground,
                                                                    )
                                                                    .child(host.name),
                                                            )
                                                            .child(
                                                                div()
                                                                    .truncate()
                                                                    .font_family(
                                                                        cx.theme()
                                                                            .mono_font_family
                                                                            .clone(),
                                                                    )
                                                                    .text_size(px(10.))
                                                                    .text_color(palette::idle(cx))
                                                                    .child(login),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_shrink_0()
                                                            .px_1p5()
                                                            .py_0p5()
                                                            .rounded(px(4.))
                                                            .bg(palette::surface(cx))
                                                            .text_size(px(10.))
                                                            .text_color(palette::idle(cx))
                                                            .child(SharedString::from(t!(
                                                                "session_group.add_connect_badge"
                                                            ))),
                                                    )
                                            },
                                        ),
                                    )
                                })
                                .when(empty, |list| {
                                    list.child(
                                        div()
                                            .py_4()
                                            .text_center()
                                            .text_xs()
                                            .text_color(palette::idle(cx))
                                            .child(SharedString::from(t!(
                                                "session_group.add_empty"
                                            ))),
                                    )
                                }),
                        ),
                    )
                    .into_any_element()
            })
            .into_any_element()
    }

    // ─── 渲染：横幅（高危广播确认 / 单窗格最大化还原）────────────────────────

    fn render_danger_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pending = self.pending_danger.as_ref()?;
        let active_count = self.active_broadcast_count(cx);
        let danger = cx.theme().danger;
        let amber = palette::amber();
        let title: SharedString = t!("session_group.danger_title", count => active_count).into();

        Some(
            h_flex()
                .id("session-group-danger-banner")
                .flex_shrink_0()
                .w_full()
                .px_3()
                .py_1p5()
                .gap_3()
                .items_center()
                .justify_between()
                .bg(danger.opacity(0.11))
                .border_b_1()
                .border_color(danger.opacity(0.45))
                .child(
                    h_flex()
                        .min_w_0()
                        .flex_1()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(AppIcon::AlertTriangle)
                                .with_size(px(14.))
                                .flex_shrink_0()
                                .text_color(danger),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_xs()
                                .font_semibold()
                                .text_color(danger)
                                .child(title),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .px_1p5()
                                .py_0p5()
                                .rounded(px(4.))
                                .bg(amber.opacity(0.14))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_xs()
                                .text_color(amber)
                                .child(pending.command.clone()),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Button::new("session-group-danger-cancel")
                                .ghost()
                                .xsmall()
                                .label(t!("session_group.danger_cancel"))
                                .on_click(cx.listener(|this, _, _, cx| this.cancel_danger(cx))),
                        )
                        .child(
                            Button::new("session-group-danger-one")
                                .outline()
                                .xsmall()
                                .label(t!("session_group.danger_only_focused"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.confirm_danger_focused_only(cx)
                                })),
                        )
                        .child(
                            Button::new("session-group-danger-all")
                                .danger()
                                .xsmall()
                                .label(t!("session_group.danger_confirm_all"))
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.confirm_danger_all(cx)),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_zoom_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let zoomed_id = self.zoomed?;
        let host_name = self
            .members
            .iter()
            .find(|m| m.session.entity_id() == zoomed_id)
            .map(|m| m.session.read(cx).host().name.clone())?;
        let broadcasting = self.broadcast;
        let active = self.active_broadcast_count(cx);
        let total = self.members.len();
        let tone = if broadcasting {
            palette::amber()
        } else {
            palette::sky()
        };

        Some(
            h_flex()
                .id("session-group-zoom-banner")
                .flex_shrink_0()
                .w_full()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .justify_between()
                .bg(tone.opacity(0.10))
                .border_b_1()
                .border_color(tone.opacity(0.38))
                .text_xs()
                .child(
                    h_flex()
                        .min_w_0()
                        .flex_1()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(if broadcasting {
                                AppIcon::AlertTriangle
                            } else {
                                AppIcon::Maximize2
                            })
                            .with_size(px(13.))
                            .flex_shrink_0()
                            .text_color(tone),
                        )
                        .child(div().font_medium().text_color(cx.theme().foreground).child(
                            SharedString::from(t!(
                                "session_group.zoom_banner",
                                host => host_name
                            )),
                        ))
                        .when(broadcasting, |this| {
                            this.child(div().text_color(palette::amber()).font_medium().child(
                                SharedString::from(t!(
                                    "session_group.zoom_broadcast_warn",
                                    active => active,
                                    total => total
                                )),
                            ))
                        }),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_1p5()
                        .when(broadcasting, |this| {
                            let amber = palette::amber();
                            this.child(
                                Button::new("session-group-zoom-pause-bcast")
                                    .xsmall()
                                    .custom(
                                        ButtonCustomVariant::new(cx)
                                            .color(amber.opacity(0.16))
                                            .foreground(amber)
                                            .hover(amber.opacity(0.24))
                                            .active(amber.opacity(0.30)),
                                    )
                                    .border_1()
                                    .border_color(amber.opacity(0.45))
                                    .label(t!("session_group.zoom_pause_broadcast"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.set_broadcast(false, Some(window), cx);
                                    })),
                            )
                        })
                        .child(
                            Button::new("session-group-zoom-restore")
                                .outline()
                                .xsmall()
                                .icon(Icon::new(AppIcon::Minimize2).with_size(px(11.)))
                                .label(t!("session_group.zoom_restore"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.zoomed = None;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    // ─── 渲染：单个分屏窗格（24px 紧凑顶条 + TerminalPane）────────────────────

    fn render_member_cell(&self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(member) = self.members.get(at) else {
            return div().size_full().into_any_element();
        };
        let member_id = member.session.entity_id();
        let (host_name, address, connected, can_reconnect, reconnecting, pane) = {
            let panel = member.session.read(cx);
            let host = panel.host();
            (
                host.name.clone(),
                SharedString::from(host.address()),
                panel.is_connected(cx),
                panel.can_reconnect(),
                panel.is_reconnecting(),
                panel.primary_pane(),
            )
        };
        let focused = self.focused == Some(member_id);
        let zoomed = self.zoomed == Some(member_id);
        let bcast_target = self.broadcast && connected && !member.broadcast_muted;
        let amber = palette::amber();
        let coral = palette::coral();

        // 1px 描边：所有窗格都有 1px 边，切换焦点或开关广播不导致终端行数跳动。
        let border_color = if bcast_target && focused {
            amber
        } else if bcast_target {
            amber.opacity(0.50)
        } else if !connected {
            coral.opacity(0.45)
        } else if focused {
            cx.theme().primary.opacity(0.55)
        } else {
            cx.theme().border
        };

        let header_bg = if bcast_target && focused {
            palette::recessed(cx).blend(amber.opacity(0.14))
        } else if bcast_target {
            palette::recessed(cx).blend(amber.opacity(0.07))
        } else if focused {
            palette::recessed(cx).blend(cx.theme().sidebar_accent.opacity(0.35))
        } else {
            palette::recessed(cx)
        };

        let header_border = if bcast_target {
            amber.opacity(0.28)
        } else {
            cx.theme().border.opacity(0.75)
        };

        let bcast_chip: Option<AnyElement> = if !self.broadcast {
            None
        } else if !connected {
            Some(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(coral.opacity(0.38))
                    .bg(coral.opacity(0.10))
                    .text_size(px(10.))
                    .text_color(coral)
                    .child(SharedString::from(t!(
                        "session_group.broadcast_chip_offline"
                    )))
                    .into_any_element(),
            )
        } else if member.broadcast_muted {
            let tip: SharedString = t!("session_group.broadcast_chip_muted_tooltip").into();
            Some(
                h_flex()
                    .id(("session-group-pane-unmute", member_id))
                    .flex_shrink_0()
                    .h(px(18.))
                    .px_1p5()
                    .gap_1()
                    .items_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(palette::surface(cx))
                    .cursor(CursorStyle::PointingHand)
                    .text_size(px(10.))
                    .text_color(palette::idle(cx))
                    .hover(|s| {
                        s.border_color(amber.opacity(0.6))
                            .text_color(cx.theme().foreground)
                    })
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_member_muted(member_id, cx);
                    }))
                    .child(
                        Icon::new(AppIcon::RadioOff)
                            .with_size(px(10.))
                            .text_color(palette::idle(cx)),
                    )
                    .child(SharedString::from(t!("session_group.broadcast_chip_muted")))
                    .into_any_element(),
            )
        } else {
            let tip: SharedString = t!("session_group.broadcast_chip_on_tooltip").into();
            Some(
                h_flex()
                    .id(("session-group-pane-mute", member_id))
                    .flex_shrink_0()
                    .h(px(18.))
                    .px_1p5()
                    .gap_1()
                    .items_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(amber.opacity(0.45))
                    .bg(amber.opacity(0.14))
                    .cursor(CursorStyle::PointingHand)
                    .text_size(px(10.))
                    .font_medium()
                    .text_color(amber)
                    .hover(move |s| s.bg(amber.opacity(0.24)))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_member_muted(member_id, cx);
                    }))
                    .child(
                        Icon::new(AppIcon::Radio)
                            .with_size(px(10.))
                            .text_color(amber),
                    )
                    .child(SharedString::from(t!("session_group.broadcast_chip_on")))
                    .into_any_element(),
            )
        };

        // 外层用 block `div()` 留出 2px 凹陷缝隙（与相邻卡片合出 4px 视觉间隙，不增加 flex 排版层）；
        // 内层是带 6px 圆角与 1px 描边的独立小窗卡片，贴合设计稿视觉风格。
        div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .p(px(2.))
            .child(
                v_flex()
                    .id(("session-group-cell", member_id))
                    .debug_selector(move || format!("session-group-cell:{at}"))
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .rounded(px(6.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(border_color)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            this.focus_member(member_id, window, cx);
                        }),
                    )
                    // 24px 紧凑窗格身份顶条
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .h(PANE_HEADER_HEIGHT)
                            .w_full()
                            .px_2()
                            .gap_2()
                            .items_center()
                            .justify_between()
                            .rounded_t(px(5.))
                            .bg(header_bg)
                            .border_b_1()
                            .border_color(header_border)
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .flex_1()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .size(px(6.))
                                            .rounded_full()
                                            .bg(if connected { palette::green() } else { coral }),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .max_w(px(150.))
                                            .truncate()
                                            .text_size(px(11.))
                                            .font_semibold()
                                            .text_color(if connected {
                                                cx.theme().foreground
                                            } else {
                                                palette::idle(cx)
                                            })
                                            .child(host_name),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(px(10.))
                                            .text_color(palette::idle(cx))
                                            .child(address),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_0p5()
                                    .children(bcast_chip)
                                    .when(!connected && can_reconnect, |bar| {
                                        let session = member.session.clone();
                                        bar.child(
                                            Button::new((
                                                "session-group-pane-reconnect",
                                                member_id,
                                            ))
                                            .ghost()
                                            .xsmall()
                                            .icon(
                                                Icon::new(AppIcon::RefreshCw)
                                                    .with_size(px(11.))
                                                    .text_color(palette::teal()),
                                            )
                                            .loading(reconnecting)
                                            .tooltip(t!("session_group.pane_reconnect"))
                                            .on_click(move |_, window, cx| {
                                                cx.stop_propagation();
                                                session.update(cx, |s, cx| {
                                                    s.reconnect_session(window, cx)
                                                });
                                            }),
                                        )
                                    })
                                    .child(
                                        Button::new(("session-group-pane-zoom", member_id))
                                            .ghost()
                                            .xsmall()
                                            .icon(
                                                Icon::new(if zoomed {
                                                    AppIcon::Minimize2
                                                } else {
                                                    AppIcon::Maximize2
                                                })
                                                .with_size(px(11.))
                                                .text_color(palette::idle(cx)),
                                            )
                                            .tooltip(if zoomed {
                                                t!("session_group.pane_unzoom")
                                            } else {
                                                t!("session_group.pane_zoom")
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.toggle_zoom(member_id, window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(("session-group-pane-detach", member_id))
                                            .ghost()
                                            .xsmall()
                                            .icon(
                                                Icon::new(AppIcon::ExternalLink)
                                                    .with_size(px(11.))
                                                    .text_color(palette::idle(cx)),
                                            )
                                            .tooltip(t!("session_group.pane_detach"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.detach_member(member_id, window, cx);
                                            })),
                                    )
                                    .child(
                                        Button::new(("session-group-pane-close", member_id))
                                            .ghost()
                                            .xsmall()
                                            .icon(
                                                Icon::new(IconName::Close)
                                                    .with_size(px(11.))
                                                    .text_color(palette::idle(cx)),
                                            )
                                            .tooltip(t!("session_group.pane_close"))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                cx.stop_propagation();
                                                this.close_member(member_id, window, cx);
                                            })),
                                    ),
                            ),
                    )
                    // 终端网格本体（直接嵌入成员的 TerminalPane，零多余包装层）
                    .child(div().flex_1().min_h_0().w_full().children(pane)),
            )
            .into_any_element()
    }
}

impl EventEmitter<PanelEvent> for SessionGroupPanel {}

impl Focusable for SessionGroupPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.focused_session()
            .map(|session| session.read(cx).focus_handle(cx))
            .unwrap_or_else(|| self.focus_handle.clone())
    }
}

impl BasePanel for SessionGroupPanel {
    fn panel_name(&self) -> &'static str {
        "SessionGroupPanel"
    }

    fn on_added_to(
        &mut self,
        _: WeakEntity<TabGroup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(focused) = self.focused_session() {
            focused.update(cx, |s, cx| s.focus_primary(window, cx));
        } else {
            cx.focus_self(window);
        }
        cx.notify();
    }

    fn on_removed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.ungrouping {
            return;
        }
        let members = std::mem::take(&mut self.members);
        for member in members {
            member.session.update(cx, |s, cx| s.end_session(cx));
        }
    }
}

impl Panel for SessionGroupPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.members.len();
        let broadcasting = self.broadcast;
        let active_bcast = self.active_broadcast_count(cx);
        let amber = palette::amber();

        h_flex()
            .items_center()
            .gap_1p5()
            .child(
                Icon::new(AppIcon::Layers)
                    .with_size(px(12.))
                    .flex_shrink_0()
                    .text_color(if broadcasting { amber } else { palette::teal() }),
            )
            .child(div().min_w_0().truncate().child(self.name.clone()))
            .child(
                div()
                    .flex_shrink_0()
                    .px_1()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(palette::surface(cx))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(10.))
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(count.to_string())),
            )
            .when(broadcasting, |this| {
                this.child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap_0p5()
                        .px_1()
                        .rounded(px(4.))
                        .bg(amber.opacity(0.16))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(10.))
                        .font_semibold()
                        .text_color(amber)
                        .child(
                            Icon::new(AppIcon::Radio)
                                .with_size(px(10.))
                                .text_color(amber),
                        )
                        .child(SharedString::from(active_bcast.to_string())),
                )
            })
            .child(
                Button::new("session-group-panel-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(t!("session_group.close_tab"))
                    .accessibility_id(t!("session_group.close_tab"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_self(window, cx);
                    })),
            )
    }

    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        Some(Self::tab_bar_create_button(cx.entity_id(), cx))
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for SessionGroupPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_focused_from_window(window, cx);

        let online_count = self.online_count(cx);
        let total_count = self.members.len();
        let active_broadcast = self.active_broadcast_count(cx);
        let has_offline = online_count < total_count;

        let focused_session = self.focused_session();
        let (
            focused_host,
            focused_cwd,
            focused_connected,
            focused_telemetry,
            focused_grid,
            has_sftp,
        ) = match focused_session.as_ref() {
            Some(session) => {
                let s = session.read(cx);
                (
                    Some(s.host().name.clone()),
                    Some(s.current_directory(cx)),
                    s.is_connected(cx),
                    s.current_telemetry(),
                    s.current_grid(cx),
                    s.has_file_panel(),
                )
            }
            None => (None, None, false, None, Default::default(), false),
        };
        let sftp_open = self.sftp_open && has_sftp;

        let scope_popover = self.render_scope_popover(cx);
        let add_popover = self.render_add_popover(cx);
        let menu = SessionGroupMenu::new("session-group-more-menu")
            .has_offline(has_offline)
            .on_action(
                cx.listener(|this, action: &SessionGroupAction, window, cx| {
                    this.handle_menu_action(action, window, cx);
                }),
            )
            .into_any_element();

        let mut bar = SessionGroupBar::new(self.name.clone(), online_count, total_count)
            .distribution(
                self.distribution_enabled,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.distribution_enabled = !this.distribution_enabled;
                    cx.notify();
                }),
            )
            .broadcast(self.broadcast, active_broadcast)
            .on_toggle_broadcast(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.toggle_broadcast(window, cx);
            }))
            .scope_popover(scope_popover)
            .layout(self.layout)
            .on_layout(cx.listener(|this, layout: &GroupLayoutMode, _, cx| {
                this.set_layout(*layout, cx);
            }))
            .add_popover(add_popover)
            .menu(menu);

        if let (Some(host), Some(cwd)) = (focused_host.clone(), focused_cwd) {
            bar = bar.focused(host, cwd);
        }
        if has_sftp {
            bar = bar
                .sftp_active(sftp_open)
                .on_sftp(cx.listener(|this, _, window, cx| {
                    this.toggle_sftp(window, cx);
                }));
        }

        let danger_banner = self.render_danger_banner(cx);
        let zoom_banner = self.render_zoom_banner(cx);

        // 构造窗格列表：最大化时只画那 1 格，常态按布局排布全部成员。
        let grid_element = if let Some(zoomed_id) = self.zoomed
            && let Some(pos) = self
                .members
                .iter()
                .position(|m| m.session.entity_id() == zoomed_id)
        {
            self.render_member_cell(pos, cx)
        } else {
            let cells: Vec<AnyElement> = (0..self.members.len())
                .map(|at| self.render_member_cell(at, cx))
                .collect();
            self.splits.render_grid(self.layout, cells, cx)
        };

        let mut status_bar = SessionStatusBar::new(focused_telemetry)
            .connected(focused_connected)
            .grid(focused_grid.num_columns(), focused_grid.num_lines())
            .broadcast_status(self.broadcast.then_some((active_broadcast, total_count)));
        if let Some(host) = focused_host {
            status_bar = status_bar.host_name(host);
        }

        let terminal_area = v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                // 凹陷底色 + 外围 2px 留白（叠上小窗自身 2px 内边距 = 四周 4px 整齐凹槽）。
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p(px(2.))
                    .bg(palette::recessed(cx))
                    .child(grid_element)
                    .when(self.distribution_enabled, |area| {
                        area.child(self.distribution_drop_zone(false, cx))
                    }),
            )
            .child(status_bar)
            .into_any_element();

        let body = if sftp_open && let Some(focused) = focused_session.clone() {
            let height = self
                .sftp_resizable_state
                .read(cx)
                .sizes()
                .last()
                .copied()
                .unwrap_or(SFTP_HEIGHT);
            focused.update(cx, |s, cx| s.sync_sftp_metrics(height, window, cx));
            let sftp_panel = focused.read(cx).sftp_panel();
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .child(
                    v_resizable(self.sftp_resizable_id.clone())
                        .with_state(&self.sftp_resizable_state)
                        .child(resizable_panel().child(terminal_area))
                        .child(
                            resizable_panel()
                                .size(SFTP_HEIGHT)
                                .size_range(SFTP_MIN_HEIGHT..SFTP_MAX_HEIGHT)
                                .child(
                                    div()
                                        .size_full()
                                        .overflow_hidden()
                                        .border_t_1()
                                        .border_color(cx.theme().border)
                                        .child(sftp_panel),
                                ),
                        ),
                )
                .into_any_element()
        } else {
            terminal_area
        };

        v_flex()
            .id("session-group-panel")
            .key_context(KEY_CONTEXT)
            .size_full()
            .bg(cx.theme().background)
            .on_action(cx.listener(Self::on_toggle_broadcast))
            .on_action(cx.listener(Self::on_toggle_sftp))
            .on_action(cx.listener(Self::on_exit_pane_zoom))
            .child(if self.distribution_enabled {
                div()
                    .relative()
                    .flex_shrink_0()
                    .child(bar)
                    .child(self.distribution_drop_zone(true, cx))
                    .into_any_element()
            } else {
                bar.into_any_element()
            })
            .children(danger_banner)
            .children(zoom_banner)
            .child(body)
    }
}

#[cfg(test)]
#[path = "../../../tests/ui/panels/session_group.rs"]
mod tests;
