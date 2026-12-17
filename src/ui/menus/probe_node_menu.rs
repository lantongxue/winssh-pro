//! 全球监测节点的右键菜单（[`ProbeNodeMenu`]）。
//!
//! 侧边栏节点行、大盘卡片墙与紧凑列表三处共用同一份菜单项构建器
//! （[`ProbeNodeMenu::items_for`]），保持动作与顺序一致：
//! 上段是节点常用动作（查看详情 / 打开 SSH 终端 / 打开 SFTP），
//! 下段以分隔线断开，放置「移出全球监测」（危险色，仅移出监测不删本机主机配置）。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName,
    menu::{PopupMenu, PopupMenuItem},
};
use gpui_kit::{
    App, Context, Hsla, ParentElement as _, Pixels, SharedString, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use rust_i18n::t;

use crate::ui::theme::{AppIcon, palette};

const MENU_MIN_WIDTH: Pixels = px(176.);

/// 全球监测节点右键菜单里的一项动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeNodeAction {
    /// 打开右侧节点详情抽屉。
    ViewDetail,
    /// 打开该主机的 SSH 终端。
    OpenSsh,
    /// 打开该主机的 SFTP 文件视图。
    OpenSftp,
    /// 将该主机移出全球监测（不删除本机主机库里的主机配置）。
    Remove,
}

impl ProbeNodeAction {
    pub fn label(self) -> SharedString {
        match self {
            Self::ViewDetail => t!("probe.btn_view_detail"),
            Self::OpenSsh => t!("probe.btn_open_ssh"),
            Self::OpenSftp => t!("probe.btn_open_sftp"),
            Self::Remove => t!("probe.btn_remove_host"),
        }
        .into()
    }

    fn icon(self) -> Icon {
        match self {
            Self::ViewDetail => Icon::new(IconName::Info),
            Self::OpenSsh => Icon::new(AppIcon::Terminal),
            Self::OpenSftp => Icon::new(IconName::Folder),
            Self::Remove => Icon::new(AppIcon::Trash),
        }
    }

    fn tone(self, cx: &App) -> Hsla {
        match self {
            Self::ViewDetail => palette::idle(cx),
            Self::OpenSsh => palette::teal(),
            Self::OpenSftp => palette::sky(),
            Self::Remove => cx.theme().danger,
        }
    }

    fn destructive(self) -> bool {
        matches!(self, Self::Remove)
    }

    fn menu_item(self, on_action: Option<ProbeNodeActionHandler>, cx: &App) -> PopupMenuItem {
        let label = self.label();
        let base = if self.destructive() {
            // 危险色写在标签自己身上：菜单项悬停时压得住强调前景色。
            let tone = cx.theme().danger;
            PopupMenuItem::element(move |_, _| div().text_color(tone).child(label.clone()))
        } else {
            PopupMenuItem::new(label)
        };

        base.icon(self.icon().text_color(self.tone(cx)))
            .when_some(on_action, |this, on_action| {
                this.on_click(move |_, window, cx| on_action(self, window, cx))
            })
    }
}

/// 节点菜单选中某一项时的回调。
pub type ProbeNodeActionHandler = Rc<dyn Fn(ProbeNodeAction, &mut Window, &mut App)>;

/// 全球监测节点的右键菜单构建器集合。
pub struct ProbeNodeMenu;

impl ProbeNodeMenu {
    /// 供 `.context_menu(...)` 挂载的菜单项构建器。
    pub fn items_for(
        on_action: Option<ProbeNodeActionHandler>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        move |menu, _, cx| {
            menu.min_w(MENU_MIN_WIDTH)
                .item(ProbeNodeAction::ViewDetail.menu_item(on_action.clone(), cx))
                .item(ProbeNodeAction::OpenSsh.menu_item(on_action.clone(), cx))
                .item(ProbeNodeAction::OpenSftp.menu_item(on_action.clone(), cx))
                .separator()
                .item(ProbeNodeAction::Remove.menu_item(on_action.clone(), cx))
        }
    }
}

#[cfg(test)]
#[path = "../../tests/ui/menus/probe_node_menu.rs"]
mod tests;
