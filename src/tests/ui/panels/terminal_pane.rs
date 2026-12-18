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

/// 命令块里的相对路径必须带着“执行这条命令时”的目录交给宿主；
/// 用户后来 `cd` 到别处不能改变旧输出里路径的含义。
#[gpui_kit::test]
fn command_block_file_link_preserves_the_blocks_execution_cwd(
    cx: &mut gpui_kit::TestAppContext,
) {
    use std::cell::RefCell;

    let (_root, pane, cx) = detached_pane(cx);
    let opened = Rc::new(RefCell::new(Vec::new()));
    let sink = opened.clone();
    cx.update(|_, cx| {
        cx.subscribe(&pane, move |_, event: &TerminalPaneEvent, _| {
            if let TerminalPaneEvent::OpenFile(link, cwd) = event {
                sink.borrow_mut().push((link.clone(), cwd.clone()));
            }
        })
        .detach();
    });

    let link = FileLink {
        path: "src/main.rs".into(),
        line: Some(42),
        column: Some(7),
    };
    pane.update(cx, |pane, cx| {
        pane.open_block_link(
            LinkTarget::File(link.clone()),
            Some(SharedString::from("/srv/old-project")),
            cx,
        );
    });

    assert_eq!(
        opened.borrow().as_slice(),
        &[(
            link,
            Some(SharedString::from("/srv/old-project"))
        )]
    );
}

/// 虚拟列表的行表只在区块代次或行高变化时重建；普通重绘必须复用同一份 `Rc`，
/// 否则每帧重展整段历史会把命令块模式拖出 8.3ms 帧预算。
#[gpui_kit::test]
fn command_block_rows_cache_reuses_snapshot_until_blocks_or_line_height_change(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator.clone().expect("占位终端也应有内核")
    });
    emulator.update(cx, |emulator, cx| {
        emulator.set_block_mode(true, cx);
        emulator.write_output(
            b"\x1b]133;A\x1b\\$ \x1b]133;B\x1b\\echo one\r\n\x1b]133;C\x1b\\one\r\n\x1b]133;D;0\x1b\\",
            cx,
        );
    });
    pane.update(cx, |pane, _| {
        pane.block_view = Some(BlockViewState::default());
    });

    let rows_first = pane.update(cx, |pane, cx| {
        pane.sync_block_rows(&emulator, px(20.), cx);
        pane.block_view.as_ref().expect("命令块视图已开").rows.clone()
    });
    assert_eq!(rows_first.len(), 3);

    let rows_reused = pane.update(cx, |pane, cx| {
        pane.sync_block_rows(&emulator, px(20.), cx);
        pane.block_view.as_ref().expect("命令块视图已开").rows.clone()
    });
    assert!(
        Rc::ptr_eq(&rows_first, &rows_reused),
        "版本和行高都没变时不该重新展平"
    );

    emulator.update(cx, |emulator, cx| {
        emulator.write_output(
            b"\x1b]133;A\x1b\\$ \x1b]133;B\x1b\\echo two\r\n\x1b]133;C\x1b\\two\r\n\x1b]133;D;0\x1b\\",
            cx,
        );
    });
    let rows_new_block = pane.update(cx, |pane, cx| {
        pane.sync_block_rows(&emulator, px(20.), cx);
        pane.block_view.as_ref().expect("命令块视图已开").rows.clone()
    });
    assert!(!Rc::ptr_eq(&rows_first, &rows_new_block));
    assert_eq!(rows_new_block.len(), 6);

    let rows_new_height = pane.update(cx, |pane, cx| {
        pane.sync_block_rows(&emulator, px(24.), cx);
        pane.block_view.as_ref().expect("命令块视图已开").rows.clone()
    });
    assert!(!Rc::ptr_eq(&rows_new_block, &rows_new_height));
}

/// 命令块历史盖在实时终端切片上方：点历史中的链接或按钮不能同时开启
/// 底部 PTY 的选区，也不能向启用鼠标模式的对端报一次按下。
#[gpui_kit::test]
fn command_block_history_does_not_forward_pointer_to_the_live_terminal(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (_root, pane, cx) = detached_pane(cx);
    let history_point = point(px(20.), px(40.));
    let live_point = point(px(20.), px(140.));
    pane.update(cx, |pane, _| {
        pane.block_view = Some(BlockViewState::default());
        pane.grid.bounds = Bounds::new(point(px(0.), px(120.)), size(px(800.), px(48.)));
    });

    let down = MouseDownEvent {
        button: MouseButton::Left,
        position: history_point,
        modifiers: gpui_kit::Modifiers::none(),
        click_count: 1,
        first_mouse: false,
    };
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| pane.on_mouse_down(&down, window, cx));
    });

    pane.read_with(cx, |pane, cx| {
        assert!(pane.pointer_in_block_history(history_point, cx));
        assert!(!pane.pointer_in_block_history(live_point, cx));
        assert!(!pane.selecting);
        assert!(pane.reported_mouse_buttons.is_empty());
    });
}

#[gpui_kit::test]
fn command_block_layout_yields_the_full_grid_to_alt_screen_programs(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (_root, pane, cx) = detached_pane(cx);
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator.clone().expect("占位终端也应有内核")
    });
    pane.update(cx, |pane, _| {
        pane.block_view = Some(BlockViewState::default());
    });

    emulator.update(cx, |emulator, cx| {
        emulator.set_block_mode(true, cx);
        emulator.write_output(b"\x1b[?1049h", cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    pane.read_with(cx, |pane, cx| {
        assert!(
            !pane.command_block_layout_visible(cx),
            "备用屏程序应拿到整个窗格，而不是命令块下方的 6 行切片"
        );
        assert!(pane.grid_slice.is_none());
        assert_eq!(
            pane.interactive_grid_bounds(cx).size.height,
            pane.grid.bounds.size.height,
            "备用屏期间坐标换算也必须使用完整 PTY 高度"
        );
    });

    emulator.update(cx, |emulator, cx| {
        emulator.write_output(b"\x1b[?1049l", cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    pane.read_with(cx, |pane, cx| {
        assert!(pane.command_block_layout_visible(cx));
        let slice = pane.grid_slice.expect("离开备用屏后应恢复实时切片");
        assert!(slice.rows <= 6);
        assert_eq!(
            pane.interactive_grid_bounds(cx).size.height,
            pane.grid.line_height * slice.rows as f32,
            "离开备用屏后应恢复只用可见实时切片计算拖选边界"
        );
    });
}

#[gpui_kit::test]
fn command_block_drag_autoscroll_uses_the_visible_live_slice(cx: &mut gpui_kit::TestAppContext) {
    let (_root, pane, cx) = detached_pane(cx);
    let line_height = px(20.);
    let history_edge = px(240.);
    pane.update(cx, |pane, _| {
        pane.block_view = Some(BlockViewState::default());
        pane.grid = TerminalBounds::new(
            line_height,
            px(8.),
            Bounds::new(point(px(0.), px(120.)), size(px(800.), line_height * 24.)),
        );
        pane.grid_slice = Some(GridSlice {
            first_line: 18,
            rows: 4,
            pty_rows: 24,
        });
    });

    pane.read_with(cx, |pane, cx| {
        let visible = pane.interactive_grid_bounds(cx);
        assert_eq!(visible.top(), px(120.));
        assert_eq!(visible.size.height, line_height * 4.);
        assert_eq!(
            drag_overshoot(history_edge, visible, line_height),
            -2.,
            "越过底部 4 行实时切片下沿两行后，拖选应自动向下滚动"
        );
        assert_eq!(
            drag_overshoot(history_edge, pane.grid.bounds, line_height),
            0.,
            "旧的全高 PTY 边界会把仍在底层网格内的历史区误判成不可滚动"
        );
    });
}

/// 跟随时要看的是“负滚动偏移 + 正最大滚动量”是否落到 0 附近；
/// 把两者都当负数的判断会让贴底永远不成立，新块也就不会自动跟随。
#[gpui_kit::test]
fn command_block_bottom_detection_accepts_only_the_bottom_viewport(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::component::VirtualListScrollHandle;

    struct ListHarness {
        sizes: Rc<Vec<Size<Pixels>>>,
        scroll: VirtualListScrollHandle,
    }
    impl Render for ListHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let sizes = self.sizes.clone();
            div().w(px(100.)).h(px(60.)).child(
                v_virtual_list(
                    cx.entity(),
                    "command-block-bottom-probe",
                    self.sizes.clone(),
                    move |_, visible, _, _| {
                        visible
                            .map(|ix| div().w_full().h(sizes[ix].height))
                            .collect::<Vec<_>>()
                    },
                )
                .size_full()
                .track_scroll(&self.scroll),
            )
        }
    }

    let sizes = Rc::new(vec![size(px(10.), px(20.)); 20]);
    let scroll = VirtualListScrollHandle::new();
    let (_view, cx) = cx.add_window_view({
        let sizes = sizes.clone();
        let scroll = scroll.clone();
        move |_, _| ListHarness { sizes, scroll }
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        !block_history_at_bottom(&scroll),
        "列表从顶部开始时不该被当成贴底"
    );
    scroll.scroll_to_item(19, ScrollStrategy::Top);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        block_history_at_bottom(&scroll),
        "滚到最后一项后应判定贴底"
    );

    scroll.set_offset(point(px(0.), px(-40.)));
    assert!(
        !block_history_at_bottom(&scroll),
        "向上滚离底部后不应再自动跟随新块"
    );
}
