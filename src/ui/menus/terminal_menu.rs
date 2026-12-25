//! 终端右键菜单：在终端网格上点右键弹出来的那一列。
//!
//! 移植自 tty7 的 `src/terminal/view.rs`（`context_menu(…)` 那一段），按这个
//! 项目有什么改了取舍：
//!
//! | tty7 的项 | 这里 |
//! | --- | --- |
//! | Copy / Paste / Select All | 照搬 |
//! | Cut | **去掉**。tty7 的 `cut_contextual` 只在它那个行内命令编辑器里有意义（`input_active()` 为假时直接返回 false），这个项目没有那一层，留着就是一个永远灰着的项 |
//! | Find in terminal | 照搬成"查找"，落到 `TerminalPanel::open_search` |
//! | Clear scrollback | 照搬，落到 [`crate::terminal::Emulator::clear`] |
//! | Fork agent session | **去掉**，这个项目没有 agent 会话 |
//! | Split right / down、Zoom pane | **去掉**（按要求） |
//! | New tab | **去掉**（按要求） |
//! | Close pane tab | 照搬成"关闭会话" |
//!
//! 另外加了一项 tty7 没有的**复制全部输出**：这个项目本来就有
//! `TerminalPanel::copy_all`（信息栏上那颗按钮），而"复制"在没选中东西时是
//! 灰的，那一段里只剩一个灰项说不过去。
//!
//! **这个菜单不放图标**，和这个目录里另外三个不一样。那三个是文件动作，
//! 图标分得出类别；这里的复制／粘贴／全选在图标集里没有对得上的字形
//! （组件库只有 `copy`、`close`、`check` 这么几个），硬凑三个不相干的
//! 反而比没有更难认。tty7 那个菜单本身也是纯文字的。
//!
//! 什么时候**不**弹，见 [`allowed`]。

use std::rc::Rc;

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::{App, Context, Pixels, SharedString, Window, px};
use rust_i18n::t;

/// 菜单的最小宽度。定死它，菜单才不会随项的长短跳动。
const MENU_MIN_WIDTH: Pixels = px(200.);

/// 右键这一下该弹菜单，还是该交给对端。
///
/// 开了鼠标模式的程序（btop、vim `set mouse=a`、lazygit、tmux）自己画右键菜单，
/// 我们再叠一层就是同一下点击喂了两个消费者。按住 Shift 抢回来 —— 这和选中、
/// 滚轮那两处的逃生门是同一个约定。
///
/// 它与 `TerminalPanel::reports_mouse` 是严格互补的：一下右键必须、且只能落进
/// 其中一边。下面那个测试遍历四种组合钉住这件事。
pub fn allowed(mouse_mode: bool, shift: bool) -> bool {
    !mouse_mode || shift
}

/// 菜单里的一项要干的事。菜单不知道终端长什么样，只报"用户想干什么"。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalAction {
    /// 复制选中的那一段。
    Copy,
    /// 把剪贴板粘进终端。
    Paste,
    /// 全选（含回卷区）。
    SelectAll,
    /// 打开终端内搜索。
    Find,
    /// 复制整个缓冲，回卷区也算进去。
    CopyAll,
    /// 清屏。
    Clear,
    /// 切换命令块模式。
    ToggleBlockMode,
    /// 切换命令执行时间左槽显示。
    ToggleCommandTimestamps,
    /// 右键命中的命令块，折叠状态决定菜单显示“展开”还是“折叠”。
    ToggleFold {
        id: u64,
        collapsed: bool,
    },
    CopyCommand(u64),
    CopyOutput(u64),
    CopyBoth(u64),
    CollapseAll,
    ExpandAll,
    /// 关掉这个会话标签页。
    Close,
}

impl TerminalAction {
    /// 命中命令行或其输出才显示单块操作。搜索和全屏程序暂停折叠，沿用普通菜单。
    fn actions(folds_enabled: bool, block: Option<(u64, bool)>) -> impl Iterator<Item = Self> {
        let current = block.filter(|_| folds_enabled).map(|(id, collapsed)| {
            [
                Self::ToggleFold { id, collapsed },
                Self::CopyCommand(id),
                Self::CopyOutput(id),
                Self::CopyBoth(id),
            ]
        });
        let all = folds_enabled.then_some([Self::CollapseAll, Self::ExpandAll]);
        [
            Self::Copy,
            Self::Paste,
            Self::SelectAll,
            Self::Find,
            Self::CopyAll,
            Self::Clear,
            Self::ToggleCommandTimestamps,
            Self::ToggleBlockMode,
        ]
        .into_iter()
        .chain(current.into_iter().flatten())
        .chain(all.into_iter().flatten())
        .chain([Self::Close])
    }

    fn label(self) -> SharedString {
        match self {
            Self::Copy => t!("terminal_menu.copy"),
            Self::Paste => t!("terminal_menu.paste"),
            Self::SelectAll => t!("terminal_menu.select_all"),
            Self::Find => t!("terminal_menu.find"),
            Self::CopyAll => t!("terminal_menu.copy_all"),
            Self::Clear => t!("terminal_menu.clear"),
            Self::ToggleBlockMode => t!("terminal_menu.toggle_block_mode"),
            Self::ToggleCommandTimestamps => t!("terminal_menu.toggle_command_timestamps"),
            Self::ToggleFold {
                collapsed: true, ..
            } => t!("command_blocks.expand"),
            Self::ToggleFold {
                collapsed: false, ..
            } => t!("command_blocks.collapse"),
            Self::CopyCommand(_) => t!("command_blocks.copy_command"),
            Self::CopyOutput(_) => t!("command_blocks.copy_output"),
            Self::CopyBoth(_) => t!("command_blocks.copy_both"),
            Self::CollapseAll => t!("command_blocks.collapse_all"),
            Self::ExpandAll => t!("command_blocks.expand_all"),
            Self::Close => t!("terminal_menu.close"),
        }
        .into()
    }

    /// 这一项现在能不能点。灰掉而不是藏掉 —— 菜单里的项跳来跳去，
    /// 用户就记不住哪一项在第几行了。
    fn enabled(self, has_selection: bool) -> bool {
        match self {
            Self::Copy => has_selection,
            _ => true,
        }
    }

    /// 各组之间用分隔线隔开，单块操作与全部命令的操作各成一组。
    fn starts_group(self) -> bool {
        matches!(
            self,
            Self::CopyAll | Self::ToggleFold { .. } | Self::CollapseAll | Self::Close
        )
    }

    fn menu_item(self, has_selection: bool, on_action: &TerminalActionHandler) -> PopupMenuItem {
        let on_action = on_action.clone();
        PopupMenuItem::new(self.label())
            .disabled(!self.enabled(has_selection))
            .on_click(move |_, window, cx| on_action(&self, window, cx))
    }
}

/// 菜单选中某一项时的回调。
pub type TerminalActionHandler = Rc<dyn Fn(&TerminalAction, &mut Window, &mut App)>;

/// 终端网格的右键菜单。
pub struct TerminalMenu;

impl TerminalMenu {
    /// 直接向已有的 [`PopupMenu`] 填充条目。
    ///
    /// `has_selection` 决定"复制"灰不灰，所以必须是**菜单弹出那一刻**读到的值，
    /// 不能是上一帧渲染时算好的 —— 用户完全可能划完词才点右键。
    pub fn build(
        menu: PopupMenu,
        has_selection: bool,
        folds_enabled: bool,
        block: Option<(u64, bool)>,
        on_action: &TerminalActionHandler,
    ) -> PopupMenu {
        TerminalAction::actions(folds_enabled, block).fold(
            menu.min_w(MENU_MIN_WIDTH),
            |menu, action| {
                let item = action.menu_item(has_selection, on_action);
                match action.starts_group() {
                    true => menu.separator().item(item),
                    false => menu.item(item),
                }
            },
        )
    }

    /// 菜单内容，交给 [`PopupMenu`] 的调用方去填。
    ///
    /// 和另外几个菜单一样返回构建器而不是菜单本身：弹层每次打开都要重建一份，
    /// 所以这个闭包会被反复调用，`has_selection` 也就每次现问一遍。
    #[allow(dead_code)]
    pub fn items(
        on_action: TerminalActionHandler,
        has_selection: impl Fn(&App) -> bool + 'static,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        move |menu, _, cx| Self::build(menu, has_selection(cx), false, None, &on_action)
    }
}

#[cfg(test)]
#[path = "../../tests/ui/menus/terminal_menu.rs"]
mod tests;
