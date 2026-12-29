//! 主窗口的界面层。
//!
//! 组件按**类型**分目录存放，目录名、类型后缀、职责三者一一对应：
//!
//! | 目录 | 后缀 | 是什么 |
//! | --- | --- | --- |
//! | [`bars`] | `*Bar` | 贴着窗口边缘的固定 chrome，位置不随内容变 |
//! | [`views`] | `*View` | 侧边栏里的整块内容，一次显示一个 |
//! | [`panels`] | `*Panel` | 进 [`gpui_kit::component::dock`] 的面板，可拖拽、分屏、存布局 |
//! | [`dialogs`] | `*Dialog` | 盖在窗口中央、要用户答复的一层 |
//! | [`drawers`] | `*Drawer` | 从边缘拉出来的抽屉（传输队列、智能助手） |
//! | [`forms`] | `*Form` | 嵌在页面/详情里的一组输入，不盖窗口、不自己收起 |
//! | [`cards`] | `*Card` | 列表或网格里代表一条数据的那一块 |
//! | [`menus`] | `*Menu` | 点开之后浮在内容之上的一列动作 |
//! | [`pickers`] | `*Picker` | 从一大堆候选项里挑一个的浮层选择控件（可搜索、带预览） |
//! | [`elements`] | `*Element` | 自己实现 [`gpui_kit::Element`]，下到布局与绘制里的那一层 |
//! | [`windows`] | `*Window` | 自己开一扇原生窗口的外壳，有自己的标题栏与 `Root` |
//!
//! 新增一类组件（气泡、浮层……）就照这个样子新开一个目录，不要塞进
//! 已有的目录里凑合 —— 目录名一旦对不上里面的东西，就没人知道该往哪儿找了。
//!
//! 另外两处不是组件：[`theme`] 是画法（主题、配色、图标），
//! [`workspace`] 是把上面这些拼起来的**主**窗口外壳。

#[cfg(target_os = "macos")]
mod app_menu;
mod bars;
mod cards;
mod dialogs;
mod drawers;
mod elements;
mod forms;
mod menus;
mod panels;
mod pickers;
mod theme;
mod views;
mod windows;
mod workspace;

pub use dialogs::{CloseChoice, CloseConfirmDialog, CloseDecision, UpdateDialog};
pub use theme::appearance::observe as observe_appearance;
pub use theme::font::apply_saved as apply_font_preference;
#[cfg(target_os = "macos")]
pub use theme::logo::apply_dock_icon;
pub use theme::selection::apply_saved as apply_theme_preference;
pub use workspace::Workspace;

use gpui_kit::component::dock::{ClosePanel, ToggleZoom};
use gpui_kit::{App, KeyBinding, NoAction};
use views::FocusSearch;

use panels::{
    BackTab, Clear, CloseGoToLine, CloseSearch, CopySelection, DiffNextChange, DiffPrevChange,
    DiffRedo, DiffReload, DiffUndo, ExitPaneZoom, ExtendSelectionDown, ExtendSelectionUp, Find,
    GoToLine, OpenSelection, PasteClipboard, SaveFile, SelectAllEntries, Tab, ToggleBroadcast,
    ToggleForwards, ToggleHistory, ToggleMonitor, ToggleSftp,
};
use workspace::{
    OpenLlmConfigWindow, OpenSettingsWindow, OpenTrustedHosts, OpenVaultWindow,
    ToggleCommandPalette, ToggleSidebar,
};

/// 主修饰键：macOS 用 Command，其余平台用 Ctrl。
/// `KeyBinding::new` 只接受静态按键文本，因此在编译期拼好完整键位。
macro_rules! command_key {
    ($name:ident, $key:literal) => {
        #[cfg(target_os = "macos")]
        const $name: &str = concat!("cmd-", $key);
        #[cfg(not(target_os = "macos"))]
        const $name: &str = concat!("ctrl-", $key);
    };
}
command_key!(CMD_K, "k");
command_key!(CMD_B, "b");
command_key!(CMD_COMMA, ",");
command_key!(CMD_W, "w");
command_key!(CMD_S, "s");
command_key!(CMD_A, "a");
command_key!(CMD_G, "g");
command_key!(CMD_C, "c");
command_key!(CMD_F, "f");
command_key!(CMD_Z, "z");
command_key!(CMD_SHIFT_Z, "shift-z");
command_key!(CMD_R, "r");

/// VNC 面板的按键上下文，和 [`VncPanel`](panels::VncPanel) 里那句
/// `key_context` 同一个名字。
const VNC: &str = "VncPanel";

/// RDP 面板的按键上下文，和 [`RdpPanel`](panels::RdpPanel) 里那句
/// `key_context` 同一个名字。
const RDP: &str = "RdpPanel";

/// 注册主窗口的快捷键与初始外观，必须在 `gpui_kit::init` 之后调用。
pub fn init(cx: &mut App) {
    // 内置主题先灌进注册表：设置页与启动时那份用户偏好都要按名字去里面找。
    // 排在 `appearance::init` 之前 —— 它之后就开始按系统深浅应用主题了。
    theme::selection::init(cx);
    theme::appearance::init(cx);
    // 界面字体赶在第一帧之前定下来（Windows 雅黑 / macOS 苹方，见模块文档）。
    theme::font::init(cx);
    cx.bind_keys(bindings());

    // macOS 原生应用菜单栏（含 Cmd+Q 退出）要放在所有绑键之后建：`set_menus`
    // 即时读 keymap 反查每项的键等价，早于上面这批业务快捷键建菜单，⌘K/⌘, 这些
    // 就会在菜单上缺字。
    #[cfg(target_os = "macos")]
    app_menu::init(cx);
}

/// 主窗口的全部快捷键，**按注册顺序**。
///
/// 顺序是这张表的一部分：同一下按键上，命中深度一样的绑定按注册先后算，
/// 后来者居上。末尾那批 `VncPanel` 的 `NoAction` 压的就是前面这些，
/// 以及 `gpui_kit::init` 更早注册的那些（`Root` 的 tab / 复制）。
fn bindings() -> Vec<KeyBinding> {
    let mut bindings = vec![
        KeyBinding::new(CMD_K, ToggleCommandPalette, None),
        KeyBinding::new(CMD_B, ToggleSidebar, None),
        KeyBinding::new(CMD_COMMA, OpenSettingsWindow, None),
        KeyBinding::new("alt-3", OpenVaultWindow, None),
        KeyBinding::new("alt-4", OpenTrustedHosts, None),
        KeyBinding::new("alt-5", OpenLlmConfigWindow, None),
        KeyBinding::new(CMD_W, ClosePanel, None),
        KeyBinding::new("shift-escape", ToggleZoom, None),
        // 主机面板内的搜索聚焦。⌘K 已经是全局命令面板的键位，不在面板里抢；
        // 面板内搜索用 ⌘F，和终端内搜索同一个键、各认各的上下文。
        KeyBinding::new(CMD_F, FocusSearch, Some("HostExplorer")),
        // 远端文件编辑标签页里的保存。绑在 `SftpEditor` 上下文而不是全局：焦点落在编辑器
        // （它是那个面板的孩子）里时冒泡上来命中；别处（终端、表格）的 cmd-s 不受影响。
        // 编辑器内层是 `Input` 上下文、不绑 cmd-s，所以让得开。
        KeyBinding::new(CMD_S, SaveFile, Some("SftpEditor")),
        // 远端文件编辑标签页里的行跳转（VSCode 同款）。同样只在 `SftpEditor`
        // 上下文里生效；输入的 Esc 只在跳转框开着时被消费，关着时放行。
        KeyBinding::new(CMD_G, GoToLine, Some("SftpEditor")),
        KeyBinding::new("escape", CloseGoToLine, Some("SftpEditor")),
        // 文件差异对比标签页快捷键：上一处 / 下一处变更、内存合入撤销 / 重做、重新读取。
        KeyBinding::new("shift-f7", DiffPrevChange, Some("FileDiff")),
        KeyBinding::new("f7", DiffNextChange, Some("FileDiff")),
        KeyBinding::new(CMD_Z, DiffUndo, Some("FileDiff")),
        KeyBinding::new(CMD_SHIFT_Z, DiffRedo, Some("FileDiff")),
        KeyBinding::new(CMD_R, DiffReload, Some("FileDiff")),
        // 终端内的 Tab / Shift-Tab：必须在 `Terminal` 上下文中显式绑定并消费，
        // 否则会被 `Root` 的 `Tab`（焦点切换）抢走，终端永远收不到 `\x09` / `\x1b[Z`。
        KeyBinding::new("tab", Tab, Some("Terminal")),
        KeyBinding::new("shift-tab", BackTab, Some("Terminal")),
        KeyBinding::new("alt-m", ToggleMonitor, Some("Terminal")),
        KeyBinding::new("alt-t", ToggleMonitor, Some("Terminal")),
        KeyBinding::new("alt-f", ToggleSftp, Some("Terminal")),
        KeyBinding::new("alt-p", ToggleForwards, Some("Terminal")),
        KeyBinding::new("alt-h", ToggleHistory, Some("Terminal")),
        // 终端内搜索。`ctrl-f` 在终端里是"光标右移一格"（emacs 键位、readline
        // 默认就绑着它），所以非 macOS 上让给 `ctrl-shift-f`，和复制粘贴让开的
        // 理由是同一个。Esc 只在搜索栏开着时消费，没开着时 `on_close_search`
        // 调 `cx.propagate()` 放行，让这一下继续走 `on_key_down` 送给终端。
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-f", Find, Some("Terminal")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-f", Find, Some("Terminal")),
        KeyBinding::new("escape", CloseSearch, Some("Terminal")),
        // 终端内清屏（iTerm2 / zed 同款键位）。⌘K 全局是命令面板：焦点在网格上
        // 时两条同深度命中（无上下文的绑定命中在栈最深处），注册在后的这条居上；
        // 搜索框里 `Input` 更深，⌘K 仍归面板。出了终端照旧开面板。
        KeyBinding::new(CMD_K, Clear, Some("Terminal")),
        // 会话组快捷切换命令广播与退出单窗格最大化。Esc 在未放大时由 `on_exit_pane_zoom`
        // 调用 `cx.propagate()` 放行，避免影响底层终端里的 vim / shell。
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-shift-b", ToggleBroadcast, Some("SessionGroup")),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-b", ToggleBroadcast, Some("SessionGroup")),
        KeyBinding::new("escape", ExitPaneZoom, Some("SessionGroup")),
        // SFTP 文件列表里的多选。方向键、Esc 归表格自己（`DataTable` 上下文里
        // 已经绑过），这里只补它没有的那几个。上下文钉成 `SftpPanel > DataTable`
        // —— 只在焦点落进文件表格里时匹配。不能挂在 `SftpPanel` 整层上：路径栏、
        // 过滤框那些输入框也是面板的后代，而按键派发是按深度逐条进行的，输入框
        // 处理完放行（单行框的回车在 `InputBaseState::enter` 里显式 `propagate()`；
        // shift-up/down 在单行框里没有监听，派空了也照样放行）就会轮到浅处的下
        // 一条 —— 于是路径栏里敲回车会把选中的文件打开。输入框自己的 `cmd-a`
        // 仍然归它（`Input` 上下文更靠里）。
        KeyBinding::new(CMD_A, SelectAllEntries, Some("SftpPanel > DataTable")),
        KeyBinding::new("shift-up", ExtendSelectionUp, Some("SftpPanel > DataTable")),
        KeyBinding::new(
            "shift-down",
            ExtendSelectionDown,
            Some("SftpPanel > DataTable"),
        ),
        KeyBinding::new("enter", OpenSelection, Some("SftpPanel > DataTable")),
        // 终端里的复制粘贴。`ctrl-c` / `ctrl-v` 在终端里是中断和控制字符，
        // 不能拿来当复制粘贴，所以非 macOS 平台也走 `ctrl-shift-*`
        // —— 各家终端都是这么让开的。
        #[cfg(target_os = "macos")]
        KeyBinding::new(CMD_C, CopySelection, None),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-v", PasteClipboard, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-c", CopySelection, None),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-v", PasteClipboard, None),
        // Shift+Insert 也是粘贴：xterm、PuTTY、Windows Terminal 都认它，
        // 从别的终端过来的人手指记得的就是这一下。绑在 `Terminal` 上下文里
        // 而不是全局 —— 别处的输入框各有各的粘贴键位，这一下不该被终端吃掉。
        //
        // 它抢在 `to_esc_str` 前面：那边 Shift+Insert 编出来的是
        // `\x1b[2;2~`（带修饰键的 Insert）。GPUI 先派 action，冒泡阶段的
        // action 默认停掉传播，所以按下去只粘贴一次，不会顺带再送一个
        // 转义序列给对端。裸 Insert 不受影响，照旧是 `\x1b[2~`。
        KeyBinding::new("shift-insert", PasteClipboard, Some("Terminal")),
        // ── 远端桌面面板（VNC / RDP）：键盘归对端 ─────────────────────────
        //
        // 远端桌面上 Tab、Ctrl+W、Ctrl+K 都是**人家的**键位，被本地快捷键截走
        // 就等于这些键在远端永远按不出来。GPUI 先派按键绑定、再走 `on_key_down`
        //（见 `Window::dispatch_key_event`），所以拦是拦不住的 —— 只能在面板
        // 上下文里把它们绑成 `NoAction`：一条 `NoAction` 会压掉同一下按键上
        // 排名不如它的绑定，绑定没派出去，这一下就顺势落到面板的
        // `on_key_down` 里送给对端。同深度按注册顺序算，所以这批要摆在最后，
        // 既压得住上面那些全局键，也压得住 `Root` 的 tab / 复制。
        //
        // 让开哪些是有讲究的：Tab 与 Alt+数字在哪个平台上都是远端的键；
        // macOS 的 ⌘ 那一档（⌘K/⌘B/⌘W/⌘,）留给本地，因为它在对端只是 Super，
        // Super+字母对 Windows / Linux 桌面几乎没用，拿它换掉本地的命令面板与
        // 关标签页不划算；非 macOS 上同样这批键是 Ctrl 开头，那就是远端最常用的
        // 一档（Ctrl+W 关网页、Ctrl+K 清行、Ctrl+C 中断），必须让开。
        //
        // 压不住的只有 macOS 原生菜单那几颗（⌘Q / ⌘H / ⌘M）：AppKit 在事件进
        // 窗口之前就吃掉了，keymap 管不着。
    ];

    // VNC 与 RDP 两扇窗是同一套规矩，两个上下文各绑一份。
    for context in [VNC, RDP] {
        bindings.extend([
            KeyBinding::new("tab", NoAction, Some(context)),
            KeyBinding::new("shift-tab", NoAction, Some(context)),
            KeyBinding::new("alt-3", NoAction, Some(context)),
            KeyBinding::new("alt-4", NoAction, Some(context)),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new(CMD_C, NoAction, Some(context)),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new(CMD_K, NoAction, Some(context)),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new(CMD_B, NoAction, Some(context)),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new(CMD_W, NoAction, Some(context)),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new(CMD_COMMA, NoAction, Some(context)),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new("ctrl-shift-c", NoAction, Some(context)),
            #[cfg(not(target_os = "macos"))]
            KeyBinding::new("ctrl-shift-v", NoAction, Some(context)),
        ]);
    }

    bindings
}

#[cfg(test)]
#[path = "../tests/ui.rs"]
mod tests;
