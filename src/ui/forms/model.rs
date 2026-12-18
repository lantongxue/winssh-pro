//! 模型编辑表单：模型 ID、图片输入支持、思考强度档位、最大输出 tokens。
//!
//! 嵌入在 [`crate::ui::windows::LlmConfigWindow`] 右侧滑出的 [`gpui_kit::component::sheet::Sheet`]
//! 抽屉里，不自己落库：保存时把校验通过的 [`ModelConfig`] 交给宿主（[`ModelSavedHandler`]），
//! 由宿主写回所属服务商并持久化；取消交回宿主收起抽屉。
//!
//! 思考强度用一排 6 枚紧凑可切换药丸（[`ThinkingEffort::ALL`]），原样写英文
//! 与各家接口参数值对齐，并提供「仅开/关 / 常用 4 档 / 清空」快捷预设。
//! 最大输出 tokens 右侧附 `8k / 64k / 128k` 三颗一键值，提示文案随所属服务商协议
//! 区分 Anthropic 的必填 8192 兜底与其它协议的留空省略。

use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Colorize as _, Selectable as _, Sizable as _, StyledExt as _, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    switch::Switch,
    v_flex,
};
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};

use crate::assistant::{
    ModelConfig, ProviderProtocol, ThinkingEffort,
    config::{DEFAULT_MAX_TOKENS, new_id},
};
use crate::ui::theme::palette;
use rust_i18n::t;

/// 存好的那一条交回宿主。
pub type ModelSavedHandler = Rc<dyn Fn(ModelConfig, &mut Window, &mut App)>;

/// 取消这一下交回宿主：宿主收起抽屉。
pub type ModelCancelHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// 最大输出 tokens 的快捷值。64k / 128k 取的是 Claude 官方的上限原数
/// （64000 / 128000），不是 2 的幂 —— 填 65536 会超出 Sonnet 4.5 的上限直接 400。
const MAX_TOKENS_PRESETS: [(&str, u64); 3] = [
    ("8k", DEFAULT_MAX_TOKENS),
    ("64k", 64_000),
    ("128k", 128_000),
];

/// 常用 4 档思考强度快捷组合。
const COMMON_EFFORTS: &[ThinkingEffort] = &[
    ThinkingEffort::None,
    ThinkingEffort::Low,
    ThinkingEffort::Medium,
    ThinkingEffort::High,
];

/// 仅开/关两档混合思考快捷组合。
const ON_OFF_EFFORTS: &[ThinkingEffort] = &[ThinkingEffort::None, ThinkingEffort::High];

/// 模型表单主体。宿主可放在 [`gpui_kit::component::sheet::Sheet`] 里，并将底栏按钮
/// 挂到 `Sheet::footer`（通过 [`Self::without_footer`] 隐藏内置底栏）。
pub struct ModelForm {
    /// 编辑的是哪一条；新建时是现生成的 id。
    id: String,
    /// 所属服务商的协议：用于区分 Anthropic 必填 `max_tokens` 的提示语。
    protocol: ProviderProtocol,
    name: Entity<InputState>,
    vision: bool,
    efforts: Vec<ThinkingEffort>,
    /// 最大输出 tokens。空着是没填。
    max_tokens: Entity<InputState>,
    /// 这一家里别的模型已经占了的名字，撞了不收。
    taken: Vec<String>,
    /// 是否在表单底部自己画取消/保存行（嵌入 `Sheet` 时由 `Sheet::footer` 吸底绘制）。
    show_footer: bool,
    on_saved: ModelSavedHandler,
    on_cancel: ModelCancelHandler,
}

impl ModelForm {
    /// 建一张表单。`model` 是要编辑的那一条，`None` 是新建；`taken` 是同一家
    /// 里别的模型的名字。
    pub(crate) fn new(
        model: Option<ModelConfig>,
        protocol: ProviderProtocol,
        taken: Vec<String>,
        on_saved: ModelSavedHandler,
        on_cancel: ModelCancelHandler,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let model = model.unwrap_or_else(|| ModelConfig {
            id: new_id("model"),
            ..Default::default()
        });
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("settings.assistant_model_placeholder"))
                .default_value(model.name.clone())
        });
        cx.subscribe_in(&name, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit(window, cx);
            }
        })
        .detach();
        let max_tokens_placeholder: SharedString = match protocol {
            ProviderProtocol::Anthropic => t!(
                "model_form.max_tokens_placeholder_anthropic",
                value => DEFAULT_MAX_TOKENS
            )
            .into(),
            ProviderProtocol::OpenAi | ProviderProtocol::OpenAiResponses => {
                t!("model_form.max_tokens_placeholder_other").into()
            }
        };
        let max_tokens = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(max_tokens_placeholder)
                .default_value(
                    model
                        .max_tokens
                        .map(|value| value.to_string())
                        .unwrap_or_default(),
                )
        });
        // 每敲一个字重画一次：快捷值那三颗键哪一颗亮着，跟着这一格的值走。
        cx.subscribe_in(
            &max_tokens,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => this.submit(window, cx),
                _ => {}
            },
        )
        .detach();
        Self {
            id: model.id,
            protocol,
            name,
            vision: model.vision,
            efforts: model.efforts,
            max_tokens,
            taken,
            show_footer: true,
            on_saved,
            on_cancel,
        }
    }

    /// 嵌入 `Sheet` 时隐藏内置底部按钮行，由 `Sheet::footer` 吸底承载。
    pub(crate) fn without_footer(mut self) -> Self {
        self.show_footer = false;
        self
    }

    /// 展开时把焦点放进模型名那一格。
    pub(crate) fn focus_first(&self, window: &mut Window, cx: &mut App) {
        self.name.update(cx, |input, cx| input.focus(window, cx))
    }

    /// 这一张表在编辑（或将要新建）的那个模型的 id。
    pub(crate) fn model_id(&self) -> &str {
        &self.id
    }

    /// 最大输出那一格现在的值：空着是 `Ok(None)`，不是正整数是 `Err`。
    fn parsed_max_tokens(&self, cx: &App) -> Result<Option<u64>, ()> {
        let text = self.max_tokens.read(cx).value().trim().to_string();
        if text.is_empty() {
            return Ok(None);
        }
        match text.parse::<u64>() {
            Ok(value) if value > 0 => Ok(Some(value)),
            _ => Err(()),
        }
    }

    /// 点了一个快捷值：填进那一格。
    fn pick_max_tokens(&mut self, value: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.max_tokens.update(cx, |input, cx| {
            input.set_value(value.to_string(), window, cx)
        });
        cx.notify();
    }

    fn toggle_effort(&mut self, effort: ThinkingEffort, cx: &mut Context<Self>) {
        if let Some(pos) = self.efforts.iter().position(|known| *known == effort) {
            self.efforts.remove(pos);
        } else {
            self.efforts.push(effort);
            self.efforts.sort();
        }
        cx.notify();
    }

    fn set_efforts(&mut self, efforts: &[ThinkingEffort], cx: &mut Context<Self>) {
        self.efforts = efforts.to_vec();
        cx.notify();
    }

    /// 校验并交给宿主。收起抽屉由宿主的 `on_saved` 自己做。
    pub(crate) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            window.push_notification(t!("model_form.name_required"), cx);
            return;
        }
        if self.taken.iter().any(|taken| taken.trim() == name) {
            window.push_notification(t!("model_form.name_taken", name => name), cx);
            return;
        }
        let Ok(max_tokens) = self.parsed_max_tokens(cx) else {
            window.push_notification(t!("model_form.max_tokens_invalid"), cx);
            return;
        };
        let model = ModelConfig {
            id: self.id.clone(),
            name,
            vision: self.vision,
            efforts: self.efforts.clone(),
            max_tokens,
        };
        (self.on_saved)(model, window, cx);
    }

    pub(crate) fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.on_cancel)(window, cx);
    }
}

impl Render for ModelForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let tone = palette::blue();
        let save_variant = ButtonCustomVariant::new(cx)
            .color(tone)
            .foreground(palette::on_accent())
            .hover(tone.lighten(0.08))
            .active(tone.darken(0.08));

        v_flex()
            .w_full()
            .gap_4()
            .py_2()
            .child(
                v_flex()
                    .gap_1p5()
                    .child(field_label(t!("model_form.name").into(), cx))
                    .child(
                        Input::new(&self.name)
                            .font_family(cx.theme().mono_font_family.clone())
                            .w_full(),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(SharedString::from(t!("model_form.name_hint"))),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .px_3()
                    .py_2p5()
                    .rounded(px(7.))
                    .bg(palette::surface(cx))
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_medium()
                                    .child(SharedString::from(t!("settings.assistant_vision"))),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(SharedString::from(t!("model_form.vision_hint"))),
                            ),
                    )
                    .child(
                        Switch::new("model-form-vision")
                            .checked(self.vision)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.vision = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .child(self.render_efforts(cx))
            .child(self.render_max_tokens(cx))
            .when(self.show_footer, |this| {
                this.child(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .pt_3()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            Button::new("model-form-cancel")
                                .ghost()
                                .label(t!("model_form.cancel"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.cancel(window, cx);
                                })),
                        )
                        .child(
                            Button::new("model-form-save")
                                .custom(save_variant)
                                .bg(tone)
                                .rounded(cx.theme().radius)
                                .label(t!("model_form.save"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit(window, cx);
                                })),
                        ),
                )
            })
    }
}

impl ModelForm {
    /// 思考强度：一排 6 枚可切换药丸 + 顶行快捷预设（「仅开/关 / 常用 4 档 / 清空」）。
    fn render_efforts(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let sky = palette::sky();
        let quick_link =
            |id: &'static str, label: SharedString, preset: &'static [ThinkingEffort]| {
                div()
                    .id(id)
                    .px_1()
                    .py_0p5()
                    .rounded(px(4.))
                    .text_xs()
                    .text_color(sky)
                    .cursor_pointer()
                    .hover(|this| this.bg(sky.opacity(0.14)))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_efforts(preset, cx)))
                    .child(label)
            };

        v_flex()
            .gap_1p5()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(field_label(t!("model_form.efforts").into(), cx))
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(quick_link(
                                "model-form-effort-preset-on-off",
                                t!("model_form.effort_preset_on_off").into(),
                                ON_OFF_EFFORTS,
                            ))
                            .child(quick_link(
                                "model-form-effort-preset-common",
                                t!("model_form.effort_preset_common").into(),
                                COMMON_EFFORTS,
                            ))
                            .child(quick_link(
                                "model-form-effort-preset-clear",
                                t!("model_form.effort_preset_clear").into(),
                                &[],
                            )),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(5.))
                    .children(ThinkingEffort::ALL.into_iter().map(|effort| {
                        let active = self.efforts.contains(&effort);
                        let blue = palette::blue();
                        div()
                            .id(SharedString::from(format!(
                                "model-form-effort-{}",
                                effort.as_str()
                            )))
                            .flex_1()
                            .h(px(28.))
                            .rounded(px(5.))
                            .border_1()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(11.))
                            .when(active, |this| {
                                this.border_color(blue)
                                    .bg(blue.opacity(0.18))
                                    .text_color(cx.theme().foreground)
                                    .font_semibold()
                            })
                            .when(!active, |this| {
                                this.border_color(cx.theme().border)
                                    .bg(palette::surface(cx))
                                    .text_color(muted)
                                    .hover(|hover| {
                                        hover
                                            .border_color(cx.theme().ring)
                                            .text_color(cx.theme().foreground)
                                    })
                            })
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.toggle_effort(effort, cx)),
                            )
                            .child(effort.as_str())
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(SharedString::from(t!("model_form.efforts_hint"))),
            )
    }

    /// 最大输出 tokens：一格输入，右边三个快捷值，和那一格的值对上的那颗亮着。
    fn render_max_tokens(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let current = self.parsed_max_tokens(cx).ok().flatten();
        let hint: SharedString = match self.protocol {
            ProviderProtocol::Anthropic => t!(
                "model_form.max_tokens_hint_anthropic",
                value => DEFAULT_MAX_TOKENS
            )
            .into(),
            ProviderProtocol::OpenAi | ProviderProtocol::OpenAiResponses => {
                t!("model_form.max_tokens_hint_other").into()
            }
        };

        v_flex()
            .gap_1p5()
            .child(field_label(t!("model_form.max_tokens").into(), cx))
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div().flex_1().child(
                            Input::new(&self.max_tokens)
                                .font_family(cx.theme().mono_font_family.clone()),
                        ),
                    )
                    .children(MAX_TOKENS_PRESETS.map(|(label, value)| {
                        Button::new(SharedString::from(format!("model-form-max-tokens-{label}")))
                            .outline()
                            .small()
                            .label(label)
                            .selected(current == Some(value))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.pick_max_tokens(value, window, cx)
                            }))
                    })),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint),
            )
    }
}

fn field_label(label: SharedString, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .font_medium()
        .text_color(cx.theme().foreground)
        .child(label)
}

#[cfg(test)]
#[path = "../../tests/ui/forms/model.rs"]
mod tests;
