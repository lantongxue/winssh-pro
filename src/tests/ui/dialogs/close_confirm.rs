use super::*;
use gpui_kit::component::Root;
use std::cell::RefCell;

struct EmptyHost;

impl Render for EmptyHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full()
    }
}

fn open_window(cx: &mut gpui_kit::TestAppContext) -> &mut gpui_kit::VisualTestContext {
    cx.update(gpui_kit::init);
    let (_root, cx) = cx.add_window_view(|window, cx| {
        Root::new(cx.new(|_| EmptyHost), window, cx)
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx
}

#[test]
fn close_choice_maps_to_expected_default_action() {
    assert_eq!(
        CloseChoice::MinimizeToTray.to_default_action(),
        CloseAction::MinimizeToTray
    );
    assert_eq!(CloseChoice::Quit.to_default_action(), CloseAction::Quit);
}

/// 弹窗正常绘制，且同一窗口已开着一份确认弹窗时不再重复叠加第二层。
#[gpui_kit::test]
fn dialog_draws_and_prevents_duplicate_opening(cx: &mut gpui_kit::TestAppContext) {
    let cx = open_window(cx);

    let first = cx.update(|window, cx| CloseConfirmDialog::open(Rc::new(|_, _, _| {}), window, cx));
    assert!(first);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.update(|window, cx| window.has_active_dialog(cx)));

    // 弹窗正开着时再点关闭不该叠出第二层。
    let second =
        cx.update(|window, cx| CloseConfirmDialog::open(Rc::new(|_, _, _| {}), window, cx));
    assert!(!second, "已打开关闭确认弹窗时不应重复叠加");

    // 关掉之后可以重新打开。
    cx.update(|window, cx| {
        clear_guard(cx);
        window.close_dialog(cx);
        window.draw(cx).clear(cx);
    });
    let reopened =
        cx.update(|window, cx| CloseConfirmDialog::open(Rc::new(|_, _, _| {}), window, cx));
    assert!(reopened);
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// 默认选中"最小化到托盘"且不记住；切换选项与勾选"不再提示"后确认会带回完整决策并关闭弹窗。
#[gpui_kit::test]
fn body_selection_and_remember_deliver_decision_on_confirm(cx: &mut gpui_kit::TestAppContext) {
    let recorded: Rc<RefCell<Option<CloseDecision>>> = Rc::new(RefCell::new(None));
    let capture = recorded.clone();
    let cx = open_window(cx);

    let body = cx.update(|_, cx| {
        cx.new(|_| CloseConfirmBody {
            choice: CloseChoice::MinimizeToTray,
            remember: false,
            on_decision: Rc::new(move |decision, _, _| {
                *capture.borrow_mut() = Some(decision);
            }),
        })
    });

    body.read_with(cx, |this, _| {
        assert_eq!(
            this.decision(),
            CloseDecision {
                choice: CloseChoice::MinimizeToTray,
                remember: false,
            }
        );
    });

    // 切到"直接退出"并勾选"不再提示，设为默认操作"。
    cx.update(|window, cx| {
        body.update(cx, |this, cx| {
            this.select(CloseChoice::Quit, cx);
            this.set_remember(true, cx);
            this.confirm(window, cx);
        });
    });

    assert_eq!(
        *recorded.borrow(),
        Some(CloseDecision {
            choice: CloseChoice::Quit,
            remember: true,
        })
    );
}
