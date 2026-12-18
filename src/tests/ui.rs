
use super::*;
use gpui_kit::{Action as _, KeyContext, Keymap, Keystroke};

/// 这张 keymap 里，某个上下文栈下按这一串键会派出哪个 action。
/// `None` 就是没有绑定 —— 那一下会落到聚焦元素的 `on_key_down`。
fn dispatch(contexts: &[&str], keystrokes: &'static str) -> Option<String> {
    let mut keymap = Keymap::default();
    // gpui-kit 的 `Root` 先注册（`gpui_kit::init` 跑在 `ui::init` 之前），
    // 它的 tab / shift-tab 是焦点切换、cmd-c 是复制选中文字。那几个 action
    // 没从 component 里导出来，这里拿本仓库的 action 占位 —— 这条测试要钉的
    // 是"更早注册、绑在 `Root` 上的那条压不压得住"，不是它干什么。
    keymap.add_bindings([
        KeyBinding::new("tab", ToggleSidebar, Some("Root")),
        KeyBinding::new("shift-tab", ToggleSidebar, Some("Root")),
        KeyBinding::new(CMD_C, CopySelection, Some("Root")),
    ]);
    keymap.add_bindings(bindings());

    let contexts: Vec<KeyContext> = contexts
        .iter()
        .map(|context| KeyContext::parse(context).unwrap())
        .collect();
    let typed: Vec<Keystroke> = keystrokes
        .split_whitespace()
        .map(|source| Keystroke::parse(source).unwrap())
        .collect();
    let (matched, _) = keymap.bindings_for_input(&typed, &contexts);
    matched
        .first()
        .map(|binding| binding.action().name().to_string())
}

/// VNC 面板里 Tab 归对端。没这几条 `NoAction`，`Root` 的焦点切换会把
/// Tab 吃掉 —— 远端桌面上那颗最常用的键永远按不出来。
#[test]
fn the_vnc_panel_keeps_tab_for_the_remote_desktop() {
    assert_eq!(dispatch(&["Root", "VncPanel"], "tab"), None);
    assert_eq!(dispatch(&["Root", "VncPanel"], "shift-tab"), None);
    // 别处照旧：终端自己接管，其余地方归 `Root` 切焦点。
    assert!(dispatch(&["Root", "Terminal"], "tab").is_some());
    assert!(dispatch(&["Root"], "tab").is_some());
}

/// RDP 面板是同一套规矩：这些键都是远端的。
#[test]
fn the_rdp_panel_keeps_the_same_keys_for_the_remote_desktop() {
    assert_eq!(dispatch(&["Root", "RdpPanel"], "tab"), None);
    assert_eq!(dispatch(&["Root", "RdpPanel"], "alt-3"), None);
    assert_eq!(dispatch(&["Root", "RdpPanel"], "alt-4"), None);
}

/// 本仓库自己的全局快捷键在 VNC 面板里让开，别处一个不少。
#[test]
fn the_vnc_panel_hands_the_stolen_chords_back() {
    assert_eq!(dispatch(&["Root", "VncPanel"], "alt-3"), None);
    assert_eq!(dispatch(&["Root", "VncPanel"], "alt-4"), None);
    assert_eq!(
        dispatch(&["Root", "HostExplorer"], "alt-3").as_deref(),
        Some(OpenVaultWindow.name())
    );

    // 非 macOS 上主修饰键就是 Ctrl，那批全局键正是远端最常用的一档，
    // 连 `Root` 的复制一起让开；macOS 的 ⌘ 那一档留给本地。
    let closes_panel = dispatch(&["Root", "VncPanel"], CMD_W);
    let copies = dispatch(&["Root", "VncPanel"], CMD_C);
    if cfg!(target_os = "macos") {
        assert_eq!(closes_panel.as_deref(), Some(ClosePanel.name()));
    } else {
        assert_eq!(closes_panel, None);
        assert_eq!(copies, None);
    }
}

/// RDP 面板把同一批 ⌃ 组合也让开（非 macOS 上就是那一档）。
#[test]
fn the_rdp_panel_hands_the_stolen_chords_back() {
    let closes_panel = dispatch(&["Root", "RdpPanel"], CMD_W);
    let copies = dispatch(&["Root", "RdpPanel"], CMD_C);
    if cfg!(target_os = "macos") {
        assert_eq!(closes_panel.as_deref(), Some(ClosePanel.name()));
    } else {
        assert_eq!(closes_panel, None);
        assert_eq!(copies, None);
    }
}

/// 文件编辑页的行跳转绑在 `SftpEditor` 上下文：焦点在编辑器里（`Input`）
/// 时命中，出了编辑页不沾。Esc 也先过 `CloseGoToLine` —— 跳转框没开着时
/// 它自己 `propagate()` 放行，不会把别处的 Esc 吃掉。
#[test]
fn editor_go_to_line_only_binds_in_the_sftp_editor() {
    assert_eq!(
        dispatch(&["Root", "SftpEditor", "Input"], CMD_G).as_deref(),
        Some(GoToLine.name())
    );
    assert_eq!(
        dispatch(&["Root", "SftpEditor", "Input"], "escape").as_deref(),
        Some(CloseGoToLine.name())
    );
    assert_eq!(dispatch(&["Root", "Terminal"], CMD_G), None);
}

/// SFTP 面板那几个文件列表键只认表格里的焦点。绑在 `SftpPanel` 整层时，
/// 路径栏输入框里敲回车：输入框处理完那一轮还放行（单行框的
/// `InputBaseState::enter` 显式 `propagate()`），派发按深度逐条继续，
/// 轮到面板那层，选中的文件就被打开了。
#[test]
fn sftp_table_keys_stay_out_of_the_path_input() {
    assert_eq!(
        dispatch(&["Root", "SftpPanel", "DataTable"], "enter").as_deref(),
        Some(OpenSelection.name())
    );
    // 路径栏 / 过滤框 / 队列搜索框 —— 面板里的输入框一概不沾。
    assert_eq!(dispatch(&["Root", "SftpPanel", "Input"], "enter"), None);
    assert_eq!(dispatch(&["Root", "SftpPanel", "Input"], "shift-up"), None);
    assert_eq!(
        dispatch(&["Root", "SftpPanel", "Input"], "shift-down"),
        None
    );
    assert_eq!(dispatch(&["Root", "SftpPanel", "Input"], CMD_A), None);
}

/// 主机面板内搜索聚焦绑在 `HostExplorer` 上下文：焦点在面板里（含搜索框
/// 自己）时 ⌘F / Ctrl+F 命中 `FocusSearch`；终端里的同一个键仍是终端内
/// 搜索，别处不沾。⌘K 不被面板抢走 —— 它始终是全局命令面板。
#[test]
fn host_explorer_search_focus_only_binds_inside_the_panel() {
    assert_eq!(
        dispatch(&["Root", "HostExplorer"], CMD_F).as_deref(),
        Some(FocusSearch.name())
    );
    assert_eq!(
        dispatch(&["Root", "HostExplorer", "Input"], CMD_F).as_deref(),
        Some(FocusSearch.name())
    );
    assert_eq!(
        dispatch(&["Root", "Terminal"], CMD_F).as_deref(),
        Some(Find.name())
    );
    assert_eq!(dispatch(&["Root"], CMD_F), None);
    assert_eq!(
        dispatch(&["Root", "HostExplorer"], CMD_K).as_deref(),
        Some(ToggleCommandPalette.name())
    );
}

/// 终端清屏的 ⌘K / Ctrl+K 绑在 `Terminal` 上下文：焦点在终端网格上时清屏，
/// 出了终端同一个键仍是命令面板。无上下文的绑定按 gpui 的算法命中在栈的
/// 最深处（`contexts.len()`），所以网格上两条同深度、注册在后的清屏居上；
/// 搜索框里 `Input` 比 `Terminal` 更深，全局那条反而压过清屏 —— ⌘K 在
/// 搜索框里保持命令面板的本义。
#[test]
fn terminal_clear_shadows_the_palette_only_inside_the_terminal() {
    assert_eq!(
        dispatch(&["Root", "Terminal"], CMD_K).as_deref(),
        Some(Clear.name())
    );
    assert_eq!(
        dispatch(&["Root", "Terminal", "Input"], CMD_K).as_deref(),
        Some(ToggleCommandPalette.name())
    );
    assert_eq!(
        dispatch(&["Root"], CMD_K).as_deref(),
        Some(ToggleCommandPalette.name())
    );
    assert_eq!(
        dispatch(&["Root", "HostExplorer"], CMD_K).as_deref(),
        Some(ToggleCommandPalette.name())
    );
}
