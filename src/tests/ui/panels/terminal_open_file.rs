
use super::*;

// ─── POSIX 路径解析（SSH / WSL）─────────────────────────────────────────

#[test]
fn absolute_posix_path_needs_no_home_and_normalizes() {
    assert!(!posix_path_needs_home("/etc/nginx/nginx.conf", &[]));
    assert_eq!(
        resolve_posix_path("/etc/nginx/../nginx/nginx.conf", &[], None),
        "/etc/nginx/nginx.conf"
    );
}

#[test]
fn relative_posix_path_resolves_against_absolute_cwd_without_home() {
    let cwd = vec!["/etc/nginx".to_owned()];
    assert!(!posix_path_needs_home("conf.d/default.conf", &cwd));
    assert_eq!(
        resolve_posix_path("conf.d/default.conf", &cwd, None),
        "/etc/nginx/conf.d/default.conf"
    );
    assert_eq!(
        resolve_posix_path("./nginx.conf", &cwd, None),
        "/etc/nginx/nginx.conf"
    );
    assert_eq!(resolve_posix_path("../hosts", &cwd, None), "/etc/hosts");
}

#[test]
fn tilde_and_unknown_cwd_paths_request_home_and_expand() {
    assert!(posix_path_needs_home("~/nginx.conf", &[]));
    assert_eq!(
        resolve_posix_path("~/nginx.conf", &[], Some("/root")),
        "/root/nginx.conf"
    );

    let tilde_cwd = vec!["~/app".to_owned()];
    assert!(posix_path_needs_home("src/main.rs", &tilde_cwd));
    assert_eq!(
        resolve_posix_path("src/main.rs", &tilde_cwd, Some("/home/ubuntu")),
        "/home/ubuntu/app/src/main.rs"
    );

    // 终端没有任何目录上报时，相对路径回退到远端家目录。
    assert!(posix_path_needs_home("src/main.rs", &[]));
    assert_eq!(
        resolve_posix_path("src/main.rs", &[], Some("/home/ubuntu")),
        "/home/ubuntu/src/main.rs"
    );
}

#[test]
fn non_path_title_candidates_are_skipped_when_resolving_cwd() {
    let cwd = vec!["vim".to_owned(), "/var/www/app".to_owned()];
    assert!(!posix_path_needs_home("index.php", &cwd));
    assert_eq!(
        resolve_posix_path("index.php", &cwd, Some("/root")),
        "/var/www/app/index.php"
    );
}

// ─── 本地路径解析（Local Shell）────────────────────────────────────────

#[test]
fn resolve_local_path_handles_absolute_tilde_and_relative() {
    let home = Path::new("/Users/dev");
    assert_eq!(
        resolve_local_path("/etc/nginx/nginx.conf", &[], Some(home)),
        PathBuf::from("/etc/nginx/nginx.conf")
    );
    assert_eq!(
        resolve_local_path("~/app/nginx.conf", &[], Some(home)),
        PathBuf::from("/Users/dev/app/nginx.conf")
    );
    assert_eq!(
        resolve_local_path("./src/main.rs", &["/workspace/proj".to_owned()], Some(home)),
        PathBuf::from("/workspace/proj/src/main.rs")
    );
    assert_eq!(
        resolve_local_path("../other.toml", &["/workspace/proj".to_owned()], Some(home)),
        PathBuf::from("/workspace/other.toml")
    );
    assert_eq!(
        resolve_local_path("notes.txt", &[], Some(home)),
        PathBuf::from("/Users/dev/notes.txt")
    );
}

#[test]
fn first_existing_local_dir_prefers_a_real_directory_over_a_stale_candidate() {
    let existing = std::env::temp_dir().join(format!(
        "winssh-pro-existing-local-cwd-{}",
        std::process::id()
    ));
    let stale = existing.with_file_name(format!(
        "winssh-pro-missing-local-cwd-{}",
        std::process::id()
    ));
    std::fs::remove_dir_all(&existing).ok();
    std::fs::create_dir_all(&existing).expect("建临时目录");

    let candidates = vec![
        stale.to_string_lossy().into_owned(),
        existing.to_string_lossy().into_owned(),
    ];
    assert_eq!(
        first_existing_local_dir(&candidates, None),
        Some(existing.to_string_lossy().into_owned())
    );

    std::fs::remove_dir_all(&existing).ok();
}

#[test]
fn display_file_name_handles_posix_and_windows_separators() {
    assert_eq!(
        display_file_name("/etc/nginx/nginx.conf").as_ref(),
        "nginx.conf"
    );
    assert_eq!(
        display_file_name(r"C:\nginx\conf\nginx.conf").as_ref(),
        "nginx.conf"
    );
    assert_eq!(display_file_name("Makefile").as_ref(), "Makefile");
}

// ─── 端到端：打开文件并定位第 128 行 + 复用已有标签页跳到第 205 行 ───────

#[gpui_kit::test]
fn open_or_focus_editor_opens_at_line_128_and_reuses_existing_tab(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::component::dock::{
        DockArea, DockPlacement, DockSkin, PaneRef, PanelId, panel_handle,
    };
    use gpui_kit::component::input::Position;
    use gpui_kit::{
        Context, Entity, IntoElement, ParentElement as _, Render, Styled as _, Window, div,
    };

    // 文件读取走应用级 Tokio runtime，完成后会从工作线程唤醒 GPUI 前台任务。
    // 这条端到端用例要等真实文件读完；默认测试调度器禁止这种跨线程唤醒。
    cx.executor().allow_parking();

    struct Harness {
        dock_area: Entity<DockArea>,
        host: Entity<TerminalPanel>,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.dock_area.clone())
        }
    }

    // 写一份 250 行的临时配置文件，用来真读并验第 128 行与第 205 行定位。
    let temp_dir =
        std::env::temp_dir().join(format!("winssh-pro-open-file-test-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).expect("建临时目录");
    let file_path = temp_dir.join("nginx.conf");
    let content: String = (1..=250)
        .map(|n| format!("line {n}: worker_connections 1024;\n"))
        .collect();
    std::fs::write(&file_path, &content).expect("写测试文件");
    let file_path_str: SharedString = file_path.to_string_lossy().into_owned().into();

    cx.update(gpui_kit::init);
    let (harness, cx) = cx.add_window_view(|window, cx| {
        let (dock_area, _skin) = DockSkin::dock_area("terminal-open-file", Some(1), window, cx);
        let host = TerminalPanel::new_detached(dock_area.downgrade(), window, cx);
        dock_area.update(cx, |area, cx| {
            area.add_panel_view(
                panel_handle(host.clone()),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
        });
        Harness { dock_area, host }
    });
    let (dock_area, host) = harness.read_with(cx, |h, _| (h.dock_area.clone(), h.host.clone()));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let host_id = PanelId::from(host.entity_id());
    let server = ServerIdentity {
        name: "web-01".into(),
        address: "root@10.0.1.11".into(),
    };

    // 1. 首次点击 `/.../nginx.conf:128:6`：新建编辑标签页并定位到第 128 行第 6 列（0 起数 127:5）。
    cx.update(|window, cx| {
        open_or_focus_editor(
            dock_area.downgrade(),
            host_id,
            "local".into(),
            file_path_str.clone(),
            Some(FileLocation {
                line: 128,
                column: Some(6),
            }),
            EditorFileService::Local,
            server.clone(),
            None,
            Rc::new(|_, _| {}),
            window,
            cx,
        );
    });
    // 等待异步 read_bytes 完成并走两帧排版让编辑器把目标行滚进视野。
    for _ in 0..30 {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        let ready = cx
            .read(|cx| find_open_editor(&dock_area.downgrade(), "local", &file_path_str, cx))
            .is_some_and(|ed| ed.read_with(cx, |e, _| e.cursor_position_for_test().is_some()));
        if ready {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    // 再画两帧确保 layout_cursors 触发的滚动生效。
    cx.update(|window, cx| {
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });

    let editor = cx
        .read(|cx| find_open_editor(&dock_area.downgrade(), "local", &file_path_str, cx))
        .expect("应该在中心区开出编辑标签页");
    let pos = editor
        .read_with(cx, |ed, cx| ed.cursor_position_for_test_with(cx))
        .expect("文件应该已加载完");
    assert_eq!(pos, Position::new(127, 5), "应精准定位到第 128 行第 6 列");
    let visible = editor
        .read_with(cx, |ed, cx| ed.visible_row_range_for_test(cx))
        .expect("编辑器应该已排版");
    assert!(
        visible.contains(&127),
        "视口应该已滚到第 128 行（0 起数 127），当前可见行范围：{visible:?}"
    );

    let tab_count = dock_area.read_with(cx, |area, _| {
        let tree = area.layout(DockPlacement::Center).unwrap();
        let node = tree.find_panel_node(host_id).unwrap();
        let PaneRef::Tabs { panels, .. } = tree.find_node(node).unwrap().kind() else {
            panic!("应为标签组");
        };
        panels.len()
    });
    assert_eq!(tab_count, 2, "中心区应有宿主终端 + 新建编辑页共 2 个标签页");

    // 2. 再次点击同一份文件的第 205 行：不新建重复标签页，直接复用并跳到第 205 行。
    cx.update(|window, cx| {
        open_or_focus_editor(
            dock_area.downgrade(),
            host_id,
            "local".into(),
            file_path_str.clone(),
            Some(FileLocation {
                line: 205,
                column: None,
            }),
            EditorFileService::Local,
            server.clone(),
            None,
            Rc::new(|_, _| {}),
            window,
            cx,
        );
        window.simulate_next_frame(cx);
        window.draw(cx).clear(cx);
    });

    let tab_count_after = dock_area.read_with(cx, |area, _| {
        let tree = area.layout(DockPlacement::Center).unwrap();
        let node = tree.find_panel_node(host_id).unwrap();
        let PaneRef::Tabs { panels, .. } = tree.find_node(node).unwrap().kind() else {
            panic!("应为标签组");
        };
        panels.len()
    });
    assert_eq!(
        tab_count_after, 2,
        "同一份文件再次打开应复用已有标签页，不重复开页"
    );
    let pos2 = editor
        .read_with(cx, |ed, cx| ed.cursor_position_for_test_with(cx))
        .expect("复用标签页应保持就绪");
    assert_eq!(pos2, Position::new(204, 0), "复用标签页应跳到第 205 行");
    let visible2 = editor
        .read_with(cx, |ed, cx| ed.visible_row_range_for_test(cx))
        .expect("复用标签页应已排版");
    assert!(
        visible2.contains(&204),
        "视口应该已滚到第 205 行（0 起数 204），当前可见行范围：{visible2:?}"
    );

    // 3. 不同归属键（另一台主机）上的同路径不互相撞车。
    assert!(
        cx.read(|cx| find_open_editor(&dock_area.downgrade(), "other-host", &file_path_str, cx))
            .is_none()
    );

    std::fs::remove_dir_all(&temp_dir).ok();
}
