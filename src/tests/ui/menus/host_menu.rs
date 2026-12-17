use super::*;

#[test]
fn compact_duration_keeps_the_two_most_useful_units() {
    assert_eq!(format_duration(0), "0m");
    assert_eq!(format_duration(2 * 60 + 5 * 3600), "5h 2m");
    assert_eq!(format_duration(2 * 3600 + 15 * 60), "2h 15m");
    assert_eq!(format_duration(2 * 3600), "2h");
    assert_eq!(format_duration(3 * 86_400 + 6 * 3_600 + 45 * 60), "3d 6h");
    assert_eq!(format_duration(2 * 86_400), "2d");
}

#[gpui_kit::test]
fn newly_listed_session_is_selectable_after_loading(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{Focusable as _, component::Root};
    use std::cell::RefCell;

    cx.update(gpui_kit::init);
    let (root, cx) = cx.add_window_view(|window, cx| {
        let menu = PopupMenu::build(window, cx, |menu, _, _| {
            session_menu_items(menu, SessionMenuState::Loading, None)
        });
        Root::new(menu, window, cx)
    });
    let menu = root.read_with(cx, |root, _| {
        root.view().clone().downcast::<PopupMenu>().unwrap()
    });
    cx.update(|window, cx| {
        menu.focus_handle(cx).focus(window, cx);
        window.draw(cx).clear(cx);
    });

    let selected = Rc::new(RefCell::new(None));
    let on_action: HostActionHandler = {
        let selected = selected.clone();
        Rc::new(move |action, _, _| *selected.borrow_mut() = Some(action.clone()))
    };
    let rows = crate::ssh::tmux::parse_sessions("1|100|项目编译 | api\n0|80|日常开发\n", 110);
    cx.update(|window, cx| {
        menu.update(cx, |menu, cx| {
            menu.rebuild(window, cx, |menu, _, _| {
                session_menu_items(menu, SessionMenuState::Ready(rows), Some(on_action))
            });
        });
        window.draw(cx).clear(cx);
    });
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(
        *selected.borrow(),
        Some(HostAction::AttachPersistentSession("项目编译 | api".into()))
    );
}
