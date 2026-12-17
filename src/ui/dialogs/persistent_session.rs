//! 新建持久化终端时的会话命名弹窗。
//!
//! 名称会直接成为服务器端的 tmux 会话名，所以先在这一层校验空名称和 tmux
//! 保留字符，再把去空白后的名称交给主机视图。真正建连仍由终端走完整的主机
//! 密钥信任流程，弹窗不自行拨号。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _, StyledExt as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use rust_i18n::t;

use crate::ssh::tmux::{SessionNameError, validate_session_name};

pub type PersistentSessionHandler = Rc<dyn Fn(SharedString, &mut Window, &mut App)>;

/// 新建持久化会话的单行命名弹窗。
pub struct PersistentSessionDialog {
    input: Entity<InputState>,
    error: Option<SharedString>,
    on_submit: PersistentSessionHandler,
}

impl PersistentSessionDialog {
    pub fn open(on_submit: PersistentSessionHandler, window: &mut Window, cx: &mut App) {
        let dialog = cx.new(|cx| Self {
            input: cx.new(|cx| {
                InputState::new(window, cx).placeholder(t!("persistent_session.dialog.placeholder"))
            }),
            error: None,
            on_submit,
        });

        window.open_dialog(cx, move |modal, _, cx| {
            let submit_dialog = dialog.clone();
            modal
                .w(px(420.))
                .title(
                    div()
                        .text_sm()
                        .font_semibold()
                        .child(t!("persistent_session.dialog.title")),
                )
                .child(dialog.clone())
                .footer(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_end()
                        .gap_2()
                        .pt_3()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            Button::new("persistent-session-cancel")
                                .ghost()
                                .small()
                                .label(t!("persistent_session.dialog.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("persistent-session-create")
                                .primary()
                                .small()
                                .label(t!("persistent_session.dialog.create"))
                                .on_click(move |_, window, cx| {
                                    let (raw, handler) = {
                                        let dialog = submit_dialog.read(cx);
                                        (
                                            dialog.input.read(cx).value().to_string(),
                                            dialog.on_submit.clone(),
                                        )
                                    };
                                    match validate_session_name(&raw) {
                                        Ok(name) => {
                                            let name = SharedString::from(name.to_owned());
                                            window.close_dialog(cx);
                                            handler(name, window, cx);
                                        }
                                        Err(reason) => {
                                            let message: SharedString = match reason {
                                                SessionNameError::Empty => {
                                                    t!("persistent_session.dialog.empty").into()
                                                }
                                                SessionNameError::ReservedCharacter => {
                                                    t!("persistent_session.dialog.reserved").into()
                                                }
                                            };
                                            submit_dialog.update(cx, |dialog, cx| {
                                                dialog.error = Some(message);
                                                cx.notify();
                                            });
                                        }
                                    }
                                }),
                        ),
                )
        });
    }
}

impl Render for PersistentSessionDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .py_1()
            .gap_2()
            .child(Input::new(&self.input).small().w_full())
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .text_size(px(12.))
                        .text_color(cx.theme().danger)
                        .child(error),
                )
            })
    }
}
