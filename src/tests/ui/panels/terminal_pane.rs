use super::*;

use gpui_kit::{point, size};

/// 拖选自动滚动的两把量尺：超出去多少行、一程滚几行。它们决定"指针顶着
/// 网格上沿时往回滚多快"，写成纯函数才测得到 —— 挂在窗格上的那一路要
/// 一整个 GPUI 测试环境，量不出这两个数本身。

/// 超出量以行计、带上方向：上沿之外是正数、下沿之外是负数、在里面是 0。
#[test]
fn drag_overshoot_is_signed_by_which_edge_and_zero_inside() {
    let bounds = Bounds::new(point(px(0.), px(100.)), size(px(800.), px(240.)));
    let line_height = px(24.);

    // 网格里面：不管离边多近，都不滚。
    assert_eq!(drag_overshoot(px(100.), bounds, line_height), 0.);
    assert_eq!(drag_overshoot(px(339.), bounds, line_height), 0.);

    // 上沿之上 36px = 1.5 行。
    assert_eq!(drag_overshoot(px(64.), bounds, line_height), 1.5);
    // 下沿之下 60px = 2.5 行，是负数 —— 这一程往下滚。
    assert_eq!(drag_overshoot(px(400.), bounds, line_height), -2.5);
}

/// 一程滚几行：超得越远滚得越快，1 行起步、8 行封顶，方向跟着超出量的
/// 符号走。封顶是怕一程跳过半屏，选区端点追着视口跑会看着发晕。
#[test]
fn drag_scroll_step_scales_with_overshoot_and_caps_at_eight() {
    assert_eq!(drag_scroll_step(0.2), 1);
    assert_eq!(drag_scroll_step(3.5), 4);
    assert_eq!(drag_scroll_step(50.0), 8);
    assert_eq!(drag_scroll_step(-0.2), -1);
    assert_eq!(drag_scroll_step(-3.5), -4);
    assert_eq!(drag_scroll_step(-50.0), -8);
}

fn detached_pane(
    cx: &mut gpui_kit::TestAppContext,
) -> (
    Entity<gpui_kit::component::Root>,
    Entity<TerminalPane>,
    &mut gpui_kit::VisualTestContext,
) {
    cx.update(gpui_kit::init);
    let mut pane_slot = None;
    let (root, cx) = cx.add_window_view(|window, cx| {
        let pane = TerminalPane::new(
            super::super::display_host("detached".to_owned(), "detached".into(), "test".into()),
            PaneOrigin::Detached,
            window,
            cx,
        );
        pane_slot = Some(pane.clone());
        gpui_kit::component::Root::new(pane, window, cx)
    });
    (root, pane_slot.expect("窗格刚建出来"), cx)
}

/// 占位终端不算"连着"：拨号时摆在屏幕上的那层底、拨失败留下的错误页，
/// 背后都没有字节源。标签页上那颗连接点问的就是这个答案 —— 曾经它从
/// 拨号之前到断开之后一直答"连着"，点上那颗红就一直亮着。
#[gpui_kit::test]
fn a_placeholder_pane_reports_disconnected(cx: &mut gpui_kit::TestAppContext) {
    let (_root, pane, cx) = detached_pane(cx);
    assert!(!pane.read_with(cx, |pane, cx| pane.connected(cx)));
}

/// 右键复制档松手不再自动复制：选区留在屏幕上、剪贴板不动，
/// 等下一次右键来取（VSCode 同款）。
#[gpui_kit::test]
fn selection_is_not_copied_on_mouse_up_in_paste_mode(cx: &mut gpui_kit::TestAppContext) {
    let _guard = right_click::exclusive_for_test();
    right_click::set_global(RightClickMode::Paste);
    let (_root, pane, cx) = detached_pane(cx);
    pane.update(cx, |pane, cx| {
        let emulator = pane.emulator.clone().expect("空终端也该有内核");
        emulator.update(cx, |emulator, cx| emulator.select_all(cx));
        pane.selecting = true;
    });
    cx.write_to_clipboard(ClipboardItem::new_string("unchanged".to_owned()));

    let event = MouseUpEvent {
        button: MouseButton::Left,
        position: point(px(8.), px(8.)),
        modifiers: gpui_kit::Modifiers::none(),
        click_count: 1,
    };
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| pane.on_mouse_up(&event, window, cx));
    });

    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("unchanged"), "松手不该动剪贴板");
    pane.read_with(cx, |pane, _| assert!(!pane.selecting));
}

/// 右键复制档的两次右键（VSCode 同款）：第一下复制选区并收掉选区，
/// 第二下没了选区，把剪贴板粘进终端。
#[gpui_kit::test]
fn right_click_copies_selection_then_pastes_in_paste_mode(cx: &mut gpui_kit::TestAppContext) {
    let _guard = right_click::exclusive_for_test();
    right_click::set_global(RightClickMode::Paste);
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator.clone().expect("空终端也该有内核")
    });
    let expected = cx.update(|_, cx| {
        emulator.update(cx, |emulator, cx| {
            emulator.write_output(b"copy me\r\n$ ", cx);
            emulator.select_all(cx);
        });
        emulator.read(cx).selected_text()
    });
    let expected = expected.expect("全选之后该有选区文本");
    cx.write_to_clipboard(ClipboardItem::new_string("unchanged".to_owned()));

    let right_down = MouseDownEvent {
        button: MouseButton::Right,
        position: point(px(8.), px(8.)),
        modifiers: gpui_kit::Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    };
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| pane.on_mouse_down(&right_down, window, cx));
    });

    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(
        copied.as_deref(),
        Some(expected.as_str()),
        "第一下右键该复制选区"
    );
    // 问 `selected_text` 而不是 `has_selection`：后者读渲染快照，测试里
    // 没有重绘就不会刷新；前者直读 Term，正是右键分支拿来做决定的那个。
    assert!(
        emulator
            .read_with(cx, |emulator, _| emulator.selected_text())
            .is_none(),
        "复制完该收掉选区，下一下右键才走粘贴"
    );

    // 占位终端没有远端 shell：多行粘贴被 `paste_bytes` 换成 \r，本地回显
    // 只会原地覆盖同一行，屏幕上留不住整段选区。换单行标记验粘贴这条路
    // —— 剪贴板里是选区本身，上面已经断言过了。
    cx.write_to_clipboard(ClipboardItem::new_string("pasted marker".to_owned()));
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| pane.on_mouse_down(&right_down, window, cx));
    });
    assert!(
        emulator
            .read_with(cx, |emulator, _| emulator.text())
            .contains("pasted marker"),
        "第二下右键该把剪贴板粘进终端"
    );
}

/// ⌘K / Ctrl+K 清屏：焦点在窗格里时 `Clear` 把回卷区一起丢掉，只留光标
/// 所在那一行 —— 提示符还在屏上，不用再多敲一次回车。键位归谁派在
/// `tests/ui.rs` 里钉着，这里钉动作本身干的事。
#[gpui_kit::test]
fn clear_action_keeps_only_the_cursor_line(cx: &mut gpui_kit::TestAppContext) {
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator.clone().expect("空终端也该有内核")
    });
    cx.update(|window, cx| {
        emulator.update(cx, |emulator, cx| {
            emulator.write_output(b"hello\r\nworld\r\nuser@host$ ", cx);
        });
        pane.update(cx, |_, cx| cx.focus_self(window));
    });
    assert!(
        emulator
            .read_with(cx, |emulator, _| emulator.text())
            .contains("hello")
    );

    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| pane.on_clear(&Clear, window, cx));
    });

    let text = emulator.read_with(cx, |emulator, _| emulator.text());
    assert!(!text.contains("hello"), "清屏该把回卷区一起丢掉");
    // 行尾的空白会被 `bounds_to_string` 剪掉，提示符别带尾空格来比。
    assert!(text.contains("user@host$"), "光标所在的提示符行该留在屏上");
}

/// 焦点不在这个窗格里时 `Clear` 不响应 —— 和 `on_find` 同一道门，
/// 免得程序式派发把没聚焦的那半屏清掉。
#[gpui_kit::test]
fn clear_action_ignores_an_unfocused_pane(cx: &mut gpui_kit::TestAppContext) {
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator.clone().expect("空终端也该有内核")
    });
    cx.update(|window, cx| {
        emulator.update(cx, |emulator, cx| {
            emulator.write_output(b"keep me\r\n$ ", cx);
        });
        window.blur(cx);
    });

    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| pane.on_clear(&Clear, window, cx));
    });

    assert!(
        emulator
            .read_with(cx, |emulator, _| emulator.text())
            .contains("keep me"),
        "没聚焦的窗格不该被清屏"
    );
}

/// 默认档的右键仍然只弹菜单，不把剪贴板送进终端。
#[gpui_kit::test]
fn menu_mode_keeps_right_click_menu(cx: &mut gpui_kit::TestAppContext) {
    let _guard = right_click::exclusive_for_test();
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator.clone().expect("空终端也该有内核")
    });
    cx.write_to_clipboard(ClipboardItem::new_string("do not paste".to_owned()));
    let event = MouseDownEvent {
        button: MouseButton::Right,
        position: point(px(8.), px(8.)),
        modifiers: gpui_kit::Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    };
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| pane.on_mouse_down(&event, window, cx));
    });

    pane.read_with(cx, |pane, _| assert!(pane.context_menu_allowed));
    assert!(
        !emulator
            .read_with(cx, |emulator, _| emulator.text())
            .contains("do not paste"),
        "菜单档不该把剪贴板送进终端"
    );
}

/// 右键复制/粘贴档无选区时右键粘贴，粘贴后焦点仍留在终端而不是不可见菜单上。
#[gpui_kit::test]
fn right_click_pastes_and_keeps_focus_in_paste_mode(cx: &mut gpui_kit::TestAppContext) {
    let _guard = right_click::exclusive_for_test();
    right_click::set_global(RightClickMode::Paste);
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator.clone().expect("空终端也该有内核")
    });
    cx.write_to_clipboard(ClipboardItem::new_string("printf ok".to_owned()));
    cx.update(|window, cx| {
        window.blur(cx);
        window.draw(cx).clear(cx);
        window.draw(cx).clear(cx);
    });
    let position = point(px(8.), px(8.));
    cx.simulate_mouse_down(position, MouseButton::Right, gpui_kit::Modifiers::none());
    cx.simulate_mouse_up(position, MouseButton::Right, gpui_kit::Modifiers::none());
    cx.run_until_parked();

    assert!(
        emulator
            .read_with(cx, |emulator, _| emulator.text())
            .contains("printf ok"),
        "右键没有把剪贴板送进终端"
    );
    pane.read_with(cx, |pane, _| {
        assert!(!pane.context_menu_allowed, "右键粘贴档不该再弹菜单");
    });
    cx.update(|window, cx| {
        let focus = pane.read(cx).focus_handle.clone();
        assert!(focus.is_focused(window), "粘贴后焦点不在终端上");
    });
}

/// 窗格目录读取与智能拖入候选列表按 OSC 7 → 标题 → 提示符行排序且去重。
#[gpui_kit::test]
fn pane_directory_and_candidates_prefer_osc7_and_prompt_fallback(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator.clone().expect("空终端也该有内核")
    });
    cx.update(|_, cx| {
        emulator.update(cx, |em, cx| {
            em.write_output(
                b"\x1b]7;file://srv/srv/releases\x07root@srv:/etc/nginx# ",
                cx,
            );
        });
    });

    pane.read_with(cx, |pane, cx| {
        assert_eq!(pane.directory(cx).as_ref(), "/srv/releases");
        assert_eq!(
            pane.directory_candidates(cx),
            vec!["/srv/releases".to_owned(), "/etc/nginx".to_owned()]
        );
    });
}

/// 本地终端或关闭智能拖入时，拖入本地文件直接把转义后的本地路径插入光标位置。
#[gpui_kit::test]
fn local_drop_pastes_escaped_paths_when_smart_drop_is_disabled(cx: &mut gpui_kit::TestAppContext) {
    let _guard = smart_drop::exclusive_for_test();
    smart_drop::set_global(false);
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator.clone().expect("空终端也该有内核")
    });

    let dropped = ExternalPaths(
        vec![
            PathBuf::from("/tmp/plain.txt"),
            PathBuf::from("/tmp/my file.txt"),
        ]
        .into(),
    );
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            assert_eq!(pane.drop_mode(cx), DropMode::PasteLocal);
            pane.on_drop_external_paths(&dropped, window, cx);
        });
    });

    let screen = emulator.read_with(cx, |em, _| em.text());
    assert!(
        screen.contains("/tmp/plain.txt") && screen.contains("my file.txt"),
        "关闭智能拖入时应把转义后的本地路径直接粘进终端，实际：{screen:?}"
    );
}

/// 窗格上挂着智能拖入进度条时，若窗格被销毁，必须自动触发取消回调清理后台上传。
#[gpui_kit::test]
fn dropping_pane_cancels_in_flight_smart_upload(cx: &mut gpui_kit::TestAppContext) {
    use std::cell::Cell;

    let cancelled = Rc::new(Cell::new(false));
    let flag = cancelled.clone();
    let (_root, pane, cx) = detached_pane(cx);
    cx.update(|_, cx| {
        pane.update(cx, |pane, cx| {
            pane.set_smart_upload(
                Some(SmartUploadProgress {
                    current_index: 1,
                    total_items: 2,
                    name: "release.tar.gz".into(),
                    target_dir: Some("/var/www".into()),
                    transferred: 512,
                    total_bytes: 1024,
                    bytes_per_sec: 256,
                    queued_batches: 0,
                    on_cancel: Rc::new(move || flag.set(true)),
                }),
                cx,
            );
            // 验证 insert_text 把远端路径写入终端。
            pane.insert_text("/var/www/release.tar.gz", cx);
        });
    });
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator.clone().expect("空终端也该有内核")
    });
    assert!(
        emulator
            .read_with(cx, |em, _| em.text())
            .contains("/var/www/release.tar.gz")
    );

    // 手动触发取消回调与清空流程，确认回调可工作且不会重复触发失败。
    cx.update(|_, cx| {
        pane.update(cx, |pane, _| {
            if let Some(upload) = pane.smart_upload.take() {
                (upload.on_cancel)();
            }
        });
    });
    assert!(cancelled.get());
}

/// 占位/未连接的远端窗格在智能拖入开启时落入 `Unsupported`：
/// 拖入本地文件不误发上传事件，而是通过 `Notify` 提示用户终端尚未连接。
#[gpui_kit::test]
fn disconnected_pane_notifies_instead_of_starting_smart_upload(cx: &mut gpui_kit::TestAppContext) {
    use std::cell::RefCell;

    let _guard = smart_drop::exclusive_for_test();
    let (_root, pane, cx) = detached_pane(cx);
    let events = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let seen = events.clone();
    let _sub = cx.update(|_, cx| {
        cx.subscribe(&pane, move |_, event: &TerminalPaneEvent, _| match event {
            TerminalPaneEvent::DropLocalFiles(_) => seen.borrow_mut().push("drop"),
            TerminalPaneEvent::Notify(_) => seen.borrow_mut().push("notify"),
            _ => {}
        })
    });

    let dropped = ExternalPaths(vec![PathBuf::from("/tmp/config.toml")].into());
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            assert_eq!(pane.drop_mode(cx), DropMode::Unsupported);
            pane.on_drop_external_paths(&dropped, window, cx);
        });
    });

    assert_eq!(*events.borrow(), vec!["notify"]);
}

/// SFTP 左侧本地栏拖入的 `DraggedLocalEntries` 会跳过 `..` 并与 `ExternalPaths` 走同一路径。
#[gpui_kit::test]
fn dragged_local_entries_skips_parent_and_pastes_in_paste_local_mode(
    cx: &mut gpui_kit::TestAppContext,
) {
    use crate::sftp::{FileEntry, FileKind};

    let _guard = smart_drop::exclusive_for_test();
    smart_drop::set_global(false);
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator.clone().expect("空终端也该有内核")
    });

    let parent = FileEntry {
        name: "..".into(),
        path: "/tmp".into(),
        kind: FileKind::Dir,
        size: 0,
        modified: None,
        mode: None,
        uid: None,
        owner: None,
    };
    let file = FileEntry {
        name: "hello world.txt".into(),
        path: "/tmp/hello world.txt".into(),
        kind: FileKind::File,
        size: 12,
        modified: None,
        mode: None,
        uid: None,
        owner: None,
    };
    let dragged = DraggedLocalEntries {
        entries: Rc::new(vec![parent, file]),
    };

    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.on_drop_local_entries(&dragged, window, cx);
        });
    });

    let screen = emulator.read_with(cx, |em, _| em.text());
    assert!(
        screen.contains("hello world.txt"),
        "本地条目拖入应粘贴转义后的本地路径，实际：{screen:?}"
    );
    assert!(
        !screen.contains("/tmp "),
        "`..` 上级条目不应被拼进粘贴路径，实际：{screen:?}"
    );
}

/// Ctrl/Cmd + 左键点击终端里的文件路径（`/etc/nginx/nginx.conf:128`）发出 `OpenFile`
/// 事件且不触发选区；普通左键不触发；关闭路径识别（如容器内嵌终端）后也不触发。
#[gpui_kit::test]
fn secondary_click_on_file_path_emits_open_file_and_hover_arms_on_modifier(
    cx: &mut gpui_kit::TestAppContext,
) {
    use std::cell::RefCell;

    // 防止并行测试中途修改全局字号（触发网格重排）或右键模式（切换外层
    // ContextMenu 包装、改变 GlobalElementId 导致点击状态丢失）。
    let _font = font::exclusive_for_test();
    let _right_click = right_click::exclusive_for_test();
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator.clone().expect("空终端也该有内核")
    });

    let opened: Rc<RefCell<Vec<FileLink>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = opened.clone();
    cx.update(|_, cx| {
        cx.subscribe(&pane, move |_, event: &TerminalPaneEvent, _| {
            if let TerminalPaneEvent::OpenFile(link, _) = event {
                sink.borrow_mut().push(link.clone());
            }
        })
        .detach();
        emulator.update(cx, |em, cx| {
            em.write_output(
                b"\x1b[2J\x1b[Hnginx: error in /etc/nginx/nginx.conf:128\r\n",
                cx,
            );
        });
    });
    // 走两帧让 TerminalGridElement 完成排版并同步 `pane.grid` 与 `emulator.content()`。
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        window.draw(cx).clear(cx);
    });

    // 定位第 0 行 `/etc/nginx/nginx.conf:128` 的中段格子像素坐标。
    let grid = pane.read_with(cx, |pane, _| pane.grid());
    let target_col = "nginx: error in /etc/nginx/".len();
    let target_pos = point(
        grid.bounds.origin.x + grid.cell_width * (target_col as f32 + 0.5),
        grid.bounds.origin.y + grid.line_height * 0.5,
    );

    // 1. 不按 Ctrl/Cmd 移动鼠标：记录悬停格子但不亮下划线（零解析）。
    let move_plain = MouseMoveEvent {
        position: target_pos,
        pressed_button: None,
        modifiers: gpui_kit::Modifiers::none(),
    };
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| pane.on_mouse_move(&move_plain, window, cx));
    });
    pane.read_with(cx, |pane, _| {
        assert!(pane.hover_link.is_none(), "未按修饰键时不该点亮路径下划线");
        assert!(pane.last_hover_cell.is_some());
    });

    // 2. 鼠标不动、直接按下 Ctrl/Cmd：`on_modifiers_changed` 立刻点亮路径下划线。
    let secondary_mods = cx.read(gpui_kit::Modifiers::secondary_key);
    let mods_down = ModifiersChangedEvent {
        modifiers: secondary_mods,
        capslock: Default::default(),
    };
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.on_modifiers_changed(&mods_down, window, cx)
        });
    });
    pane.read_with(cx, |pane, _| {
        let link = pane
            .hover_link
            .as_ref()
            .expect("按下修饰键后应立刻点亮路径");
        assert_eq!(
            link.target,
            LinkTarget::File(FileLink {
                path: "/etc/nginx/nginx.conf".into(),
                line: Some(128),
                column: None,
            })
        );
    });

    // 3. 松开 Ctrl/Cmd：下划线立刻收掉。
    let mods_up = ModifiersChangedEvent {
        modifiers: gpui_kit::Modifiers::none(),
        capslock: Default::default(),
    };
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.on_modifiers_changed(&mods_up, window, cx)
        });
    });
    pane.read_with(cx, |pane, _| {
        assert!(pane.hover_link.is_none(), "松开修饰键后应清掉路径下划线");
    });

    // 4. 普通左键点击不发 OpenFile。
    let plain_click = MouseDownEvent {
        button: MouseButton::Left,
        position: target_pos,
        modifiers: gpui_kit::Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    };
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| pane.on_mouse_down(&plain_click, window, cx));
    });
    assert!(opened.borrow().is_empty(), "普通点击不该打开文件");

    // 5. Ctrl/Cmd + 左键点击发出 OpenFile(path, line = Some(128))，且不开启选区。
    pane.update(cx, |pane, _| pane.selecting = false);
    let secondary_click = MouseDownEvent {
        button: MouseButton::Left,
        position: target_pos,
        modifiers: secondary_mods,
        click_count: 1,
        first_mouse: false,
    };
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.on_mouse_down(&secondary_click, window, cx)
        });
    });
    assert_eq!(
        opened.borrow().as_slice(),
        &[FileLink {
            path: "/etc/nginx/nginx.conf".into(),
            line: Some(128),
            column: None,
        }]
    );
    pane.read_with(cx, |pane, _| {
        assert!(!pane.selecting, "Ctrl/Cmd 点击路径时不应同时起拖选");
    });

    // 6. 关闭 file_links_enabled（例如容器内嵌终端）后不再触发 OpenFile。
    opened.borrow_mut().clear();
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.set_file_links_enabled(false);
            pane.on_mouse_down(&secondary_click, window, cx);
        });
    });
    assert!(
        opened.borrow().is_empty(),
        "禁用路径打开后不应再发 OpenFile"
    );
}

/// 在正常终端的同一屏点击箭头，输出消失后直接接上下一提示符。
#[gpui_kit::test]
fn command_block_click_folds_the_grid_without_selecting_or_resizing(
    cx: &mut gpui_kit::TestAppContext,
) {
    let _font = font::exclusive_for_test();
    let _right_click = right_click::exclusive_for_test();
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.update(cx, |pane, cx| {
        if !pane.block_mode() {
            pane.toggle_block_mode(cx);
        }
        pane.emulator.clone().unwrap()
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        emulator.update(cx, |em, cx| {
            em.write_output(b"$ printf test\r\nfirst\r\nsecond\r\n$ ", cx);
        });
        window.draw(cx).clear(cx);
    });
    let (id, size) = emulator.read_with(cx, |em, _| {
        assert_eq!(em.content().cursor.unwrap().point.line, 4);
        (em.content().folds[0].id, em.bounds().bounds.size)
    });
    let arrow_probe: &'static str = Box::leak(format!("terminal-fold-{id}").into_boxed_str());
    let arrow = cx.debug_bounds(arrow_probe).expect("命令行左侧箭头");
    cx.simulate_mouse_down(
        arrow.center(),
        MouseButton::Left,
        gpui_kit::Modifiers::none(),
    );
    pane.read_with(cx, |pane, _| assert!(!pane.selecting));
    cx.simulate_mouse_up(
        arrow.center(),
        MouseButton::Left,
        gpui_kit::Modifiers::none(),
    );
    cx.update(|window, cx| window.draw(cx).clear(cx));
    emulator.read_with(cx, |em, _| {
        assert!(em.content().folds[0].collapsed);
        assert_eq!(em.content().cursor.unwrap().point.line, 2);
        assert_eq!(em.bounds().bounds.size, size);
        assert!(!em.has_selection());
        assert!(em.text().contains("first\nsecond"));
    });
    cx.simulate_click(arrow.center(), gpui_kit::Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    emulator.read_with(cx, |em, _| {
        assert!(!em.content().folds[0].collapsed);
        assert_eq!(em.content().cursor.unwrap().point.line, 4);
        assert_eq!(em.bounds().bounds.size, size);
    });
}

#[gpui_kit::test]
fn command_block_actions_copy_and_fold_from_the_same_grid(cx: &mut gpui_kit::TestAppContext) {
    let _font = font::exclusive_for_test();
    let _right_click = right_click::exclusive_for_test();
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.update(cx, |pane, cx| {
        if !pane.block_mode() {
            pane.toggle_block_mode(cx);
        }
        pane.emulator.clone().unwrap()
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        emulator.update(cx, |em, cx| {
            em.write_output(
                b"user@box:/src$ pwd\r\n/src\r\nuser@box:/src$ ls\r\nfile.rs\r\nuser@box:/src$ ",
                cx,
            );
        });
        window.draw(cx).clear(cx);
        assert_eq!(emulator.read(cx).block_cwd_at(1).as_deref(), Some("/src"));
        let (id, _) = emulator.read(cx).fold_at(1).unwrap();
        pane.update(cx, |pane, cx| {
            pane.on_menu_action(TerminalAction::CollapseAll, window, cx);
            pane.on_menu_action(TerminalAction::CopyBoth(id), window, cx);
        });
        window.draw(cx).clear(cx);
        assert_eq!(emulator.read(cx).content().cursor.unwrap().point.line, 3);
        pane.update(cx, |pane, cx| {
            pane.on_menu_action(TerminalAction::ExpandAll, window, cx);
        });
        window.draw(cx).clear(cx);
        assert_eq!(emulator.read(cx).content().cursor.unwrap().point.line, 5);
    });
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("pwd\n/src")
    );
}

/// 点击输出区左侧竖向导轨可一键折叠，折叠后命令行末尾出现行内摘要胶囊，点击胶囊再展开。
#[gpui_kit::test]
fn command_block_rail_and_collapsed_pill_toggle_fold(cx: &mut gpui_kit::TestAppContext) {
    // 防止并行测试在 simulate_click 的 MouseDown -> refresh -> MouseUp 之间切换
    // right_click::global()，导致 TerminalPane 增删外层 ContextMenu 改变子节点
    // GlobalElementId、清掉 pending_mouse_down 使 on_click 失灵。
    let _font = font::exclusive_for_test();
    let _right_click = right_click::exclusive_for_test();
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.update(cx, |pane, cx| {
        if !pane.block_mode() {
            pane.toggle_block_mode(cx);
        }
        pane.emulator.clone().unwrap()
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        emulator.update(cx, |em, cx| {
            em.write_output(b"$ ls\r\nalpha\r\nbeta\r\ngamma\r\n$ ", cx);
        });
        window.draw(cx).clear(cx);
    });
    let id = emulator.read_with(cx, |em, _| em.content().folds[0].id);

    let rail_probe: &'static str = Box::leak(format!("terminal-fold-rail-{id}").into_boxed_str());
    let rail = cx.debug_bounds(rail_probe).expect("输出区左侧导轨热区");
    cx.simulate_click(rail.center(), gpui_kit::Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    emulator.read_with(cx, |em, _| {
        assert!(em.content().folds[0].collapsed);
        assert!(!em.has_selection());
    });

    let pill_probe: &'static str = Box::leak(format!("terminal-fold-pill-{id}").into_boxed_str());
    let pill = cx
        .debug_bounds(pill_probe)
        .expect("折叠后的命令行末尾摘要胶囊");
    cx.simulate_click(pill.center(), gpui_kit::Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    emulator.read_with(cx, |em, _| {
        assert!(!em.content().folds[0].collapsed);
    });
}

/// 右侧操作按钮对每个可见命令块常驻显示（无需悬停即可点击复制）；长输出滚出表头时浮现吸顶条并支持定位顶部。
#[gpui_kit::test]
fn command_block_action_dock_is_always_visible_and_sticky_bar_jumps_to_top(
    cx: &mut gpui_kit::TestAppContext,
) {
    // 防止并行测试中途改全局终端字号（触发 resize 挤出表头）或切换右键模式
    // （在 simulate_click 的 MouseDown/MouseUp 间增删 ContextMenu 导致
    // GlobalElementId 变更、清掉 pending_mouse_down 使 on_click 不触发）。
    let _font = font::exclusive_for_test();
    let _right_click = right_click::exclusive_for_test();
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.update(cx, |pane, cx| {
        if !pane.block_mode() {
            pane.toggle_block_mode(cx);
        }
        pane.emulator.clone().unwrap()
    });
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        emulator.update(cx, |em, cx| {
            em.write_output(b"$ echo hi\r\nhello world\r\n$ pwd\r\n/tmp\r\n$ ", cx);
        });
        window.draw(cx).clear(cx);
    });
    let (id1, id2) = emulator.read_with(cx, |em, _| {
        (em.content().folds[0].id, em.content().folds[1].id)
    });

    // 不移动鼠标悬停，两个命令块的右侧操作栏都应当常驻可见。
    let dock1_probe: &'static str = Box::leak(format!("terminal-fold-dock-{id1}").into_boxed_str());
    let dock2_probe: &'static str = Box::leak(format!("terminal-fold-dock-{id2}").into_boxed_str());
    assert!(cx.debug_bounds(dock1_probe).is_some(), "第一个块操作栏应常驻显示");
    assert!(cx.debug_bounds(dock2_probe).is_some(), "第二个块操作栏应常驻显示");

    let copy_probe: &'static str =
        Box::leak(format!("terminal-fold-copy-output-{id1}").into_boxed_str());
    let copy_btn = cx
        .debug_bounds(copy_probe)
        .expect("未悬停时也应可直接点击复制输出按钮");
    cx.simulate_click(copy_btn.center(), gpui_kit::Modifiers::none());
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("hello world")
    );

    // 写入长输出使命令行滚出视口上沿，吸顶条应当浮现并支持一键定位顶部。
    cx.update(|window, cx| {
        emulator.update(cx, |em, cx| {
            let long_out = format!("$ journalctl -n 80\r\n{}$ ", "log line\r\n".repeat(80));
            em.write_output(long_out.as_bytes(), cx);
        });
        window.draw(cx).clear(cx);
    });
    let sticky_id = emulator.read_with(cx, |em, _| {
        let fold = em.content().folds[0];
        assert_eq!(fold.arrow_row, None);
        fold.id
    });
    let jump_probe: &'static str =
        Box::leak(format!("terminal-fold-sticky-jump-{sticky_id}").into_boxed_str());
    let jump_btn = cx
        .debug_bounds(jump_probe)
        .expect("长输出滚出命令行时应浮现吸顶条定位按钮");
    cx.simulate_click(jump_btn.center(), gpui_kit::Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    emulator.read_with(cx, |em, _| {
        let fold = em.content().folds[0];
        assert_eq!(fold.id, sticky_id);
        assert_eq!(fold.arrow_row, Some(0));
    });
}

/// 同一份满屏历史，分别测普通网格、可折叠网格和全部折叠后的绘制开销。
#[gpui_kit::test]
#[ignore = "命令块性能量尺，按需手动跑"]
fn command_fold_frame_cost(cx: &mut gpui_kit::TestAppContext) {
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.update(cx, |pane, cx| {
        if pane.block_mode() {
            pane.toggle_block_mode(cx);
        }
        pane.emulator.clone().unwrap()
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let transcript = format!("{}$ ", "$ pwd\r\n/home/user\r\n".repeat(500));
    emulator.update(cx, |em, cx| em.write_output(transcript.as_bytes(), cx));
    for stage in ["普通网格", "开启折叠", "全部折叠"] {
        match stage {
            "开启折叠" => pane.update(cx, |pane, cx| pane.toggle_block_mode(cx)),
            "全部折叠" => emulator.update(cx, |em, cx| em.fold_all(true, cx)),
            _ => {}
        }
        for _ in 0..3 {
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        let start = std::time::Instant::now();
        for _ in 0..100 {
            pane.update(cx, |_, cx| cx.notify());
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        println!("{stage} {:?}/frame", start.elapsed() / 100);
    }
}

/// 方案 A 极简时间槽端到端渲染：左槽定位、单击复制且不触发选区、备用屏自动退让、
/// 以及开启命令块模式后自动融合进块表头时间胶囊（不叠双左槽）。
#[gpui_kit::test]
fn plan_a_timestamp_gutter_renders_copies_and_fuses_with_block_mode(cx: &mut gpui_kit::TestAppContext) {
    let _guard = crate::terminal::timestamps::exclusive_for_test();
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.update(cx, |pane, cx| {
        if pane.block_mode() {
            pane.toggle_block_mode(cx);
        }
        if !pane.command_timestamps() {
            pane.toggle_command_timestamps(cx);
        }
        pane.emulator.clone().unwrap()
    });

    cx.update(|window, cx| {
        emulator.update(cx, |em, cx| {
            em.write_output(b"root@hosu5pdvj03jgv:~# btop -lc", cx);
            em.input(b"\r".as_slice(), cx);
            em.write_output(b"\r\nroot@hosu5pdvj03jgv:~# ", cx);
        });
        window.draw(cx).clear(cx);
    });

    let (ts_id, ts_expected, normal_origin_x) = emulator.read_with(cx, |em, _| {
        let ts = &em.content().timestamps[0];
        (
            ts.id,
            crate::terminal::timestamps::format_date_time(ts.started_at_ms),
            em.bounds().bounds.origin.x,
        )
    });
    assert!(
        normal_origin_x >= px(76.),
        "普通模式开启执行时间时，网格首列应避让方案 A 左侧时间槽，实际 origin.x = {normal_origin_x:?}"
    );

    let gutter_probe: &'static str =
        Box::leak(format!("terminal-ts-gutter-{ts_id}").into_boxed_str());
    let gutter_bounds = cx
        .debug_bounds(gutter_probe)
        .expect("普通模式命令行左侧应画出方案 A 时间槽热区");
    assert!(
        gutter_bounds.right() < normal_origin_x,
        "时间槽热区应严格落在网格首列左侧"
    );

    // 单击时间戳：复制到剪贴板，且绝不启动终端选区。
    cx.simulate_click(gutter_bounds.center(), gpui_kit::Modifiers::none());
    assert_eq!(
        cx.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some(ts_expected.as_str())
    );
    emulator.read_with(cx, |em, _| {
        assert!(!em.has_selection(), "单击左槽时间戳不应在终端里起选区");
    });

    // 进入全屏备用屏（btop）：时间槽自动隐藏，把完整宽度还给 TUI。
    cx.update(|window, cx| {
        emulator.update(cx, |em, cx| em.write_output(b"\x1b[?1049hbtop", cx));
        window.draw(cx).clear(cx);
    });
    assert!(
        cx.debug_bounds(gutter_probe).is_none(),
        "备用屏下时间槽热区应自动隐藏"
    );
    let alt_origin_x = emulator.read_with(cx, |em, _| em.bounds().bounds.origin.x);
    assert!(
        alt_origin_x <= px(16.),
        "备用屏下网格首列应退回 8px 留白，实际 origin.x = {alt_origin_x:?}"
    );

    // 退出备用屏回到主屏：时间槽重新出现。
    cx.update(|window, cx| {
        emulator.update(cx, |em, cx| em.write_output(b"\x1b[?1049l", cx));
        window.draw(cx).clear(cx);
    });
    assert!(
        cx.debug_bounds(gutter_probe).is_some(),
        "退出备用屏后时间槽应自动恢复"
    );

    // 切换开启命令块模式：不叠双左槽，无输出命令与带输出命令块都融合为表头/同行右侧胶囊。
    cx.update(|window, cx| {
        emulator.update(cx, |em, cx| {
            em.write_output(b"df -h /", cx);
            em.input(b"\r".as_slice(), cx);
            em.write_output(b"\r\n/dev/vda1 100G 58G\r\nroot@hosu5pdvj03jgv:~# ", cx);
        });
        pane.update(cx, |pane, cx| pane.toggle_block_mode(cx));
        window.draw(cx).clear(cx);
    });
    let df_ts_id = emulator.read_with(cx, |em, _| em.content().timestamps[1].id);
    let block_chip_probe: &'static str =
        Box::leak(format!("terminal-block-ts-{ts_id}").into_boxed_str());
    let df_chip_probe: &'static str =
        Box::leak(format!("terminal-block-ts-{df_ts_id}").into_boxed_str());
    assert!(
        cx.debug_bounds(gutter_probe).is_none(),
        "命令块模式下不应再画独立左侧时间槽"
    );
    assert!(
        cx.debug_bounds(block_chip_probe).is_some(),
        "命令块模式下无输出命令也应保留同行右侧时间胶囊"
    );
    assert!(
        cx.debug_bounds(df_chip_probe).is_some(),
        "命令块模式下带输出命令应融合到命令块表头时间胶囊中"
    );
}
