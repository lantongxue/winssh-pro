//! 新建与重命名 SSH 会话组的弹窗。
//!
//! 两个入口共用这一处：
//! - [`SessionGroupDialog::open`]：从当前已打开的独立 SSH 标签与已保存 SSH 主机中
//!   多选目标，可选填组名与「创建后默认开启命令广播」，确认后交给调用方建组。
//! - [`SessionGroupDialog::open_rename`]：给已有会话组改名（单行输入框）。

use std::{collections::HashSet, rc::Rc};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EntityId, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use rust_i18n::t;

use crate::{
    host::Host,
    ui::theme::{AppIcon, palette},
};

use super::max_form_height;

const DIALOG_WIDTH: Pixels = px(440.);
const LIST_MAX_HEIGHT: Pixels = px(280.);

/// 创建会话组弹窗里的一项候选：已打开的独立 SSH 标签，或一条已保存的 SSH 主机。
#[derive(Clone)]
pub enum SessionGroupCandidate {
    /// 中心区已打开的一条独立 SSH 终端标签（吸纳进组不断线）。
    OpenTab {
        panel_id: EntityId,
        name: SharedString,
        login: SharedString,
    },
    /// 主机库里的一条已保存 SSH 主机（确认后当场拨号并加入分组）。
    SavedHost {
        host: Host,
        group_name: SharedString,
    },
}

impl SessionGroupCandidate {
    fn key(&self) -> SharedString {
        match self {
            Self::OpenTab { panel_id, .. } => format!("open:{}", panel_id.as_u64()).into(),
            Self::SavedHost { host, .. } => format!("saved:{}", host.id).into(),
        }
    }
}

/// 用户在新建弹窗里确认的结果。
pub struct SessionGroupCreateRequest {
    /// 用户填写的组名；留空时由宿主按首台主机名自动生成。
    pub name: Option<SharedString>,
    /// 选中的独立标签实体 id（不断线吸纳）。
    pub open_panel_ids: Vec<EntityId>,
    /// 选中的已保存主机（新拨号加入）。
    pub saved_hosts: Vec<Host>,
    /// 创建后是否默认开启命令广播。
    pub broadcast: bool,
}

pub type SessionGroupCreateHandler = Rc<dyn Fn(SessionGroupCreateRequest, &mut Window, &mut App)>;
pub type SessionGroupRenameHandler = Rc<dyn Fn(SharedString, &mut Window, &mut App)>;

/// 新建 SSH 会话组弹窗内容视图。
pub struct SessionGroupDialog {
    name_input: Entity<InputState>,
    candidates: Vec<SessionGroupCandidate>,
    selected: HashSet<SharedString>,
    broadcast: bool,
    on_submit: SessionGroupCreateHandler,
}

impl SessionGroupDialog {
    /// 弹出「新建 SSH 会话组」对话框。
    ///
    /// `preselected_tabs` 里的独立标签会默认勾选（例如从某条终端上点「新建会话组…」）。
    pub fn open(
        candidates: Vec<SessionGroupCandidate>,
        preselected_tabs: &[EntityId],
        on_submit: SessionGroupCreateHandler,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut selected = HashSet::new();
        for candidate in &candidates {
            if let SessionGroupCandidate::OpenTab { panel_id, .. } = candidate
                && preselected_tabs.contains(panel_id)
            {
                selected.insert(candidate.key());
            }
        }
        // 若没有预选且恰好存在 2+ 个独立标签，默认全选它们，开窗一步到位。
        if selected.is_empty() {
            let open_keys: Vec<SharedString> = candidates
                .iter()
                .filter_map(|c| match c {
                    SessionGroupCandidate::OpenTab { .. } => Some(c.key()),
                    SessionGroupCandidate::SavedHost { .. } => None,
                })
                .collect();
            if open_keys.len() >= 2 {
                for key in open_keys {
                    selected.insert(key);
                }
            }
        }

        let dialog = cx.new(|cx| Self {
            name_input: cx.new(|cx| {
                InputState::new(window, cx).placeholder(t!("session_group.dialog_name_placeholder"))
            }),
            candidates,
            selected,
            broadcast: false,
            on_submit,
        });

        let max_h = max_form_height(window);
        window.open_dialog(cx, move |modal, _, cx| {
            let submit = dialog.clone();
            let count = submit.read(cx).selected.len();
            let confirm_label: SharedString = if count > 0 {
                t!("session_group.dialog_confirm", count => count).into()
            } else {
                t!("session_group.new").into()
            };

            modal
                .w(DIALOG_WIDTH)
                .max_h(max_h)
                .title(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            Icon::new(AppIcon::Layers)
                                .with_size(px(15.))
                                .text_color(palette::teal()),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .child(SharedString::from(t!("session_group.dialog_title"))),
                        ),
                )
                .child(dialog.clone())
                .footer(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .pt_3()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .text_xs()
                                .text_color(if count == 0 {
                                    palette::amber()
                                } else {
                                    palette::idle(cx)
                                })
                                .child(if count == 0 {
                                    SharedString::from(t!("session_group.dialog_need_one"))
                                } else {
                                    SharedString::from(t!(
                                        "session_group.dialog_select_hint",
                                        count => count
                                    ))
                                }),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Button::new("session-group-create-cancel")
                                        .ghost()
                                        .small()
                                        .label(t!("session_group.cancel"))
                                        .on_click(|_, window, cx| window.close_dialog(cx)),
                                )
                                .child(
                                    Button::new("session-group-create-ok")
                                        .primary()
                                        .small()
                                        .disabled(count == 0)
                                        .label(confirm_label)
                                        .on_click(move |_, window, cx| {
                                            let Some((request, handler)) =
                                                submit.read(cx).build_request(cx)
                                            else {
                                                return;
                                            };
                                            window.close_dialog(cx);
                                            handler(request, window, cx);
                                        }),
                                ),
                        ),
                )
        });
    }

    /// 弹出「重命名会话组」单行输入框。
    pub fn open_rename(
        current: SharedString,
        on_submit: SessionGroupRenameHandler,
        window: &mut Window,
        cx: &mut App,
    ) {
        let input = cx.new(|cx| {
            let state =
                InputState::new(window, cx).placeholder(t!("session_group.rename_placeholder"));
            if current.is_empty() {
                state
            } else {
                state.default_value(current)
            }
        });
        let view = cx.new(|_| RenameGroupBody {
            input: input.clone(),
        });
        window.open_dialog(cx, move |modal, _, cx| {
            let input = input.clone();
            let on_submit = on_submit.clone();
            modal
                .w(px(380.))
                .title(
                    div()
                        .text_sm()
                        .font_semibold()
                        .child(SharedString::from(t!("session_group.rename_title"))),
                )
                .child(view.clone())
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
                            Button::new("session-group-rename-cancel")
                                .ghost()
                                .small()
                                .label(t!("session_group.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("session-group-rename-ok")
                                .primary()
                                .small()
                                .label(t!("session_group.confirm"))
                                .on_click(move |_, window, cx| {
                                    let value = input.read(cx).value().trim().to_owned();
                                    if value.is_empty() {
                                        return;
                                    }
                                    window.close_dialog(cx);
                                    on_submit(SharedString::from(value), window, cx);
                                }),
                        ),
                )
        });
    }

    fn toggle_key(&mut self, key: SharedString, cx: &mut Context<Self>) {
        if !self.selected.remove(&key) {
            self.selected.insert(key);
        }
        cx.notify();
    }

    fn build_request(
        &self,
        cx: &App,
    ) -> Option<(SessionGroupCreateRequest, SessionGroupCreateHandler)> {
        if self.selected.is_empty() {
            return None;
        }
        let raw_name = self.name_input.read(cx).value();
        let trimmed = raw_name.trim();
        let name = (!trimmed.is_empty()).then(|| SharedString::from(trimmed.to_owned()));

        let mut open_panel_ids = Vec::new();
        let mut saved_hosts = Vec::new();
        for candidate in &self.candidates {
            if !self.selected.contains(&candidate.key()) {
                continue;
            }
            match candidate {
                SessionGroupCandidate::OpenTab { panel_id, .. } => open_panel_ids.push(*panel_id),
                SessionGroupCandidate::SavedHost { host, .. } => saved_hosts.push(host.clone()),
            }
        }
        if open_panel_ids.is_empty() && saved_hosts.is_empty() {
            return None;
        }
        Some((
            SessionGroupCreateRequest {
                name,
                open_panel_ids,
                saved_hosts,
                broadcast: self.broadcast,
            },
            self.on_submit.clone(),
        ))
    }

    fn render_candidate_row(
        &self,
        ix: usize,
        candidate: &SessionGroupCandidate,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = candidate.key();
        let checked = self.selected.contains(&key);
        let (title, subtitle, badge_text, is_open) = match candidate {
            SessionGroupCandidate::OpenTab { name, login, .. } => (
                name.clone(),
                login.clone(),
                SharedString::from(t!("session_group.dialog_already_in_group")),
                true,
            ),
            SessionGroupCandidate::SavedHost { host, group_name } => {
                let login = host.address();
                let subtitle = if group_name.is_empty() {
                    SharedString::from(login)
                } else {
                    SharedString::from(format!("{login} · {group_name}"))
                };
                (
                    host.name.clone(),
                    subtitle,
                    SharedString::from(t!("session_group.dialog_saved_host")),
                    false,
                )
            }
        };

        let blue = palette::blue();
        h_flex()
            .id(("session-group-candidate", ix))
            .w_full()
            .items_center()
            .gap_2()
            .px_2()
            .py_1p5()
            .rounded(px(6.))
            .border_1()
            .border_color(if checked {
                blue.opacity(0.55)
            } else {
                cx.theme().border.opacity(0.6)
            })
            .bg(if checked {
                blue.opacity(0.12)
            } else {
                palette::surface(cx)
            })
            .hover(|style| style.bg(palette::surface_strong(cx)))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_key(key.clone(), cx)))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(14.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(if checked { blue } else { palette::idle(cx) })
                    .when(checked, |box_div| {
                        box_div.bg(blue).child(
                            Icon::new(IconName::Check)
                                .with_size(px(10.))
                                .text_color(palette::on_accent()),
                        )
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .size(px(6.))
                    .rounded_full()
                    .bg(if is_open {
                        palette::green()
                    } else {
                        palette::idle(cx)
                    }),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .child(title),
                    )
                    .child(
                        div()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.5))
                            .text_color(palette::idle(cx))
                            .child(subtitle),
                    ),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py_0p5()
                    .rounded(px(4.))
                    .text_size(px(10.))
                    .bg(if is_open {
                        palette::teal().opacity(0.14)
                    } else {
                        palette::recessed(cx)
                    })
                    .text_color(if is_open {
                        palette::teal()
                    } else {
                        palette::idle(cx)
                    })
                    .child(badge_text),
            )
            .into_any_element()
    }
}

impl Render for SessionGroupDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let open_items: Vec<(usize, &SessionGroupCandidate)> = self
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| matches!(c, SessionGroupCandidate::OpenTab { .. }))
            .collect();
        let saved_items: Vec<(usize, &SessionGroupCandidate)> = self
            .candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| matches!(c, SessionGroupCandidate::SavedHost { .. }))
            .collect();

        v_flex()
            .w_full()
            .gap_3()
            .py_1()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .child(SharedString::from(t!("session_group.dialog_name_label"))),
                    )
                    .child(Input::new(&self.name_input).small().w_full()),
            )
            .child(
                div()
                    .w_full()
                    .max_h(LIST_MAX_HEIGHT)
                    .overflow_y_scrollbar()
                    .child(
                        v_flex()
                            .w_full()
                            .gap_1p5()
                            .pr_1()
                            .when(!open_items.is_empty(), |list| {
                                list.child(
                                    div()
                                        .text_size(px(11.))
                                        .font_medium()
                                        .text_color(palette::idle(cx))
                                        .child(SharedString::from(t!(
                                            "session_group.add_open_section"
                                        ))),
                                )
                                .children(
                                    open_items
                                        .iter()
                                        .map(|(ix, c)| self.render_candidate_row(*ix, c, cx)),
                                )
                            })
                            .when(!saved_items.is_empty(), |list| {
                                list.child(
                                    div()
                                        .pt_1()
                                        .text_size(px(11.))
                                        .font_medium()
                                        .text_color(palette::idle(cx))
                                        .child(SharedString::from(t!(
                                            "session_group.add_saved_section"
                                        ))),
                                )
                                .children(
                                    saved_items
                                        .iter()
                                        .map(|(ix, c)| self.render_candidate_row(*ix, c, cx)),
                                )
                            })
                            .when(self.candidates.is_empty(), |list| {
                                list.child(
                                    div()
                                        .py_6()
                                        .text_center()
                                        .text_xs()
                                        .text_color(palette::idle(cx))
                                        .child(SharedString::from(t!("session_group.add_empty"))),
                                )
                            }),
                    ),
            )
            .child(
                Checkbox::new("session-group-dialog-broadcast")
                    .checked(self.broadcast)
                    .label(SharedString::from(t!(
                        "session_group.dialog_broadcast_default"
                    )))
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.broadcast = *checked;
                        cx.notify();
                    })),
            )
    }
}

struct RenameGroupBody {
    input: Entity<InputState>,
}

impl Render for RenameGroupBody {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .py_1()
            .child(Input::new(&self.input).small().w_full())
    }
}
