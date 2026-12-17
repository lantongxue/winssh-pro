//! 主机卡片的操作菜单：右上角的 ⋮ 按钮，以及在卡片上右键。
//!
//! 菜单分两段，中间用分隔线断开 —— 上面是“照着这台主机开终端”，
//! 下面三项改的是这条主机配置本身。SSH 主机的第一段依次是普通连接、
//! 新建持久化会话与可展开的已有会话列表，删除仍在最后。
//!
//! 图标带颜色，而且颜色是按动作的类别给的：终端是青色（会话），
//! 编辑是蓝色（配置），复制安静，删除是危险色。菜单里一列彩色图标不是装饰 ——
//! 四项挤在一列，颜色是扫读时最先命中的东西。
//!
//! 菜单本体交给 [`gpui_kit::component::menu::PopupMenu`]：弹层的定位、键盘上下选择、
//! 点外面关掉、Esc 关掉都归它。这里只声明有哪些项、长什么样，以及点下去往外报
//! 哪一个 [`HostAction`]。
//!
//! 两个入口共用同一份菜单项（[`HostMenu::items_for`]）：⋮ 按钮把它挂成下拉菜单，
//! 卡片把它挂成右键菜单。项一旦在这里改，两处一起变。

use std::{
    rc::Rc,
    sync::{Arc, Mutex},
};

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
};
use gpui_kit::{
    Anchor, App, Context, ElementId, Hsla, IntoElement, ParentElement as _, Pixels, RenderOnce,
    SharedString, Styled as _, Window, div, prelude::FluentBuilder as _, px, transparent_black,
};

use crate::ui::theme::{AppIcon, palette};
use crate::{
    host::Host,
    service::{SshService, TrustedHostService},
    ssh::tmux::{PersistentSession, SessionList},
    trusted_host::{HostKeyInfo, TrustPolicy},
};
use rust_i18n::t;

/// 菜单的最小宽度。宽度定死菜单才不会随选中的主机忽宽忽窄。
const MENU_MIN_WIDTH: Pixels = px(176.);

/// 主机卡片菜单里的一项。
///
/// 这里只描述“用户想干什么”，怎么干由收到它的人决定 —— 卡片和菜单都不知道
/// 终端从哪儿开、配置存在哪儿。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostAction {
    /// 开一个终端会话。
    OpenTerminal,
    /// 输入名称后新建一条服务器端 tmux 持久化会话。
    NewPersistentSession,
    /// 接管服务器上已经存在的一条 tmux 会话。
    AttachPersistentSession(SharedString),
    /// 编辑这条主机配置。
    EditConfig,
    /// 照这条配置再建一台。
    Duplicate,
    /// 删掉这条主机配置。
    Delete,
}

impl HostAction {
    pub fn label(&self) -> SharedString {
        let label = match self {
            Self::OpenTerminal => t!("host_menu.open_terminal"),
            Self::NewPersistentSession => t!("host_menu.new_persistent_session"),
            Self::AttachPersistentSession(name) => return name.clone(),
            Self::EditConfig => t!("host_menu.edit_config"),
            Self::Duplicate => t!("host_menu.duplicate"),
            Self::Delete => t!("host_menu.delete"),
        };
        label.to_string().into()
    }

    fn icon(&self) -> Icon {
        match self {
            Self::OpenTerminal => Icon::new(AppIcon::Terminal),
            Self::NewPersistentSession | Self::AttachPersistentSession(_) => {
                Icon::new(AppIcon::Layers)
            }
            Self::EditConfig => Icon::new(AppIcon::Pencil),
            Self::Duplicate => Icon::new(IconName::Copy),
            Self::Delete => Icon::new(AppIcon::Trash),
        }
    }

    /// 图标颜色，按动作的类别给。
    fn tone(&self, cx: &App) -> Hsla {
        match self {
            Self::OpenTerminal => palette::teal(),
            Self::NewPersistentSession | Self::AttachPersistentSession(_) => palette::teal(),
            Self::EditConfig => palette::sky(),
            Self::Duplicate => palette::idle(cx),
            Self::Delete => cx.theme().danger,
        }
    }

    /// 右侧快捷键提示（预留，当前无项使用）。
    fn shortcut(&self) -> Option<SharedString> {
        None
    }

    /// 会丢东西的动作，标签也跟着变危险色。
    fn destructive(&self) -> bool {
        matches!(self, Self::Delete)
    }

    /// 把这个动作变成一个菜单项。
    fn menu_item(&self, on_action: Option<HostActionHandler>, cx: &App) -> PopupMenuItem {
        let action = self.clone();
        let label = self.label();
        let base = if self.destructive() {
            // 危险色写在标签自己身上：菜单项悬停时整行会换成强调前景色，
            // 只有显式设过颜色的那一层压得住它。
            let tone = cx.theme().danger;
            PopupMenuItem::element(move |_, _| div().text_color(tone).child(label.clone()))
        } else if let Some(shortcut) = self.shortcut() {
            let muted = palette::idle(cx);
            PopupMenuItem::element(move |_, _| {
                h_flex()
                    .w_full()
                    .gap_3()
                    .justify_between()
                    .child(label.clone())
                    .child(div().text_color(muted).child(shortcut.clone()))
            })
        } else {
            PopupMenuItem::new(label)
        };

        base.icon(self.icon().text_color(self.tone(cx)))
            .when_some(on_action, |this, on_action| {
                this.on_click(move |_, window, cx| on_action(&action, window, cx))
            })
    }
}

#[derive(Clone)]
enum SessionMenuState {
    Loading,
    Ready(Vec<PersistentSession>),
    NeedsTrust,
    MissingTmux,
    Failed,
}

/// 构造「已有会话」子菜单。子菜单先显示加载占位，异步结果回来后原位重建，
/// 不关闭父菜单、也不阻塞打开菜单的那一帧。
fn persistent_session_submenu(
    host: Host,
    on_action: Option<HostActionHandler>,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    move |menu, window, cx| {
        let host_for_load = host.clone();
        let action_for_load = on_action.clone();
        cx.spawn_in(window, async move |menu, cx| {
            let state = load_persistent_sessions(host_for_load).await;
            _ = menu.update_in(cx, |menu, window, cx| {
                menu.rebuild(window, cx, |menu, _, _cx| {
                    session_menu_items(menu, state, action_for_load)
                });
            });
        })
        .detach();

        session_menu_items(menu, SessionMenuState::Loading, on_action.clone())
    }
}

async fn load_persistent_sessions(host: Host) -> SessionMenuState {
    let hostname = host.hostname.to_string();
    let port = host.port;
    let finger = match TrustedHostService::open()
        .fingerprint_for(&hostname, port)
        .await
    {
        Ok(Some(finger)) => finger,
        // 菜单不是第一次信任主机的地方。若在这里直接用 CaptureAndAbort 连接，
        // 用户会先看到信任框，但确认后原菜单已被收起，会话列表反而看不见。
        // 让正常连接/新建会话走完整的终端信任流程，之后菜单就能直接读取。
        Ok(None) => return SessionMenuState::NeedsTrust,
        Err(_) => return SessionMenuState::Failed,
    };

    let capture: Arc<Mutex<Option<HostKeyInfo>>> = Arc::new(Mutex::new(None));
    let session = SshService::new()
        .connect_session_trusted(
            &host,
            TrustPolicy::Verify {
                expected: finger,
                capture,
            },
        )
        .await;
    let Ok(session) = session else {
        return SessionMenuState::Failed;
    };
    TrustedHostService::open().touch(&hostname, port).await.ok();

    match SshService::new().list_persistent_sessions(&session).await {
        Ok(SessionList::Ready(sessions)) => SessionMenuState::Ready(sessions),
        Ok(SessionList::MissingTmux) => SessionMenuState::MissingTmux,
        Err(_) => SessionMenuState::Failed,
    }
}

fn session_menu_items(
    menu: PopupMenu,
    state: SessionMenuState,
    on_action: Option<HostActionHandler>,
) -> PopupMenu {
    let menu = menu.min_w(px(270.));
    match state {
        SessionMenuState::Loading => {
            menu.item(PopupMenuItem::label(t!("host_menu.sessions_loading")))
        }
        SessionMenuState::NeedsTrust => {
            menu.item(PopupMenuItem::label(t!("host_menu.sessions_need_trust")))
        }
        SessionMenuState::MissingTmux => {
            menu.item(PopupMenuItem::label(t!("host_menu.sessions_missing_tmux")))
        }
        SessionMenuState::Failed => {
            menu.item(PopupMenuItem::label(t!("host_menu.sessions_unavailable")))
        }
        SessionMenuState::Ready(sessions) => {
            let menu = menu
                .item(PopupMenuItem::label(t!(
                    "host_menu.existing_sessions_count",
                    count => sessions.len()
                )))
                .separator();
            if sessions.is_empty() {
                return menu.item(PopupMenuItem::label(t!("host_menu.sessions_empty")));
            }

            sessions.into_iter().fold(menu, |menu, session| {
                let active = session.attached > 0;
                let status = if active {
                    t!(
                        "host_menu.session_running",
                        duration => format_duration(session.age_secs)
                    )
                    .to_string()
                } else {
                    t!("host_menu.session_detached").to_string()
                };
                let name: SharedString = session.name.into();
                let action = HostAction::AttachPersistentSession(name.clone());
                let handler = on_action.clone();
                let disabled = handler.is_none();
                let item = PopupMenuItem::element(move |_, cx| {
                    let dot = if active {
                        palette::green()
                    } else {
                        palette::idle(cx)
                    };
                    h_flex()
                        .w_full()
                        .gap_2()
                        .items_center()
                        .child(div().flex_shrink_0().size(px(6.)).rounded_full().bg(dot))
                        .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(11.))
                                .text_color(palette::idle(cx))
                                .child(SharedString::from(status.clone())),
                        )
                })
                .disabled(disabled)
                .on_click(move |_, window, cx| {
                    if let Some(handler) = handler.as_ref() {
                        handler(&action, window, cx);
                    }
                });
                menu.item(item)
            })
        }
    }
}

/// 菜单里的紧凑运行时长。只保留对扫读有用的单位，例如 `3d 6h`、`2h 15m`。
fn format_duration(age_secs: u64) -> String {
    let days = age_secs / 86_400;
    let hours = (age_secs % 86_400) / 3_600;
    let minutes = (age_secs % 3_600) / 60;
    if days > 0 {
        if hours > 0 {
            format!("{days}d {hours}h")
        } else {
            format!("{days}d")
        }
    } else if hours > 0 {
        if minutes > 0 {
            format!("{hours}h {minutes}m")
        } else {
            format!("{hours}h")
        }
    } else {
        format!("{minutes}m")
    }
}

/// 菜单选中某一项时的回调。菜单和卡片都要持有它，所以是 [`Rc`]。
pub type HostActionHandler = Rc<dyn Fn(&HostAction, &mut Window, &mut App)>;

/// 主机卡片上的「更多」菜单，连它的 ⋮ 触发按钮一起。
#[derive(IntoElement)]
pub struct HostMenu {
    id: ElementId,
    on_action: Option<HostActionHandler>,
    transparent: bool,
    session_host: Option<Host>,
}

impl HostMenu {
    /// 主机菜单的内容，交给 [`PopupMenu`] 的调用方去填。
    ///
    /// 只有 SSH 主机会传入 `session_host`，因此持久化入口不会出现在 SFTP、串口等
    /// 不支持 tmux 的主机上。返回构建器是为了让每次打开菜单都重新读取一次会话列表。
    pub fn items_for(
        on_action: Option<HostActionHandler>,
        session_host: Option<Host>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        move |mut menu, window, cx| {
            menu = menu
                .min_w(MENU_MIN_WIDTH)
                .item(HostAction::OpenTerminal.menu_item(on_action.clone(), cx));

            if let Some(host) = session_host.clone() {
                menu = menu.item(HostAction::NewPersistentSession.menu_item(on_action.clone(), cx));
                menu = menu.submenu_with_icon(
                    Some(Icon::new(AppIcon::Layers).text_color(palette::teal())),
                    t!("host_menu.existing_sessions"),
                    window,
                    cx,
                    persistent_session_submenu(host, on_action.clone()),
                );
            }

            menu = menu.separator();
            [
                HostAction::EditConfig,
                HostAction::Duplicate,
                HostAction::Delete,
            ]
            .into_iter()
            .fold(menu, |menu, action| {
                menu.item(action.menu_item(on_action.clone(), cx))
            })
        }
    }

    /// `id` 必须每张卡片各不相同：弹层的开合状态是按元素 id 存的，
    /// 一列卡片共用一个 id 就会一起打开。
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            on_action: None,
            transparent: false,
            session_host: None,
        }
    }

    /// 触发按钮常态不画底色，仅在指针直接悬停到按钮本身时给一层柔和底色。
    /// 挂在主机行悬停浮层里时用：常态与行悬停底无缝融合，指向按钮本身时
    /// 仍有清晰的命中反馈。默认仍是 ghost，别处单挂时照旧。
    pub fn transparent(mut self) -> Self {
        self.transparent = true;
        self
    }

    /// 为 SSH 主机启用持久化会话分组；传入主机让子菜单在打开时读取服务器列表。
    pub fn persistent_host(mut self, host: Host) -> Self {
        self.session_host = Some(host);
        self
    }

    /// 用户选了菜单里的某一项。
    pub fn on_action(
        mut self,
        handler: impl Fn(&HostAction, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_action = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for HostMenu {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let on_action = self.on_action;
        let session_host = self.session_host;
        let blend = ButtonCustomVariant::new(cx)
            .color(transparent_black())
            .foreground(palette::idle(cx))
            .hover(palette::surface_strong(cx))
            .active(palette::surface_strong(cx));

        Button::new(self.id)
            .xsmall()
            .icon(IconName::EllipsisVertical)
            .tooltip(t!("menu.more"))
            .accessibility_id(t!("menu.more"))
            .when(self.transparent, |this| this.custom(blend))
            .when(!self.transparent, |this| this.ghost())
            // 菜单从按钮的右上角往左下展开：卡片贴着侧边栏右边缘，
            // 从左上角展开的话整个菜单会盖到工作区上去。
            .dropdown_menu_with_anchor(Anchor::TopRight, Self::items_for(on_action, session_host))
    }
}

#[cfg(test)]
#[path = "../../tests/ui/menus/host_menu.rs"]
mod tests;
