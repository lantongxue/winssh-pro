//! 远端文本文件编辑器标签页：双击一个远端文件之后，在 Dock 中心区开出的一个标签页
//! （和终端标签页并排、可切换、可关闭）。
//!
//! 前身是一个居中的模态对话框（`SftpEditorDialog`）：一次只能编一份、盖住整个界面，
//! 而且没开语法高亮 feature。改成标签页之后可以同时开好几份、来回切，配合
//! `gpui-kit` 的代码 `Editor`（tree-sitter 语法高亮，见 `Cargo.toml` 的 feature）
//! 对常见文件涂色。
//!
//! 读写口径和以前一样，不是副本：
//!
//! - **读**走 [`crate::service::FileService::read_bytes`]（一次 `GET`，超过 5 MiB 就说清原因，不开
//!   一个空框让人以为文件是空的），再按工具栏上选的编码解（见
//!   [`crate::ui::menus::TextEncoding`]）。解不动就停在失败态、不建编辑器，并在
//!   工具栏上留着编码键让人换一档。读到的原始字节会留一份，换编码不用再跑一趟远端。
//!   工具栏的重载键会再跑一趟远端、整篇顶掉正文（远端被别人改过时用）；有未保存的
//!   改动先问一句再丢。
//! - **写**走 [`crate::service::FileService::write_bytes`]（整篇覆盖），按同一档编码编回字节；
//!   有编不下的字符就让保存失败，不写替换字符。**保存失败不关标签页**：内容还在
//!   编辑器里，改完再存一次。保存成功也不关 —— 标签页是常驻的，存完接着编是常态。
//! - **保存是整篇覆盖**。远端 SFTP 没有"局部改"，所以同一份文件开两个标签页各自保存会
//!   互相覆盖（后存者赢）；这一点和以前"取消即丢弃"的对话框同级，先不做去重。
//!
//! **编辑标签页也绑着一台机器。** 从某台主机的 SFTP 栏里打开的文件，切到这个
//! 标签页时智能助手的"当前会话"仍停在那一台 —— 它带着打开文件那一刻的
//! [`SessionTarget`]（见 [`SftpEditorPanel::session_target`]）。FTP / S3 / WebDAV
//! 那几档没有 SSH 连接可借，这一格是 `None`，助手在那种页面上按"没有服务器
//! 标识"处理。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
    diff::{
        Diff, DiffChangeIndicator, DiffFile, DiffHoverHighlight, DiffInlineUnit, DiffLinePosition,
        DiffMode, DiffSide, DiffSplitRow, DiffState,
    },
    dock::{
        BasePanel, DockArea, DockPlacement, InsertTarget, PaneRef, Panel, PanelEvent, PanelId,
        TabGroup, panel_handle,
    },
    h_flex,
    input::{Editor, EditorState, Input, InputEvent, InputState, Position, RopeExt as _},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, CursorStyle, Entity, EventEmitter, FocusHandle,
    Focusable, Half as _, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
    div, prelude::FluentBuilder as _, px, relative,
};

use crate::assistant::SessionTarget;
use crate::service::{
    ApplyDirection, DiffChangeGroup, DiffChangeKind, DiffOptions, apply_change, compute_text_diff,
};
use crate::ui::menus::{EditorEncodingMenu, TextEncoding};
use crate::ui::panels::file_diff::{SPLIT_SEAM_WIDTH, seam_action_button};
use crate::ui::theme::{AppIcon, palette};
use rust_i18n::t;

gpui_kit::actions!(
    sftp_editor,
    [
        /// 在编辑标签页里按 `cmd-s` / `ctrl-s`：保存这份远端文件。
        SaveFile,
        /// 按 `cmd-g` / `ctrl-g`：打开行跳转框。
        GoToLine,
        /// 行跳转框开着时按 Esc：收起它，回到编辑器。
        CloseGoToLine,
    ]
);

/// 保存成功之后要干的事（SFTP 面板拿它重列目录，把新大小与时间画出来）。
pub type SavedHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// 工具栏的高度。和终端会话上下两条 chrome 一样高（[`crate::ui::bars::SessionInfoBar`]
/// 那条也是 26px）—— 文件编辑标签页的这条状态栏和终端标签页的信息栏是同一套 chrome，
/// 一高一矮会让两种标签页来回切换时上沿对不齐。
const TOOLBAR_HEIGHT: gpui_kit::Pixels = px(26.);

/// 工具栏里图标的尺寸。和 [`crate::ui::bars::SessionInfoBar`] 一致：26 高的条比列表窄，
/// 图标要收一档才压得住。
const ICON_SIZE: gpui_kit::Pixels = px(12.);

/// 服务器标识那一格的测试探针名（`debug_bounds` 只认 `debug_selector`）。
const SERVER_PROBE: &str = "sftp-editor-server";

/// 路径那一格的测试探针名。路径要能点着复制，测试靠它找到落点。
const PATH_PROBE: &str = "sftp-editor-path";

/// 重载按钮的测试探针名。改工具栏时最容易把这一格弄丢，测试靠它钉住。
const RELOAD_PROBE: &str = "sftp-editor-reload";

/// 正文这一侧的读取状态。
enum Read {
    /// 正在从对端读。
    Pending,
    /// 读到了，编辑器已经建好、内容在里面。
    Ready,
    /// 读不出来：对端 / 本地文件系统给的原因，或者按当前编码解不动。
    Failed(SharedString),
}

/// 重载按钮此刻能不能点。正在读、正在存（内容是在点下保存那一刻取走的，
/// 这时重读会把正要写回的正文顶掉）都不行；读失败（`Failed`）反而要能点 ——
/// 那正是重试的入口。
fn can_reload(read: &Read, saving: bool) -> bool {
    !matches!(read, Read::Pending) && !saving
}

/// 工具栏左端的服务器标识：这份文件所属主机的显示名与地址。
///
/// 地址取 [`crate::host::Host::address`] 那一份（SSH 系是 `user@host[:port]`，
/// S3 / WebDAV 是端点 URL）。和 [`SessionTarget`] 各管各的：那一条是智能助手
/// 要的 SSH 通道，FTP / S3 / WebDAV 没有它 —— 标识只是"这份文件在哪台机器上"，
/// 四种文件协议都画。
#[derive(Clone)]
pub struct ServerIdentity {
    pub name: SharedString,
    pub address: SharedString,
}

/// 编辑器里要定位的目标位置（1 起数，行号必有、列号可选）。
///
/// 终端路径点击（如 `/etc/nginx/nginx.conf:128`）与行跳转框共用这套口径。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileLocation {
    pub line: usize,
    pub column: Option<usize>,
}

/// 远端或本地文本编辑标签页。
pub struct SftpEditorPanel {
    /// 文件读写通道（SFTP / FTP / S3 / WebDAV / WSL 或本机文件系统）。`None` 只在测试
    /// 空壳（`new_detached`）里出现 —— 那种面板不读也不写，只用来验助手认不认得出主机。
    service: Option<crate::service::EditorFileService>,
    path: SharedString,
    name: SharedString,
    /// 文件归属标识（SSH/SFTP 等主机 id、WSL 发行版键或 `"local"`），连同 `path`
    /// 决定"这份文件是不是已经在中心区开着了"，避免同一份文件开出重复标签页。
    owner_key: Option<SharedString>,
    /// 打开或切回来时待定位的目标行/列（1 起数）；文件读好并建出编辑器后消费一次。
    pending_location: Option<FileLocation>,
    /// 目标位置要等编辑器首次排版完成后才能滚动到可见区域。
    pending_reveal: Option<(FileLocation, bool)>,
    /// 工具栏左端画的那台服务器（名字 + 地址）。`None` 只在测试空壳
    /// （`new_detached`）里出现 —— 真实打开路径上一定有一台主机。
    server: Option<ServerIdentity>,
    /// 从文件名解析出的语法名（如 `"rust"`、`"bash"`），喂给编辑器高亮，也在工具栏画一个
    /// 语言标签。`None` 表示按纯文本处理（未知扩展名、无扩展名）。
    language: Option<SharedString>,
    /// 读成功之后才建：这样初始内容走 `default_value` 塞进去，不触发一次"已修改"。
    editor: Option<Entity<EditorState>>,
    /// 行跳转框（Ctrl+G / Cmd+G）。第一次打开时建，之后一直留着复用 ——
    /// 收起只翻 [`Self::goto_open`]：在框子自己的回车事件里把它丢掉，等于在
    /// 派事件的当口拆掉事件源。
    goto: Option<Entity<InputState>>,
    /// 跳转框此刻是不是露在正文上面。
    goto_open: bool,
    /// 盯着跳转框的回车。订阅要留住，掉了回车就不跳了。
    _goto: Option<Subscription>,
    /// 最近一次从远端读到（或刚写回）的原始字节。换编码时拿它重解，不用再跑
    /// 一趟远端；解不出来时也留着 —— 换一档再解正是它存在的理由。
    bytes: Option<Vec<u8>>,
    /// 按哪一档解字节、编回字节。默认 UTF-8；文件带 BOM 时切到 UTF-8 BOM。
    /// 解不动可以换档重解，写回去用的也是这一档。
    encoding: TextEncoding,
    read: Read,
    saving: bool,
    /// 编辑器里的内容相对上一次保存有没有动过。标题栏那颗点靠它。
    dirty: bool,
    /// 上一次保存为什么没成。内容留在编辑器里，这行字挂在工具栏上，改了还能再存一次。
    save_error: Option<SharedString>,
    /// 这份文件是从哪台 SSH 主机上打开的。从某台主机的 SFTP 栏里开的编辑页，
    /// 照样是一块"绑着那台机器"的标签页 —— 切到它时智能助手的对话与会话都不该
    /// 跟丢（见 [`crate::ui::panels::AssistantPanel`]）。
    session: Option<SessionTarget>,
    on_saved: SavedHandler,
    /// 所在标签组。关闭按钮要通过它把自己摘掉 —— 面板不知道自己在布局树哪儿，只有标签组知道。
    group: Option<WeakEntity<TabGroup>>,
    /// 打开这份文件的那个标签页（终端、独立 SFTP / FTP / S3 / WebDAV 之一）。
    ///
    /// 编辑页就插在它后面（见 [`open_after_host`]），关编辑页之前先把它翻到前面：
    /// Dock 摘掉当前标签页时激活的是右边那一页，不先翻的话关完看到的是下一台
    /// 服务器，而不是打开文件的那一台。
    host_tab: Option<PanelId>,
    /// 面板自己的焦点句柄。**只是加载期间的兜底** —— 读好之后 [`Focusable`] 交出去的是
    /// 编辑器的句柄。
    focus_handle: FocusHandle,
    /// 盯着编辑器的改动。订阅要留住，掉了就不再收 [`InputEvent::Change`]。
    _change: Option<Subscription>,
    /// 是否正处于「未保存改动对比」审阅视图（远端加载快照 vs 当前草稿）。
    diff_open: bool,
    /// 审阅视图复用的只读 `DiffState`（首次切换时懒建）。
    diff_state: Option<Entity<DiffState>>,
    /// 当前草稿相对加载快照的变更块列表（供中缝单向还原）。
    diff_changes: Vec<DiffChangeGroup>,
    /// `(additions, deletions)`，用于工具栏提示。
    diff_stats: (usize, usize),
}

/// 把建好的编辑页挂进中心区，**紧跟在打开它的那个标签页后面**。
///
/// 宿主可能是终端标签页（底部 SFTP 栏），也可能是独立 SFTP / FTP / S3 / WebDAV
/// 标签页；`host` 是它自己的 [`PanelId`]。Dock 的 `add_panel_view` 只会把新面板
/// 追加到中心区第一个标签组的末尾 —— 从第二条会话里打开文件时，编辑页会跑到所有
/// 服务器标签页后面，关掉它落回的就是另一台服务器。所以挂进去之后再把它挪到
/// `host` 后面（宿主在别的标签组里，比如中心区分过屏，就整个搬过去）。
///
/// 顺带把宿主记进 [`SftpEditorPanel::host_tab`]，关闭时好在同一个组里找它。
///
/// Dock 的重排会回读当前宿主面板。调用方经常来自宿主实体的事件订阅，如果在
/// 订阅回调里立刻改 Dock，就会在宿主仍被 `Entity::update` 借用时再次读取它，触发
/// GPUI 的实体重复借用 panic。所以整个挂载动作都排到当前 effect cycle 结束后执行。
pub(super) fn open_after_host(
    dock_area: &WeakEntity<DockArea>,
    host: PanelId,
    editor: Entity<SftpEditorPanel>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(area) = dock_area.upgrade() else {
        return;
    };
    let editor_id = PanelId::from(editor.entity_id());
    window.defer(cx, move |window, cx| {
        editor.update(cx, |editor, _| editor.host_tab = Some(host));
        area.update(cx, |area, cx| {
            area.add_panel_view(
                panel_handle(editor),
                DockPlacement::Center,
                None,
                window,
                cx,
            );

            // 挂进去之后再找宿主的落点：新面板落在第一个标签组的末尾，宿主的那个组
            // 与它在组内的下标都不受影响。
            let target = area.layout(DockPlacement::Center).and_then(|tree| {
                let node = tree.find_panel_node(host)?;
                let PaneRef::Tabs { panels, .. } = tree.find_node(node)?.kind() else {
                    return None;
                };
                let ix = panels.iter().position(|held| *held == host)?;
                Some(InsertTarget::Tabs {
                    node,
                    ix: Some(ix + 1),
                    activate: true,
                })
            });
            // 宿主已经不在中心区（被关掉了之类）就按 Dock 自己的落点来，不再挪。
            if let Some(target) = target {
                area.move_panel(editor_id, target, window, cx);
            }
        });
    });
}

/// 在中心区查找已经打开的同一份文件（同一 `owner_key` + 同一 `path`）。
///
/// 终端里连续点击同一份文件的不同报错行号（如 `/etc/nginx/nginx.conf:128` 后再点 `:205`）
/// 时复用已有标签页并跳转过去，避免开出两份相同文件互相覆盖保存。
pub(super) fn find_open_editor(
    dock_area: &WeakEntity<DockArea>,
    owner_key: &str,
    path: &str,
    cx: &App,
) -> Option<Entity<SftpEditorPanel>> {
    let area = dock_area.upgrade()?;
    let area = area.read(cx);
    let tree = area.layout(DockPlacement::Center)?;
    for panel_id in tree.panels() {
        let Some(panel) = area.panel(panel_id) else {
            continue;
        };
        if let Ok(editor) = panel.view().downcast::<SftpEditorPanel>()
            && editor.read(cx).matches_file(owner_key, path)
        {
            return Some(editor);
        }
    }
    None
}

/// 把已打开的编辑页切到前台，并在指定了位置时跳到对应行/列。
pub(super) fn focus_existing_editor(
    editor: &Entity<SftpEditorPanel>,
    location: Option<FileLocation>,
    window: &mut Window,
    cx: &mut App,
) {
    let panel_id = PanelId::from(editor.entity_id());
    let group = editor.read(cx).group.clone();
    if let Some(group) = group.and_then(|g| g.upgrade()) {
        group.update(cx, |group, cx| {
            if let Some(ix) = group
                .panels()
                .iter()
                .position(|held| held.panel_id(cx) == panel_id)
            {
                group.select_tab(ix, window, cx);
            }
        });
    }
    editor.update(cx, |editor, cx| match location {
        Some(loc) => editor.jump_to(loc, window, cx),
        None => {
            let handle = editor.focus_handle(cx);
            window.focus(&handle, cx);
        }
    });
}

impl SftpEditorPanel {
    /// 建一个编辑标签页并立刻开始读那份文件。
    ///
    /// 由 [`crate::ui::panels::SftpPanel`] 或 [`crate::ui::panels::TerminalPanel`]
    /// 在 `cx.new(..)` 里调，建好之后作为一个 Dock 面板挂进中心区。
    pub fn new(
        service: impl Into<crate::service::EditorFileService>,
        path: impl Into<SharedString>,
        name: impl Into<SharedString>,
        server: Option<ServerIdentity>,
        session: Option<SessionTarget>,
        on_saved: SavedHandler,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (path, name) = (path.into(), name.into());
        let language = language_for(&name);

        let mut this = Self {
            service: Some(service.into()),
            path,
            name,
            owner_key: None,
            pending_location: None,
            pending_reveal: None,
            server,
            language,
            editor: None,
            goto: None,
            goto_open: false,
            _goto: None,
            bytes: None,
            encoding: TextEncoding::Utf8,
            read: Read::Pending,
            saving: false,
            dirty: false,
            save_error: None,
            session,
            on_saved,
            group: None,
            host_tab: None,
            focus_handle: cx.focus_handle(),
            _change: None,
            diff_open: false,
            diff_state: None,
            diff_changes: Vec::new(),
            diff_stats: (0, 0),
        };
        // 立刻去读。读不出来要在标签页里说清楚原因，只弹一条通知的话用户会以为文件是空的。
        this.start_read(window, cx);
        this
    }

    /// 绑定文件归属键，供中心区查找/复用同一份文件的已有标签页。
    pub fn set_owner_key(&mut self, key: impl Into<SharedString>) {
        self.owner_key = Some(key.into());
    }

    /// 记下首次读完文件后要自动跳转到的行/列位置（1 起数）。
    pub fn set_initial_location(&mut self, location: Option<FileLocation>) {
        self.pending_location = location;
    }

    /// 这扇编辑页打开的是不是指定主机/机器上的同一路径。
    pub fn matches_file(&self, owner_key: &str, path: &str) -> bool {
        self.owner_key.as_deref() == Some(owner_key) && self.path.as_ref() == path
    }

    /// 把光标与视口定位到指定行/列（1 起数，越界自动夹到有效范围）。
    ///
    /// 文件已读好时立刻跳并接过焦点；还在加载中就记进 [`Self::pending_location`] 等
    /// 读完自动跳；上次读失败则记下目标位置并重试读取。
    pub fn jump_to(&mut self, location: FileLocation, window: &mut Window, cx: &mut Context<Self>) {
        match &self.read {
            Read::Ready => {
                if let Some(editor) = self.editor.clone() {
                    if editor.read(cx).visible_row_range().is_some() {
                        reveal_location(&editor, location, true, window, cx);
                    } else {
                        place_caret_without_scroll(&editor, location, cx);
                        self.pending_reveal = Some((location, true));
                        cx.notify();
                    }
                }
            }
            Read::Pending => {
                self.pending_location = Some(location);
            }
            Read::Failed(_) => {
                self.pending_location = Some(location);
                self.start_read(window, cx);
            }
        }
    }

    /// 只在测试里用：不读也不写的一具空壳，只带着"这份文件属于哪台机器"。
    ///
    /// 智能助手要验"切到文件编辑标签页时还认不认得出那台主机"，而真的编辑器
    /// 要一条能用的文件服务 —— 那件事不该由这条判断负责。
    #[cfg(test)]
    pub(crate) fn new_detached(session: Option<SessionTarget>, cx: &mut Context<Self>) -> Self {
        Self {
            service: None,
            path: "/tmp/detached.conf".into(),
            name: "detached.conf".into(),
            owner_key: None,
            pending_location: None,
            pending_reveal: None,
            server: None,
            language: None,
            editor: None,
            goto: None,
            goto_open: false,
            _goto: None,
            bytes: None,
            encoding: TextEncoding::Utf8,
            read: Read::Failed(SharedString::from("测试空壳不读文件")),
            saving: false,
            dirty: false,
            save_error: None,
            session,
            on_saved: Rc::new(|_, _| {}),
            group: None,
            host_tab: None,
            focus_handle: cx.focus_handle(),
            _change: None,
            diff_open: false,
            diff_state: None,
            diff_changes: Vec::new(),
            diff_stats: (0, 0),
        }
    }

    /// 这个标签页绑着的那台机器。智能助手在它作为活动标签页时认这一条；
    /// `None` 是"这一页没有服务器标识"。
    pub fn session_target(&self) -> Option<SessionTarget> {
        self.session.clone()
    }

    #[cfg(test)]
    pub(crate) fn cursor_position_for_test(&self) -> Option<()> {
        self.editor.as_ref().map(|_| ())
    }

    #[cfg(test)]
    pub(crate) fn cursor_position_for_test_with(&self, cx: &App) -> Option<Position> {
        self.editor
            .as_ref()
            .map(|editor| editor.read(cx).cursor_position())
    }

    #[cfg(test)]
    pub(crate) fn visible_row_range_for_test(&self, cx: &App) -> Option<std::ops::Range<usize>> {
        self.editor
            .as_ref()
            .and_then(|editor| editor.read(cx).visible_row_range())
    }

    /// 从远端把这份文件的原始字节读回来。首次打开与"换编码时手上还没有字节"
    /// 都走这里；读到的字节留给 [`Self::decode_cached`]。
    fn start_read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 空壳（`new_detached`）没有服务，本来就不读。
        let Some(service) = self.service.clone() else {
            return;
        };
        let path = self.path.clone();
        self.read = Read::Pending;
        self.save_error = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let outcome = service.read_bytes(&path).await;
            _ = this.update_in(cx, |this, window, cx| match outcome {
                Ok(bytes) => {
                    // 带 BOM 的 UTF-8 显示成、也存回 UTF-8 BOM。只替默认的 UTF-8
                    // 做这个判断：别的档是用户手选的，不替他改。
                    if TextEncoding::has_utf8_bom(&bytes) && this.encoding == TextEncoding::Utf8 {
                        this.encoding = TextEncoding::Utf8Bom;
                    }
                    this.bytes = Some(bytes);
                    this.decode_cached(window, cx);
                }
                Err(error) => {
                    this.bytes = None;
                    this.read = Read::Failed(SharedString::from(format!("{error:#}")));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// 用手上那份原始字节按当前编码重解一遍。首次读到与换编码都走这里；
    /// 解不动就收掉编辑器、停在失败态 —— 不能把上一档的正文留在屏幕上冒充成功。
    fn decode_cached(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bytes) = self.bytes.take() else {
            return;
        };
        let decoded = self.encoding.decode(&bytes);
        self.bytes = Some(bytes);
        match decoded {
            Some(text) => self.install_text(text, window, cx),
            None => {
                self.editor = None;
                self._change = None;
                // 编辑器都没了，跳转框和差异审阅也别再露着。
                self.goto_open = false;
                self.diff_open = false;
                self.dirty = false;
                self.read = Read::Failed(SharedString::from(t!(
                    "sftp_editor.decode_failed",
                    encoding => self.encoding.label(),
                )));
                cx.notify();
            }
        }
    }

    /// 解出来的正文交给编辑器：首次读到就建一个（带上语法与初始文本、盯住改动、
    /// 把焦点移进去），换编码/重读时整篇换掉。
    fn install_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        // 文件名认不出语言时（无扩展名的脚本 `deploy`、`run` 那种），用第一行 shebang 兜底。
        // 内容已经在手上，顺手认一下；认出来也让工具栏的语言标签跟着显示。
        if self.language.is_none() {
            self.language = text.lines().next().and_then(language_for_shebang);
        }

        if let Some(editor) = self.editor.clone() {
            // 已经有一个编辑器：整篇换内容。`set_value` 不发 `Change`、也不留撤销栈 ——
            // 换编码是"把同一份字节重新读一遍"，不是用户敲的改动。
            editor.update(cx, |editor, cx| editor.set_value(text, window, cx));
            self.dirty = false;
            if let Some(location) = self.pending_location.take() {
                self.apply_initial_location(&editor, location, window, cx);
            }
        } else {
            let language = self.language.clone();
            let editor = cx.new(|cx| {
                let state = EditorState::new(window, cx)
                    .line_number(true)
                    .default_value(text);
                match language {
                    Some(lang) => state.language(lang),
                    None => state,
                }
            });

            // 用 `default_value` 塞的初始内容不发 `Change`，所以订阅放在这之后，第一次改才标脏。
            let subscription = cx.subscribe(&editor, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) && !this.dirty {
                    this.dirty = true;
                    cx.notify();
                }
            });

            if let Some(location) = self.pending_location.take() {
                self.apply_initial_location(&editor, location, window, cx);
            } else if self.focus_handle.contains_focused(window, cx) {
                // 读好后把焦点移进编辑器 —— 但只在本面板此刻仍持有焦点时。用户可能在加载期间点去了
                // 别的标签页，硬把焦点拽回来是打断他。
                window.focus(&editor.read(cx).focus_handle(cx), cx);
            }

            self._change = Some(subscription);
            self.editor = Some(editor);
        }

        self.save_error = None;
        self.read = Read::Ready;
        cx.notify();
    }

    /// 首次读完文件后把光标落到目标行/列。若用户加载期间切去了别的标签页，
    /// 只挪光标不硬抢焦点（下次切回此页时光标与视口仍在目标行上）。
    fn apply_initial_location(
        &mut self,
        editor: &Entity<EditorState>,
        location: FileLocation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keep_focus = self.focus_handle.contains_focused(window, cx);
        if editor.read(cx).visible_row_range().is_some() {
            reveal_location(editor, location, keep_focus, window, cx);
        } else {
            // 首次加载时编辑器还没排版，`set_cursor_position` 内部的滚动会因为没有
            // 行高而空转；先把光标放到目标处，等首帧排版完成再由 Render 调度滚动。
            place_caret_without_scroll(editor, location, cx);
            self.pending_reveal = Some((location, keep_focus));
        }
    }

    /// 工具栏上换了一档编码：拿手上的字节按新档重解，不再跑一趟远端。
    ///
    /// 有未保存的改动时不换 —— 重解会把编辑器里的内容整篇顶掉。
    fn set_encoding(
        &mut self,
        encoding: TextEncoding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if encoding == self.encoding || self.saving {
            return;
        }
        if self.dirty {
            window.push_notification(t!("sftp_editor.encoding_locked"), cx);
            return;
        }
        self.encoding = encoding;
        self.save_error = None;
        if self.bytes.is_some() {
            self.decode_cached(window, cx);
        } else {
            // 上次连"字节"都没读到（网络、超限那一类）：换档顺手重试一次。
            self.start_read(window, cx);
        }
    }

    /// 工具栏上点重载：重新去远端读这份文件，整篇顶掉正文。
    ///
    /// 有未保存的改动就先问一句（见 [`Self::confirm_reload`]）—— 重载丢改动和
    /// 关标签页丢改动同级；没改动就直接重读。读失败时也能点，那是重试入口。
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !can_reload(&self.read, self.saving) {
            return;
        }
        if self.dirty {
            self.confirm_reload(window, cx);
        } else {
            self.start_read(window, cx);
        }
    }

    /// 重载一份有未保存改动的文件之前问一句：丢弃并重载，还是取消。
    ///
    /// 确认框和 [`Self::confirm_close`] 同一套（组件库的 `AlertDialog`），但只有
    /// 两个出口 —— 不提供"保存并重载"：想存的话工具栏上就有保存键，存完再点重载
    /// 自然不会再问。丢弃会丢东西，配危险色。
    fn confirm_reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let name = self.name.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            // 外壳闭包是 `Fn`，弹一次搭一次：弱句柄在这里复制一份才能挪进消费它的回调。
            let name = name.clone();
            let discard = this.clone();
            alert
                .title(t!("sftp_editor.close_dirty_title"))
                .description(SharedString::from(t!(
                    "sftp_editor.reload_dirty_confirm",
                    name => name,
                )))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("sftp-editor-reload-cancel")
                                .ghost()
                                .label(t!("sftp_editor.close_cancel"))
                                .on_click(move |_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("sftp-editor-reload-discard")
                                .danger()
                                .label(t!("sftp_editor.reload_discard"))
                                .on_click(move |_, window, cx| {
                                    // 先收起确认框，再去重读。
                                    window.close_dialog(cx);
                                    if let Some(editor) = discard.upgrade() {
                                        editor.update(cx, |editor, cx| {
                                            // 用户已经选了丢弃：脏标记先清掉。这样就算这一趟
                                            // 读失败，标签页也不会再回到"有未保存"的样子。
                                            editor.dirty = false;
                                            editor.start_read(window, cx);
                                        });
                                    }
                                }),
                        ),
                )
        });
    }

    // ─── 行跳转（Ctrl+G / Cmd+G） ────────────────────────────────────────────
    //
    // 和 VSCode 一样：按一下，正文顶上浮出一个小输入框；敲行号（可以带 `:列`）
    // 回车跳过去，Esc 收起。动作绑在 `SftpEditor` 上下文（见 `crate::ui::init`），
    // 焦点在编辑器里时冒泡上来命中 —— 编辑器内层是 `Input` 上下文、不绑 cmd-g，
    // 让得开（道理同 ⌘S）。

    /// 打开行跳转框。已经开着就把它收回焦点、全选，方便直接重输。
    fn open_goto_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.read, Read::Ready) || self.editor.is_none() {
            return;
        }
        let input = match self.goto.clone() {
            Some(input) => input,
            None => {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(t!("sftp_editor.goto_placeholder"))
                        .submit_on_enter(true)
                });
                self._goto = Some(cx.subscribe_in(&input, window, Self::on_goto_event));
                self.goto = Some(input.clone());
                input
            }
        };
        self.goto_open = true;
        input.update(cx, |state, cx| {
            state.focus(window, cx);
            state.select_all(window, cx);
        });
        cx.notify();
    }

    fn on_goto_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 单行框里的 Shift+回车和回车是一回事，不分开处理。
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.jump_to_line(window, cx);
        }
    }

    /// 回车：把框里的行号（`125`，或者 VSCode 那种 `125:7`）变成光标位置。
    ///
    /// 跳成功、或者框里本来就是空的，收起输入框回到编辑器；敲进去的东西解析
    /// 不出行号时留着框子让人改 —— 静悄悄关掉像是"跳了但没动"。
    fn jump_to_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.goto.clone() else {
            return;
        };
        let Some(editor) = self.editor.clone() else {
            return;
        };
        let query = input.read(cx).value().to_string();
        let line_count = editor.read(cx).text().lines_len();
        let position = parse_goto(&query, line_count);
        if position.is_none() && !query.trim().is_empty() {
            return;
        }
        self.hide_goto_line(window, cx);
        if let Some(position) = position {
            // `set_cursor_position` 自己会把光标滚进视野并接过焦点；滚动量按
            // 编辑器当前的排版算，折叠过的地方也不会跳歪。
            editor.update(cx, |state, cx| {
                state.set_cursor_position(position, window, cx)
            });
        }
    }

    /// 收起行跳转框，焦点还给编辑器。框子本身留着下次复用。
    fn hide_goto_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.goto_open {
            return;
        }
        self.goto_open = false;
        if let Some(editor) = self.editor.clone() {
            editor.update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    /// Esc：跳转框开着时才消费，关着时放行（编辑器和别处可能还有自己的 Esc）。
    fn on_close_goto(&mut self, _: &CloseGoToLine, window: &mut Window, cx: &mut Context<Self>) {
        if !self.goto_open {
            cx.propagate();
            return;
        }
        self.hide_goto_line(window, cx);
        cx.stop_propagation();
    }

    /// 行跳转框：正文顶上一条通栏，和编辑器自带的搜索栏（`gpui-kit` 的
    /// `SearchPanel`）同一套版式 —— 整宽、`py_2 px_3`、弹层底色、一条下边线、
    /// 圆角只有主题的一半；输入框是默认外观、`focus_bordered(false)`、无投影，
    /// 右端一颗收起按钮。
    ///
    /// 它占布局、把正文往下推一截，和搜索栏开出来时一样。
    fn render_goto_bar(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        if !self.goto_open {
            return None;
        }
        let input = self.goto.as_ref()?;
        Some(
            v_flex()
                .occlude()
                .items_center()
                .py_2()
                .px_3()
                .w_full()
                .gap_1()
                .bg(cx.theme().popover)
                .border_b_1()
                .rounded(cx.theme().radius.half())
                .border_color(cx.theme().border)
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(
                            div().flex().flex_1().gap_1().child(
                                Input::new(input)
                                    .focus_bordered(false)
                                    .small()
                                    .w_full()
                                    .shadow_none(),
                            ),
                        )
                        .child(
                            Button::new("sftp-editor-goto-close")
                                .xsmall()
                                .ghost()
                                .icon(IconName::Close)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.hide_goto_line(window, cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    /// 覆盖保存这份远端文件。
    ///
    /// `close_after` 是从关闭确认框里点“保存”过来的那一路：存成功了顺手把标签页关掉。
    /// 普通的 ⌘S / 工具栏“保存”传 `false` —— 那是“存下来接着编”，标签页留着。
    fn save(&mut self, close_after: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.read, Read::Ready) || self.saving {
            return;
        }
        let Some(editor) = self.editor.clone() else {
            return;
        };
        // 空壳（`new_detached`）没有服务可写；真实面板建出来时一定有。
        let Some(service) = self.service.clone() else {
            return;
        };

        let content = editor.read(cx).value().to_string();
        // 按当前编码编回字节。有编不下的字符就不发出去 —— 往远端文件里写一串
        // 替换字符比保存失败更糟。
        let Some(bytes) = self.encoding.encode(&content) else {
            self.save_error = Some(SharedString::from(t!(
                "sftp_editor.encode_failed",
                encoding => self.encoding.label(),
            )));
            cx.notify();
            return;
        };

        self.saving = true;
        self.save_error = None;
        cx.notify();

        let path = self.path.to_string();
        let name = self.name.to_string();
        // 存成功之后手上这份字节就是远端的那份；换编码时拿它重解。
        let cached = bytes.clone();

        cx.spawn_in(window, async move |this, cx| {
            let outcome = service.write_bytes(&path, bytes).await;
            _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                match outcome {
                    Ok(()) => {
                        this.dirty = false;
                        this.diff_open = false;
                        this.diff_changes.clear();
                        this.diff_stats = (0, 0);
                        this.bytes = Some(cached);
                        window.push_notification(t!("sftp_editor.saved", name => name), cx);
                        // 存完让 SFTP 面板重列目录，把新大小与时间画对。
                        let handler = this.on_saved.clone();
                        handler(window, cx);
                        // 关闭确认框里点“保存”过来的（`close_after`）才关标签页，而且是存
                        // 成功之后才关；存失败走下面那条分支，标签页留着让人改完再存。
                        if close_after {
                            this.close_now(window, cx);
                        }
                    }
                    Err(error) => {
                        // 留着这个标签页：内容还在编辑器里，改完可以直接再存一次。
                        this.save_error = Some(SharedString::from(t!(
                            "sftp_editor.save_failed",
                            error => format!("{error:#}"),
                        )));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 关掉自己这个标签页。
    ///
    /// 有未保存的改动（[`Self::dirty`]）就先弹一个确认框问一句，别让编辑到一半的内容跟着
    /// 标签页一起没了；没有改动、或者压根没读出来过（读失败/加载中，`dirty` 都是 `false`），
    /// 就直接关。
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.diff_open = false;
        self.close_now_or_prompt(window, cx)
    }

    /// 在编辑视图与「未保存改动对比」之间切换。
    fn toggle_unsaved_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.diff_open {
            self.diff_open = false;
            if let Some(editor) = self.editor.clone() {
                editor.update(cx, |state, cx| state.focus(window, cx));
            }
            cx.notify();
            return;
        }
        if !matches!(self.read, Read::Ready) {
            return;
        }
        self.goto_open = false;
        self.diff_open = true;
        self.refresh_unsaved_diff(None, cx);
    }

    /// 零网络请求：直接对比已缓存的远端加载快照 `self.bytes` 与编辑器当前正文。
    fn refresh_unsaved_diff(&mut self, anchor_line: Option<usize>, cx: &mut Context<Self>) {
        let (Some(bytes), Some(editor)) = (self.bytes.as_deref(), self.editor.as_ref()) else {
            return;
        };
        let Some(snapshot) = self.encoding.decode(bytes) else {
            return;
        };
        let draft = editor.read(cx).value().to_string();
        let computed = compute_text_diff(
            self.path.as_str(),
            &snapshot,
            &draft,
            DiffOptions {
                ignore_trailing_whitespace: false,
            },
        );
        self.diff_stats = (computed.additions, computed.deletions);
        self.diff_changes = computed.changes;

        let files = if computed.identical {
            Vec::new()
        } else {
            match DiffFile::parse(&computed.unified_patch) {
                Ok(mut parsed) => {
                    if let Some(lang) = &self.language {
                        for file in &mut parsed {
                            *file = file.clone().with_language(lang.clone());
                        }
                    }
                    parsed
                }
                Err(_) => Vec::new(),
            }
        };
        let path_for_scroll = files.first().map(|f| f.path().clone());

        let state = self
            .diff_state
            .get_or_insert_with(|| {
                cx.new(|cx| {
                    DiffState::new([], cx)
                        .with_mode(DiffMode::Split)
                        .with_context_lines(Some(3))
                        .with_inline_unit(Some(DiffInlineUnit::Word))
                })
            })
            .clone();
        state.update(cx, |state, cx| {
            state.set_files(files, cx);
            if let (Some(path), Some(line)) = (path_for_scroll, anchor_line) {
                let pos = DiffLinePosition::new(path, DiffSide::Modified, line.max(1));
                if state.has_line(&pos) {
                    state.scroll_to_line(pos, cx);
                }
            }
        });
        cx.notify();
    }

    /// 在未保存对比的中缝点 `→` / `✕`：将草稿中这一块改动还原回远端原版。
    fn revert_unsaved_hunk(
        &mut self,
        group_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(bytes), Some(editor), Some(group)) = (
            self.bytes.as_deref(),
            self.editor.clone(),
            self.diff_changes.get(group_index).cloned(),
        ) else {
            return;
        };
        let Some(snapshot) = self.encoding.decode(bytes) else {
            return;
        };
        let draft = editor.read(cx).value().to_string();
        let anchor = group.first_right_line.or(group.first_left_line);
        let (_, next_draft) = apply_change(&snapshot, &draft, &group, ApplyDirection::LeftToRight);
        editor.update(cx, |state, cx| {
            state.set_value(next_draft.clone(), window, cx);
        });
        self.dirty = next_draft != snapshot;
        self.refresh_unsaved_diff(anchor, cx);
        window.push_notification(t!("sftp_editor.diff_reverted_hunk"), cx);
    }

    fn render_unsaved_diff_body(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let source_bar = h_flex()
            .flex_shrink_0()
            .h(px(36.))
            .w_full()
            .items_stretch()
            .bg(cx.theme().tab_bar)
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .px_2p5()
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .px_1()
                                    .py(px(1.))
                                    .rounded(px(3.))
                                    .bg(cx.theme().danger.opacity(0.14))
                                    .border_1()
                                    .border_color(cx.theme().danger.opacity(0.28))
                                    .text_size(px(10.))
                                    .font_semibold()
                                    .text_color(cx.theme().danger)
                                    .child(SharedString::from(t!(
                                        "sftp_editor.diff_remote_snapshot"
                                    ))),
                            )
                            .child(
                                div()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(SharedString::from(t!(
                                        "sftp_editor.diff_remote_snapshot_desc"
                                    ))),
                            ),
                    ),
            )
            .child(
                div()
                    .w(SPLIT_SEAM_WIDTH)
                    .flex_shrink_0()
                    .h_full()
                    .bg(palette::recessed(cx))
                    .border_l_1()
                    .border_r_1()
                    .border_color(cx.theme().border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(10.))
                    .text_color(palette::idle(cx))
                    .child(SharedString::from(t!("sftp_editor.diff_seam_revert"))),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .px_2p5()
                    .items_center()
                    .justify_between()
                    .when(self.dirty, |this| this.bg(palette::amber().opacity(0.08)))
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .px_1()
                                    .py(px(1.))
                                    .rounded(px(3.))
                                    .bg(cx.theme().success.opacity(0.14))
                                    .border_1()
                                    .border_color(cx.theme().success.opacity(0.28))
                                    .text_size(px(10.))
                                    .font_semibold()
                                    .text_color(cx.theme().success)
                                    .child(SharedString::from(t!("sftp_editor.diff_local_draft"))),
                            )
                            .child(
                                div()
                                    .text_color(palette::amber())
                                    .child(SharedString::from(t!(
                                        "sftp_editor.diff_local_draft_desc"
                                    ))),
                            ),
                    ),
            );

        let body: gpui_kit::AnyElement = if self.diff_changes.is_empty() {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .child(SharedString::from(t!("sftp_editor.diff_no_changes")))
                .into_any_element()
        } else if let Some(state) = &self.diff_state {
            let changes = Rc::new(self.diff_changes.clone());
            let panel_weak = cx.entity().downgrade();
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    Diff::new(state)
                        .w_full()
                        .h(relative(1.))
                        .border_0()
                        .header_visible(false)
                        .hover_highlight(DiffHoverHighlight::Line)
                        .change_indicator(DiffChangeIndicator::Signs)
                        .split_ratio(0.5)
                        .split_seam_width(SPLIT_SEAM_WIDTH)
                        .render_split_seam(move |row: &DiffSplitRow, _, cx| {
                            let base = div()
                                .w(SPLIT_SEAM_WIDTH)
                                .h_full()
                                .border_l_1()
                                .border_r_1()
                                .border_color(cx.theme().border)
                                .flex()
                                .items_center()
                                .justify_center();
                            if !row.is_changed() {
                                return base.bg(palette::recessed(cx)).into_any_element();
                            }
                            let found = changes.iter().find(|g| {
                                g.matches_split_first_row(
                                    row.original_line(),
                                    row.modified_line(),
                                )
                            });
                            let Some(group) = found else {
                                return base
                                    .bg(palette::surface(cx))
                                    .child(
                                        div()
                                            .w(px(2.))
                                            .h_full()
                                            .bg(cx.theme().border.opacity(0.65)),
                                    )
                                    .into_any_element();
                            };
                            let idx = group.index;
                            let (glyph, tone) = match group.kind() {
                                DiffChangeKind::PureAddition => ("✕", cx.theme().danger),
                                _ => ("→", palette::teal()),
                            };
                            let panel = panel_weak.clone();
                            base.bg(palette::surface(cx))
                                .child(seam_action_button(
                                    ("editor-diff-revert", idx),
                                    glyph,
                                    tone,
                                    SharedString::from(t!("sftp_editor.diff_revert_hunk_tip")),
                                    move |window, cx| {
                                        if let Some(p) = panel.upgrade() {
                                            p.update(cx, |this, cx| {
                                                this.revert_unsaved_hunk(idx, window, cx)
                                            });
                                        }
                                    },
                                    cx,
                                ))
                                .into_any_element()
                        }),
                )
                .into_any_element()
        } else {
            div().flex_1().into_any_element()
        };

        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(source_bar)
            .child(body)
            .into_any_element()
    }

    fn close_now_or_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dirty {
            self.confirm_close(window, cx);
        } else {
            self.close_now(window, cx);
        }
    }

    /// 关一个有未保存改动的标签页之前问一句：保存、不保存、还是先别关。
    ///
    /// 确认框是组件库现成的 [`gpui_kit::component::dialog::AlertDialog`]，和主机列表删除前
    /// 那句同一套。三个出口：
    ///
    /// - **保存并关闭**：存下来，成功了才关。存失败会留着这个标签页 —— 内容还在编辑器里，
    ///   失败原因也挂在工具栏上（见 [`Self::save`]），改完能再存一次。
    /// - **不保存**：直接关，丢掉这次的改动。会丢东西，配危险色。
    /// - **取消 / Esc**：什么都不做，回到编辑。
    ///
    /// 三颗按钮得自己搭：AlertDialog 默认那套只有确定 / 取消两颗，摆不下“不保存”。
    fn confirm_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let name = self.name.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            // 外壳闭包是 `Fn`，弹一次搭一次：捕获的弱句柄在这里各复制一份，才能挪进
            // “保存”“不保存”那两颗各自消费它的回调里。
            let name = name.clone();
            let save = this.clone();
            let discard = this.clone();
            alert
                .title(t!("sftp_editor.close_dirty_title"))
                .description(SharedString::from(t!(
                    "sftp_editor.close_dirty_confirm",
                    name => name,
                )))
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("sftp-editor-close-discard")
                                .danger()
                                .label(t!("sftp_editor.close_discard"))
                                .on_click(move |_, window, cx| {
                                    // 先收起确认框，再摘标签页 —— 摘除是挪到帧末做的。
                                    window.close_dialog(cx);
                                    if let Some(editor) = discard.upgrade() {
                                        editor
                                            .update(cx, |editor, cx| editor.close_now(window, cx));
                                    }
                                }),
                        )
                        .child(
                            Button::new("sftp-editor-close-cancel")
                                .ghost()
                                .label(t!("sftp_editor.close_cancel"))
                                .on_click(move |_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("sftp-editor-close-save")
                                .primary()
                                .label(t!("sftp_editor.close_save"))
                                .on_click(move |_, window, cx| {
                                    // 确认框先收起；标签页由 `save` 在存成功之后再关。
                                    window.close_dialog(cx);
                                    if let Some(editor) = save.upgrade() {
                                        editor
                                            .update(cx, |editor, cx| editor.save(true, window, cx));
                                    }
                                }),
                        ),
                )
        });
    }

    /// 真的把标签页从标签组里摘掉。
    ///
    /// 走标签组、并挪到帧末执行：标签组处理关闭时要回头读这个面板（问 `closable`、通知
    /// `on_removed`），而调用这个方法的按钮回调正借着它 —— 同一个 `Entity` 借两次会 panic。
    /// 这和 [`crate::ui::panels::TerminalPanel`] 的关闭是同一套。
    fn close_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = PanelId::from(cx.entity_id());
        let host = self.host_tab;
        let Some(group) = self.group.clone() else {
            return;
        };
        window.defer(cx, move |window, cx| {
            _ = group.update(cx, |group, cx| {
                // 先把宿主标签翻到前面再关自己：Dock 摘掉当前标签页时激活的是它
                // 右边那一页，而编辑页紧挨着宿主（见 [`open_after_host`]），不先翻
                // 的话关完落回的是下一台服务器。宿主不在这个组里（被关掉了，或者
                // 用户把编辑页拖去了别的组），或者编辑页此刻已经不是显示中的那一页，
                // 就按 Dock 自己的规则来。
                if let Some(host) = host
                    && group
                        .active_panel(cx)
                        .is_some_and(|active| active.panel_id(cx) == panel)
                {
                    let ix = group
                        .panels()
                        .iter()
                        .position(|held| held.panel_id(cx) == host);
                    if let Some(ix) = ix {
                        group.select_tab(ix, window, cx);
                    }
                }
                group.close_panel(panel, cx);
            });
        });
    }
}

impl EventEmitter<PanelEvent> for SftpEditorPanel {}

impl Focusable for SftpEditorPanel {
    /// 读好之后交出去的是**编辑器**的句柄，不是面板自己的 —— Dock 激活标签页时聚焦它拿到
    /// 的这个句柄，给面板自己那个的话敲字没地方去。加载期间编辑器还没建，才用兜底句柄。
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.editor {
            Some(editor) => editor.read(cx).focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }
}

impl BasePanel for SftpEditorPanel {
    fn panel_name(&self) -> &'static str {
        "SftpEditorPanel"
    }

    fn on_added_to(
        &mut self,
        group: WeakEntity<TabGroup>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.group = Some(group);
        // 新开的标签页直接获得焦点。此刻编辑器多半还没建好，聚的是兜底句柄；读好之后
        // [`Self::install_text`] 再把焦点移进编辑器。
        cx.focus_self(window);
        cx.notify();
    }
}

impl Panel for SftpEditorPanel {
    /// 标签页的样子：铅笔图标、文件名、一颗"未保存"点、一个关闭按钮。
    ///
    /// 和 [`crate::ui::panels::TerminalPanel`] 一样自绘一整块而不是用 `tab_name`：那个只收
    /// 纯文本，点和关闭按钮就没地方放了。
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dirty = self.dirty;
        h_flex()
            .items_center()
            .gap_1p5()
            .child(
                Icon::new(AppIcon::Pencil)
                    .with_size(px(13.))
                    .flex_shrink_0()
                    .text_color(palette::sky()),
            )
            .child(div().min_w_0().truncate().child(self.name.clone()))
            .when(dirty, |this| {
                // 一颗琥珀色小点 = 有没存的改动。和主机卡片那颗会话点区分开（那是绿色）。
                this.child(
                    div()
                        .flex_shrink_0()
                        .size(px(6.))
                        .rounded_full()
                        .bg(palette::amber()),
                )
            })
            .child(
                Button::new("sftp-editor-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip(t!("sftp_editor.close_tab"))
                    .accessibility_id(t!("sftp_editor.close_tab"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        // 按钮吞掉这一下：不然点关闭会顺带把这个标签页选中，而它下一刻就没了。
                        cx.stop_propagation();
                        this.close(window, cx);
                    })),
            )
    }

    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        Some(super::SessionGroupPanel::tab_bar_create_button(
            cx.entity_id(),
            cx,
        ))
    }

    /// 面板自己贴着工具栏排，不要 Dock 再给一层内边距。
    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl Render for SftpEditorPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let (Some(editor), Some((location, keep_focus))) =
            (self.editor.clone(), self.pending_reveal.take())
        {
            // 首帧的布局在 render 返回之后才发生。`on_next_frame` 恰好在整帧绘制完后
            // 执行，此时编辑器已经知道行高和视口范围，可以直接把目标行滚进视野。
            let this = cx.weak_entity();
            window.on_next_frame(move |window, cx| {
                if editor.read(cx).visible_row_range().is_some() {
                    reveal_location(&editor, location, keep_focus, window, cx);
                } else if let Some(this) = this.upgrade() {
                    this.update(cx, |this, _| {
                        this.pending_reveal = Some((location, keep_focus));
                    });
                }
            });
        }

        // 读不出来的原因优先说；读好了之后再说的是上一次保存为什么没成。
        let note = match &self.read {
            Read::Failed(reason) => Some(reason.clone()),
            _ => self.save_error.clone(),
        };
        let loading = matches!(self.read, Read::Pending);
        let ready = matches!(self.read, Read::Ready);
        let saving = self.saving;
        let can_save = ready && !saving;

        v_flex()
            .size_full()
            .bg(cx.theme().background)
            // ⌘S / Ctrl+S 走动作，不在编辑器里抢回车（那里回车是换行）。挂在根节点上，
            // 焦点在编辑器（它是这棵子树的孩子）里时会冒泡上来。`track_focus` 让加载态也
            // 在焦点链上，`SftpEditor` 上下文那时也生效（虽然此刻 save 会因为没 Ready 而空转）。
            .track_focus(&self.focus_handle)
            .key_context("SftpEditor")
            .on_action(cx.listener(|this, _: &SaveFile, window, cx| this.save(false, window, cx)))
            .on_action(
                cx.listener(|this, _: &GoToLine, window, cx| this.open_goto_line(window, cx)),
            )
            .on_action(cx.listener(|this, action: &CloseGoToLine, window, cx| {
                this.on_close_goto(action, window, cx)
            }))
            // 工具栏：服务器标识 + 远端路径 + 语言标签 + 编码 + 重载 + 保存按钮。和终端会话的信息栏
            // 同一套 chrome —— 固定 26 高、凹陷底色、一道下边线、`text_xs` 的安静前景，
            // 让编辑标签页和终端标签页并排时读起来是同一条上沿。
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(TOOLBAR_HEIGHT)
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_2()
                    // Chrome 那一档凹陷底色，加一道下边线把它和编辑器正文断开。
                    .bg(palette::recessed(cx))
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_xs()
                    .text_color(palette::idle(cx))
                    .child(
                        h_flex()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            // 左端第一格是"这份文件在哪台机器上"：服务器图标 +
                            // 名字 + 地址，一道竖线接路径 —— 和终端信息栏
                            // "user@host | 目录"同一条读法。几台机器各开一份文件时，
                            // 光看路径分不出是谁家的 `/etc/hosts`。标识不缩，
                            // 截断让给路径（信息栏也是地址不缩、目录吃截断）。
                            .when_some(self.server.clone(), |this, server| {
                                this.child(
                                    Icon::new(AppIcon::Server)
                                        .with_size(ICON_SIZE)
                                        .flex_shrink_0()
                                        .text_color(palette::sky()),
                                )
                                .child(
                                    div()
                                        .id(SERVER_PROBE)
                                        .debug_selector(|| SERVER_PROBE.to_string())
                                        .flex_shrink_0()
                                        .font_medium()
                                        .text_color(cx.theme().foreground)
                                        .child(server.name),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family(cx.theme().mono_font_family.clone())
                                        .child(server.address),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_color(cx.theme().border)
                                        .child("|"),
                                )
                            })
                            // 没有服务器可标（测试空壳）时退回原来那枚铅笔。
                            .when(self.server.is_none(), |this| {
                                this.child(
                                    Icon::new(AppIcon::Pencil)
                                        .with_size(ICON_SIZE)
                                        .flex_shrink_0()
                                        .text_color(palette::sky()),
                                )
                            })
                            .child({
                                let path = self.path.clone();
                                // 路径继承条上的 `text_xs` 与安静前景，只额外要一副等宽字。
                                div()
                                    .id(PATH_PROBE)
                                    .debug_selector(|| PATH_PROBE.to_string())
                                    .min_w_0()
                                    .truncate()
                                    .cursor(CursorStyle::PointingHand)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(SharedString::from(t!(
                                            "sftp_editor.copy_path_tooltip"
                                        )))
                                        .build(window, cx)
                                    })
                                    .on_click(move |_, window, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(
                                            path.to_string(),
                                        ));
                                        window.push_notification(t!("sftp_editor.path_copied"), cx);
                                    })
                                    .child(self.path.clone())
                            })
                            .when_some(self.language.clone(), |this, lang| {
                                this.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .rounded(cx.theme().radius)
                                        .bg(cx.theme().secondary)
                                        .text_color(cx.theme().secondary_foreground)
                                        .child(lang),
                                )
                            })
                            // 编码一直露在外面：读失败时也看得见，点开就能换一档重解。
                            .child(
                                EditorEncodingMenu::new("sftp-editor-encoding", self.encoding)
                                    .on_change(cx.listener(|this, encoding, window, cx| {
                                        this.set_encoding(*encoding, window, cx)
                                    })),
                            )
                            // 重载：重新去远端读这份文件（远端被别人改过时用）。
                            // 正在读/存时灰着；读失败时能点，那是重试入口。
                            // 探针挂在 block div 上（Button 不收 debug_selector），
                            // 不加 flex 层。
                            .child(
                                div()
                                    .id(RELOAD_PROBE)
                                    .debug_selector(|| RELOAD_PROBE.to_string())
                                    .flex_shrink_0()
                                    .child(
                                        Button::new("sftp-editor-reload")
                                            .ghost()
                                            .xsmall()
                                            .icon(
                                                Icon::new(AppIcon::RefreshCw).with_size(ICON_SIZE),
                                            )
                                            .tooltip(t!("sftp_editor.reload_tooltip"))
                                            .disabled(!can_reload(&self.read, self.saving))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.reload(window, cx)
                                            })),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1p5()
                            .when(ready && (self.dirty || self.diff_open), |this| {
                                this.when(self.diff_open, |row| {
                                    row.child(
                                        div()
                                            .text_color(palette::amber())
                                            .child(format!(
                                                "● +{} −{}",
                                                self.diff_stats.0, self.diff_stats.1
                                            )),
                                    )
                                })
                                .child(
                                    Button::new("sftp-editor-diff-toggle")
                                        .outline()
                                        .xsmall()
                                        .icon(
                                            Icon::new(if self.diff_open {
                                                AppIcon::Pencil
                                            } else {
                                                AppIcon::FileDiff
                                            })
                                            .with_size(ICON_SIZE)
                                            .text_color(palette::teal()),
                                        )
                                        .label(if self.diff_open {
                                            t!("sftp_editor.back_to_edit")
                                        } else {
                                            t!("sftp_editor.diff_changes")
                                        })
                                        .disabled(saving)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.toggle_unsaved_diff(window, cx)
                                        })),
                                )
                            })
                            .child(
                                // 和信息栏右端那几颗动作同尺寸（`xsmall`），压在 26 高的条里不顶格。
                                Button::new("sftp-editor-save")
                                    .primary()
                                    .xsmall()
                                    .label(t!("sftp_editor.save"))
                                    .tooltip(t!("sftp_editor.save_tooltip"))
                                    .disabled(!can_save)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.save(false, window, cx)
                                    })),
                            ),
                    ),
            )
            // 出错/失败横幅：读失败的原因或上一次保存失败的原因。
            .when_some(note, |this, reason| {
                this.child(
                    h_flex()
                        .w_full()
                        .flex_shrink_0()
                        .items_start()
                        .gap_1p5()
                        .m_2()
                        .p_2()
                        .rounded(cx.theme().radius)
                        .bg(cx.theme().danger.opacity(0.12))
                        .border_1()
                        .border_color(cx.theme().danger.opacity(0.3))
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .with_size(px(12.))
                                .flex_shrink_0(),
                        )
                        .child(div().min_w_0().child(reason)),
                )
            })
            .when(loading, |this| {
                this.child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(t!("sftp_editor.loading"))),
                )
            })
            .when(ready && self.diff_open, |this| {
                this.child(self.render_unsaved_diff_body(cx))
            })
            .when(ready && !self.diff_open, |this| {
                // `ready` 蕴含 `editor` 是 `Some`（[`Self::install_text`] 里同时置的）。
                let editor = self.editor.as_ref().expect("ready 时编辑器一定在");
                this.child(
                    v_flex()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        // 行跳转框占布局，开出来时把正文往下推一截 —— 和编辑器
                        // 自己的搜索栏一样。
                        .children(self.render_goto_bar(cx))
                        .child(
                            div().flex_1().min_h_0().w_full().child(
                                // 存盘那一下不让人接着改：内容是在点下保存的那一刻取走的。
                                Editor::new(editor)
                                    .w_full()
                                    .h(relative(1.))
                                    .bordered(false)
                                    .readonly(saving),
                            ),
                        ),
                )
            })
    }
}

/// 把 1 起数的 [`FileLocation`] 夹进 `[0, line_count - 1]`，转成编辑器要的 0 起数 [`Position`]。
fn clamp_location(location: FileLocation, line_count: usize) -> Position {
    let row = location.line.max(1).min(line_count.max(1)) - 1;
    let column = location.column.unwrap_or(1).saturating_sub(1);
    Position::new(row as u32, column as u32)
}

/// 在编辑器已经排版、知道行高后把目标位置真正滚进视口。
fn reveal_location(
    editor: &Entity<EditorState>,
    location: FileLocation,
    keep_focus: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let line_count = editor.read(cx).text().lines_len();
    let position = clamp_location(location, line_count);
    editor.update(cx, |state, cx| {
        if keep_focus {
            state.set_cursor_position(position, window, cx);
        } else {
            let offset = state.text().position_to_offset(&position);
            state.set_selected_range(offset..offset, cx);
        }
    });
}

/// 首帧排版前只落下光标，不调用依赖行高的滚动逻辑。
fn place_caret_without_scroll(editor: &Entity<EditorState>, location: FileLocation, cx: &mut App) {
    let line_count = editor.read(cx).text().lines_len();
    let position = clamp_location(location, line_count);
    editor.update(cx, |state, cx| {
        let offset = state.text().position_to_offset(&position);
        state.set_selected_range(offset..offset, cx);
    });
}

/// 把行跳转框里的字解析成 0 起数的 [`Position`]。
///
/// 认这几种写法（行、列都按人读的 1 起数；`position_to_offset` 自己会把列夹进
/// 行宽）：`125`、`125:7`、`:125`。行号超出文档就夹到末行 —— 敲 `9999` 想去的
/// 是文件结尾，不是让跳转失败。空串和解析不出数字的返回 `None`。
fn parse_goto(query: &str, line_count: usize) -> Option<Position> {
    let query = query.trim();
    let query = query.strip_prefix(':').unwrap_or(query);
    if query.is_empty() {
        return None;
    }
    let (line, column) = match query.split_once(':') {
        Some((line, column)) => (line, column),
        None => (query, ""),
    };
    let line = line.trim().parse::<usize>().ok()?;
    let column = match column.trim() {
        "" => None,
        column => Some(column.parse::<usize>().ok()?),
    };
    Some(clamp_location(FileLocation { line, column }, line_count))
}

/// 从文件名猜它是什么语言，返回一个 `gpui-kit` 编辑器认得的语法名（喂给 `.language(..)`）。
///
/// `None` 表示按纯文本处理。名字对不上编辑器里那张表时它也会自己退化成纯文本，所以这里
/// 宁可少猜也不瞎猜 —— 返回的名字都对齐 `Language::from_name` 收的规范名/别名（那个函数是
/// `pub(crate)`，应用侧调不到，只能自己维护这张对照）。
pub fn language_for(name: &str) -> Option<SharedString> {
    let lower = name.to_ascii_lowercase();
    // 传进来的是文件名，但保险起见按 `/` 取最后一段，别让路径里的目录名混进来。
    let base = lower.rsplit('/').next().unwrap_or(lower.as_str());

    // 先认几个无扩展名或特殊的整名。
    let special = match base {
        "makefile" | "gnumakefile" => Some("make"),
        "cmakelists.txt" => Some("cmake"),
        ".bashrc" | ".bash_profile" | ".bash_aliases" | ".bash_logout" | ".profile" | ".zshrc"
        | ".zprofile" | ".zshenv" | ".zlogin" | ".zlogout" => Some("bash"),
        _ => None,
    };
    if let Some(lang) = special {
        return Some(SharedString::from(lang));
    }

    // 再按扩展名。没有点（`ext == base`）就没有扩展名可认。
    let ext = base.rsplit('.').next().filter(|ext| *ext != base)?;
    let lang = match ext {
        "sh" | "bash" | "zsh" | "ksh" => "bash",
        "py" | "pyw" | "pyi" => "python",
        "rs" => "rust",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => "cpp",
        "cs" => "csharp",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "ts" => "typescript",
        "tsx" => "tsx",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "scala" | "sc" => "scala",
        "swift" => "swift",
        "rb" => "ruby",
        "php" | "php3" | "php4" | "php5" | "phtml" => "php",
        "lua" => "lua",
        "sql" => "sql",
        "json" | "jsonc" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "md" | "markdown" | "mdx" => "markdown",
        "html" | "htm" => "html",
        "css" | "scss" => "css",
        "svelte" => "svelte",
        "astro" => "astro",
        "ex" | "exs" => "elixir",
        "erb" => "erb",
        "ejs" => "ejs",
        "graphql" | "gql" => "graphql",
        "proto" => "proto",
        "zig" => "zig",
        "cmake" => "cmake",
        "diff" | "patch" => "diff",
        "mk" => "make",
        _ => return None,
    };
    Some(SharedString::from(lang))
}

/// 从一行 shebang 猜语言（`#!/usr/bin/env python`、`#!/bin/bash` 这类）。
///
/// 给 [`language_for`] 兜底：无扩展名的脚本（`deploy`、`run` 这种）光看文件名认不出来，
/// 但内容已经在手上，第一行往往就说清了。只认几种最常见的解释器。
pub fn language_for_shebang(first_line: &str) -> Option<SharedString> {
    let rest = first_line.trim().strip_prefix("#!")?;
    let mut words = rest.split_whitespace();
    // 第一个词是解释器路径（`/bin/bash`、`/usr/bin/env`），取它的最后一段。
    let first = words.next()?;
    let basename = first.rsplit('/').next().unwrap_or(first);
    // `env INTERP` 这种：真正的解释器是下一个词（一般已经是裸名，保险再取一次 basename）。
    let interpreter = if basename == "env" {
        let next = words.next()?;
        next.rsplit('/').next().unwrap_or(next)
    } else {
        basename
    };
    let lang = match interpreter {
        i if i.starts_with("bash") || i.starts_with("sh") || i.starts_with("zsh") => "bash",
        i if i.starts_with("python") => "python",
        i if i.starts_with("ruby") => "ruby",
        i if i.starts_with("php") => "php",
        i if i.starts_with("lua") => "lua",
        i if i.starts_with("node") => "javascript",
        _ => return None,
    };
    Some(SharedString::from(lang))
}

#[cfg(test)]
#[path = "../../tests/ui/panels/sftp_editor.rs"]
mod tests;
