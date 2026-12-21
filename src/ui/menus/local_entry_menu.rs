//! 本地条目右键菜单：左栏一行的动作都从这儿走。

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

/// 本地栏对比菜单上下文。
#[derive(Clone, Debug, Default)]
pub struct LocalCompareMenuContext {
    pub has_remote_match: bool,
    pub baseline_name: Option<SharedString>,
}

/// 本地菜单里的一项要干的事。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalEntryAction {
    /// 传到当前那格远端目录（文件与目录都收）。
    Upload,
    /// 用系统默认程序打开（只对文件）。
    OpenWithDefault,
    /// 进到本地目录（只对目录）。
    OpenFolder,
    /// 多选两个本地文件直接对比。
    CompareSelected,
    /// 打开目标选择弹窗对比差异（单文件）。
    CompareDiff,
    /// 与远端当前目录同名文件一键对比。
    CompareRemoteSameName,
    /// 与已选定的对比基准一键对比。
    CompareWithBaseline,
    /// 将此本地文件设为全局对比基准。
    SelectForCompare,
    /// 复制本地绝对路径。
    CopyPath,
    /// 刷新本地这一栏（重列当前目录）。
    Refresh,
    /// 删掉这个本地条目。
    Delete,
}

impl LocalEntryAction {
    const ALL: [Self; 11] = [
        Self::Upload,
        Self::OpenWithDefault,
        Self::OpenFolder,
        Self::CompareSelected,
        Self::CompareDiff,
        Self::CompareRemoteSameName,
        Self::CompareWithBaseline,
        Self::SelectForCompare,
        Self::CopyPath,
        Self::Refresh,
        Self::Delete,
    ];

    fn is_compare(self) -> bool {
        matches!(
            self,
            Self::CompareSelected
                | Self::CompareDiff
                | Self::CompareRemoteSameName
                | Self::CompareWithBaseline
                | Self::SelectForCompare
        )
    }

    fn label(self, count: usize, compare: &LocalCompareMenuContext) -> SharedString {
        if self == Self::CompareWithBaseline {
            let name = compare.baseline_name.as_deref().unwrap_or("");
            return SharedString::from(t!("local_menu.compare_with_baseline", name => name));
        }
        let label = match self {
            Self::Upload => t!("local_menu.upload"),
            Self::OpenWithDefault => t!("local_menu.open_with_default"),
            Self::OpenFolder => t!("local_menu.open_folder"),
            Self::CompareSelected => t!("local_menu.compare_selected"),
            Self::CompareDiff => t!("local_menu.compare_diff"),
            Self::CompareRemoteSameName => t!("local_menu.compare_remote_same"),
            Self::CompareWithBaseline => unreachable!(),
            Self::SelectForCompare => t!("local_menu.select_for_compare"),
            Self::CopyPath => t!("local_menu.copy_path"),
            Self::Refresh => t!("local_menu.refresh"),
            Self::Delete => t!("local_menu.delete"),
        };
        if count > 1 && self != Self::Refresh && !self.is_compare() {
            return SharedString::from(t!("menu.label_with_count", label => label, count => count));
        }
        SharedString::from(label)
    }

    fn icon(self) -> Icon {
        match self {
            Self::Upload => Icon::new(AppIcon::Upload),
            Self::OpenWithDefault => Icon::new(IconName::ExternalLink),
            Self::OpenFolder => Icon::new(IconName::FolderOpen),
            Self::CompareSelected
            | Self::CompareDiff
            | Self::CompareWithBaseline
            | Self::SelectForCompare => Icon::new(AppIcon::FileDiff),
            Self::CompareRemoteSameName => Icon::new(AppIcon::Columns2),
            Self::CopyPath => Icon::new(IconName::Copy),
            Self::Refresh => Icon::new(AppIcon::RefreshCw),
            Self::Delete => Icon::new(AppIcon::Trash),
        }
    }

    fn tone(self, cx: &App) -> Hsla {
        match self {
            Self::Upload
            | Self::CompareSelected
            | Self::CompareDiff
            | Self::CompareRemoteSameName
            | Self::CompareWithBaseline => palette::teal(),
            Self::OpenWithDefault | Self::SelectForCompare => palette::sky(),
            Self::OpenFolder => palette::coral(),
            Self::CopyPath | Self::Refresh => palette::idle(cx),
            Self::Delete => cx.theme().danger,
        }
    }

    fn applies_to(self, entries: &[FileEntry], compare: &LocalCompareMenuContext) -> bool {
        if entries.iter().any(FileEntry::is_parent) {
            return self == Self::OpenFolder;
        }
        match entries {
            [entry] => {
                let is_file = !entry.kind.is_dir();
                match self {
                    Self::OpenWithDefault => is_file,
                    Self::OpenFolder => !is_file,
                    Self::CompareSelected => false,
                    Self::CompareDiff | Self::SelectForCompare => is_file,
                    Self::CompareRemoteSameName => is_file && compare.has_remote_match,
                    Self::CompareWithBaseline => is_file && compare.baseline_name.is_some(),
                    _ => true,
                }
            }
            [a, b] => match self {
                Self::CompareSelected => !a.kind.is_dir() && !b.kind.is_dir(),
                Self::Upload | Self::CopyPath | Self::Refresh | Self::Delete => true,
                _ => false,
            },
            _ => matches!(
                self,
                Self::Upload | Self::CopyPath | Self::Refresh | Self::Delete
            ),
        }
    }

    fn menu_item(
        self,
        entries: &[FileEntry],
        compare: &LocalCompareMenuContext,
        on_action: &LocalEntryActionHandler,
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

pub type LocalEntryActionHandler =
    Rc<dyn Fn(&[FileEntry], &LocalEntryAction, &mut Window, &mut App)>;

pub struct LocalEntryMenu;

impl LocalEntryMenu {
    pub fn build(
        menu: PopupMenu,
        entries: &[FileEntry],
        on_action: &LocalEntryActionHandler,
        compare: &LocalCompareMenuContext,
        cx: &App,
    ) -> PopupMenu {
        let visible: Vec<LocalEntryAction> = LocalEntryAction::ALL
            .into_iter()
            .filter(|action| action.applies_to(entries, compare))
            .collect();
        let mut menu = menu.min_w(MENU_MIN_WIDTH);
        let mut prev_group: Option<u8> = None;
        for action in visible {
            let group = if action == LocalEntryAction::Delete {
                3
            } else if action.is_compare() {
                1
            } else if matches!(
                action,
                LocalEntryAction::Upload
                    | LocalEntryAction::OpenWithDefault
                    | LocalEntryAction::OpenFolder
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
        on_action: LocalEntryActionHandler,
        compare: LocalCompareMenuContext,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        move |menu, _, cx| Self::build(menu, &entries, &on_action, &compare, cx)
    }
}
