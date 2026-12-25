
use super::*;

use crate::service::HostService;
use crate::ui::bars::{
    DIRECTORY_PROBE, DUPLICATE_PROBE, RECONNECT_PROBE, SCHEME_PROBE, SFTP_PROBE,
    SPLIT_GROUP_PROBE, TIMESTAMPS_PROBE,
};

/// 把这一栏完整画一遍：layout → prepaint → paint 全走完。
///
/// 存在的理由是一次真的翻车：把终端拆成 [`TerminalPane`] 之后元素树深了
/// 一层，`cargo check`、clippy、单元测试全绿，一连主机就
/// `has overflowed its stack`。那种错编译期看不见，只有把树真的走一遍
/// 才掉得出来 —— 所以这个测试不断言任何具体样式，它断言的是"画得完"。
///
/// **它也是那条线的量尺。** libtest 每个测试跑在自己的线程上，栈大小听
/// `RUST_MIN_STACK` 的，所以画一帧到底要多少栈可以直接卡出来：
///
/// ```text
/// RUST_MIN_STACK=1048576 cargo test --bin winssh-pro ui::panels::terminal::tests
/// ```
///
/// 崩的那天量出来是 1.0~1.25 MiB，而 MSVC 给可执行文件的默认栈正好 1 MiB
/// —— 那就是原因。之后两头都动了：`Cargo.toml` 把自己这个 crate 开到
/// `opt-level=1`（帧瘦下来，需求落到 0.38~0.5 MiB），`build.rs` 把栈抬到
/// 8 MiB。哪天这个数字又开始爬，上面那行就能看出来。
#[gpui_kit::test]
fn the_panel_draws_all_the_way_through(cx: &mut gpui_kit::TestAppContext) {
    let (_panel, cx) = draw_panel(cx);
    // 再画一帧：第一帧和后续帧走的不是同一条路（元素状态、焦点、
    // 上一帧量出来的网格尺寸都只有第二帧才读得到）。
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// 信息栏里的当前目录可以直接复制，复制内容取自终端上报的完整路径。
#[gpui_kit::test]
fn clicking_the_current_directory_copies_it_to_the_clipboard(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (panel, cx) = draw_panel(cx);
    let pane = panel.read_with(cx, |panel, _| panel.active_pane().expect("活动窗格").clone());
    let emulator = pane.read_with(cx, |pane, _| {
        pane.emulator().cloned().expect("空终端应该有模拟器")
    });

    cx.update(|_, cx| {
        emulator.update(cx, |emulator, cx| {
            emulator.write_output(b"\x1b]7;file://host/opt\x07", cx);
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let directory = cx
        .debug_bounds(DIRECTORY_PROBE)
        .expect("信息栏上应该显示当前目录");
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("unchanged".to_owned()));
    cx.simulate_click(directory.center(), gpui_kit::Modifiers::none());

    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("/opt"));
}

/// 没有终端上报目录时显示破折号，点击该占位文本不能覆盖剪贴板。
#[gpui_kit::test]
fn clicking_an_unknown_current_directory_does_not_copy(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (_panel, cx) = draw_panel(cx);
    let directory = cx
        .debug_bounds(DIRECTORY_PROBE)
        .expect("信息栏上应该显示目录占位符");
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string("unchanged".to_owned()));
    cx.simulate_click(directory.center(), gpui_kit::Modifiers::none());

    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some("unchanged"));
}

/// 库里有这台主机时，快捷键路径（`has_history`）能正常挂上且信息栏不再多出按钮。
///
/// 端口转发、命令历史、资源监控已收拢到右侧活动栏，即便主机有历史记录，
/// SFTP 按钮也应当紧挨在复制会话左边（中间没有被监控按钮隔开）。
#[gpui_kit::test]
fn a_session_backed_by_a_host_record_keeps_history_out_of_info_bar(
    cx: &mut gpui_kit::TestAppContext,
) {
    // 开窗之前把这一下阻塞做完，之后一次异步都不能再发
    // （见 [`crate::service::SnippetService::in_memory_blocking`]）。
    let history = CommandHistoryService::in_memory_blocking();
    let (panel, cx) = draw_panel(cx);

    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.history = Some(history);
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });
    // 再画一帧：理由同 [`the_panel_draws_all_the_way_through`]。
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let split_group = cx
        .debug_bounds(SPLIT_GROUP_PROBE)
        .expect("信息栏上该有分屏按钮组");
    let sftp = cx
        .debug_bounds(SFTP_PROBE)
        .expect("SSH 会话的信息栏上该保留 SFTP 面板按钮");
    let duplicate = cx
        .debug_bounds(DUPLICATE_PROBE)
        .expect("SSH 会话的信息栏上该有复制会话按钮");
    assert!(
        sftp.size.width > px(0.) && sftp.size.height > px(0.),
        "SFTP 面板按钮被压没了（{:?}）",
        sftp.size
    );
    let split_to_sftp = sftp.origin.x - (split_group.origin.x + split_group.size.width);
    assert!(
        split_to_sftp >= px(0.) && split_to_sftp < px(16.),
        "分屏组应当紧挨着 SFTP 按钮，中间不该再有端口转发与命令历史按钮（split={split_group:?}, sftp={sftp:?}）"
    );
    let sftp_to_duplicate = duplicate.origin.x - (sftp.origin.x + sftp.size.width);
    assert!(
        sftp_to_duplicate >= px(0.) && sftp_to_duplicate < px(16.),
        "SFTP 按钮应当紧挨在复制会话左边，中间不该再有资源监控按钮（sftp={sftp:?}, duplicate={duplicate:?}）"
    );
}

/// 库里有这台主机时，信息栏上多一颗配色按钮；本机 shell 那一档不摆。
///
/// 它和命令历史那一颗跟着同一个条件（`saved_host`），走的却是另一条分支，
/// 不专门画一遍就没有用例走到它。反面同样要钉：本机 shell 没有主机记录，
/// 换出来的配色无处可存 —— 摆一颗存不下去的按钮比不摆更让人困惑。
#[gpui_kit::test]
fn a_session_backed_by_a_host_record_draws_its_scheme_button(cx: &mut gpui_kit::TestAppContext) {
    // 开窗之前把这一下阻塞做完，之后一次异步都不能再发
    // （见 [`HostService::in_memory_blocking`]）。
    let hosts = HostService::in_memory_blocking();
    let (panel, cx) = draw_panel(cx);

    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds(SCHEME_PROBE).is_none(),
        "本机 shell 不该摆配色那一颗"
    );

    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.hosts = Some(hosts);
            panel.host.terminal_scheme = "dracula".into();
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });
    // 再画一帧：理由同 [`the_panel_draws_all_the_way_through`]。
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let bounds = cx
        .debug_bounds(SCHEME_PROBE)
        .expect("库里有这台主机时该摆出配色那一颗");
    assert!(
        bounds.size.width > px(0.) && bounds.size.height > px(0.),
        "配色那一颗被压没了（{:?}）",
        bounds.size
    );
}

/// 断线之后重连是唯一的回头路，信息栏上得摆着那一颗。
///
/// 这个壳用的是 `Source::Detached`，测试里等同 SSH 那一档（见
/// [`Source::can_reconnect`]）；本机 shell 与 WSL 不画它。
#[gpui_kit::test]
fn the_bar_draws_a_reconnect_button(cx: &mut gpui_kit::TestAppContext) {
    let (_panel, cx) = draw_panel(cx);
    // 再画一帧：理由同 [`the_panel_draws_all_the_way_through`]。
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let bounds = cx
        .debug_bounds(RECONNECT_PROBE)
        .expect("SSH 会话的信息栏上该有重连按钮");
    assert!(
        bounds.size.width > px(0.) && bounds.size.height > px(0.),
        "重连按钮被压没了（{:?}）",
        bounds.size
    );
}

/// 复制会话要挨着重连、摆在它左边：想再开一份时眼睛不必离开这排按钮。
#[gpui_kit::test]
fn the_bar_draws_a_duplicate_button_left_of_reconnect(cx: &mut gpui_kit::TestAppContext) {
    let (_panel, cx) = draw_panel(cx);
    // 再画一帧：理由同 [`the_panel_draws_all_the_way_through`]。
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let duplicate = cx
        .debug_bounds(DUPLICATE_PROBE)
        .expect("SSH 会话的信息栏上该有复制会话按钮");
    let reconnect = cx
        .debug_bounds(RECONNECT_PROBE)
        .expect("SSH 会话的信息栏上该有重连按钮");
    assert!(
        duplicate.size.width > px(0.) && duplicate.size.height > px(0.),
        "复制会话按钮被压没了（{:?}）",
        duplicate.size
    );
    assert!(
        duplicate.origin.x + duplicate.size.width <= reconnect.origin.x,
        "复制会话该摆在重连左边（{:?} vs {:?}）",
        duplicate,
        reconnect
    );
}

/// 重连只对真 SSH 会话接：本机 shell 与 WSL 没有远端连接可重拨。
#[test]
fn only_ssh_sessions_can_reconnect() {
    assert!(Source::Ssh.can_reconnect());
    assert!(!Source::Local.can_reconnect());
    assert!(!Source::Wsl("Ubuntu".into()).can_reconnect());
    assert!(Source::Detached.can_reconnect());
}

/// 换配色要推给**每一个**窗格，不只是活动的那一半。
///
/// 窗格手上那份 `Host` 是构造时拷的一份快照，靠标签页推下去才跟着变
/// （见 [`TerminalPane::set_terminal_scheme`]）。只推一半的话，分屏出来的
/// 另一半会一直画着开会话那一刻的配色 —— 两半并排摆着，一眼就看得出来。
#[gpui_kit::test]
fn switching_the_scheme_reaches_every_pane(cx: &mut gpui_kit::TestAppContext) {
    let (panel, cx) = draw_panel(cx);
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_split(SplitLayout::Quad, window, cx)
        })
    });
    cx.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.apply_session_scheme("dracula".into(), cx)
        })
    });

    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.panes.len(), 4, "这一档是四宫格");
        assert_eq!(panel.host.terminal_scheme, "dracula");
        for (ix, pane) in panel.panes.iter().enumerate() {
            assert_eq!(
                pane.read(cx).terminal_scheme(),
                "dracula",
                "第 {ix} 半没跟上"
            );
        }
    });
}

/// 换外观（配色 + 字号覆盖）同样要推给每一个分屏窗格，不能只改活动窗格。
#[gpui_kit::test]
fn switching_appearance_reaches_every_pane(cx: &mut gpui_kit::TestAppContext) {
    let (panel, cx) = draw_panel(cx);
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_split(SplitLayout::Quad, window, cx)
        })
    });
    cx.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.apply_session_appearance("nord".into(), Some(17.), cx)
        })
    });

    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.panes.len(), 4);
        assert_eq!(panel.host.terminal_scheme, "nord");
        assert_eq!(panel.host.terminal_font_size, Some(17.));
        for (ix, pane) in panel.panes.iter().enumerate() {
            assert_eq!(pane.read(cx).terminal_scheme(), "nord", "第 {ix} 半配色没跟上");
            assert_eq!(
                pane.read(cx).terminal_font_size(),
                Some(17.),
                "第 {ix} 半字号没跟上"
            );
        }
    });

    // 切回跟随全局字号（None）同样要推到每一个窗格。
    cx.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.apply_session_appearance("nord".into(), None, cx)
        })
    });

    panel.read_with(cx, |panel, cx| {
        assert_eq!(panel.host.terminal_font_size, None);
        for (ix, pane) in panel.panes.iter().enumerate() {
            assert_eq!(
                pane.read(cx).terminal_font_size(),
                None,
                "第 {ix} 半未切回跟随全局字号"
            );
        }
    });
}

/// 三档分屏都要画得出来，包括中间那条拖得动的分隔条。
#[gpui_kit::test]
fn every_split_layout_draws(cx: &mut gpui_kit::TestAppContext) {
    let (panel, cx) = draw_panel(cx);
    for layout in [
        SplitLayout::Columns,
        SplitLayout::Rows,
        SplitLayout::Quad,
        SplitLayout::Single,
        SplitLayout::Rows,
        SplitLayout::Quad,
    ] {
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| panel.set_split(layout, window, cx));
            window.draw(cx).clear(cx);
        });
        let panes = panel.read_with(cx, |panel, _| panel.panes.len());
        assert_eq!(panes, layout.panes(), "{layout:?} 的窗格数不对");
    }
}

/// 收回单屏时留下的必须是**最初那个**窗格，而不是刚变得活动的第二半。
///
/// 线上踩过的坑：分屏后在其中一半跑着任务，再收回单屏，那一半连同 shell
/// 一起被丢掉，变成了一个重新登录的新终端。分屏新开的窗格从创建起就是
/// 活动的，按活动窗格保留正好会丢掉最初那个正在干活的会话。
#[gpui_kit::test]
fn collapsing_keeps_the_first_pane(cx: &mut gpui_kit::TestAppContext) {
    let (panel, cx) = draw_panel(cx);
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_split(SplitLayout::Rows, window, cx)
        })
    });
    let first = panel.read_with(cx, |panel, _| {
        assert_eq!(panel.active, 1, "新开的那一半应当是活动的");
        panel.panes[0].entity_id()
    });
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_split(SplitLayout::Single, window, cx)
        })
    });
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.panes.len(), 1);
        assert_eq!(panel.active, 0);
        assert_eq!(panel.panes[0].entity_id(), first, "最初那个窗格被换掉了");
    });
}

/// 分屏的每一半右上角都有一颗关闭按钮，点哪一颗只收掉哪一半。
///
/// 线上踩过的坑：终端右键设成"粘贴"档时没有右键菜单，分屏的窗格就没法
/// 单独关掉。按钮浮在网格上，单屏时不画 —— 那条路径由标签页自己的关闭
/// 按钮负责。
#[gpui_kit::test]
fn each_split_pane_has_a_close_button(cx: &mut gpui_kit::TestAppContext) {
    let (panel, cx) = draw_panel(cx);
    assert!(
        cx.debug_bounds("terminal-pane-close-0").is_none(),
        "单屏不该多出一颗窗格关闭按钮"
    );

    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_split(SplitLayout::Rows, window, cx)
        });
        window.draw(cx).clear(cx);
    });

    let (first, second) = panel.read_with(cx, |panel, _| {
        assert_eq!(panel.panes.len(), 2);
        (panel.panes[0].entity_id(), panel.panes[1].entity_id())
    });
    assert!(
        cx.debug_bounds("terminal-pane-close-0").is_some(),
        "上半边没画出关闭按钮"
    );
    let close = cx
        .debug_bounds("terminal-pane-close-1")
        .expect("下半边没画出关闭按钮");

    cx.simulate_click(close.center(), gpui_kit::Modifiers::none());

    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.split, SplitLayout::Single);
        assert_eq!(panel.panes.len(), 1);
        assert_eq!(
            panel.panes[0].entity_id(),
            first,
            "点第二半的关闭，收错了窗格"
        );
        assert_ne!(panel.panes[0].entity_id(), second);
    });
}

/// 四宫格里关掉一格，只少这一个终端；剩下三格继续画出来。
///
/// 固定档位没有"三格"这一档，不能为了凑回两格或单屏再顺手关掉一个
/// 正在跑任务的终端。三格排成"首窗格占左列、另两格在右列上下"。
#[gpui_kit::test]
fn closing_a_quad_pane_keeps_the_other_three(cx: &mut gpui_kit::TestAppContext) {
    let (panel, cx) = draw_panel(cx);
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_split(SplitLayout::Quad, window, cx)
        });
        window.draw(cx).clear(cx);
    });

    let ids = panel.read_with(cx, |panel, _| {
        assert_eq!(panel.panes.len(), 4);
        assert_eq!(panel.split, SplitLayout::Quad);
        panel
            .panes
            .iter()
            .map(|pane| pane.entity_id())
            .collect::<Vec<_>>()
    });
    for (at, probe) in [
        "terminal-pane-close-0",
        "terminal-pane-close-1",
        "terminal-pane-close-2",
        "terminal-pane-close-3",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(cx.debug_bounds(probe).is_some(), "第 {at} 格没画出关闭按钮");
    }

    let close = cx
        .debug_bounds("terminal-pane-close-3")
        .expect("右下那一格没画出关闭按钮");
    cx.simulate_click(close.center(), gpui_kit::Modifiers::none());

    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.split, SplitLayout::Quad, "三格还应留在四宫格档");
        assert_eq!(panel.panes.len(), 3, "关一格不该连带收起别的终端");
        assert_eq!(panel.panes[0].entity_id(), ids[0]);
        assert_eq!(panel.panes[1].entity_id(), ids[1]);
        assert_eq!(panel.panes[2].entity_id(), ids[2]);
    });

    // 再关掉右列上半格，剩左列那格与右列下半格，左右排。
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let close = cx
        .debug_bounds("terminal-pane-close-1")
        .expect("三格布局里右列上半格没画出关闭按钮");
    cx.simulate_click(close.center(), gpui_kit::Modifiers::none());

    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.split, SplitLayout::Columns);
        assert_eq!(panel.panes.len(), 2);
        assert_eq!(panel.panes[0].entity_id(), ids[0]);
        assert_eq!(panel.panes[1].entity_id(), ids[2]);
    });
}

/// 四宫格关掉一格后仍是四宫格档，再点这一档要把缺的那格补回来。
#[gpui_kit::test]
fn choosing_quad_again_refills_the_missing_pane(cx: &mut gpui_kit::TestAppContext) {
    let (panel, cx) = draw_panel(cx);
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_split(SplitLayout::Quad, window, cx)
        });
        window.draw(cx).clear(cx);
    });
    let ids = panel.read_with(cx, |panel, _| {
        panel
            .panes
            .iter()
            .map(|pane| pane.entity_id())
            .collect::<Vec<_>>()
    });

    let close = cx
        .debug_bounds("terminal-pane-close-2")
        .expect("左下那一格没画出关闭按钮");
    cx.simulate_click(close.center(), gpui_kit::Modifiers::none());
    panel.read_with(cx, |panel, _| assert_eq!(panel.panes.len(), 3));

    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_split(SplitLayout::Quad, window, cx)
        });
        window.draw(cx).clear(cx);
    });
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.split, SplitLayout::Quad);
        assert_eq!(panel.panes.len(), 4, "缺的那格没补回来");
        assert_eq!(panel.panes[0].entity_id(), ids[0]);
        assert_eq!(panel.panes[1].entity_id(), ids[1]);
        assert_eq!(panel.panes[2].entity_id(), ids[3]);
    });
}

/// 从四宫格直接收回单屏，留下的仍是首窗格。
#[gpui_kit::test]
fn collapsing_the_quad_keeps_the_first_pane(cx: &mut gpui_kit::TestAppContext) {
    let (panel, cx) = draw_panel(cx);
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_split(SplitLayout::Quad, window, cx)
        })
    });
    let first = panel.read_with(cx, |panel, _| {
        assert_eq!(panel.active, 3, "最后补进来的那一格应当是活动的");
        panel.panes[0].entity_id()
    });
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.set_split(SplitLayout::Single, window, cx)
        })
    });
    panel.read_with(cx, |panel, _| {
        assert_eq!(panel.panes.len(), 1);
        assert_eq!(panel.panes[0].entity_id(), first, "四宫格收屏换掉了首窗格");
    });
}

/// 把面板放进真正的 Dock 里画。
///
/// 光把面板当根视图画是不够的：标签条那条路（[`Panel::title`]）、
/// `on_added_to` 的取焦、以及 Dock 交给 [`Focusable`] 的那次问询，
/// 都只有真的挂进 `DockArea` 才会走到。
fn draw_panel(
    cx: &mut gpui_kit::TestAppContext,
) -> (Entity<TerminalPanel>, &mut gpui_kit::VisualTestContext) {
    let (harness, cx) = dock_harness(cx);
    let panel = harness.read_with(cx, |harness, _| harness.panel.clone());
    (panel, cx)
}

/// 同上，但把 Dock 也交出来 —— [`TerminalPanel::active_in`] 要从它身上找。
fn dock_harness(
    cx: &mut gpui_kit::TestAppContext,
) -> (Entity<Harness>, &mut gpui_kit::VisualTestContext) {
    use gpui_kit::component::{
        Root,
        dock::{DockSkin, panel_handle},
    };

    cx.update(gpui_kit::init);
    let mut harness_slot = None;
    let (_root, cx) = cx.add_window_view(|window, cx| {
        let (dock_area, _skin) = DockSkin::dock_area("test-dock", Some(1), window, cx);
        let panel = TerminalPanel::new_detached(dock_area.downgrade(), window, cx);
        dock_area.update(cx, |area, cx| {
            area.add_panel_view(
                panel_handle(panel.clone()),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
        });
        let harness = cx.new(|_| Harness { dock_area, panel });
        harness_slot = Some(harness.clone());
        // 路径点击会弹通知，测试窗口也要有组件库的 Root 承接通知状态。
        Root::new(harness, window, cx)
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (harness_slot.expect("测试面板刚建出来"), cx)
}

/// 存活状态翻面了才报，没变就不报。
///
/// 后半句和前半句一样要紧：窗格报上来的 `Changed` 里也包含"标题变了"，
/// 而多数 shell 的 `PS1` 每出一次提示符就设一次标题 —— 照着它每次都往外
/// 报，主机列表就会跟着对端的提示符重建。
#[gpui_kit::test]
fn liveness_is_reported_only_when_it_flips(cx: &mut gpui_kit::TestAppContext) {
    use std::{cell::Cell, rc::Rc};

    let (panel, cx) = draw_panel(cx);

    let count = Rc::new(Cell::new(0usize));
    let seen = count.clone();
    // 订阅要留着：`Subscription` 一掉这条线就断了。
    let _subscription = cx.update(|_, cx| {
        cx.subscribe(&panel, move |_, event: &SessionEvent, _| {
            if event == &SessionEvent::LivenessChanged {
                seen.set(seen.get() + 1);
            }
        })
    });

    // 这个壳里的窗格是**占位终端**（见 [`PaneOrigin::Detached`]），背后
    // 没有字节源，所以它不算活着（`Emulator::live`）。把记录拨成"连着"
    // 再同步一次，那就是一次翻面 —— 标签页上那颗点、主机卡片上的会话点
    // 认的都是这一个数。
    cx.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.alive = true;
            panel.sync_liveness(cx);
        })
    });
    assert_eq!(count.get(), 1, "翻面了要报一声");

    cx.update(|_, cx| {
        panel.update(cx, |panel, cx| {
            panel.sync_liveness(cx);
            panel.sync_liveness(cx);
        })
    });
    assert_eq!(count.get(), 1, "状态没动还在报");
}

/// 关掉标签页要报一声 [`SessionEvent::Ended`]。
///
/// 主机列表全靠这一句把那条会话从名册上划掉：Dock 是把面板摘出布局树
/// **之后**才通知它的，那一刻它自己还活着、窗格里的 shell 也还没退，
/// 除了它自己说，没有谁读得出"这条会话没了"。
#[gpui_kit::test]
fn closing_a_session_says_so(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::component::dock::{DockLayout, panel_handle};
    use std::{cell::Cell, rc::Rc};

    let (harness, cx) = dock_harness(cx);
    let (dock_area, panel) = harness.read_with(cx, |harness, _| {
        (harness.dock_area.clone(), harness.panel.clone())
    });

    // 先让中心区只放欢迎页，再移除它并重新接入会话，复现真实流程：
    // 欢迎页关闭后中心区只剩下一条会话，此时会话仍然应该能关掉。
    let welcome = cx.update(|window, cx| {
        let welcome = crate::ui::panels::WelcomePanel::new(window, cx);
        dock_area.update(cx, |area, cx| {
            area.set_center(
                DockLayout::tabs().panel_view(panel_handle(welcome.clone()), cx),
                window,
                cx,
            );
        });
        welcome
    });
    cx.update(|window, cx| {
        dock_area.update(cx, |area, cx| {
            area.remove_panel(welcome.clone(), window, cx);
            area.add_panel_view(
                panel_handle(panel.clone()),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
        });
        window.draw(cx).clear(cx);
    });

    let ended = Rc::new(Cell::new(false));
    let heard = ended.clone();
    let _subscription = cx.update(|_, cx| {
        cx.subscribe(&panel, move |_, event: &SessionEvent, _| {
            if event == &SessionEvent::Ended {
                heard.set(true);
            }
        })
    });

    cx.update(|window, cx| panel.update(cx, |panel, cx| panel.close(window, cx)));
    // 关闭是挪到帧末做的（见 [`TerminalPanel::close`]），所以要再走一帧。
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(ended.get(), "关掉标签页之后没人知道这条会话结束了");
}

/// 本机 shell 不接需要 SSH 连接的动作（文件栏、监控、端口转发快捷键）。
///
/// 它们背后都是"在这条 SSH 连接上再开一条通道"，本机根本没有连接 ——
/// 动作接上去的话要么没反应，要么开出一栏永远连不上的空面板。
#[test]
fn a_local_shell_has_no_ssh_only_actions() {
    assert!(Source::Ssh.over_ssh());
    assert!(!Source::Local.over_ssh(), "本机 shell 不该接 SSH 专属动作");
}

/// 没有 SSH 连接的会话对智能助手是不存在的。
///
/// 助手唯一的工具是"在这条连接上另开一条 exec 通道"，本机 shell 没有
/// 连接可借。这条守的是那道结构上的门：不是提示词里说它不该碰本机，
/// 而是它压根拿不到本机这一条。
#[gpui_kit::test]
fn a_session_without_ssh_is_invisible_to_the_assistant(cx: &mut gpui_kit::TestAppContext) {
    let (panel, cx) = draw_panel(cx);
    panel.read_with(cx, |panel, cx| {
        assert!(panel.ssh.is_none(), "这个壳本来就没有 SSH 连接");
        assert!(panel.session_target(cx).is_none(), "没有连接却译得出目标");
    });
}

/// 中心区里那条活动会话找得到。
///
/// 侧边栏的命令片段全靠这一趟：`active_in` 要走一遍 Dock 的布局树，
/// 从每个标签组的活动标签上把面板取出来再 `downcast`。这条路认不出面板
/// 类型的话它只会安静地返回 `None`，界面上的表现是"发送"按下去永远只弹
/// 一句"没有会话在前面"—— 编译器一个字都不会说。
#[gpui_kit::test]
fn the_active_session_is_found_through_the_dock(cx: &mut gpui_kit::TestAppContext) {
    let (harness, cx) = dock_harness(cx);
    let (dock_area, panel) = harness.read_with(cx, |harness, _| {
        (harness.dock_area.clone(), harness.panel.clone())
    });

    cx.update(|window, cx| {
        let found =
            TerminalPanel::active_in(&dock_area, window, cx).expect("中心区里就停着一条会话");
        assert_eq!(found.entity_id(), panel.entity_id());
    });
}

/// 中心区里只有别的面板（欢迎页那种）时是"没有会话"，不是 panic ——
/// `downcast` 认不出的一律跳过。
#[gpui_kit::test]
fn a_dock_without_a_terminal_has_no_active_session(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::component::dock::{DockSkin, panel_handle};

    cx.update(gpui_kit::init);
    let (harness, cx) = cx.add_window_view(|window, cx| {
        let (dock_area, _skin) = DockSkin::dock_area("test-dock-empty", Some(1), window, cx);
        let welcome = crate::ui::panels::WelcomePanel::new(window, cx);
        dock_area.update(cx, |area, cx| {
            area.add_panel_view(
                panel_handle(welcome),
                DockPlacement::Center,
                None,
                window,
                cx,
            );
        });
        EmptyHarness { dock_area }
    });
    let dock_area = harness.read_with(cx, |harness, _| harness.dock_area.clone());
    cx.update(|window, cx| window.draw(cx).clear(cx));

    cx.update(|window, cx| {
        assert!(TerminalPanel::active_in(&dock_area, window, cx).is_none());
    });
}

struct EmptyHarness {
    dock_area: Entity<gpui_kit::component::dock::DockArea>,
}

impl Render for EmptyHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.dock_area.clone())
    }
}

/// 这条标签页一帧要多少 CPU。**平时不跑**（`#[ignore]`），要量的时候：
///
/// ```text
/// cargo test --release --bin winssh-pro terminal::tests::frame_cost \
///     -- --ignored --nocapture --test-threads=1
/// ```
///
/// 量的是"终端里正刷屏"这个场景：每帧给终端窗格一次 `cx.notify()`，然后
/// 整帧走完 layout/prepaint/paint。它是这一栏所有面板的预算表 ——
/// 终端每吐一批输出，Dock 那一层的面板缓存就不命中（见
/// [`crate::ui::panels::MonitorPanel`] 的模块文档），**整条标签页**连底部
/// SFTP 一起重建一遍，所以这里的数就是一帧的实际开销。
///
/// 监控 / 转发 / 历史已搬去右侧边栏（不在本标签页的子树里），不再计入这条
/// 量尺；监控自己那一栏的开销另有 [`MonitorPanel`] 的 `frame_cost`。
///
/// 落这条量尺时（release 档）：
///
/// | 开了什么 | 每帧 |
/// | --- | --- |
/// | 只有终端 | 0.8ms |
/// | 再加 SFTP 栏 | 4.8ms |
///
/// 120fps 的预算是 8.3ms。
#[gpui_kit::test]
#[ignore = "性能量尺，按需手动跑"]
fn frame_cost(cx: &mut gpui_kit::TestAppContext) {
    use std::time::Instant;

    /// 每帧先让终端窗格脏一次，再整帧画完 —— 终端刷屏时就是这个节奏。
    fn run(cx: &mut gpui_kit::VisualTestContext, pane: &Entity<TerminalPane>, label: &str) {
        for _ in 0..3 {
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        const FRAMES: u32 = 100;
        let start = Instant::now();
        for _ in 0..FRAMES {
            pane.update(cx, |_, cx| cx.notify());
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        println!("{label}: {:?}/frame", start.elapsed() / FRAMES);
    }

    let (panel, cx) = draw_panel(cx);
    let pane = panel.read_with(cx, |panel, _| panel.panes[0].clone());

    run(cx, &pane, "只有终端");
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| panel.toggle_sftp(window, cx));
    });
    run(cx, &pane, "再加 SFTP 栏");
}

/// WSL 会话有文件栏（走 `\\wsl.localhost` 共享）也有监控（采集经 `wsl.exe`
/// 进发行版跑），但没有 SSH 才成立的隧道 —— 本机 Shell 三样都没有。
#[test]
fn wsl_gets_file_panel_and_monitor_but_not_the_ssh_only_tunnel() {
    let wsl = Source::Wsl("Ubuntu-24.04".into());
    assert!(wsl.has_file_panel());
    assert!(wsl.has_monitor());
    assert!(!wsl.over_ssh());

    assert!(Source::Ssh.has_file_panel());
    assert!(Source::Ssh.has_monitor());
    assert!(Source::Ssh.over_ssh());

    assert!(!Source::Local.has_file_panel());
    assert!(!Source::Local.has_monitor());
    assert!(!Source::Local.over_ssh());
}

/// 信息栏提供独立的「执行时间」快捷开关，单击即可切换当前活动窗格的左槽显示。
#[gpui_kit::test]
fn the_bar_draws_a_command_timestamps_button_and_toggles_active_pane(
    cx: &mut gpui_kit::TestAppContext,
) {
    let _guard = crate::terminal::timestamps::exclusive_for_test();
    let (panel, cx) = draw_panel(cx);
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let btn = cx
        .debug_bounds(TIMESTAMPS_PROBE)
        .expect("信息栏上应展示命令执行时间切换按钮");
    assert!(btn.size.width > px(0.) && btn.size.height > px(0.));

    let before = panel.read_with(cx, |panel, cx| panel.command_timestamps(cx));
    cx.simulate_click(btn.center(), gpui_kit::Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let after = panel.read_with(cx, |panel, cx| panel.command_timestamps(cx));
    assert_ne!(before, after, "单击信息栏「执行时间」按钮应切换活动窗格开关");
}

struct Harness {
    dock_area: Entity<gpui_kit::component::dock::DockArea>,
    panel: Entity<TerminalPanel>,
}

impl Render for Harness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.dock_area.clone())
    }
}
