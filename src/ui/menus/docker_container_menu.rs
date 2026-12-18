//! 容器行的操作菜单：悬停浮层的 `⋯` 按钮，以及在容器行上右键。
//!
//! 菜单分三段，中间用分隔线断开 —— 上面是生命周期控制（运行态：重启 / 停止；
//! 停机态：启动），中间是复制容器名与完整 ID，最底是删除容器（危险色）。
//! 把「停止 / 删除」这类破坏性动作收进菜单而非裸露在行内悬停条上，
//! 窄栏滑过时既干净又防误触。
//!
//! 菜单本体交给 [`gpui_kit::component::menu::PopupMenu`]：定位、键盘选择、
//! 点外面关掉都归它。这里只声明有哪些项，具体操作由 [`DockerView`] 执行 ——
//! 与 [`HostMenu`](super::HostMenu) 同一种分工。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
};
use gpui_kit::{
    Anchor, App, Context, ElementId, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Pixels, RenderOnce, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, transparent_black,
};

use crate::ui::theme::{AppIcon, palette};
use rust_i18n::t;

/// 菜单的最小宽度。宽度定死，菜单才不会随容器名长短忽宽忽窄。
const MENU_MIN_WIDTH: Pixels = px(168.);

/// 容器行菜单里的一项。菜单不知道容器叫什么，只报「用户想做什么」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockerContainerAction {
    /// 启动已停止的容器。
    Start,
    /// 重启运行中的容器。
    Restart,
    /// 停止运行中的容器（需二次确认）。
    Stop,
    /// 复制容器名。
    CopyName,
    /// 复制完整容器 ID。
    CopyId,
    /// 删除容器（需二次确认）。
    Remove,
}

impl DockerContainerAction {
    fn label(&self) -> SharedString {
        match self {
            Self::Start => t!("docker.action.start"),
            Self::Restart => t!("docker.action.restart"),
            Self::Stop => t!("docker.action.stop"),
            Self::CopyName => t!("docker.detail.copy_name"),
            Self::CopyId => t!("docker.detail.copy_id"),
            Self::Remove => t!("docker.action.remove"),
        }
        .into()
    }

    fn icon(&self) -> Icon {
        match self {
            Self::Start => Icon::new(IconName::Play),
            Self::Restart => Icon::new(AppIcon::RefreshCw),
            Self::Stop => Icon::new(AppIcon::Square),
            Self::CopyName | Self::CopyId => Icon::new(IconName::Copy),
            Self::Remove => Icon::new(AppIcon::Trash),
        }
    }

    fn tone(&self, cx: &App) -> Hsla {
        match self {
            Self::Start => palette::green(),
            Self::Remove => cx.theme().danger,
            _ => palette::idle(cx),
        }
    }

    fn destructive(&self) -> bool {
        matches!(self, Self::Remove)
    }

    fn menu_item(
        &self,
        on_action: Option<DockerContainerActionHandler>,
        cx: &App,
    ) -> PopupMenuItem {
        let action = *self;
        let label = self.label();
        let base = if self.destructive() {
            // 危险色写在标签自己身上：悬停时压得住强调前景色。
            let tone = cx.theme().danger;
            PopupMenuItem::element(move |_, _| div().text_color(tone).child(label.clone()))
        } else {
            PopupMenuItem::new(label)
        };

        base.icon(self.icon().text_color(self.tone(cx)))
            .when_some(on_action, |this, on_action| {
                this.on_click(move |_, window, cx| on_action(&action, window, cx))
            })
    }
}

/// 菜单选中某一项时的回调。菜单与视图都要持有它，所以是 [`Rc`]。
pub type DockerContainerActionHandler = Rc<dyn Fn(&DockerContainerAction, &mut Window, &mut App)>;

/// 容器行上的「更多」菜单，连它的 `⋯` 触发按钮一起。
#[derive(IntoElement)]
pub struct DockerContainerMenu {
    id: ElementId,
    running: bool,
    stopped: bool,
    on_action: Option<DockerContainerActionHandler>,
    transparent: bool,
}

impl DockerContainerMenu {
    /// 菜单内容，交给 [`PopupMenu`] 的调用方去填。`⋯` 按钮和整行右键菜单
    /// 共用这一份构建器，保证两处条目一致。
    pub fn items(
        running: bool,
        stopped: bool,
        on_action: Option<DockerContainerActionHandler>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        move |menu, _, cx| {
            let mut menu = menu.min_w(MENU_MIN_WIDTH);
            let mut has_lifecycle = false;
            if running {
                menu = menu
                    .item(DockerContainerAction::Restart.menu_item(on_action.clone(), cx))
                    .item(DockerContainerAction::Stop.menu_item(on_action.clone(), cx));
                has_lifecycle = true;
            } else if stopped {
                menu = menu.item(DockerContainerAction::Start.menu_item(on_action.clone(), cx));
                has_lifecycle = true;
            }
            if has_lifecycle {
                menu = menu.separator();
            }
            menu.item(DockerContainerAction::CopyName.menu_item(on_action.clone(), cx))
                .item(DockerContainerAction::CopyId.menu_item(on_action.clone(), cx))
                .separator()
                .item(DockerContainerAction::Remove.menu_item(on_action.clone(), cx))
        }
    }

    /// `id` 必须每个容器行各不相同：弹层开合状态按元素 id 存，共用 id 会串位。
    pub fn new(id: impl Into<ElementId>, running: bool, stopped: bool) -> Self {
        Self {
            id: id.into(),
            running,
            stopped,
            on_action: None,
            transparent: false,
        }
    }

    /// 常态透明融合在行悬停底上，指针指向按钮自身时给柔和底色。
    pub fn transparent(mut self) -> Self {
        self.transparent = true;
        self
    }

    pub fn on_action(
        mut self,
        handler: impl Fn(&DockerContainerAction, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_action = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for DockerContainerMenu {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let on_action = self.on_action;
        let blend = ButtonCustomVariant::new(cx)
            .color(transparent_black())
            .foreground(palette::idle(cx))
            .hover(palette::surface_strong(cx))
            .active(palette::surface_strong(cx));

        // 拦住鼠标按下，免得点击 `⋯` 顺带触发整行的单击打开详情。
        div()
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                Button::new(self.id)
                    .xsmall()
                    .icon(IconName::Ellipsis)
                    .tooltip(t!("docker.action.more"))
                    .accessibility_id(t!("docker.action.more"))
                    .when(self.transparent, |this| this.custom(blend))
                    .when(!self.transparent, |this| this.ghost())
                    .dropdown_menu_with_anchor(
                        Anchor::TopRight,
                        Self::items(self.running, self.stopped, on_action),
                    ),
            )
    }
}
