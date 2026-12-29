//! 关闭主窗口确认弹窗：让用户选择最小化到系统托盘还是直接退出应用，
//! 并可勾选"不再提示"将当前选择存为默认行为。
//!
//! 弹窗只负责采集决策（[`CloseDecision`]），不直接触达设置服务或进程退出，
//! 执行与落库交由调用方（[`crate::tray`]）承接，便于单元测试覆盖全部界面路径。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    radio::Radio,
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, Global, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, WindowId, div, prelude::FluentBuilder as _, px,
};
use rust_i18n::t;

use crate::tray::CloseAction;
use crate::ui::theme::{AppIcon, palette};

/// 用户在弹窗中选中的关闭方式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseChoice {
    /// 隐藏主窗口到系统托盘，保持后台会话运行。
    MinimizeToTray,
    /// 直接退出程序并断开所有连接。
    Quit,
}

impl CloseChoice {
    /// 勾选"记住我的选择"时对应持久化的默认行为。
    pub const fn to_default_action(self) -> CloseAction {
        match self {
            Self::MinimizeToTray => CloseAction::MinimizeToTray,
            Self::Quit => CloseAction::Quit,
        }
    }
}

/// 用户点击确认后带出的完整决策。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CloseDecision {
    pub choice: CloseChoice,
    /// 为 `true` 时将本次选择设为默认关闭行为，后续不再弹窗询问。
    pub remember: bool,
}

/// 决策回调：仅在用户明确点击确认（或回车确认）时触发一次。
pub type CloseDecisionHandler = Rc<dyn Fn(CloseDecision, &mut Window, &mut App)>;

/// 防重复打开守卫：同一扇主窗口上已有确认弹窗时，连点 × 或 Alt+F4 不叠加第二层。
struct CloseConfirmGuard(WindowId);

impl Global for CloseConfirmGuard {}

fn clear_guard(cx: &mut App) {
    if cx.has_global::<CloseConfirmGuard>() {
        cx.remove_global::<CloseConfirmGuard>();
    }
}

struct CloseConfirmBody {
    choice: CloseChoice,
    remember: bool,
    on_decision: CloseDecisionHandler,
}

impl CloseConfirmBody {
    fn select(&mut self, choice: CloseChoice, cx: &mut Context<Self>) {
        if self.choice != choice {
            self.choice = choice;
            cx.notify();
        }
    }

    fn set_remember(&mut self, remember: bool, cx: &mut Context<Self>) {
        if self.remember != remember {
            self.remember = remember;
            cx.notify();
        }
    }

    fn decision(&self) -> CloseDecision {
        CloseDecision {
            choice: self.choice,
            remember: self.remember,
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let decision = self.decision();
        let handler = self.on_decision.clone();
        clear_guard(cx);
        window.close_dialog(cx);
        handler(decision, window, cx);
    }

    fn render_option_card(
        &self,
        id: &'static str,
        radio_id: &'static str,
        choice: CloseChoice,
        title: SharedString,
        description: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.choice == choice;
        let accent = match choice {
            CloseChoice::MinimizeToTray => cx.theme().primary,
            CloseChoice::Quit => cx.theme().danger,
        };
        let border = if selected {
            accent.opacity(0.6)
        } else {
            cx.theme().border
        };
        let bg = if selected {
            accent.opacity(0.07)
        } else {
            palette::surface(cx)
        };

        h_flex()
            .id(id)
            .w_full()
            .items_start()
            .gap_3()
            .p_3()
            .rounded(cx.theme().radius)
            .bg(bg)
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .hover(|this| this.border_color(accent.opacity(0.5)))
            .on_click(cx.listener(move |this, _, _, cx| this.select(choice, cx)))
            .child(
                div().pt(px(2.)).flex_shrink_0().child(
                    Radio::new(radio_id)
                        .checked(selected)
                        .on_click(cx.listener(move |this, _, _, cx| this.select(choice, cx))),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(description),
                    ),
            )
    }
}

impl Render for CloseConfirmBody {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .w_full()
            .gap_3()
            .pt_1()
            .child(self.render_option_card(
                "close-confirm-option-tray",
                "close-confirm-radio-tray",
                CloseChoice::MinimizeToTray,
                SharedString::from(t!("close_confirm.option_tray_title")),
                SharedString::from(t!("close_confirm.option_tray_desc")),
                cx,
            ))
            .child(self.render_option_card(
                "close-confirm-option-quit",
                "close-confirm-radio-quit",
                CloseChoice::Quit,
                SharedString::from(t!("close_confirm.option_quit_title")),
                SharedString::from(t!("close_confirm.option_quit_desc")),
                cx,
            ))
            .child(
                div().pt_1().child(
                    Checkbox::new("close-confirm-remember")
                        .small()
                        .label(SharedString::from(t!("close_confirm.remember")))
                        .checked(self.remember)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.set_remember(*checked, cx);
                        })),
                ),
            )
    }
}

/// 观察 [`CloseConfirmBody`] 并在选中项变化时同步切换主按钮颜色与文案。
struct CloseConfirmFooter {
    body: Entity<CloseConfirmBody>,
    _sub: Subscription,
}

impl Render for CloseConfirmFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ok_body = self.body.clone();
        let is_quit = self.body.read(cx).choice == CloseChoice::Quit;
        let confirm_label = if is_quit {
            t!("close_confirm.confirm_quit")
        } else {
            t!("close_confirm.confirm_tray")
        };

        h_flex()
            .w_full()
            .items_center()
            .justify_end()
            .gap_2()
            .pt_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("close-confirm-cancel")
                    .ghost()
                    .small()
                    .label(t!("close_confirm.cancel"))
                    .on_click(|_, window, cx| {
                        clear_guard(cx);
                        window.close_dialog(cx);
                    }),
            )
            .child(
                Button::new("close-confirm-ok")
                    .when(is_quit, |this| this.danger())
                    .when(!is_quit, |this| this.primary())
                    .small()
                    .label(confirm_label)
                    .on_click(move |_, window, cx| {
                        ok_body.update(cx, |this, cx| this.confirm(window, cx));
                    }),
            )
    }
}

/// 关闭主窗口提示弹窗。
pub struct CloseConfirmDialog;

impl CloseConfirmDialog {
    /// 打开关闭主窗口提示弹窗。
    ///
    /// 若当前窗口已经弹出一份 [`CloseConfirmDialog`]，返回 `false` 并不再叠加。
    pub fn open(on_decision: CloseDecisionHandler, window: &mut Window, cx: &mut App) -> bool {
        let window_id = window.window_handle().window_id();
        if cx
            .try_global::<CloseConfirmGuard>()
            .is_some_and(|guard| guard.0 == window_id)
            && window.has_active_dialog(cx)
        {
            return false;
        }
        cx.set_global(CloseConfirmGuard(window_id));

        let body: Entity<CloseConfirmBody> = cx.new(|_| CloseConfirmBody {
            choice: CloseChoice::MinimizeToTray,
            remember: false,
            on_decision,
        });
        let footer = cx.new(|cx| {
            let sub = cx.observe(&body, |_, _, cx| cx.notify());
            CloseConfirmFooter {
                body: body.clone(),
                _sub: sub,
            }
        });

        window.open_dialog(cx, move |dialog, _, app| {
            let enter_body = body.clone();

            dialog
                .w(px(430.))
                .centered()
                .title(render_header(app))
                .child(body.clone())
                .on_ok(move |_, window, cx| {
                    let decision = enter_body.read(cx).decision();
                    let handler = enter_body.read(cx).on_decision.clone();
                    clear_guard(cx);
                    // 返回 true 让 Dialog 自己完成收尾，再由 defer 回调执行动作。
                    window.defer(cx, move |window, cx| handler(decision, window, cx));
                    true
                })
                .on_close(|_, _, cx| clear_guard(cx))
                .footer(footer.clone())
        });
        true
    }
}

fn render_header(cx: &App) -> impl IntoElement + use<> {
    let accent = palette::blue();
    h_flex()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .size(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(cx.theme().radius)
                .bg(accent.opacity(0.1))
                .border_1()
                .border_color(accent.opacity(0.3))
                .text_color(accent)
                .child(Icon::new(AppIcon::Minimize2).with_size(px(16.))),
        )
        .child(
            v_flex()
                .gap(px(2.))
                .child(
                    div()
                        .text_sm()
                        .font_semibold()
                        .child(SharedString::from(t!("close_confirm.title"))),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(t!("close_confirm.subtitle"))),
                ),
        )
}

#[cfg(test)]
#[path = "../../tests/ui/dialogs/close_confirm.rs"]
mod tests;
