//! 对话消息流卡片、多主机批量审核卡片（含「全部批准（N 台）」）与 AI 内联主机选择卡片。

use std::collections::HashSet;
use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    WindowExt as _,
    attachment::{Attachment, AttachmentMedia},
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    hover_card::HoverCard,
    progress::Progress,
    scroll::ScrollableElement as _,
    shimmer::ShimmerText,
    spinner::Spinner,
    text::{TextView, TextViewState, TextViewStyle},
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, Axis, ClipboardItem, Context, ElementId, Entity, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, img, prelude::FluentBuilder as _, px,
    relative, rems,
};
use rust_i18n::t;

use crate::assistant::{
    ChatImage, ChatMessage, ChatRole, CommandStatus, LocalAction, LocalCommand, LocalReview,
    MessageBody, Proposal, TransferCard, TransferDirection,
};
use crate::sftp::human_size;
use crate::ui::theme::{AppIcon, palette};

use super::{
    AssistantPanel, CARD_HEAD_SELECTOR, CARD_OUTPUT_SELECTOR, COPY_SELECTOR, DialStatus,
    HostAskPhase, LiveTransfer, MESSAGE_THUMB, MODEL_SELECTOR, OUTPUT_DISPLAY_CHARS, PREVIEW_EDGE,
    PendingApproval, PendingHostConnectionAsk, REASONING_BODY_SELECTOR, REASONING_HEAD_SELECTOR,
    SPEED_SELECTOR, WRITE_PREVIEW_LINES,
};

/// 一张命令卡片（或一段思考）的开合状态与切换回调。
pub(super) struct Disclosure {
    pub open: bool,
    pub toggle: Rc<dyn Fn(&mut App)>,
}

/// 渲染命令卡时的主机上下文：单主机时可省去重复主机名，多主机或无主机时必显目标主机标。
pub(super) struct BoundContext<'a> {
    pub count: usize,
    pub single_name: Option<&'a SharedString>,
}

/// 该画脚注的那几条消息：助手每一场的最后一条回复，且那一场已经跑完。
pub(super) fn reply_footers(messages: &[ChatMessage], running: bool) -> HashSet<usize> {
    let run_start = messages
        .iter()
        .rposition(|message| message.role == ChatRole::User)
        .map_or(0, |index| index + 1);
    messages
        .iter()
        .enumerate()
        .filter(|(index, message)| {
            message.role == ChatRole::Assistant
                && matches!(&message.body, MessageBody::Text { .. })
                && messages
                    .get(*index + 1)
                    .is_none_or(|next| next.role != ChatRole::Assistant)
                && !(running && *index >= run_start)
        })
        .map(|(index, _)| index)
        .collect()
}

/// 上下文细带右端的紧凑语义胶囊（`执行中` / `自动执行`）。
pub(super) fn render_ribbon_pill(
    icon: Option<AppIcon>,
    label: impl Into<SharedString>,
    tone: Hsla,
) -> impl IntoElement {
    h_flex()
        .flex_shrink_0()
        .h(px(16.))
        .px_1p5()
        .gap_0p5()
        .items_center()
        .rounded(px(3.))
        .bg(tone.opacity(0.12))
        .border_1()
        .border_color(tone.opacity(0.32))
        .text_size(px(10.))
        .font_medium()
        .text_color(tone)
        .when_some(icon, |this, icon| {
            this.child(Icon::new(icon).with_size(px(10.)).flex_shrink_0())
        })
        .child(label.into())
}

/// 这一行是不是属于"执行步骤链"（思考 / 命令 / 传输 / 主机绑定留痕）。
pub(super) fn is_step_body(body: &MessageBody) -> bool {
    matches!(
        body,
        MessageBody::Reasoning { .. }
            | MessageBody::Command { .. }
            | MessageBody::Transfer(_)
            | MessageBody::HostBinding { .. }
    )
}

/// 从路径末尾取文件名，支持 `/` 与 `\`。
pub(super) fn path_basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(path)
}

/// 按主机名确定性分配柔和语义圆点色，方便在多机执行链里一眼扫清归属。
fn host_dot_tone(host: &str) -> Hsla {
    let hash = host.bytes().fold(0u32, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(u32::from(b))
    });
    match hash % 4 {
        0 => palette::teal(),
        1 => palette::sky(),
        2 => palette::amber(),
        _ => palette::magenta(),
    }
}

/// 主机归属微徽标（多主机命令卡 / 传输卡 / 审批卡复用）。
pub(super) fn render_host_badge(host: SharedString, is_local: bool, cx: &App) -> impl IntoElement {
    if is_local {
        return h_flex()
            .flex_shrink_0()
            .h(px(16.))
            .px_1()
            .items_center()
            .rounded(px(3.5))
            .bg(palette::sky().opacity(0.12))
            .border_1()
            .border_color(palette::sky().opacity(0.32))
            .text_size(px(9.5))
            .font_medium()
            .text_color(palette::sky())
            .child(host);
    }
    let dot = host_dot_tone(&host);
    h_flex()
        .flex_shrink_0()
        .h(px(16.))
        .max_w(px(110.))
        .px_1()
        .gap_1()
        .items_center()
        .rounded(px(3.5))
        .bg(cx.theme().background)
        .border_1()
        .border_color(cx.theme().border)
        .child(div().size(px(4.5)).flex_shrink_0().rounded_full().bg(dot))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(9.5))
                .font_medium()
                .text_color(cx.theme().foreground)
                .child(host),
        )
}

/// 一条消息画成一行（高密度运维流水线）。
#[allow(clippy::too_many_arguments)]
pub(super) fn render_message(
    message: &ChatMessage,
    disclosure: Disclosure,
    thinking: bool,
    footer: bool,
    live: Option<&LiveTransfer>,
    bound: &BoundContext<'_>,
    text_view: Option<&Entity<TextViewState>>,
    cx: &App,
) -> AnyElement {
    match &message.body {
        MessageBody::Text {
            text,
            images,
            tokens_per_sec,
            model,
        } => match message.role {
            ChatRole::User => render_user_message(&message.id, text, images, cx),
            ChatRole::Assistant => render_assistant_text(
                &message.id,
                text,
                model,
                *tokens_per_sec,
                footer,
                text_view,
                cx,
            ),
        },
        MessageBody::Reasoning { text } => {
            render_reasoning(message, text, disclosure, thinking, cx)
        }
        MessageBody::Command {
            command,
            session,
            output,
            status,
        } => render_command_card(
            message, command, session, output, *status, disclosure, bound, cx,
        ),
        MessageBody::Transfer(card) => render_transfer_card(message, card, live, bound, cx),
        MessageBody::HostBinding { hosts } => render_host_binding_card(hosts, cx),
    }
}

/// 用户提问：通栏浅底 + 左侧 2px 品牌蓝条；悬停右上浮出复制键，零常驻占位。
fn render_user_message(
    message_id: &SharedString,
    text: &SharedString,
    images: &[ChatImage],
    cx: &App,
) -> AnyElement {
    let has_text = !text.is_empty();
    let group: SharedString = format!("assistant-user-{message_id}").into();

    div()
        .group(group.clone())
        .relative()
        .w_full()
        .min_w_0()
        .px_2()
        .py_1p5()
        .rounded_r(px(5.))
        .border_l_2()
        .border_color(palette::blue())
        .bg(palette::surface(cx))
        .when(!images.is_empty(), |this| {
            this.child(
                div()
                    .when(has_text, |this| this.mb_1p5())
                    .child(render_message_images(message_id, images)),
            )
        })
        .when(has_text, |this| {
            this.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(12.5))
                    .line_height(relative(1.46))
                    .text_color(cx.theme().foreground)
                    .child(text.clone()),
            )
            .child(
                div()
                    .absolute()
                    .top(px(3.))
                    .right(px(4.))
                    .rounded(px(4.))
                    .bg(cx.theme().background)
                    .border_1()
                    .border_color(cx.theme().border)
                    .opacity(0.)
                    .group_hover(group, |this| this.opacity(1.))
                    .child(render_copy_button(message_id, text)),
            )
        })
        .into_any_element()
}

/// 助手 Markdown 回复 + 18px 单行微脚注。
fn render_assistant_text(
    message_id: &SharedString,
    text: &SharedString,
    model: &Option<SharedString>,
    tokens_per_sec: Option<f32>,
    footer: bool,
    text_view: Option<&Entity<TextViewState>>,
    cx: &App,
) -> AnyElement {
    let has_text = !text.is_empty();
    let with_footer = has_text && footer;

    div()
        .w_full()
        .min_w_0()
        .when(has_text, |this| {
            let view = match text_view {
                Some(state) => TextView::new(state),
                None => TextView::markdown(message_id.clone(), text.clone()),
            };
            this.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(px(12.5))
                    .line_height(relative(1.5))
                    .text_color(cx.theme().foreground)
                    .child(view.style(TextViewStyle::default().paragraph_gap(rems(0.45)))),
            )
        })
        .when(with_footer, |this| {
            let has_both = model.is_some() && tokens_per_sec.is_some();
            this.child(
                h_flex()
                    .mt_1()
                    .h(px(18.))
                    .gap_1p5()
                    .items_center()
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_size(px(10.))
                    .text_color(palette::idle(cx))
                    .when_some(model.clone(), |this, model| {
                        this.child(render_model_name(model))
                    })
                    .when(has_both, |this| this.child("·"))
                    .when_some(tokens_per_sec, |this, speed| {
                        this.child(render_speed(speed))
                    })
                    .child(
                        div()
                            .ml_auto()
                            .flex_shrink_0()
                            .child(render_copy_button(message_id, text)),
                    ),
            )
        })
        .into_any_element()
}

fn render_message_images(message_id: &SharedString, images: &[ChatImage]) -> impl IntoElement {
    h_flex()
        .max_w_full()
        .flex_wrap()
        .gap_1p5()
        .children(images.iter().enumerate().map(|(index, image)| {
            preview_on_hover(
                SharedString::from(format!("assistant-image-{message_id}-{index}")),
                image,
                Attachment::new()
                    .axis(Axis::Vertical)
                    .small()
                    .w(MESSAGE_THUMB)
                    .media(AttachmentMedia::new().src(image.image())),
            )
        }))
}

pub(super) fn preview_on_hover(
    id: impl Into<ElementId>,
    image: &ChatImage,
    trigger: impl IntoElement + 'static,
) -> AnyElement {
    let scale = (PREVIEW_EDGE / image.width().max(image.height()).max(1) as f32).min(1.);
    let (width, height) = (
        (image.width() as f32 * scale).max(1.),
        (image.height() as f32 * scale).max(1.),
    );
    let source = image.image();
    let caption: SharedString = format!(
        "{} × {} · {}",
        image.width(),
        image.height(),
        match image.is_png() {
            true => "PNG",
            false => "JPEG",
        }
    )
    .into();

    HoverCard::new(id)
        .anchor(Anchor::BottomCenter)
        .trigger(trigger)
        .content(move |_, _, cx| {
            v_flex()
                .gap_1p5()
                .child(img(source.clone()).w(px(width)).h(px(height)).rounded_md())
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(caption.clone()),
                )
        })
        .into_any_element()
}

fn render_copy_button(id: &SharedString, text: &SharedString) -> Button {
    let text = text.clone();
    Button::new(SharedString::from(format!("assistant-copy-{id}")))
        .ghost()
        .xsmall()
        .icon(IconName::Copy)
        .tooltip(t!("assistant.copy"))
        .debug_selector(|| COPY_SELECTOR.to_string())
        .on_click(move |_, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
            window.push_notification(t!("assistant.copied"), cx);
        })
}

fn render_model_name(model: SharedString) -> impl IntoElement {
    div()
        .min_w_0()
        .truncate()
        .debug_selector(|| MODEL_SELECTOR.to_string())
        .child(model)
}

fn render_speed(tokens_per_sec: f32) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .debug_selector(|| SPEED_SELECTOR.to_string())
        .child(format!("{tokens_per_sec:.1} tok/s"))
}

fn render_reasoning(
    message: &ChatMessage,
    text: &SharedString,
    disclosure: Disclosure,
    thinking: bool,
    cx: &App,
) -> AnyElement {
    let Disclosure { open, toggle } = disclosure;
    let idle = palette::idle(cx);
    let char_count = text.chars().count();

    div()
        .w_full()
        .min_w_0()
        .child(
            h_flex()
                .id(SharedString::from(format!(
                    "assistant-reasoning-head-{}",
                    message.id
                )))
                .h(px(21.))
                .gap_1()
                .items_center()
                .text_size(px(11.))
                .text_color(idle)
                .cursor_pointer()
                .debug_selector(|| REASONING_HEAD_SELECTOR.to_string())
                .on_click(move |_, _, cx| toggle(cx))
                .child(
                    Icon::new(match open {
                        true => IconName::ChevronDown,
                        false => IconName::ChevronRight,
                    })
                    .with_size(px(11.))
                    .flex_shrink_0(),
                )
                .child(match thinking {
                    true => ShimmerText::new(t!("assistant.reasoning_live"))
                        .id(SharedString::from(format!(
                            "assistant-reasoning-shimmer-{}",
                            message.id
                        )))
                        .into_any_element(),
                    false => div()
                        .child(t!("assistant.reasoning_done"))
                        .into_any_element(),
                })
                .when(!thinking && char_count > 0, |this| {
                    this.child(
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.))
                            .text_color(idle.opacity(0.8))
                            .child(format!(
                                "· {}",
                                t!("assistant.reasoning_chars", count => char_count)
                            )),
                    )
                }),
        )
        .when(open && !text.is_empty(), |this| {
            this.child(
                div()
                    .mt_0p5()
                    .mb_1()
                    .ml(px(14.))
                    .pl_2()
                    .py_1()
                    .border_l_2()
                    .border_color(cx.theme().border)
                    .text_size(px(11.5))
                    .line_height(relative(1.48))
                    .text_color(cx.theme().muted_foreground)
                    .debug_selector(|| REASONING_BODY_SELECTOR.to_string())
                    .child(text.clone()),
            )
        })
        .into_any_element()
}

/// 命令执行步骤条：折叠态固定 26px 单行；多主机绑定时显式挂目标主机归属徽标。
#[allow(clippy::too_many_arguments)]
fn render_command_card(
    message: &ChatMessage,
    command: &SharedString,
    session: &SharedString,
    output: &SharedString,
    status: CommandStatus,
    disclosure: Disclosure,
    bound: &BoundContext<'_>,
    cx: &App,
) -> AnyElement {
    let (icon, tone, border_tone) = match status {
        CommandStatus::Ok => (
            IconName::CircleCheck,
            palette::green(),
            cx.theme().border.opacity(0.65),
        ),
        CommandStatus::Failed => (
            IconName::CircleX,
            palette::coral(),
            palette::coral().opacity(0.35),
        ),
        CommandStatus::Denied => (
            IconName::TriangleAlert,
            palette::amber(),
            palette::amber().opacity(0.35),
        ),
    };

    let Disclosure { open, toggle } = disclosure;
    let is_local = session == &crate::assistant::local::local_label();
    // 单主机且命令就落在这台主机上时隐藏重复主机名；多主机、本机或跨机历史一律显式挂标。
    let show_scope = !session.is_empty()
        && (is_local || bound.count != 1 || bound.single_name.is_some_and(|name| name != session));
    let output_lines = if output.is_empty() {
        0
    } else {
        output.lines().count()
    };

    let right_meta: Option<(SharedString, Hsla)> = match status {
        CommandStatus::Failed => Some((t!("assistant.status_failed").into(), palette::coral())),
        CommandStatus::Denied => Some((t!("assistant.status_denied").into(), palette::amber())),
        CommandStatus::Ok if output_lines > 0 => {
            Some((format!("{output_lines}L").into(), palette::idle(cx)))
        }
        CommandStatus::Ok => None,
    };

    div()
        .id(SharedString::from(format!(
            "assistant-command-{}",
            message.id
        )))
        .w_full()
        .min_w_0()
        .rounded(px(5.))
        .border_1()
        .border_color(border_tone)
        .bg(palette::surface(cx))
        .overflow_hidden()
        .child(
            h_flex()
                .id(SharedString::from(format!(
                    "assistant-command-head-{}",
                    message.id
                )))
                .h(px(26.))
                .w_full()
                .min_w_0()
                .px(px(7.))
                .gap_1p5()
                .items_center()
                .cursor_pointer()
                .debug_selector(|| CARD_HEAD_SELECTOR.to_string())
                .on_click(move |_, _, cx| toggle(cx))
                .child(
                    Icon::new(icon)
                        .with_size(px(12.))
                        .flex_shrink_0()
                        .text_color(tone),
                )
                .when(show_scope, |this| {
                    this.child(render_host_badge(session.clone(), is_local, cx))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(11.))
                        .text_color(cx.theme().foreground)
                        .child(match is_local {
                            true => command.clone(),
                            false => SharedString::from(format!("$ {command}")),
                        }),
                )
                .when_some(right_meta, |this, (text, color)| {
                    this.child(
                        div()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.))
                            .text_color(color)
                            .child(text),
                    )
                })
                .child(
                    Icon::new(match open {
                        true => IconName::ChevronDown,
                        false => IconName::ChevronRight,
                    })
                    .with_size(px(11.))
                    .flex_shrink_0()
                    .text_color(palette::idle(cx)),
                ),
        )
        .when(open, |this| {
            let has_output = !output.is_empty();
            let shown: SharedString = if output.chars().count() > OUTPUT_DISPLAY_CHARS {
                let mut clipped: String = output.chars().take(OUTPUT_DISPLAY_CHARS).collect();
                clipped.push('…');
                clipped.into()
            } else {
                output.clone()
            };
            this.child(
                div()
                    .w_full()
                    .min_w_0()
                    .px_2()
                    .py_1p5()
                    .border_t_1()
                    .border_color(cx.theme().border.opacity(0.5))
                    .bg(palette::recessed(cx))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.5))
                            .line_height(relative(1.42))
                            .text_color(cx.theme().foreground)
                            .when(has_output, |this| {
                                this.pb_1()
                                    .mb_1()
                                    .border_b_1()
                                    .border_color(cx.theme().border.opacity(0.5))
                            })
                            .child(match is_local {
                                true => command.clone(),
                                false => SharedString::from(format!("@{session} $ {command}")),
                            }),
                    )
                    .when(has_output, |this| {
                        this.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(px(10.5))
                                .line_height(relative(1.42))
                                .text_color(cx.theme().muted_foreground)
                                .debug_selector(|| CARD_OUTPUT_SELECTOR.to_string())
                                .child(shown),
                        )
                    }),
            )
        })
        .into_any_element()
}

fn render_transfer_card(
    message: &ChatMessage,
    card: &TransferCard,
    live: Option<&LiveTransfer>,
    bound: &BoundContext<'_>,
    cx: &App,
) -> AnyElement {
    let (tone, border_tone) = match (live, card.status) {
        (Some(_), _) => (palette::magenta(), palette::magenta().opacity(0.38)),
        (None, CommandStatus::Ok) => (palette::green(), cx.theme().border.opacity(0.65)),
        (None, CommandStatus::Failed) => (palette::coral(), palette::coral().opacity(0.35)),
        (None, CommandStatus::Denied) => (palette::amber(), palette::amber().opacity(0.35)),
    };
    let (icon, direction): (AppIcon, SharedString) = match (card.direction, live.is_some()) {
        (TransferDirection::Upload, false) => {
            (AppIcon::Upload, t!("assistant.transfer_upload").into())
        }
        (TransferDirection::Download, false) => {
            (AppIcon::Download, t!("assistant.transfer_download").into())
        }
        (TransferDirection::Upload, true) => {
            (AppIcon::Upload, t!("assistant.transfer_running").into())
        }
        (TransferDirection::Download, true) => {
            (AppIcon::Download, t!("assistant.transfer_running").into())
        }
        (TransferDirection::RemoteCopy | TransferDirection::RemoteMove, _) => {
            unreachable!("助手不搬远端到远端的复制 / 移动")
        }
    };

    let show_host = !card.session.is_empty()
        && (bound.count != 1 || bound.single_name.is_some_and(|n| n != &card.session));
    let filename: SharedString = path_basename(&card.source).to_owned().into();
    let right_stat: (SharedString, Hsla) = match (live, card.status) {
        (Some(live), _) if live.total > 0 => {
            let pct = ((live.transferred as f64 / live.total as f64) * 100.0).min(100.0);
            (
                format!(
                    "{pct:.0}% · {}/{}",
                    human_size(live.transferred),
                    human_size(live.total)
                )
                .into(),
                palette::idle(cx),
            )
        }
        (Some(live), _) => (human_size(live.transferred).into(), palette::idle(cx)),
        (None, CommandStatus::Ok) => (
            t!(
                "assistant.transfer_summary",
                files => card.files,
                size => human_size(card.bytes),
            )
            .into(),
            palette::idle(cx),
        ),
        (None, CommandStatus::Failed) => (t!("assistant.status_failed").into(), palette::coral()),
        (None, CommandStatus::Denied) => (t!("assistant.status_denied").into(), palette::amber()),
    };

    div()
        .id(SharedString::from(format!(
            "assistant-transfer-{}",
            message.id
        )))
        .w_full()
        .min_w_0()
        .px(px(7.))
        .py(px(5.))
        .rounded(px(5.))
        .border_1()
        .border_color(border_tone)
        .bg(palette::surface(cx))
        .child(
            h_flex()
                .gap_1p5()
                .items_center()
                .min_w_0()
                .child(
                    Icon::new(icon)
                        .with_size(px(11.))
                        .flex_shrink_0()
                        .text_color(tone),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(10.5))
                        .font_medium()
                        .text_color(tone)
                        .child(direction),
                )
                .when(show_host, |this| {
                    this.child(render_host_badge(card.session.clone(), false, cx))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(11.))
                        .text_color(cx.theme().foreground)
                        .child(filename),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(10.))
                        .text_color(right_stat.1)
                        .child(right_stat.0),
                ),
        )
        .child(
            div()
                .mt_0p5()
                .w_full()
                .min_w_0()
                .font_family(cx.theme().mono_font_family.clone())
                .text_size(px(10.))
                .line_height(relative(1.38))
                .text_color(palette::idle(cx))
                .child(format!("{} → {}", card.source, card.destination)),
        )
        .when_some(live, |this, live| {
            let fraction = match live.total {
                0 => None,
                total => Some((live.transferred as f32 / total as f32).min(1.)),
            };
            this.child(
                div().mt_1().child(
                    Progress::new(SharedString::from(format!(
                        "assistant-transfer-progress-{}",
                        message.id
                    )))
                    .xsmall()
                    .w_full()
                    .value(fraction.unwrap_or(0.) * 100.)
                    .loading(fraction.is_none())
                    .color(palette::magenta()),
                ),
            )
        })
        .when(
            live.is_none() && card.status == CommandStatus::Failed && !card.error.is_empty(),
            |this| {
                this.child(
                    div()
                        .mt_0p5()
                        .text_size(px(10.5))
                        .text_color(palette::coral())
                        .child(card.error.clone()),
                )
            },
        )
        .into_any_element()
}

/// AI 询问绑定主机确认后的 24px 紧凑留痕条。
fn render_host_binding_card(hosts: &[SharedString], cx: &App) -> AnyElement {
    let skipped = hosts.is_empty();
    let tone = if skipped {
        palette::sky()
    } else {
        palette::teal()
    };
    let text: SharedString = if skipped {
        t!("assistant.host_binding_skipped").into()
    } else {
        let joined: String = hosts
            .iter()
            .map(SharedString::as_ref)
            .collect::<Vec<_>>()
            .join(" · ");
        t!("assistant.host_binding_done", count => hosts.len(), hosts => joined).into()
    };

    h_flex()
        .h(px(24.))
        .px_2()
        .gap_1p5()
        .items_center()
        .rounded(px(5.))
        .bg(tone.opacity(0.08))
        .border_1()
        .border_color(tone.opacity(0.32))
        .child(
            Icon::new(if skipped {
                IconName::Info
            } else {
                IconName::CircleCheck
            })
            .with_size(px(12.))
            .flex_shrink_0()
            .text_color(tone),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(11.))
                .text_color(cx.theme().foreground)
                .child(text),
        )
        .into_any_element()
}

impl AssistantPanel {
    /// 审核卡片：固定在输入行上方的紧凑警示条，支持多主机目标徽标与「全部批准（N 台）」。
    pub(super) fn render_approval(
        &self,
        pending: &PendingApproval,
        queue_len: usize,
        online_bound_count: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let is_remote_cmd = matches!(pending.proposal, Proposal::Command(_));
        let is_batch_cmd = is_remote_cmd && pending.sessions.len() >= 2;
        let primary_session = pending.sessions.first().cloned().unwrap_or_default();
        let mut risks: Vec<SharedString> = Vec::new();
        let mut note: Option<SharedString> = None;
        let mut approve_label: SharedString = t!("assistant.approve").into();

        let (kind_title, target_label, body): (SharedString, Option<SharedString>, AnyElement) =
            match &pending.proposal {
                Proposal::Command(command) => (
                    t!("assistant.approval_cmd_short").into(),
                    None,
                    div()
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .rounded(px(4.))
                        .bg(palette::recessed(cx))
                        .border_1()
                        .border_color(cx.theme().border.opacity(0.5))
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(10.5))
                        .line_height(relative(1.42))
                        .child(command.clone())
                        .into_any_element(),
                ),
                Proposal::Transfer(request) => {
                    if request.overwrite {
                        risks.push(t!("assistant.risk_overwrite").into());
                    }
                    note = Some(t!("assistant.approval_transfer_note").into());
                    approve_label = t!("assistant.approve_transfer").into();
                    (
                        match request.direction {
                            TransferDirection::Upload => t!("assistant.approval_upload_short"),
                            TransferDirection::Download => t!("assistant.approval_download_short"),
                            TransferDirection::RemoteCopy | TransferDirection::RemoteMove => {
                                unreachable!("助手不搬远端到远端的复制 / 移动")
                            }
                        }
                        .into(),
                        Some(SharedString::from(format!("@{primary_session}"))),
                        div()
                            .w_full()
                            .px_2()
                            .py_1p5()
                            .rounded(px(4.))
                            .bg(palette::recessed(cx))
                            .border_1()
                            .border_color(cx.theme().border.opacity(0.5))
                            .text_size(px(10.5))
                            .line_height(relative(1.42))
                            .child(render_path_row(
                                t!("assistant.transfer_from"),
                                request.source(),
                                cx,
                            ))
                            .child(render_path_row(
                                t!("assistant.transfer_to"),
                                request.destination(),
                                cx,
                            ))
                            .into_any_element(),
                    )
                }
                Proposal::Local(review) => {
                    if review.replaces {
                        risks.push(t!("assistant.risk_overwrite").into());
                    }
                    if review.sensitive {
                        risks.push(t!("assistant.risk_sensitive").into());
                    }
                    (
                        match review.action.writes() {
                            true => t!("assistant.approval_local_write_short"),
                            false => t!("assistant.approval_local_short"),
                        }
                        .into(),
                        Some(review.action.path().display().to_string().into()),
                        render_local_proposal(review, cx).into_any_element(),
                    )
                }
                Proposal::LocalShell(command) => (
                    t!("assistant.approval_local_shell_short", shell => command.shell.name())
                        .into(),
                    Some(primary_session.clone()),
                    render_local_shell_proposal(command, cx).into_any_element(),
                ),
            };

        // 计算「全部批准（N 台）」展示条件与台数：
        // - 批量远端命令（一次调用覆盖 >=2 台）：主按钮直接写「全部批准（N 台）」
        // - 单台远端命令但队列有多项或本会话绑定 >=2 台在线主机：提供「批准」＋「全部批准（N 台）」
        let batch_count = if is_batch_cmd {
            pending.sessions.len()
        } else if is_remote_cmd && (queue_len >= 2 || online_bound_count >= 2) {
            queue_len.max(online_bound_count)
        } else {
            0
        };
        let show_single_approve = !is_batch_cmd;

        v_flex()
            .flex_shrink_0()
            .mx_2()
            .mb_1p5()
            .px_2()
            .py_1p5()
            .gap_1p5()
            .rounded(px(6.))
            .border_1()
            .border_color(palette::amber().opacity(0.45))
            .bg(palette::amber().opacity(0.08))
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .min_w_0()
                    .flex_wrap()
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .with_size(px(13.))
                            .flex_shrink_0()
                            .text_color(palette::amber()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.5))
                            .font_semibold()
                            .text_color(palette::amber())
                            .child(kind_title),
                    )
                    .when(is_remote_cmd, |this| {
                        this.children(
                            pending
                                .sessions
                                .iter()
                                .take(4)
                                .map(|host| render_host_badge(host.clone(), false, cx)),
                        )
                        .when(pending.sessions.len() > 4, |this| {
                            this.child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(10.))
                                    .text_color(palette::amber())
                                    .child(format!("+{}", pending.sessions.len() - 4)),
                            )
                        })
                    })
                    .when_some(target_label, |this, label| {
                        this.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(px(10.5))
                                .text_color(palette::idle(cx))
                                .child(label),
                        )
                    })
                    .when(queue_len > 1, |this| {
                        this.child(
                            div()
                                .ml_auto()
                                .flex_shrink_0()
                                .px_1()
                                .h(px(16.))
                                .rounded(px(3.))
                                .bg(palette::amber().opacity(0.16))
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(px(9.5))
                                .text_color(palette::amber())
                                .child(t!("assistant.approval_queue", current => 1, total => queue_len)),
                        )
                    })
                    .children(risks.into_iter().map(|risk| {
                        div()
                            .flex_shrink_0()
                            .px_1()
                            .py(px(1.))
                            .rounded(px(3.))
                            .bg(palette::coral().opacity(0.16))
                            .border_1()
                            .border_color(palette::coral().opacity(0.45))
                            .text_size(px(9.5))
                            .font_medium()
                            .text_color(palette::coral())
                            .child(risk)
                    })),
            )
            .child(body)
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .flex_wrap()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(10.))
                            .text_color(palette::idle(cx))
                            .child(note.unwrap_or_else(|| t!("assistant.approval_bg_hint").into())),
                    )
                    .child(
                        Button::new("assistant-deny")
                            .flex_shrink_0()
                            .outline()
                            .xsmall()
                            .icon(IconName::Close)
                            .label(t!("assistant.deny"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.decide_approval(false, false, cx);
                            })),
                    )
                    .when(show_single_approve && batch_count >= 2, |this| {
                        this.child(
                            Button::new("assistant-approve")
                                .flex_shrink_0()
                                .outline()
                                .xsmall()
                                .icon(IconName::Check)
                                .label(approve_label.clone())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.decide_approval(true, false, cx);
                                })),
                        )
                    })
                    .when(batch_count >= 2, |this| {
                        this.child(
                            Button::new("assistant-approve-all")
                                .flex_shrink_0()
                                .primary()
                                .xsmall()
                                .icon(IconName::Check)
                                .label(t!("assistant.approve_all_hosts", count => batch_count))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.decide_approval(true, true, cx);
                                })),
                        )
                    })
                    .when(batch_count < 2, |this| {
                        this.child(
                            Button::new("assistant-approve")
                                .flex_shrink_0()
                                .primary()
                                .xsmall()
                                .icon(IconName::Check)
                                .label(approve_label)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.decide_approval(true, false, cx);
                                })),
                        )
                    }),
            )
    }

    /// 绑定方式 ②：`host_connection_ask` 内联主机选择与自动连接卡片。
    /// 支持勾选已连接会话与已保存但未连接的 SSH 主机；确认后自动打开未连接会话并实时展示拨号进度。
    pub(super) fn render_host_connection_ask_card(
        &self,
        selection: &PendingHostConnectionAsk,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let HostAskPhase::Connecting { statuses, .. } = &selection.phase {
            return self
                .render_host_connection_progress_card(statuses, cx)
                .into_any_element();
        }

        let chosen_count = selection.selected.len();
        let open_ids: HashSet<&str> = self
            .open_sessions
            .iter()
            .map(|s| s.target.id.as_ref())
            .collect();
        let need_connect_count = selection
            .candidates
            .iter()
            .filter(|host| {
                selection.selected.contains(&host.id)
                    && !host.connected
                    && !open_ids.contains(host.id.as_ref())
            })
            .count();
        let recommended = selection.recommended.clone();

        v_flex()
            .flex_shrink_0()
            .mx_2()
            .mb_1p5()
            .px_2p5()
            .py_2()
            .gap_1p5()
            .rounded(px(7.))
            .border_1()
            .border_color(palette::sky().opacity(0.45))
            .bg(palette::surface(cx))
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        Icon::new(AppIcon::Server)
                            .with_size(px(13.))
                            .flex_shrink_0()
                            .text_color(palette::sky()),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(t!("assistant.select_hosts_title")),
                    )
                    .child(
                        div()
                            .ml_auto()
                            .flex_shrink_0()
                            .px_1p5()
                            .h(px(16.))
                            .rounded(px(4.))
                            .bg(palette::sky().opacity(0.14))
                            .border_1()
                            .border_color(palette::sky().opacity(0.32))
                            .text_size(px(9.5))
                            .font_medium()
                            .text_color(palette::sky())
                            .child(t!("assistant.select_hosts_badge")),
                    ),
            )
            .when(!selection.reason.is_empty(), |this| {
                this.child(
                    div()
                        .text_size(px(11.5))
                        .line_height(relative(1.45))
                        .text_color(cx.theme().muted_foreground)
                        .child(selection.reason.clone()),
                )
            })
            .child(
                div()
                    .id("assistant-ask-hosts-list")
                    .max_h(px(210.))
                    .overflow_y_scrollbar()
                    .children(selection.candidates.iter().map(|host| {
                        let checked = selection.selected.contains(&host.id);
                        let is_rec = recommended.contains(&host.id);
                        let is_connected = host.connected || open_ids.contains(host.id.as_ref());
                        let id_row = host.id.clone();
                        let id_chk = host.id.clone();

                        h_flex()
                            .id(SharedString::from(format!("assistant-ask-opt-{}", host.id)))
                            .h(px(30.))
                            .mb_1()
                            .px_2()
                            .gap_1p5()
                            .items_center()
                            .rounded(px(5.))
                            .border_1()
                            .border_color(if checked {
                                palette::blue().opacity(0.65)
                            } else {
                                cx.theme().border
                            })
                            .bg(if checked {
                                palette::blue().opacity(0.12)
                            } else {
                                cx.theme().background
                            })
                            .hover(|this| this.bg(palette::surface_strong(cx)))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_pending_host_selection(&id_row, cx);
                            }))
                            .child(
                                Checkbox::new(SharedString::from(format!(
                                    "assistant-ask-chk-{}",
                                    host.id
                                )))
                                .xsmall()
                                .checked(checked)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_pending_host_selection(&id_chk, cx);
                                    },
                                )),
                            )
                            .child(if is_connected {
                                div()
                                    .size(px(5.5))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(palette::green())
                            } else {
                                div()
                                    .size(px(5.5))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .border_1()
                                    .border_color(palette::amber())
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .max_w(px(120.))
                                    .truncate()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(11.))
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(host.name.clone()),
                            )
                            .when(!host.group.is_empty(), |this| {
                                this.child(
                                    div()
                                        .flex_shrink_0()
                                        .max_w(px(68.))
                                        .truncate()
                                        .px_1()
                                        .h(px(15.))
                                        .rounded(px(3.))
                                        .bg(palette::surface_strong(cx))
                                        .text_size(px(9.))
                                        .text_color(palette::idle(cx))
                                        .child(host.group.clone()),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(10.))
                                    .text_color(palette::idle(cx))
                                    .child(host.login.clone()),
                            )
                            .when(is_rec, |this| {
                                this.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1()
                                        .h(px(15.))
                                        .rounded(px(3.))
                                        .bg(palette::teal().opacity(0.14))
                                        .border_1()
                                        .border_color(palette::teal().opacity(0.32))
                                        .text_size(px(9.))
                                        .text_color(palette::teal())
                                        .child(t!("assistant.select_hosts_recommended")),
                                )
                            })
                            .child(if is_connected {
                                div()
                                    .flex_shrink_0()
                                    .px_1()
                                    .h(px(15.))
                                    .rounded(px(3.))
                                    .bg(palette::green().opacity(0.12))
                                    .border_1()
                                    .border_color(palette::green().opacity(0.32))
                                    .text_size(px(9.))
                                    .text_color(palette::green())
                                    .child(t!("assistant.host_ask_status_connected"))
                            } else {
                                div()
                                    .flex_shrink_0()
                                    .px_1()
                                    .h(px(15.))
                                    .rounded(px(3.))
                                    .bg(palette::amber().opacity(0.14))
                                    .border_1()
                                    .border_color(palette::amber().opacity(0.35))
                                    .text_size(px(9.))
                                    .text_color(palette::amber())
                                    .child(t!("assistant.host_ask_status_auto_connect"))
                            })
                    })),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .flex_wrap()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(10.))
                            .text_color(palette::idle(cx))
                            .when(need_connect_count > 0, |this| {
                                this.child(t!(
                                    "assistant.host_ask_will_connect_hint",
                                    count => need_connect_count
                                ))
                            }),
                    )
                    .child(
                        Button::new("assistant-ask-hosts-skip")
                            .outline()
                            .xsmall()
                            .label(t!("assistant.select_hosts_skip"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_pending_host_connection(false, window, cx);
                            })),
                    )
                    .child(
                        Button::new("assistant-ask-hosts-confirm")
                            .primary()
                            .xsmall()
                            .icon(IconName::Check)
                            .label(if need_connect_count > 0 {
                                t!("assistant.host_ask_confirm_connect", count => chosen_count)
                            } else {
                                t!("assistant.select_hosts_confirm", count => chosen_count)
                            })
                            .disabled(chosen_count == 0)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_pending_host_connection(true, window, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    /// `host_connection_ask` 确认后的自动打开与连接进度卡片。
    fn render_host_connection_progress_card(
        &self,
        statuses: &[(SharedString, SharedString, DialStatus)],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let done_count = statuses
            .iter()
            .filter(|(_, _, s)| !matches!(s, DialStatus::Connecting))
            .count();
        let total = statuses.len();

        v_flex()
            .flex_shrink_0()
            .mx_2()
            .mb_1p5()
            .px_2p5()
            .py_2()
            .gap_1p5()
            .rounded(px(7.))
            .border_1()
            .border_color(palette::teal().opacity(0.45))
            .bg(palette::surface(cx))
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(Spinner::new().xsmall().color(palette::teal()))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(t!("assistant.host_ask_connecting_title")),
                    )
                    .child(
                        div()
                            .ml_auto()
                            .flex_shrink_0()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.))
                            .text_color(palette::teal())
                            .child(format!("{done_count}/{total}")),
                    ),
            )
            .child(div().children(statuses.iter().map(|(id, name, status)| {
                let (icon_el, tone, label): (AnyElement, Hsla, SharedString) = match status {
                    DialStatus::Connecting => (
                        Spinner::new()
                            .xsmall()
                            .color(palette::teal())
                            .into_any_element(),
                        palette::teal(),
                        t!("assistant.host_ask_status_connecting").into(),
                    ),
                    DialStatus::Connected(_) => (
                        Icon::new(IconName::Check)
                            .with_size(px(11.))
                            .text_color(palette::teal())
                            .into_any_element(),
                        palette::teal(),
                        t!("assistant.host_ask_status_connected").into(),
                    ),
                    DialStatus::Failed(reason) => (
                        Icon::new(IconName::Close)
                            .with_size(px(11.))
                            .text_color(palette::coral())
                            .into_any_element(),
                        palette::coral(),
                        reason.clone(),
                    ),
                };

                h_flex()
                    .id(SharedString::from(format!("assistant-ask-dial-{id}")))
                    .h(px(24.))
                    .px_1p5()
                    .mb_0p5()
                    .gap_1p5()
                    .items_center()
                    .rounded(px(4.))
                    .bg(cx.theme().background)
                    .border_1()
                    .border_color(cx.theme().border.opacity(0.75))
                    .child(icon_el)
                    .child(
                        div()
                            .flex_shrink_0()
                            .max_w(px(130.))
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(11.))
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .ml_auto()
                            .min_w_0()
                            .truncate()
                            .text_size(px(10.))
                            .text_color(tone)
                            .child(label),
                    )
            })))
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(10.))
                            .text_color(palette::idle(cx))
                            .child(t!("assistant.host_ask_connecting_hint")),
                    )
                    .child(
                        Button::new("assistant-ask-hosts-cancel-wait")
                            .outline()
                            .xsmall()
                            .label(t!("assistant.host_ask_cancel_wait"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.cancel_host_connection_wait(window, cx);
                            })),
                    ),
            )
    }
}

fn render_local_proposal(review: &LocalReview, cx: &App) -> impl IntoElement {
    let preview = match &review.action {
        LocalAction::Write { content, .. } => {
            let mut lines = content.lines();
            let mut shown: String = lines
                .by_ref()
                .take(WRITE_PREVIEW_LINES)
                .collect::<Vec<_>>()
                .join("\n");
            if shown.chars().count() > OUTPUT_DISPLAY_CHARS {
                shown = shown.chars().take(OUTPUT_DISPLAY_CHARS).collect();
                shown.push('…');
            } else if lines.next().is_some() {
                shown.push_str("\n…");
            }
            Some(shown)
        }
        _ => None,
    };

    div()
        .w_full()
        .px_2()
        .py_1p5()
        .rounded(px(4.))
        .bg(palette::recessed(cx))
        .border_1()
        .border_color(cx.theme().border.opacity(0.5))
        .text_size(px(10.5))
        .line_height(relative(1.42))
        .child(
            div()
                .font_family(cx.theme().mono_font_family.clone())
                .child(review.action.describe()),
        )
        .when_some(preview, |this, preview| {
            this.child(
                div()
                    .mt_1()
                    .pt_1()
                    .border_t_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .font_family(cx.theme().mono_font_family.clone())
                    .text_color(cx.theme().muted_foreground)
                    .child(preview),
            )
        })
}

fn render_local_shell_proposal(command: &LocalCommand, cx: &App) -> impl IntoElement {
    div()
        .w_full()
        .px_2()
        .py_1p5()
        .rounded(px(4.))
        .bg(palette::recessed(cx))
        .border_1()
        .border_color(cx.theme().border.opacity(0.5))
        .font_family(cx.theme().mono_font_family.clone())
        .text_size(px(10.5))
        .line_height(relative(1.42))
        .child(command.command.clone())
}

fn render_path_row(
    label: impl Into<SharedString>,
    path: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .min_w_0()
        .gap_1p5()
        .items_start()
        .child(
            div()
                .flex_shrink_0()
                .text_color(palette::idle(cx))
                .child(label.into()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(cx.theme().mono_font_family.clone())
                .child(path.into()),
        )
}
