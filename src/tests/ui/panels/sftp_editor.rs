
use super::{
    PATH_PROBE, RELOAD_PROBE, Read, SERVER_PROBE, ServerIdentity, SftpEditorPanel, can_reload,
    ByteSearchMatcher, LargePageLineCollector, TextEncoding, encode_large_line,
    encode_large_search_pattern, large_at_bottom, large_page_sizes, language_for,
    language_for_shebang, open_after_host, parse_goto, published_large_pages,
    split_large_page_lines,
};

/// 编辑页开在打开它的那个会话标签页后面，关掉它要落回那一页。
///
/// 线上场景：开着 A、B 两台服务器，从 A 的 SFTP 栏双击一个文件。旧行为把
/// 编辑页追加到标签条末尾（B 后面），关掉时 Dock 激活右边那一页（没有就往
/// 左夹），落回的是 B —— 用户要的是回到 A。这里把两半都钉住：插在 A 后面，
/// 关之前先把 A 翻到前面。
#[gpui_kit::test]
fn editor_tab_opens_and_closes_around_its_host(cx: &mut gpui_kit::TestAppContext) {
    use crate::ui::panels::TerminalPanel;
    use gpui_kit::component::dock::{
        DockArea, DockPlacement, DockSkin, PaneRef, PanelId, panel_handle,
    };
    use gpui_kit::{
        AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
        Window, div,
    };

    struct Harness {
        dock_area: Entity<DockArea>,
        host: Entity<TerminalPanel>,
        other: Entity<TerminalPanel>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.dock_area.clone())
        }
    }

    cx.update(gpui_kit::init);
    let (harness, cx) = cx.add_window_view(|window, cx| {
        let (dock_area, _skin) = DockSkin::dock_area("editor-tab-order", Some(1), window, cx);
        let host = TerminalPanel::new_detached(dock_area.downgrade(), window, cx);
        let other = TerminalPanel::new_detached(dock_area.downgrade(), window, cx);
        dock_area.update(cx, |area, cx| {
            area.add_panel_view(
                panel_handle(host.clone()),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
            area.add_panel_view(
                panel_handle(other.clone()),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
        });
        Harness {
            dock_area,
            host,
            other,
        }
    });
    let (dock_area, host, other) = harness.read_with(cx, |harness, _| {
        (
            harness.dock_area.clone(),
            harness.host.clone(),
            harness.other.clone(),
        )
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let editor = cx.update(|_, cx| cx.new(|cx| SftpEditorPanel::new_detached(None, cx)));
    let editor_id = PanelId::from(editor.entity_id());
    cx.update(|window, cx| {
        // 模拟 SFTP 事件订阅：宿主仍在 `Entity::update` 借用时请求打开编辑页。
        // 挂载必须延后，否则 Dock 重排回读宿主会触发 GPUI 的实体重复借用 panic。
        host.update(cx, |_, cx| {
            open_after_host(
                &dock_area.downgrade(),
                PanelId::from(host.entity_id()),
                editor.clone(),
                window,
                cx,
            );
        });
        window.draw(cx).clear(cx);
    });

    // 中心区那个标签组里的顺序与显示中的那一页。
    let tabs = |cx: &mut gpui_kit::VisualTestContext| {
        dock_area.read_with(cx, |area, _| {
            let tree = area.layout(DockPlacement::Center).expect("中心区有布局树");
            let node = tree
                .find_panel_node(PanelId::from(host.entity_id()))
                .expect("宿主还在 Dock 里");
            let PaneRef::Tabs { panels, active_ix } = tree.find_node(node).unwrap().kind() else {
                panic!("宿主应该在一个标签组里")
            };
            (panels.to_vec(), panels[active_ix])
        })
    };

    let (panels, active) = tabs(cx);
    assert_eq!(
        panels,
        vec![
            PanelId::from(host.entity_id()),
            editor_id,
            PanelId::from(other.entity_id()),
        ],
        "编辑页应该紧跟在宿主后面，不是所有标签页的末尾"
    );
    assert_eq!(active, editor_id, "新开的编辑页要显示在最前");

    // 无改动直接关。关闭挪到帧末执行，所以要再走一帧。
    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| editor.close_now(window, cx));
        window.draw(cx).clear(cx);
    });

    let (panels, active) = tabs(cx);
    assert_eq!(
        panels,
        vec![
            PanelId::from(host.entity_id()),
            PanelId::from(other.entity_id()),
        ],
        "编辑页应该从标签条里消失"
    );
    assert_eq!(
        active,
        PanelId::from(host.entity_id()),
        "关掉编辑页要落回打开它的那一页，而不是下一台服务器"
    );
}

/// 一具画在窗口里的空壳编辑页：不读不写，但工具栏照常画。
fn drawn_editor(
    cx: &mut gpui_kit::TestAppContext,
    server: Option<ServerIdentity>,
) -> (
    gpui_kit::Entity<gpui_kit::component::Root>,
    &mut gpui_kit::VisualTestContext,
) {
    cx.update(gpui_kit::init);
    let (root, cx) = cx.add_window_view(|window, cx| {
        use gpui_kit::AppContext as _;
        let editor = cx.new(|cx| {
            let mut editor = SftpEditorPanel::new_detached(None, cx);
            editor.server = server;
            editor
        });
        gpui_kit::component::Root::new(editor, window, cx)
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (root, cx)
}

/// 工具栏左端画着这份文件所属的服务器（名字 + 地址）—— 几台机器各开一份
/// 文件时，光看路径分不出是谁家的 `/etc/hosts`。
#[gpui_kit::test]
fn toolbar_shows_the_server_the_file_belongs_to(cx: &mut gpui_kit::TestAppContext) {
    let (_root, cx) = drawn_editor(
        cx,
        Some(ServerIdentity {
            name: "web-01".into(),
            address: "root@10.0.1.11".into(),
        }),
    );
    assert!(
        cx.debug_bounds(SERVER_PROBE).is_some(),
        "工具栏上没有服务器标识"
    );
}

/// 没有服务器可标（测试空壳）时退回铅笔那一格，不画空标识。
#[gpui_kit::test]
fn toolbar_without_a_server_keeps_the_pencil(cx: &mut gpui_kit::TestAppContext) {
    let (_root, cx) = drawn_editor(cx, None);
    assert!(
        cx.debug_bounds(SERVER_PROBE).is_none(),
        "没有服务器却画出了标识"
    );
}

/// 点路径复制到的是完整远端路径，不是文件名 —— 这条行为已上线，
/// 钉住防回归（改工具栏时最容易把这一格的点击弄丢）。
#[gpui_kit::test]
fn clicking_the_path_copies_the_full_remote_path(cx: &mut gpui_kit::TestAppContext) {
    let (_root, cx) = drawn_editor(cx, None);
    let path = cx.debug_bounds(PATH_PROBE).expect("工具栏上没有路径");
    cx.simulate_click(path.center(), gpui_kit::Modifiers::none());
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("/tmp/detached.conf"));
}

/// 工具栏编码键旁边有重载按钮：远端被别人改过时重新读这份文件。
/// 改工具栏时最容易把这一格弄丢，钉住它在。
#[gpui_kit::test]
fn toolbar_has_a_reload_button(cx: &mut gpui_kit::TestAppContext) {
    let (_root, cx) = drawn_editor(cx, None);
    assert!(
        cx.debug_bounds(RELOAD_PROBE).is_some(),
        "工具栏上没有重载按钮"
    );
}

/// 重载的闸门：正在读、正在存时不能点（存盘那一下重读会把正要写回的正文
/// 顶掉）；读失败反而要能点 —— 那是重试入口，灰掉它用户就没路可走了。
#[test]
fn reload_is_blocked_while_reading_or_saving() {
    assert!(!can_reload(&Read::Pending, false));
    assert!(!can_reload(&Read::Ready, true));
    assert!(can_reload(&Read::Ready, false));
    assert!(can_reload(&Read::Failed("boom".into()), false));
}

#[test]
fn maps_by_extension() {
    assert_eq!(language_for("main.rs").as_deref(), Some("rust"));
    assert_eq!(language_for("deploy.sh").as_deref(), Some("bash"));
    assert_eq!(language_for("app.py").as_deref(), Some("python"));
    assert_eq!(language_for("server.go").as_deref(), Some("go"));
    assert_eq!(language_for("index.tsx").as_deref(), Some("tsx"));
    assert_eq!(language_for("query.sql").as_deref(), Some("sql"));
}

#[test]
fn extension_match_is_case_insensitive() {
    assert_eq!(language_for("Config.TOML").as_deref(), Some("toml"));
    assert_eq!(language_for("Data.YAML").as_deref(), Some("yaml"));
}

#[test]
fn maps_special_names() {
    assert_eq!(language_for("Makefile").as_deref(), Some("make"));
    assert_eq!(language_for(".bashrc").as_deref(), Some("bash"));
    assert_eq!(language_for(".zshrc").as_deref(), Some("bash"));
    assert_eq!(language_for("CMakeLists.txt").as_deref(), Some("cmake"));
}

#[test]
fn unknown_falls_back_to_plain() {
    assert_eq!(language_for("README"), None);
    assert_eq!(language_for("notes.unknownext"), None);
    assert_eq!(language_for("archive.tar.gz"), None);
    // 无扩展名、无特例：交给 shebang 兜底，不硬猜。
    assert_eq!(language_for("run"), None);
}

/// 行跳转框认 VSCode 那几种写法；行、列都是人读的 1 起数，换成编辑器要的
/// 0 起数时不能差一位。
#[test]
fn parse_goto_accepts_vscode_forms() {
    use gpui_kit::component::input::Position;

    assert_eq!(parse_goto("125", 1000), Some(Position::new(124, 0)));
    assert_eq!(parse_goto("125:7", 1000), Some(Position::new(124, 6)));
    assert_eq!(parse_goto(":125", 1000), Some(Position::new(124, 0)));
    assert_eq!(parse_goto("  125  ", 1000), Some(Position::new(124, 0)));
    assert_eq!(parse_goto("1", 1), Some(Position::new(0, 0)));
}

/// 越界的行号夹到末行（`9999` 想去的是文件结尾），解析不动的留给人改，
/// 不跳也不关框 —— 静悄悄关掉像是"跳了但没动"。
#[test]
fn parse_goto_clamps_out_of_range_lines_and_rejects_non_numbers() {
    use gpui_kit::component::input::Position;

    assert_eq!(parse_goto("9999", 10), Some(Position::new(9, 0)));
    assert_eq!(parse_goto("0", 10), Some(Position::new(0, 0)));
    assert_eq!(parse_goto("", 10), None);
    assert_eq!(parse_goto("   ", 10), None);
    assert_eq!(parse_goto("abc", 10), None);
    assert_eq!(parse_goto("12:abc", 10), None);
    assert_eq!(parse_goto("-3", 10), None);
}

#[test]
fn large_page_split_keeps_lf_and_crlf_line_content() {
    assert_eq!(
        split_large_page_lines(b"one\r\ntwo\nthree", true),
        vec![b"one".to_vec(), b"two".to_vec(), b"three".to_vec()]
    );
    assert_eq!(split_large_page_lines(b"", true), vec![Vec::<u8>::new()]);
    assert_eq!(
        split_large_page_lines(b"one\n", false),
        vec![b"one".to_vec()]
    );
    assert_eq!(
        split_large_page_lines(b"one\n", true),
        vec![b"one".to_vec(), Vec::<u8>::new()]
    );
}

#[test]
fn large_page_collector_caps_a_single_line_and_keeps_following_rows() {
    let mut collector = LargePageLineCollector::new();
    let mut input = vec![b'x'; super::LARGE_LINE_DISPLAY_LIMIT + 9];
    input.extend_from_slice(b"\nnext\n");
    collector.push(&input[..super::LARGE_PAGE_MAX_BYTES.min(input.len())]);
    collector.push(&input[super::LARGE_PAGE_MAX_BYTES.min(input.len())..]);

    let lines = collector.finish(true);
    assert_eq!(lines.len(), 3);
    assert!(lines[0].truncated);
    assert_eq!(lines[0].bytes.len(), super::LARGE_LINE_DISPLAY_LIMIT);
    assert_eq!(lines[1].bytes, b"next");
    assert!(lines[2].bytes.is_empty());
}

#[test]
fn large_follow_uses_gpui_negative_scroll_offsets() {
    assert!(large_at_bottom(gpui_kit::px(-798.), gpui_kit::px(800.)));
    assert!(!large_at_bottom(gpui_kit::px(-600.), gpui_kit::px(800.)));
}

#[test]
fn large_index_publishes_complete_pages_before_the_scan_finishes() {
    assert_eq!(published_large_pages(&[0], true), 0);
    assert_eq!(published_large_pages(&[0, 512], true), 1);
    assert_eq!(published_large_pages(&[0, 512], false), 2);

    let partial = large_page_sizes(&[0, 512], 129, true);
    assert_eq!(partial.len(), 1);
    assert_eq!(partial[0].height, super::LARGE_PAGE_HEIGHT);

    let complete = large_page_sizes(&[0, 512], 129, false);
    assert_eq!(complete.len(), 2);
    assert_eq!(complete[0].height, super::LARGE_PAGE_HEIGHT);
    assert_eq!(complete[1].height, super::LARGE_LINE_HEIGHT);
}

#[test]
fn large_line_encoding_keeps_utf8_bom_only_on_first_line() {
    assert_eq!(
        encode_large_line("first", TextEncoding::Utf8Bom, 0),
        Some(vec![0xEF, 0xBB, 0xBF, b'f', b'i', b'r', b's', b't'])
    );
    assert_eq!(
        encode_large_line("second", TextEncoding::Utf8Bom, 1),
        Some(b"second".to_vec())
    );
}

#[test]
fn large_search_matches_across_read_chunks_without_retaining_the_line() {
    let pattern = encode_large_search_pattern("error-42", TextEncoding::Utf8)
        .expect("搜索词应该能编码");
    let mut matcher = ByteSearchMatcher::new(&pattern);
    for byte in b"prefix error-42 suffix" {
        matcher.push(*byte);
    }
    assert!(matcher.is_match(), "跨块输入中的关键字应该被匹配");
}

#[test]
fn large_search_uses_the_selected_encoding_and_strips_utf8_bom_from_the_query() {
    let pattern = encode_large_search_pattern("日志", TextEncoding::Utf8Bom)
        .expect("UTF-8 BOM 搜索词应该能编码");
    assert!(pattern.matches("前缀日志后缀".as_bytes()));
    assert!(!pattern.bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
}

#[test]
fn shebang_detects_interpreters() {
    assert_eq!(language_for_shebang("#!/bin/bash").as_deref(), Some("bash"));
    assert_eq!(
        language_for_shebang("#!/bin/sh -e").as_deref(),
        Some("bash")
    );
    assert_eq!(
        language_for_shebang("#!/usr/bin/env python3").as_deref(),
        Some("python")
    );
    assert_eq!(
        language_for_shebang("#!/usr/bin/env node").as_deref(),
        Some("javascript")
    );
    assert_eq!(language_for_shebang("not a shebang"), None);
    assert_eq!(language_for_shebang("#!/unknown/thing"), None);
}

/// 编辑器内「未保存改动对比」零网络请求对比加载快照与草稿，并支持逐块还原。
#[gpui_kit::test]
fn unsaved_diff_mode_draws_seam_and_reverts_hunk(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;

    cx.update(gpui_kit::init);
    let mut editor_holder = None;
    let (_root, cx) = cx.add_window_view(|window, cx| {
        let editor = cx.new(|cx| SftpEditorPanel::new_detached(None, cx));
        editor_holder = Some(editor.clone());
        gpui_kit::component::Root::new(editor, window, cx)
    });
    let editor_panel = editor_holder.expect("editor created");

    let snapshot = "worker_processes auto;\nworker_connections 4096;\npid /run/nginx.pid;\n";
    let draft = "worker_processes auto;\nworker_connections 8192;\npid /run/nginx.pid;\n";

    cx.update(|window, cx| {
        editor_panel.update(cx, |this, cx| {
            this.bytes = Some(snapshot.as_bytes().to_vec());
            this.install_text(snapshot.to_string(), window, cx);
            let input = this.editor.clone().expect("editor installed");
            input.update(cx, |state, cx| {
                state.set_value(draft.to_string(), window, cx);
            });
            this.dirty = true;
            this.toggle_unsaved_diff(window, cx);
        });
        window.draw(cx).clear(cx);
    });

    editor_panel.read_with(cx, |this, _| {
        assert!(this.diff_open, "应处于未保存改动对比视图");
        assert_eq!(this.diff_changes.len(), 1);
        assert_eq!(this.diff_stats, (1, 1));
    });

    cx.update(|window, cx| {
        editor_panel.update(cx, |this, cx| {
            this.revert_unsaved_hunk(0, window, cx);
        });
        window.draw(cx).clear(cx);
    });

    editor_panel.read_with(cx, |this, cx| {
        assert!(!this.dirty, "唯一改动块还原后应清除未保存状态");
        assert!(this.diff_changes.is_empty());
        let text = this
            .editor
            .as_ref()
            .expect("editor exists")
            .read(cx)
            .value()
            .to_string();
        assert_eq!(text, snapshot);
    });
}
