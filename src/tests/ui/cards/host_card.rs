use super::*;
use crate::assets::Assets;
use crate::host::{AuthMethod, MonitorIntervals};
use gpui_kit::AssetSource as _;

fn sample_host(kind: HostKind, platform: &str) -> Host {
    Host {
        id: "h1".into(),
        name: "web-01".into(),
        kind,
        user: "root".into(),
        hostname: "10.0.1.11".into(),
        port: kind.default_port(),
        platform: platform.into(),
        auth_method: AuthMethod::Password,
        password: "".into(),
        key_content: "".into(),
        key_passphrase: "".into(),
        jump_host_id: None,
        monitor_intervals: MonitorIntervals::default(),
        forwards: Vec::new(),
        tags: Vec::new(),
        proxy: Default::default(),
        vnc: Default::default(),
        rdp: Default::default(),
        serial: Default::default(),
        easytier: Default::default(),
        s3: Default::default(),
        ftp: Default::default(),
        webdav: Default::default(),
        sftp: Default::default(),
        terminal_scheme: "".into(),
        terminal_font_size: None,
        shell_integration: false,
        favorites: Vec::new(),
    }
}

/// 每种协议都必须能解析到真实内嵌的 SVG 字节：路径写错或漏登 `OWNED`
/// 会在界面上画成空白方块，编译期查不出来。
#[test]
fn every_kind_protocol_icon_resolves_to_svg_bytes() {
    for kind in HostKind::ALL {
        let path = protocol_icon(kind).path();
        let bytes = Assets
            .load(&path)
            .unwrap_or_else(|error| panic!("{kind:?} 图标 {path} 读取失败：{error}"))
            .unwrap_or_else(|| panic!("{kind:?} 图标 {path} 未内嵌进应用或默认组件资源"));
        assert!(
            bytes.starts_with(b"<svg"),
            "{kind:?} 图标 {path} 不是有效 SVG"
        );
    }
}

/// 十种协议的矢量图标互不重复：一列扫下来能靠轮廓分清协议类型。
#[test]
fn protocol_icons_are_unique_across_kinds() {
    let mut seen = std::collections::HashSet::new();
    for kind in HostKind::ALL {
        let path = protocol_icon(kind).path();
        assert!(
            seen.insert(path.clone()),
            "{kind:?} 的协议图标 {path} 与其他协议重复"
        );
    }
}

/// SSH 是默认类型，第一行右缘显示发行版简称；没填平台时不占位，让长主机名拿满整行。
#[test]
fn ssh_right_meta_shows_platform_or_nothing() {
    let ubuntu = sample_host(HostKind::Ssh, "Ubuntu 24.04");
    assert_eq!(
        right_meta(&ubuntu),
        Some(RightMeta::Platform("Ubuntu".into()))
    );

    let bare = sample_host(HostKind::Ssh, "");
    assert_eq!(right_meta(&bare), None);
}

/// 非 SSH 协议在第一行右缘显示协议微标，即便没有平台信息也能一眼和 SSH 区分。
#[test]
fn non_ssh_right_meta_always_shows_protocol_label() {
    for kind in HostKind::ALL {
        if kind == HostKind::Ssh {
            continue;
        }
        let host = sample_host(kind, "Windows");
        assert_eq!(right_meta(&host), Some(RightMeta::Protocol(kind.label())));
    }
}

/// 同一连击序列内，只要首击已在 ▶ 触发连接，后续连击无论是按钮还是行上都不再重复连接。
#[test]
fn click_streak_guards_against_duplicate_connect() {
    let mut connected_in_streak = false;

    assert!(decide_quick_connect(1, &mut connected_in_streak));
    assert!(connected_in_streak);
    assert!(!decide_quick_connect(2, &mut connected_in_streak));
    assert!(!decide_row_click(2, &mut connected_in_streak));

    // 下一次独立单击（行上）会重置连击标记，随后双击行可正常触发一次。
    assert!(decide_row_click(1, &mut connected_in_streak));
    assert!(!connected_in_streak);
    assert!(decide_row_click(2, &mut connected_in_streak));

    // 首击落在行上（未连接）、次击落到 ▶ 时仍能触发连接且仅此一次。
    assert!(decide_row_click(1, &mut connected_in_streak));
    assert!(decide_quick_connect(2, &mut connected_in_streak));
    assert!(!decide_quick_connect(3, &mut connected_in_streak));

    // 间隔后的两次独立单击（`click_count == 1`）每次都能打开一个新会话。
    assert!(decide_quick_connect(1, &mut connected_in_streak));
    assert!(decide_quick_connect(1, &mut connected_in_streak));
}

#[cfg(test)]
mod ui_interactions {
    use super::*;
    use gpui_kit::{
        Context, InputEvent as _, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
        MouseUpEvent, Render, Window, div, px,
    };
    use std::cell::Cell;

    struct CardHarness {
        host: Host,
        select_count: Rc<Cell<usize>>,
        connect_count: Rc<Cell<usize>>,
    }

    impl Render for CardHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let select_count = self.select_count.clone();
            let connect_by_row = self.connect_count.clone();
            let connect_by_action = self.connect_count.clone();

            div().w(px(300.)).p_2().child(
                HostCard::new("host-0", self.host.clone(), HostStatus::default())
                    .on_click(move |event, _, _| {
                        if event.click_count() >= 2 {
                            connect_by_row.set(connect_by_row.get() + 1);
                        } else {
                            select_count.set(select_count.get() + 1);
                        }
                    })
                    .on_action(move |action, _, _| {
                        if action == &HostAction::OpenTerminal {
                            connect_by_action.set(connect_by_action.get() + 1);
                        }
                    }),
            )
        }
    }

    fn setup_card(
        cx: &mut gpui_kit::TestAppContext,
    ) -> (
        Rc<Cell<usize>>,
        Rc<Cell<usize>>,
        &mut gpui_kit::VisualTestContext,
    ) {
        cx.update(gpui_kit::init);
        let select_count = Rc::new(Cell::new(0));
        let connect_count = Rc::new(Cell::new(0));
        let sc = select_count.clone();
        let cc = connect_count.clone();

        let (_view, cx) = cx.add_window_view(|_, _| CardHarness {
            host: sample_host(HostKind::S3, ""),
            select_count: sc,
            connect_count: cc,
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        // 先悬停卡片，让浮层操作区（▶ 与 ⋮）显形后再读取按钮位置。
        let card_center = cx
            .debug_bounds("host-card:h1")
            .expect("主机卡片未画出")
            .center();
        cx.update(|window, cx| {
            window.dispatch_event(
                MouseMoveEvent {
                    position: card_center,
                    pressed_button: None,
                    modifiers: Modifiers::none(),
                }
                .to_platform_input(),
                cx,
            );
            window.draw(cx).clear(cx);
        });
        (select_count, connect_count, cx)
    }

    fn dispatch_click(
        cx: &mut gpui_kit::VisualTestContext,
        position: gpui_kit::Point<Pixels>,
        click_count: usize,
    ) {
        cx.update(|window, cx| {
            window.dispatch_event(
                MouseMoveEvent {
                    position,
                    pressed_button: None,
                    modifiers: Modifiers::none(),
                }
                .to_platform_input(),
                cx,
            );
            window.draw(cx).clear(cx);
            window.dispatch_event(
                MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::none(),
                    click_count,
                    first_mouse: false,
                }
                .to_platform_input(),
                cx,
            );
            window.dispatch_event(
                MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::none(),
                    click_count,
                }
                .to_platform_input(),
                cx,
            );
        });
    }

    /// 双击悬停浮出的 ▶ 按钮时，仅连接一次（不会因为 click_count=1/2 连开两次，也不会冒泡到行双击）。
    #[gpui_kit::test]
    fn double_clicking_quick_connect_button_connects_only_once(cx: &mut gpui_kit::TestAppContext) {
        let (select_count, connect_count, cx) = setup_card(cx);
        let button_pos = cx
            .debug_bounds("host-card-connect:h1")
            .expect("▶ 快捷连接按钮未画出")
            .center();

        dispatch_click(cx, button_pos, 1);
        dispatch_click(cx, button_pos, 2);

        assert_eq!(connect_count.get(), 1, "双击 ▶ 按钮不应重复连接两次");
        assert_eq!(select_count.get(), 0, "点击 ▶ 按钮不应冒泡成选中卡片");
    }

    /// 首击命中 ▶ 按钮、次击稍微偏出到卡片行上时，仍只连接一次。
    #[gpui_kit::test]
    fn double_click_starting_on_button_and_ending_on_row_connects_only_once(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (_select_count, connect_count, cx) = setup_card(cx);
        let button_pos = cx
            .debug_bounds("host-card-connect:h1")
            .expect("▶ 快捷连接按钮未画出")
            .center();
        let row_pos = cx
            .debug_bounds("host-card:h1")
            .expect("主机卡片未画出")
            .left_center()
            + gpui_kit::point(px(24.), px(0.));

        dispatch_click(cx, button_pos, 1);
        dispatch_click(cx, row_pos, 2);

        assert_eq!(connect_count.get(), 1, "首击按钮+次击偏到行上不应重复连接");
    }

    /// 正常双击卡片主体（避开 ▶ 按钮）依然只连接一次。
    #[gpui_kit::test]
    fn double_clicking_card_body_connects_once(cx: &mut gpui_kit::TestAppContext) {
        let (select_count, connect_count, cx) = setup_card(cx);
        let row_pos = cx
            .debug_bounds("host-card:h1")
            .expect("主机卡片未画出")
            .left_center()
            + gpui_kit::point(px(24.), px(0.));

        dispatch_click(cx, row_pos, 1);
        dispatch_click(cx, row_pos, 2);

        assert_eq!(select_count.get(), 1);
        assert_eq!(connect_count.get(), 1);
    }

    /// 首击落在卡片行上、次击落到 ▶ 按钮时，仍会连接一次且仅连接一次。
    #[gpui_kit::test]
    fn double_click_starting_on_row_and_ending_on_button_connects_once(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (select_count, connect_count, cx) = setup_card(cx);
        let row_pos = cx
            .debug_bounds("host-card:h1")
            .expect("主机卡片未画出")
            .left_center()
            + gpui_kit::point(px(24.), px(0.));
        let button_pos = cx
            .debug_bounds("host-card-connect:h1")
            .expect("▶ 快捷连接按钮未画出")
            .center();

        dispatch_click(cx, row_pos, 1);
        dispatch_click(cx, button_pos, 2);

        assert_eq!(select_count.get(), 1);
        assert_eq!(connect_count.get(), 1);
    }

    /// 两次独立的单击（非连击）点击 ▶ 按钮，每次都正常触发连接。
    #[gpui_kit::test]
    fn separate_single_clicks_on_button_each_connect(cx: &mut gpui_kit::TestAppContext) {
        let (_select_count, connect_count, cx) = setup_card(cx);
        let button_pos = cx
            .debug_bounds("host-card-connect:h1")
            .expect("▶ 快捷连接按钮未画出")
            .center();

        dispatch_click(cx, button_pos, 1);
        dispatch_click(cx, button_pos, 1);

        assert_eq!(connect_count.get(), 2);
    }
}
