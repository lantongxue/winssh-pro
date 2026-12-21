//! 远端条目右键菜单：一行的所有动作都从这儿走。
//!
//! 项的顺序：先是"看一眼 / 进这个条目"（编辑 / 下载 / 进目录），接着是文件差异对比
//! 组（对比差异… / 与本地同名文件对比 / 与已选基准对比 / 设为对比基准 / 多选两文件直达），
//! 再是要发到别处的动作（复制到其他会话、复制到其他目录、移动到其他目录、`cd here`、
//! 复制路径），然后是改名、权限，删除永远在最后并且单独一段 —— 分组是防手滑。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName,
    menu::{PopupMenu, PopupMenuItem},
};
use gpui_kit::{
    App, Context, Hsla, ParentElement as _, Pixels, SharedString, Styled as _, Window, div, px,
};

use crate::{
    sftp::FileEntry,
    ui::theme::{AppIcon, palette},
};
use rust_i18n::t;

/// 菜单的最小宽度。定死它，菜单才不会随条目名长短跳动。
const MENU_MIN_WIDTH: Pixels = px(208.);

/// 对比菜单项所需的上下文：本地栏有无同名文件，以及当前是否已选定跨会话对比基准。
#[derive(Clone, Debug, Default)]
pub struct SftpCompareMenuContext {
    pub has_local_match: bool,
    pub baseline_name: Option<SharedString>,
}

/// 菜单里的一项要干的事。菜单不知道远端长什么样，只报"用户想干什么"。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SftpEntryAction {
    /// 打开文本编辑器（只对文件）。
    Edit,
    /// 下载到本地（只对文件）。
    Download,
    /// 进到这个目录（只对目录）。
    OpenFolder,
    /// 对比选中的两个远端文件（仅多选恰好 2 个普通文件时显示，0 弹窗直达）。
    CompareSelected,
    /// 打开目标选择弹窗对比差异（单文件）。
    CompareDiff,
    /// 与本地栏当前目录同名文件一键对比（单文件且本地存在同名文件）。
    CompareLocalSameName,
    /// 与已选定的对比基准一键对比（单文件且存在全局基准）。
    CompareWithBaseline,
    /// 将当前文件设为全局对比基准（单文件）。
    SelectForCompare,
    /// 复制到另一条已连接的会话（SFTP → SFTP，两台服务器之间搬）。
    CopyToSession,
    /// 复制到当前服务器上的另一个目录（SFTP → SFTP，同一台机器内部搬）。
    CopyToDirectory,
    /// 移动到当前服务器上的另一个目录（源条目挪走，原处不留副本）。
    MoveToDirectory,
    /// 把用户那条终端的当前目录换到这个条目上。
    CdHere,
    /// 复制完整路径。
    CopyPath,
    /// 改名。
    Rename,
    /// 改权限。
    Chmod,
    /// 删掉。
    Delete,
}

impl SftpEntryAction {
    /// 菜单里的项，从上到下的顺序。
    const ALL: [Self; 16] = [
        Self::Edit,
        Self::Download,
        Self::OpenFolder,
        Self::CompareSelected,
        Self::CompareDiff,
        Self::CompareLocalSameName,
        Self::CompareWithBaseline,
        Self::SelectForCompare,
        Self::CopyToSession,
        Self::CopyToDirectory,
        Self::MoveToDirectory,
        Self::CdHere,
        Self::CopyPath,
        Self::Rename,
        Self::Chmod,
        Self::Delete,
    ];

    fn is_compare(self) -> bool {
        matches!(
            self,
            Self::CompareSelected
                | Self::CompareDiff
                | Self::CompareLocalSameName
                | Self::CompareWithBaseline
                | Self::SelectForCompare
        )
    }

    /// 菜单里那一行字。多选时把数目写进去（对比两文件本身已说明数量，不额外挂 `(2)`）。
    fn label(self, count: usize, compare: &SftpCompareMenuContext) -> SharedString {
        if self == Self::CompareWithBaseline {
            let name = compare.baseline_name.as_deref().unwrap_or("");
            return SharedString::from(t!("sftp_menu.compare_with_baseline", name => name));
        }
        let label = match self {
            Self::Edit => t!("sftp_menu.edit"),
            Self::Download => t!("sftp_menu.download"),
            Self::OpenFolder => t!("sftp_menu.open_folder"),
            Self::CompareSelected => t!("sftp_menu.compare_selected"),
            Self::CompareDiff => t!("sftp_menu.compare_diff"),
            Self::CompareLocalSameName => t!("sftp_menu.compare_local_same"),
            Self::CompareWithBaseline => unreachable!(),
            Self::SelectForCompare => t!("sftp_menu.select_for_compare"),
            Self::CopyToSession => t!("sftp_menu.copy_to_session"),
            Self::CopyToDirectory => t!("sftp_menu.copy_to_directory"),
            Self::MoveToDirectory => t!("sftp_menu.move_to_directory"),
            Self::CdHere => t!("sftp_menu.cd_here"),
            Self::CopyPath => t!("sftp_menu.copy_path"),
            Self::Rename => t!("sftp_menu.rename"),
            Self::Chmod => t!("sftp_menu.chmod"),
            Self::Delete => t!("sftp_menu.delete"),
        };
        if count > 1 && !self.is_compare() {
            return SharedString::from(t!("menu.label_with_count", label => label, count => count));
        }
        SharedString::from(label)
    }

    fn icon(self) -> Icon {
        match self {
            Self::Edit => Icon::new(AppIcon::Pencil),
            Self::Download => Icon::new(AppIcon::Download),
            Self::OpenFolder => Icon::new(IconName::Folder),
            Self::CompareSelected
            | Self::CompareDiff
            | Self::CompareWithBaseline
            | Self::SelectForCompare => Icon::new(AppIcon::FileDiff),
            Self::CompareLocalSameName => Icon::new(AppIcon::Columns2),
            Self::CopyToSession => Icon::new(AppIcon::FolderSync),
            Self::CopyToDirectory => Icon::new(IconName::Copy),
            Self::MoveToDirectory => Icon::new(IconName::ArrowRight),
            Self::CdHere => Icon::new(AppIcon::Terminal),
            Self::CopyPath => Icon::new(IconName::Copy),
            Self::Rename => Icon::new(AppIcon::Columns2),
            Self::Chmod => Icon::new(AppIcon::KeyRound),
            Self::Delete => Icon::new(AppIcon::Trash),
        }
    }

    fn tone(self, cx: &App) -> Hsla {
        match self {
            Self::Edit | Self::SelectForCompare | Self::Chmod => palette::sky(),
            Self::Download
            | Self::CompareSelected
            | Self::CompareDiff
            | Self::CompareLocalSameName
            | Self::CompareWithBaseline
            | Self::CopyToSession
            | Self::CopyToDirectory
            | Self::CdHere => palette::teal(),
            Self::MoveToDirectory => palette::amber(),
            Self::OpenFolder => palette::coral(),
            Self::CopyPath => palette::idle(cx),
            Self::Rename => palette::magenta(),
            Self::Delete => cx.theme().danger,
        }
    }

    fn applies_to(
        self,
        entries: &[FileEntry],
        copy_to_session: bool,
        copy_to_directory: bool,
        compare: &SftpCompareMenuContext,
    ) -> bool {
        if entries.iter().any(FileEntry::is_parent) {
            return self == Self::OpenFolder;
        }
        match entries {
            [entry] => {
                let is_file = !entry.kind.is_dir();
                match self {
                    Self::Edit => is_file,
                    Self::OpenFolder => !is_file,
                    Self::CompareSelected => false,
                    Self::CompareDiff | Self::SelectForCompare => is_file,
                    Self::CompareLocalSameName => is_file && compare.has_local_match,
                    Self::CompareWithBaseline => is_file && compare.baseline_name.is_some(),
                    Self::CopyToSession => copy_to_session,
                    Self::CopyToDirectory | Self::MoveToDirectory => copy_to_directory,
                    _ => true,
                }
            }
            [a, b] => match self {
                Self::CompareSelected => !a.kind.is_dir() && !b.kind.is_dir(),
                Self::Download | Self::CopyPath | Self::Delete => true,
                Self::CopyToSession => copy_to_session,
                Self::CopyToDirectory | Self::MoveToDirectory => copy_to_directory,
                _ => false,
            },
            _ => match self {
                Self::Download | Self::CopyPath | Self::Delete => true,
                Self::CopyToSession => copy_to_session,
                Self::CopyToDirectory | Self::MoveToDirectory => copy_to_directory,
                _ => false,
            },
        }
    }

    fn menu_item(
        self,
        entries: &[FileEntry],
        compare: &SftpCompareMenuContext,
        on_action: &SftpEntryActionHandler,
        cx: &App,
    ) -> PopupMenuItem {
        let label = self.label(entries.len(), compare);
        let base = if self == Self::Delete {
            let tone = cx.theme().danger;
            PopupMenuItem::element(move |_, _| div().text_color(tone).child(label.clone()))
        } else {
            PopupMenuItem::new(label)
        };

        let on_action = on_action.clone();
        let targets = entries.to_vec();
        base.icon(self.icon().text_color(self.tone(cx)))
            .on_click(move |_, window, cx| on_action(&targets, &self, window, cx))
    }
}

/// 菜单选中某一项时的回调。带上被右键的那些条目 —— 菜单只知道自己对着谁。
pub type SftpEntryActionHandler = Rc<dyn Fn(&[FileEntry], &SftpEntryAction, &mut Window, &mut App)>;

/// 远端一行的右键菜单。
pub struct SftpEntryMenu;

impl SftpEntryMenu {
    pub fn build(
        menu: PopupMenu,
        entries: &[FileEntry],
        on_action: &SftpEntryActionHandler,
        copy_to_session: bool,
        copy_to_directory: bool,
        compare: &SftpCompareMenuContext,
        cx: &App,
    ) -> PopupMenu {
        let visible: Vec<SftpEntryAction> = SftpEntryAction::ALL
            .into_iter()
            .filter(|action| action.applies_to(entries, copy_to_session, copy_to_directory, compare))
            .collect();
        let mut menu = menu.min_w(MENU_MIN_WIDTH);
        let mut prev_group: Option<u8> = None;
        for action in visible {
            let group = if action == SftpEntryAction::Delete {
                3
            } else if action.is_compare() {
                1
            } else if matches!(
                action,
                SftpEntryAction::Edit | SftpEntryAction::Download | SftpEntryAction::OpenFolder
            ) {
                0
            } else {
                2
            };
            if prev_group.is_some_and(|prev| prev != group) {
                menu = menu.separator();
            }
            menu = menu.item(action.menu_item(entries, compare, on_action, cx));
            prev_group = Some(group);
        }
        menu
    }

    #[allow(dead_code)]
    pub fn items(
        entries: Vec<FileEntry>,
        on_action: SftpEntryActionHandler,
        copy_to_session: bool,
        copy_to_directory: bool,
        compare: SftpCompareMenuContext,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        move |menu, _, cx| {
            Self::build(
                menu,
                &entries,
                &on_action,
                copy_to_session,
                copy_to_directory,
                &compare,
                cx,
            )
        }
    }
}

#[cfg(test)]
#[path = "../../tests/ui/menus/sftp_entry_menu.rs"]
mod tests;
