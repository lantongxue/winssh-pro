use std::cell::RefCell;

use super::*;

#[test]
fn only_remove_action_is_marked_destructive() {
    assert!(!ProbeNodeAction::ViewDetail.destructive());
    assert!(!ProbeNodeAction::OpenSsh.destructive());
    assert!(!ProbeNodeAction::OpenSftp.destructive());
    assert!(ProbeNodeAction::Remove.destructive());
}

#[gpui_kit::test]
fn selecting_last_menu_item_emits_remove_action(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{Focusable as _, component::Root};

    cx.update(gpui_kit::init);
    let triggered = Rc::new(RefCell::new(None));
    let on_action: ProbeNodeActionHandler = {
        let triggered = triggered.clone();
        Rc::new(move |action, _, _| *triggered.borrow_mut() = Some(action))
    };

    let (root, cx) = cx.add_window_view(|window, cx| {
        let menu = PopupMenu::build(window, cx, ProbeNodeMenu::items_for(Some(on_action)));
        Root::new(menu, window, cx)
    });
    let menu = root.read_with(cx, |root, _| {
        root.view().clone().downcast::<PopupMenu>().unwrap()
    });
    cx.update(|window, cx| {
        menu.focus_handle(cx).focus(window, cx);
        window.draw(cx).clear(cx);
    });

    // 4 项里第 4 项（跳过分隔线）是「移出全球监测」；向上按一次即可从底部命中末项。
    cx.simulate_keystrokes("up enter");
    cx.run_until_parked();
    assert_eq!(*triggered.borrow(), Some(ProbeNodeAction::Remove));
}
