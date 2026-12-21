use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};

use gpui_kit::Keystroke;
use gpui_kit::component::{
    Root,
    dock::{DockLayout, DockSkin},
};

use crate::ui::panels::{ActiveCenterPanel, SessionEvent};

struct Harness {
    dock_area: Entity<DockArea>,
    _skin: Rc<DockSkin>,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.dock_area.clone())
    }
}

fn setup_group(
    count: usize,
    broadcast: bool,
    cx: &mut gpui_kit::TestAppContext,
) -> (
    Entity<DockArea>,
    Entity<SessionGroupPanel>,
    Vec<Entity<TerminalPanel>>,
    gpui_kit::VisualTestContext,
) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::init(cx);
    });
    let mut out_dock = None;
    let mut out_group = None;
    let mut out_sessions = Vec::new();
    let window = cx.add_window(|window, cx| {
        let (dock_area, skin) = DockSkin::dock_area("test-group-dock", None, window, cx);
        let sessions: Vec<Entity<TerminalPanel>> = (1..=count)
            .map(|i| {
                let panel = TerminalPanel::new_detached_named(
                    format!("host-{i}"),
                    format!("web-0{i}"),
                    dock_area.downgrade(),
                    window,
                    cx,
                );
                panel.update(cx, |p, _| p.set_connected_for_test(Some(true)));
                panel
            })
            .collect();
        let group = SessionGroupPanel::new(
            Some("生产 Web 集群".into()),
            sessions.clone(),
            broadcast,
            dock_area.downgrade(),
            window,
            cx,
        );
        dock_area.update(cx, |area, cx| {
            area.set_center(
                DockLayout::tabs().panel_view(panel_handle(group.clone()), cx),
                window,
                cx,
            );
        });
        out_dock = Some(dock_area.clone());
        out_group = Some(group);
        out_sessions = sessions;
        let harness = cx.new(|_| Harness {
            dock_area,
            _skin: skin,
        });
        Root::new(harness, window, cx)
    });
    let mut vcx = gpui_kit::VisualTestContext::from_window(window.into(), cx);
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    (out_dock.unwrap(), out_group.unwrap(), out_sessions, vcx)
}

#[gpui_kit::test]
fn session_group_panel_draws_across_layouts_and_zoom(cx: &mut gpui_kit::TestAppContext) {
    let (_dock, group, sessions, mut vcx) = setup_group(4, true, cx);

    // 默认 4 宫格 + 广播开启画完两帧不栈溢出、不 panic。
    vcx.update(|window, cx| window.draw(cx).clear(cx));

    // 切左右 / 上下 / 放大单窗格 / 还原均能完整绘制。
    vcx.update(|window, cx| {
        group.update(cx, |g, cx| g.set_layout(GroupLayoutMode::Columns, cx));
        window.draw(cx).clear(cx);
        group.update(cx, |g, cx| g.set_layout(GroupLayoutMode::Rows, cx));
        window.draw(cx).clear(cx);
        group.update(cx, |g, cx| {
            g.toggle_zoom(sessions[0].entity_id(), window, cx);
        });
        window.draw(cx).clear(cx);
        group.update(cx, |g, cx| {
            g.set_layout(GroupLayoutMode::Auto, cx);
        });
        window.draw(cx).clear(cx);
    });
}

#[gpui_kit::test]
fn distribution_is_opt_in_on_the_left_of_broadcast_and_independent_of_it(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (_dock, group, sessions, mut vcx) = setup_group(2, true, cx);
    let toggle = vcx
        .debug_bounds("session-group-distribution-toggle")
        .unwrap();
    let broadcast = vcx.debug_bounds("session-group-broadcast-toggle").unwrap();
    assert!(toggle.right() < broadcast.left());
    assert_eq!(toggle.center().y, broadcast.center().y);
    group.read_with(&vcx, |g, cx| {
        assert!(g.broadcast);
        assert!(!g.distribution_enabled);
        assert!(g.distribution_targets(cx).is_empty());
    });
    vcx.simulate_click(toggle.center(), gpui_kit::Modifiers::none());
    vcx.update(|window, cx| {
        group.update(cx, |g, cx| {
            assert!(g.broadcast && g.distribution_enabled);
            g.set_member_muted(sessions[0].entity_id(), true, cx);
            assert_eq!(g.active_broadcast_count(cx), 1);
            assert_eq!(g.distribution_targets(cx), sessions);
            g.set_broadcast(false, None, cx);
        });
        window.draw(cx).clear(cx);
    });
    assert!(group.read_with(&vcx, |g, _| g.distribution_enabled));
    let toggle = vcx
        .debug_bounds("session-group-distribution-toggle")
        .unwrap();
    vcx.simulate_click(toggle.center(), gpui_kit::Modifiers::none());
    group.read_with(&vcx, |g, _| {
        assert!(!g.broadcast && !g.distribution_enabled);
        assert!(g.distribution_member(sessions[0].entity_id()).is_none());
    });
}

#[gpui_kit::test]
fn distribution_deduplicates_sessions_and_rejects_departed_members(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (dock, group, sessions, mut vcx) = setup_group(2, false, cx);
    vcx.update(|window, cx| {
        let duplicate =
            TerminalPanel::new_detached_named("host-1", "copy", dock.downgrade(), window, cx);
        duplicate.update(cx, |session, _| session.set_connected_for_test(Some(true)));
        sessions[0].update(cx, |session, _| session.set_connected_for_test(Some(false)));
        group.update(cx, |g, cx| {
            g.distribution_enabled = true;
            g.add_member(duplicate.clone(), window, cx);
            assert_eq!(
                g.distribution_targets(cx),
                [duplicate.clone(), sessions[1].clone()]
            );
            let removed = duplicate.entity_id();
            g.detach_member(removed, window, cx);
            assert!(g.distribution_member(removed).is_none());
            assert_eq!(g.distribution_targets(cx), sessions);
        });
    });
}

fn drop_on_session_group(
    cx: &mut gpui_kit::VisualTestContext,
    position: gpui_kit::Point<Pixels>,
    paths: &[&str],
) {
    use gpui_kit::{ExternalPaths, FileDropEvent};
    let paths = ExternalPaths(paths.iter().map(std::path::PathBuf::from).collect());
    cx.simulate_event(FileDropEvent::Entered { position, paths });
    cx.simulate_event(FileDropEvent::Submit { position });
    cx.simulate_event(FileDropEvent::Ended);
}

#[gpui_kit::test]
fn distribution_toolbar_accepts_files_only_while_enabled(cx: &mut gpui_kit::TestAppContext) {
    let (_dock, _group, _sessions, mut vcx) = setup_group(2, false, cx);
    let position = vcx
        .debug_bounds("session-group-distribution-toggle")
        .unwrap()
        .center();
    // 两条路径会同步触发单文件校验，无需连接远端。
    drop_on_session_group(&mut vcx, position, &["a", "b"]);
    vcx.update(|window, cx| assert!(window.notifications(cx).is_empty()));
    vcx.simulate_click(position, gpui_kit::Modifiers::none());
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    drop_on_session_group(&mut vcx, position, &["a", "b"]);
    vcx.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
}

#[gpui_kit::test]
fn distribution_does_not_capture_the_shared_sftp_drawer(cx: &mut gpui_kit::TestAppContext) {
    cx.executor().allow_parking();
    let (_dock, group, _sessions, mut vcx) = setup_group(2, false, cx);
    vcx.update(|window, cx| {
        group.update(cx, |g, cx| {
            g.distribution_enabled = true;
            g.set_sftp_open(true, window, cx);
        });
        window.draw(cx).clear(cx);
    });
    let drawer = vcx.debug_bounds("sftp-host-badge:host-1").unwrap().center();
    let cell = vcx.debug_bounds("session-group-cell:0").unwrap().center();
    drop_on_session_group(&mut vcx, drawer, &["a", "b"]);
    vcx.update(|window, cx| assert!(window.notifications(cx).is_empty()));
    // 普通终端会过滤没有文件名的路径。组级单文件校验必须先收到这一次拖放。
    drop_on_session_group(&mut vcx, cell, &["/", "/"]);
    vcx.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
    let toggle = vcx
        .debug_bounds("session-group-distribution-toggle")
        .unwrap()
        .center();
    vcx.simulate_click(toggle, gpui_kit::Modifiers::none());
    vcx.update(|window, cx| {
        assert!(!group.read(cx).distribution_enabled);
        window.draw(cx).clear(cx);
    });
    drop_on_session_group(&mut vcx, cell, &["/", "/"]);
    vcx.update(|window, cx| assert_eq!(window.notifications(cx).len(), 1));
}

#[gpui_kit::test]
fn distribution_grid_precedes_single_machine_drop_and_includes_unfocused_members(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.executor().allow_parking();
    let (_dock, group, sessions, mut vcx) = setup_group(3, false, cx);
    vcx.update(|window, cx| {
        group.update(cx, |g, cx| {
            g.distribution_enabled = true;
            g.toggle_zoom(sessions[1].entity_id(), window, cx);
        });
        window.draw(cx).clear(cx);
    });
    let position = vcx.debug_bounds("session-group-cell:1").unwrap().center();
    drop_on_session_group(
        &mut vcx,
        position,
        &[concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml")],
    );
    // 等待本地文件元数据和弹窗布局。测试会话没有 SSH 句柄，三条都应显示可重试的离线状态。
    for _ in 0..60 {
        vcx.run_until_parked();
        vcx.update(|window, cx| window.draw(cx).clear(cx));
        if vcx.debug_bounds("file-distribution-retry-2").is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    vcx.update(|window, cx| assert!(window.has_active_dialog(cx)));
    assert!(vcx.debug_bounds("file-distribution-retry-0").is_some());
    assert!(vcx.debug_bounds("file-distribution-retry-1").is_some());
    assert!(vcx.debug_bounds("file-distribution-retry-2").is_some());
    assert!(vcx.debug_bounds("file-distribution-host-3").is_none());
}

#[gpui_kit::test]
fn broadcast_mirrors_input_to_online_unmuted_members_only(cx: &mut gpui_kit::TestAppContext) {
    let (_dock, group, sessions, mut vcx) = setup_group(3, true, cx);

    // 静音第 3 台（下标 2），再模拟第 1 台收到用户输入。
    vcx.update(|_, cx| {
        group.update(cx, |g, cx| {
            g.set_member_muted(sessions[2].entity_id(), true, cx);
            assert_eq!(g.active_broadcast_count(cx), 2);
            g.handle_member_input(
                sessions[0].entity_id(),
                &PaneInput::Bytes(Arc::from(b"uptime\n".as_slice())),
                cx,
            );
        });
    });

    vcx.update(|_, cx| {
        let out_0 = sessions[0]
            .read(cx)
            .recent_output(10, cx)
            .unwrap_or_default();
        let out_1 = sessions[1]
            .read(cx)
            .recent_output(10, cx)
            .unwrap_or_default();
        let out_2 = sessions[2]
            .read(cx)
            .recent_output(10, cx)
            .unwrap_or_default();

        // 来源自身不重复回写；未静音成员收到并落入终端缓冲；静音成员被跳过。
        assert!(
            !out_0.contains("uptime"),
            "来源窗格不该被广播回写自己（out_0={out_0:?}）"
        );
        assert!(
            out_1.contains("uptime"),
            "未静音在线成员应当收到广播输入（out_1={out_1:?}）"
        );
        assert!(
            !out_2.contains("uptime"),
            "已静音成员不该收到广播输入（out_2={out_2:?}）"
        );
    });
}

#[gpui_kit::test]
fn broadcast_disabled_or_muted_source_keeps_input_local(cx: &mut gpui_kit::TestAppContext) {
    let (_dock, group, sessions, mut vcx) = setup_group(2, false, cx);

    // 广播关闭时不转发给其它成员。
    vcx.update(|_, cx| {
        group.update(cx, |g, cx| {
            g.handle_member_input(
                sessions[0].entity_id(),
                &PaneInput::Bytes(Arc::from(b"ls\n".as_slice())),
                cx,
            );
        });
    });

    // 开启广播但来源窗格被静音时，也不该把它的输入广播出去。
    vcx.update(|_, cx| {
        group.update(cx, |g, cx| {
            g.set_broadcast(true, None, cx);
            g.set_member_muted(sessions[0].entity_id(), true, cx);
            g.handle_member_input(
                sessions[0].entity_id(),
                &PaneInput::Bytes(Arc::from(b"vim\n".as_slice())),
                cx,
            );
        });
    });

    vcx.update(|_, cx| {
        let out_1 = sessions[1]
            .read(cx)
            .recent_output(10, cx)
            .unwrap_or_default();
        assert!(
            !out_1.contains("ls") && !out_1.contains("vim"),
            "关闭广播或在静音窗格内输入时，其余成员不得收到输入（out_1={out_1:?}）"
        );
    });
}

#[gpui_kit::test]
fn dangerous_command_intercepts_enter_until_confirmed(cx: &mut gpui_kit::TestAppContext) {
    let (_dock, group, sessions, mut vcx) = setup_group(2, true, cx);

    // 刻意撤掉第 1 台的测试覆写，让任何对发起方 `is_connected` 的回读都会真实落到
    // `pane0.read(cx)`；若将来有人改坏 `intercept_member_input` 回读发起方，
    // 这条测试会立刻复现 `cannot read TerminalPane while it is already being updated`。
    vcx.update(|_, cx| {
        sessions[0].update(cx, |p, _| p.set_connected_for_test(None));
    });
    let enter = PaneInput::KeyDown(Keystroke {
        key: "enter".to_owned(),
        key_char: None,
        modifiers: Default::default(),
    });

    // 模拟在 pane 0 键入 `rm -rf /tmp/x`，再按 Enter：拦截器应返回 true 并挂起确认条。
    let blocked = vcx.update(|_, cx| {
        group.update(cx, |g, cx| {
            g.handle_member_input(
                sessions[0].entity_id(),
                &PaneInput::Bytes(Arc::from(b"rm -rf /tmp/x".as_slice())),
                cx,
            );
            g.intercept_member_input(sessions[0].entity_id(), &enter, cx)
        })
    });
    assert!(blocked, "高危广播命令按回车前必须被暂扣等待确认");
    vcx.update(|_, cx| {
        assert!(group.read(cx).pending_danger.is_some());
    });

    // 点确认广播后，两台成员都会收到这次回车并清掉挂起条。
    vcx.update(|_, cx| {
        group.update(cx, |g, cx| g.confirm_danger_all(cx));
        assert!(group.read(cx).pending_danger.is_none());
    });
}

#[gpui_kit::test]
fn pressing_enter_during_broadcast_never_reenters_source_terminal_pane(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (_dock, group, sessions, mut vcx) = setup_group(2, true, cx);

    // 刻意撤掉第 1 台的测试覆写，让任何对发起方 `is_connected` 的回读都会真实落到
    // `pane0.read(cx)`；若将来有人改坏 `intercept_member_input` 回读发起方，
    // 这条测试会立刻复现 `cannot read TerminalPane while it is already being updated`。
    vcx.update(|_, cx| {
        sessions[0].update(cx, |p, _| p.set_connected_for_test(None));
    });

    // 聚焦到第 1 台成员的真实 TerminalPane，走完整键盘派发路径敲普通命令 + Enter。
    // 回归守卫：曾因 `TerminalPane::on_key_down` 持有 `TerminalPane` 可变借用期间
    // 同步调用 `input_guard` → `intercept_member_input` → `active_broadcast_count`
    // 回读了发起方自己的 `TerminalPane` 而触发
    // `cannot read TerminalPane while it is already being updated` panic。
    let pane0 = vcx.update(|window, cx| {
        let pane = sessions[0].read(cx).primary_pane().unwrap();
        let handle = pane.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        window.draw(cx).clear(cx);
        pane
    });
    assert!(
        vcx.update(|window, cx| pane0.read(cx).focus_handle(cx).is_focused(window)),
        "测试前提：焦点必须落在第 1 台成员的 TerminalPane 上"
    );

    vcx.simulate_keystrokes("u p t i m e enter");
    vcx.run_until_parked();

    vcx.update(|_, cx| {
        let out_0 = sessions[0]
            .read(cx)
            .recent_output(10, cx)
            .unwrap_or_default();
        let out_1 = sessions[1]
            .read(cx)
            .recent_output(10, cx)
            .unwrap_or_default();
        assert!(
            out_0.contains("uptime"),
            "源窗格应收到输入（out_0={out_0:?}）"
        );
        assert!(
            out_1.contains("uptime"),
            "广播目标窗格应同步收到键盘敲入的整行命令与回车（out_1={out_1:?}）"
        );
        assert!(group.read(cx).pending_danger.is_none());
    });

    // 再经真实键盘路径敲高危指令 + Enter，同样不得触发重入 panic，且应拦截挂起确认条。
    vcx.simulate_keystrokes("r m space - r f space / t m p / x enter");
    vcx.run_until_parked();
    vcx.update(|_, cx| {
        assert!(
            group.read(cx).pending_danger.is_some(),
            "真实按键路径敲完高危指令按回车时应无 panic 且弹出确认条"
        );
    });
}

#[gpui_kit::test]
fn active_center_panel_resolves_focused_member_and_ungroup_keeps_sessions_alive(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (dock_area, group, sessions, mut vcx) = setup_group(2, false, cx);

    // 监控 / AI 助手依赖 ActiveCenterPanel::in_center 找回焦点成员。
    vcx.update(|window, cx| {
        let active = ActiveCenterPanel::in_center(&dock_area, window, cx)
            .expect("会话组激活时应能解析出当前焦点终端");
        match active {
            ActiveCenterPanel::Terminal(panel) => {
                assert_eq!(panel.entity_id(), sessions[0].entity_id());
            }
            _ => panic!("会话组应解析为 ActiveCenterPanel::Terminal"),
        }
    });

    // 订阅两台会话的 Ended：解散会话组时两者都只是拆回独立标签，绝不触发 Ended。
    let ended = Arc::new(AtomicUsize::new(0));
    for s in &sessions {
        let ended = ended.clone();
        vcx.update(|_, cx| {
            cx.subscribe(s, move |_, event: &SessionEvent, _| {
                if event == &SessionEvent::Ended {
                    ended.fetch_add(1, Ordering::SeqCst);
                }
            })
            .detach();
        });
    }

    vcx.update(|window, cx| {
        group.update(cx, |g, cx| g.ungroup_all(window, cx));
    });
    vcx.run_until_parked();
    assert_eq!(
        ended.load(Ordering::SeqCst),
        0,
        "解散会话组拆回独立标签时，成员会话不断线也不应触发 SessionEvent::Ended"
    );
}

#[gpui_kit::test]
fn broadcast_scope_count_is_vertically_centered_and_panes_have_gaps(
    cx: &mut gpui_kit::TestAppContext,
) {
    // 回归守卫（用户截图反馈两处视觉缺陷）：
    // 1. 广播胶囊右侧 `2/2 ▾` 曾因 `Popover` 触发容器未定高 + 内部 `Button::h_full()` 退化为内容高度
    //    并顶对齐在 22px 块容器里，导致计数偏上未垂直居中。
    // 2. 分屏窗格曾紧贴无缝隙且带直角实线分隔，现改为带 4px 凹陷缝隙的圆角卡片。
    let (_dock, _group, sessions, mut vcx) = setup_group(4, false, cx);
    vcx.update(|window, cx| window.draw(cx).clear(cx));

    let toggle_bounds = vcx
        .debug_bounds("session-group-broadcast-toggle")
        .expect("应找到广播主按钮");
    let scope_bounds = vcx
        .debug_bounds("session-group-scope-content")
        .expect("应找到广播范围触发器内部容器");
    let toggle_text = vcx
        .debug_bounds("session-group-broadcast-text")
        .expect("应找到广播主文字");
    let scope_text = vcx
        .debug_bounds("session-group-scope-text")
        .expect("应找到广播计数文字");

    let height_diff = (toggle_bounds.size.height - scope_bounds.size.height).abs();
    assert!(
        height_diff <= px(0.5),
        "左右两半胶囊高度必须一致：toggle={:?}, scope={:?}",
        toggle_bounds,
        scope_bounds
    );
    let container_center_diff = (toggle_bounds.center().y - scope_bounds.center().y).abs();
    assert!(
        container_center_diff <= px(0.5),
        "广播范围触发器必须与左侧开关垂直居中对齐：toggle={:?}, scope={:?}",
        toggle_bounds,
        scope_bounds
    );
    let text_center_diff = (toggle_text.center().y - scope_text.center().y).abs();
    assert!(
        text_center_diff <= px(1.5),
        "右侧 `4/4` 文本垂直中心应与左侧 `命令广播` 对齐：toggle_text={:?}, scope_text={:?}",
        toggle_text,
        scope_text
    );

    // 2×2 四宫格：横向（0 与 1）与纵向（0 与 2）卡片之间都必须留出 4px 凹陷缝隙。
    let c0 = vcx
        .debug_bounds("session-group-cell:0")
        .expect("应找到窗格 0");
    let c1 = vcx
        .debug_bounds("session-group-cell:1")
        .expect("应找到窗格 1");
    let c2 = vcx
        .debug_bounds("session-group-cell:2")
        .expect("应找到窗格 2");
    let h_gap = c1.origin.x - c0.right();
    let v_gap = c2.origin.y - c0.bottom();
    assert!(
        h_gap >= px(3.5),
        "左右小窗卡片间必须有间隙（设计稿卡片风格），实测 h_gap={h_gap:?}, c0={c0:?}, c1={c1:?}"
    );
    assert!(
        v_gap >= px(3.5),
        "上下小窗卡片间必须有间隙（设计稿卡片风格），实测 v_gap={v_gap:?}, c0={c0:?}, c2={c2:?}"
    );

    // 回归守卫：新建会话组按钮必须落在中心区标签栏右侧（`…` 按钮左侧），
    // 不在顶部窗口标题栏。验证按钮位于顶栏之上、标签条右半区。
    let new_group_btn = vcx
        .debug_bounds("tab-bar-new-session-group")
        .expect("中心区标签栏右侧应渲染「新建会话组」按钮");
    assert!(
        new_group_btn.bottom() <= toggle_bounds.origin.y,
        "「新建会话组」按钮应在标签栏内（位于会话组顶栏之上）：btn={new_group_btn:?}, bar={toggle_bounds:?}"
    );
    assert!(
        new_group_btn.origin.x > c0.center().x,
        "「新建会话组」按钮应靠标签栏右侧排列：btn={new_group_btn:?}, c0={c0:?}"
    );

    // 顺手守卫窗格地址格式：`Host::address()` 已自带 `user@`，不得拼出 `root@root@...`。
    vcx.update(|_, cx| {
        let addr = sessions[0].read(cx).host().address();
        assert_eq!(
            addr.matches('@').count(),
            1,
            "SSH 主机地址只应包含一个 `@`，实测 {addr:?}"
        );
    });
}

#[gpui_kit::test]
fn shared_sftp_drawer_follows_focus_while_preserving_independent_member_state(
    cx: &mut gpui_kit::TestAppContext,
) {
    // 展开 SFTP 会向 tokio 派发本地目录枚举，允许测试调度器接收外部线程唤醒。
    cx.executor().allow_parking();
    // 回归守卫（用户反馈的组内 SFTP 体验问题）：
    // 1. 打开 A 的 SFTP 后切到 B，抽屉曾因 B 自己未打开而直接消失；在 B 里关掉后切回 A 又自己弹出。
    // 2. 改为会话组统一持有抽屉显隐与高度，但各成员保留独立 `Entity<SftpPanel>`，
    //    使 A 的 `/etc` 与 B 的 `/opt` 互不干扰、切窗格不丢状态且不抢终端焦点。
    let (dock_area, group, sessions, mut vcx) = setup_group(2, false, cx);

    let sftp_a = vcx.update(|_, cx| sessions[0].read(cx).sftp_panel());
    let sftp_b = vcx.update(|_, cx| sessions[1].read(cx).sftp_panel());
    assert_ne!(
        sftp_a.entity_id(),
        sftp_b.entity_id(),
        "每个成员必须各自持有独立的 SftpPanel 实体"
    );

    // 给两台成员写入各自不同的远端目录：A 在 /etc，B 在 /opt。
    vcx.update(|window, cx| {
        sftp_a.update(cx, |p, cx| p.set_remote_path_for_test("/etc", window, cx));
        sftp_b.update(cx, |p, cx| p.set_remote_path_for_test("/opt", window, cx));
        group.update(cx, |g, cx| g.set_sftp_open(true, window, cx));
        window.draw(cx).clear(cx);
    });

    assert!(vcx.update(|_, cx| group.read(cx).is_sftp_open()));
    assert!(
        vcx.debug_bounds("sftp-host-badge:host-1").is_some(),
        "焦点在主机 A 时，共享 SFTP 栏应显示主机 A 的徽标"
    );
    assert!(vcx.debug_bounds("sftp-host-badge:host-2").is_none());

    // 焦点切到主机 B：抽屉保持打开，自动切换展示 B 的 SftpPanel，且焦点仍留在 B 的终端窗格。
    vcx.update(|window, cx| {
        group.update(cx, |g, cx| {
            g.focus_member(sessions[1].entity_id(), window, cx);
        });
        window.draw(cx).clear(cx);
    });

    assert!(
        vcx.update(|_, cx| group.read(cx).is_sftp_open()),
        "焦点切到未单独开过 SFTP 的主机 B 时，共享抽屉不得消失"
    );
    assert!(
        vcx.update(|window, cx| sessions[1].read(cx).contains_focused(window, cx)),
        "抽屉已开着时切焦点到 B，SFTP 面板不得从 B 的终端窗格抢走键盘焦点"
    );
    assert!(
        vcx.debug_bounds("sftp-host-badge:host-2").is_some(),
        "切到主机 B 后共享 SFTP 栏应自动切换为主机 B"
    );
    assert!(vcx.debug_bounds("sftp-host-badge:host-1").is_none());
    vcx.update(|_, cx| {
        assert_eq!(sftp_a.read(cx).remote_path_for_test(), "/etc");
        assert_eq!(sftp_b.read(cx).remote_path_for_test(), "/opt");
    });

    // 在 B 里点 SFTP 面板的关闭按钮（经 SftpPanelEvent::Close 上报）：整个组的抽屉统一关闭。
    vcx.update(|window, cx| {
        sftp_b.update(cx, |_, cx| {
            cx.emit(crate::ui::panels::SftpPanelEvent::Close);
        });
        window.draw(cx).clear(cx);
    });
    assert!(
        !vcx.update(|_, cx| group.read(cx).is_sftp_open()),
        "在 B 的 SFTP 面板里点关闭应关掉整组共享抽屉"
    );

    // 再切回主机 A：抽屉必须保持关闭（不再因为 A 曾经开过而重新弹出来），但 A 的目录仍是 /etc。
    vcx.update(|window, cx| {
        group.update(cx, |g, cx| {
            g.focus_member(sessions[0].entity_id(), window, cx);
        });
        window.draw(cx).clear(cx);
    });
    assert!(
        !vcx.update(|_, cx| group.read(cx).is_sftp_open()),
        "在 B 关掉 SFTP 后切回 A，抽屉必须保持关闭状态"
    );
    assert!(vcx.debug_bounds("sftp-host-badge:host-1").is_none());
    assert!(vcx.debug_bounds("sftp-host-badge:host-2").is_none());

    // 在焦点位于 A 的终端窗格时按 Alt+F：重新展开共享抽屉，且 A 仍停在 /etc。
    vcx.simulate_keystrokes("alt-f");
    vcx.run_until_parked();
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        vcx.update(|_, cx| group.read(cx).is_sftp_open()),
        "在会话组终端内按 Alt+F 应展开组级共享 SFTP 抽屉"
    );
    assert!(vcx.debug_bounds("sftp-host-badge:host-1").is_some());
    vcx.update(|_, cx| {
        assert_eq!(
            sftp_a.read(cx).remote_path_for_test(),
            "/etc",
            "来回切换并开关抽屉后，主机 A 必须完整保留原先的 /etc 目录"
        );
        assert_eq!(
            sftp_b.read(cx).remote_path_for_test(),
            "/opt",
            "来回切换并开关抽屉后，主机 B 必须完整保留原先的 /opt 目录"
        );
    });

    // 在共享 SFTP 内点展开/收缩高度按钮（SftpPanelEvent::SetHeight）应驱动组级分隔条。
    vcx.update(|_, cx| {
        sftp_a.update(cx, |_, cx| {
            cx.emit(crate::ui::panels::SftpPanelEvent::SetHeight(px(420.)));
        });
    });
    vcx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let sizes = group
            .read(cx)
            .sftp_resizable_state
            .read(cx)
            .sizes()
            .to_vec();
        assert!(
            sizes.len() >= 2 && sizes[1] >= px(360.),
            "SftpPanelEvent::SetHeight 应调整会话组共享抽屉高度，实测 sizes={sizes:?}"
        );
    });

    // 拆出当前焦点成员 A：A 成为新的独立活动标签，继承 SFTP 展开态且收起组内主机徽标；
    // 切回会话组标签页后，留守的 B 保持组抽屉打开并显示主机 B 徽标。
    vcx.update(|window, cx| {
        group.update(cx, |g, cx| {
            g.detach_member(sessions[0].entity_id(), window, cx);
        });
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| window.draw(cx).clear(cx));
    vcx.update(|_, cx| {
        assert!(sessions[0].read(cx).is_sftp_open());
        assert!(group.read(cx).is_sftp_open());
        assert_eq!(sftp_a.read(cx).remote_path_for_test(), "/etc");
        assert_eq!(sftp_b.read(cx).remote_path_for_test(), "/opt");
    });
    assert!(
        vcx.debug_bounds("sftp-host-badge:host-1").is_none(),
        "拆回独立标签页后，SFTP 导航栏不应再显示会话组主机徽标"
    );

    vcx.update(|window, cx| {
        dock_area.update(cx, |area, cx| {
            area.select_panel(PanelId::from(group.entity_id()), window, cx);
        });
        window.draw(cx).clear(cx);
    });
    assert!(
        vcx.debug_bounds("sftp-host-badge:host-2").is_some(),
        "切回会话组标签页后，共享 SFTP 抽屉应保持打开并展示留守主机 B"
    );
}
