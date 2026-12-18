//! 大模型接口配置窗口：独立原生窗口，承载服务商、网络代理与模型管理。
//!
//! 从 [`super::SettingsWindow`] 剥离出来，与 [`super::CredentialVaultWindow`]、
//! [`super::TrustedHostsWindow`] 同级：单例管理，可与主窗口及右侧 AI 助手并排打开，
//! 边调接口参数边测试对话互不遮挡。
//!
//! 版式照视觉稿（`design/sketches/llm_config_redesign.html`）：
//! - 顶部原生标题栏（[`TitleBar`]），中置窗口名，右端概览计数
//! - 左栏（248px）：筛选框 + 「+ 添加」预填菜单、单底色服务商行（健康点 + 协议 + 域名 + 代理微标）、
//!   底部常驻「新对话默认模型」快速定位卡
//! - 右主区：吸顶头部（名称 + 就绪状态 + 测试连接 + 删除）、连接配置（名称 / 协议 / Base URL 与实时请求路径预览 /
//!   API Key / 条件思考开关 / 供应商维度网络代理）、表格化模型列表（星标设默认 + 能力微章 + 编辑/删除）
//! - 模型添加与编辑经 `gpui-kit` 的 [`Sheet`](gpui_kit::component::sheet::Sheet) 从右侧滑出，
//!   承载 [`ModelForm`]，列表高度零跳动
//! - 零服务商时显示 6 格一键预设起手面板

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Colorize as _, Disableable as _, Icon, IconName, Root, Sizable as _,
    StyledExt as _, TitleBar, WindowExt as _,
    button::{Button, ButtonCustomVariant, ButtonVariant, ButtonVariants as _},
    dialog::DialogButtonProps,
    h_flex,
    input::{Input, InputContentType, InputEvent, InputState},
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    scroll::ScrollableElement as _,
    v_flex,
};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, Bounds, Context, Entity, FocusHandle, Focusable,
    Global, Hsla, InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, div, prelude::FluentBuilder as _, px,
    size,
};
use rust_i18n::t;

use crate::assistant::{
    AssistantConfig, ModelConfig, PRESETS, Provider, ProviderPreset, ProviderProtocol,
    ProviderProxyMode, ProviderProxyScheme, ThinkingEffort, ThinkingSwitch,
    config::{self as assistant_config, DEFAULT_MAX_TOKENS, new_id},
};
use crate::proxy;
use crate::service::SettingService;
use crate::ui::forms::{ModelCancelHandler, ModelForm, ModelSavedHandler};
use crate::ui::theme::{AppIcon, appearance, palette};

/// 左栏宽度。固定值：与 [`super::CredentialVaultWindow`] 同级，切服务商时不跳动。
const RAIL_WIDTH: Pixels = px(248.);
/// 右侧模型编辑抽屉宽度。
const MODEL_SHEET_WIDTH: Pixels = px(372.);
/// 详情吸顶头高度。
const DETAIL_HEAD_HEIGHT: Pixels = px(58.);
/// 服务商列表行的定高，减少排版量测开销。
const PROVIDER_ROW_HEIGHT: Pixels = px(52.);
/// 模型列表行的最小高度。
const MODEL_ROW_HEIGHT: Pixels = px(46.);

/// 已经开着的那扇大模型配置窗口（单例句柄）。
struct ActiveLlmConfigWindow(WindowHandle<Root>);

impl Global for ActiveLlmConfigWindow {}

/// 换掉智能助手配置：进程里那份缓存立刻生效，落库派到后台。
///
/// 缓存先换：助手面板按下"发送"读的就是缓存那份，审核门每一条命令也现读它的执行模式。
/// 重画所有窗口 —— 助手面板的模型菜单、警示牌、以及本窗同步更新。
/// 注意 `handle.update` 重画不了**发起调用的那扇窗**，调用方需自行 `window.refresh()` / `cx.notify()`。
pub fn persist_assistant_config(config: AssistantConfig, cx: &mut App) {
    assistant_config::set_global(config.clone());
    for handle in cx.windows() {
        _ = handle.update(cx, |_, window, _| window.refresh());
    }
    if cfg!(test) {
        return;
    }
    cx.background_spawn(async move {
        if let Err(error) = SettingService::open().save_assistant_config(config).await {
            log::error!("助手配置存不下去：{error:#}");
        }
    })
    .detach();
}

/// 修改某一家服务商的一个或多个字段并写回缓存与库。找不到这一家就什么也不做。
fn update_provider(id: &str, cx: &mut App, f: impl FnOnce(&mut Provider)) {
    let mut config = assistant_config::global();
    let Some(provider) = config
        .providers
        .iter_mut()
        .find(|provider| provider.id == id)
    else {
        return;
    };
    f(provider);
    persist_assistant_config(config, cx);
}

/// 当前服务商的一组受控输入框（名称 / 地址 / 密钥 + 自定义代理四格）。
///
/// 切换服务商时通过 [`Self::fill`] 就地重填；[`LlmConfigWindow::syncing`] 置位期间
/// 忽略输入变更事件，防止把上一家的值写进新切过来的这一家。
struct ProviderInputs {
    name: Entity<InputState>,
    base_url: Entity<InputState>,
    api_key: Entity<InputState>,
    proxy_host: Entity<InputState>,
    proxy_port: Entity<InputState>,
    proxy_username: Entity<InputState>,
    proxy_password: Entity<InputState>,
}

impl ProviderInputs {
    fn new(provider: Option<&Provider>, window: &mut Window, cx: &mut App) -> Self {
        let port_text = provider
            .filter(|p| p.proxy.port > 0)
            .map(|p| p.proxy.port.to_string())
            .unwrap_or_default();
        let default_url = provider
            .map(|p| p.protocol.default_base_url())
            .unwrap_or_else(|| ProviderProtocol::OpenAi.default_base_url());
        let port_placeholder = provider
            .map(|p| p.proxy.scheme.default_port().to_string())
            .unwrap_or_else(|| ProviderProxyScheme::Socks5.default_port().to_string());

        Self {
            name: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.assistant_name_placeholder"))
                    .default_value(provider.map(|p| p.name.clone()).unwrap_or_default())
            }),
            base_url: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(default_url)
                    .default_value(provider.map(|p| p.base_url.clone()).unwrap_or_default())
            }),
            api_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("settings.assistant_api_key_placeholder"))
                    // 默认掩码：content_type(Password) 只是自动填充语义提示，不改渲染；
                    // 掩码态需要在 state 上显式打开，眼睛按钮（mask_toggle）才从「隐藏」起步。
                    .masked(true)
                    .default_value(provider.map(|p| p.api_key.clone()).unwrap_or_default())
            }),
            proxy_host: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("host_form.proxy_host_placeholder"))
                    .default_value(provider.map(|p| p.proxy.host.clone()).unwrap_or_default())
            }),
            proxy_port: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(port_placeholder)
                    .default_value(port_text)
            }),
            proxy_username: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(t!("llm_config.proxy_username_placeholder"))
                    .default_value(
                        provider
                            .map(|p| p.proxy.username.clone())
                            .unwrap_or_default(),
                    )
            }),
            proxy_password: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("••••••")
                    .masked(true)
                    .default_value(
                        provider
                            .map(|p| p.proxy.password.clone())
                            .unwrap_or_default(),
                    )
            }),
        }
    }

    fn fill(&self, provider: Option<&Provider>, window: &mut Window, cx: &mut App) {
        let port_text = provider
            .filter(|p| p.proxy.port > 0)
            .map(|p| p.proxy.port.to_string())
            .unwrap_or_default();
        let default_url = provider
            .map(|p| p.protocol.default_base_url())
            .unwrap_or_else(|| ProviderProtocol::OpenAi.default_base_url());
        let port_placeholder = provider
            .map(|p| p.proxy.scheme.default_port().to_string())
            .unwrap_or_else(|| ProviderProxyScheme::Socks5.default_port().to_string());

        self.name.update(cx, |input, cx| {
            input.set_value(
                provider.map(|p| p.name.clone()).unwrap_or_default(),
                window,
                cx,
            )
        });
        self.base_url.update(cx, |input, cx| {
            input.set_placeholder(default_url, window, cx);
            input.set_value(
                provider.map(|p| p.base_url.clone()).unwrap_or_default(),
                window,
                cx,
            )
        });
        self.api_key.update(cx, |input, cx| {
            input.set_value(
                provider.map(|p| p.api_key.clone()).unwrap_or_default(),
                window,
                cx,
            )
        });
        self.proxy_host.update(cx, |input, cx| {
            input.set_value(
                provider.map(|p| p.proxy.host.clone()).unwrap_or_default(),
                window,
                cx,
            )
        });
        self.proxy_port.update(cx, |input, cx| {
            input.set_placeholder(port_placeholder, window, cx);
            input.set_value(port_text, window, cx)
        });
        self.proxy_username.update(cx, |input, cx| {
            input.set_value(
                provider
                    .map(|p| p.proxy.username.clone())
                    .unwrap_or_default(),
                window,
                cx,
            )
        });
        self.proxy_password.update(cx, |input, cx| {
            input.set_value(
                provider
                    .map(|p| p.proxy.password.clone())
                    .unwrap_or_default(),
                window,
                cx,
            )
        });
    }

    /// 仅更新协议或代理协议切换后的占位符，不动当前值。
    fn sync_placeholders(&self, provider: &Provider, window: &mut Window, cx: &mut App) {
        let default_url = provider.protocol.default_base_url();
        let port_placeholder = provider.proxy.scheme.default_port().to_string();
        self.base_url
            .update(cx, |input, cx| input.set_placeholder(default_url, window, cx));
        self.proxy_port
            .update(cx, |input, cx| input.set_placeholder(port_placeholder, window, cx));
    }
}

/// 一家服务商的就绪评估。
#[derive(Clone, Debug, PartialEq, Eq)]
struct ProviderHealth {
    ready: bool,
    label: SharedString,
    proxy_warn: bool,
}

/// 测试连接的即时结果。
#[derive(Clone, Debug, PartialEq, Eq)]
enum TestStatus {
    Testing,
    Ok(u128),
    Err(SharedString),
}

/// 正在抽屉里编辑的模型（便于测试检查和删模型时收起）。
struct ActiveModelSheet {
    provider_id: String,
    model_id: String,
    #[cfg(test)]
    form: Entity<ModelForm>,
}

/// 大模型接口配置独立窗口。
pub struct LlmConfigWindow {
    focus_handle: FocusHandle,
    _appearance: Subscription,
    _activation: Subscription,
    /// 左栏筛选框。
    search: Entity<InputState>,
    _search_sub: Subscription,
    /// 当前选中的服务商 id；空或找不到时回退第一家。
    selected_id: Option<String>,
    /// 当前选中服务商的各格输入。
    inputs: ProviderInputs,
    _input_subs: Vec<Subscription>,
    /// 重填输入框时的防回写开关。
    syncing: bool,
    /// 每家服务商的连通测试状态，改动连接或代理字段时清空。
    test_status: HashMap<String, TestStatus>,
    /// 每家服务商的测试请求代次，丢弃过期回包。
    test_seq: HashMap<String, u64>,
    /// 当前打开的右侧模型编辑抽屉。
    active_sheet: Option<ActiveModelSheet>,
}

impl LlmConfigWindow {
    /// 打开大模型接口配置窗口；已经开着就将其激活置顶。
    pub fn open(cx: &mut App) {
        if let Some(open) = cx.try_global::<ActiveLlmConfigWindow>() {
            let handle = open.0;
            if handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                return;
            }
        }

        let mut window_size = size(px(920.), px(620.));
        if let Some(display) = cx.primary_display() {
            let display_size = display.bounds().size;
            window_size.width = window_size.width.min(display_size.width * 0.9);
            window_size.height = window_size.height.min(display_size.height * 0.9);
        }

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                window_size,
                cx,
            ))),
            window_min_size: Some(size(px(720.), px(480.))),
            kind: WindowKind::Normal,
            #[cfg(target_os = "linux")]
            window_background: gpui_kit::WindowBackgroundAppearance::Transparent,
            #[cfg(target_os = "linux")]
            window_decorations: Some(gpui_kit::WindowDecorations::Client),
            ..TitleBar::window_options()
        };

        let opened = cx.open_window(options, |window, cx| {
            let shell = cx.new(|cx| Self::new(window, cx));
            cx.new(|cx| Root::new(shell, window, cx))
        });

        cx.spawn(async move |cx| {
            match opened.await {
                Ok(handle) => {
                    _ = handle.update(cx, |_, window, cx| {
                        window.activate_window();
                        window.set_window_title(&t!("llm_config.window_title"));
                        crate::ui::observe_appearance(window, cx).detach();
                    });
                    cx.update(|cx| cx.set_global(ActiveLlmConfigWindow(handle)));
                }
                Err(error) => log::error!("打开大模型配置窗口失败：{error:#}"),
            }
        })
        .detach();
    }

    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let _appearance = appearance::observe(window, cx);
        // 切回本窗时重画一次：用户可能在设置窗改了全局代理或在主窗启停了 Clash。
        let _activation = cx.observe_window_activation(window, |_, _, cx| {
            cx.notify();
        });

        let config = assistant_config::global();
        let initial = config.providers.first().cloned();
        let selected_id = initial.as_ref().map(|p| p.id.clone());

        let search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t!("llm_config.search_placeholder"))
        });
        let _search_sub = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });

        let inputs = ProviderInputs::new(initial.as_ref(), window, cx);
        let field_writer = |write: fn(&mut Provider, String)| {
            move |this: &mut Self,
                  input: Entity<InputState>,
                  event: &InputEvent,
                  cx: &mut Context<Self>| {
                if this.syncing || !matches!(event, InputEvent::Change) {
                    return;
                }
                let Some(id) = this.current_provider().map(|p| p.id) else {
                    return;
                };
                let value = input.read(cx).value().to_string();
                update_provider(&id, cx, |provider| write(provider, value));
                this.test_status.remove(&id);
                cx.notify();
            }
        };
        let _input_subs = vec![
            cx.subscribe(
                &inputs.name,
                field_writer(|provider, value| provider.name = value),
            ),
            cx.subscribe(
                &inputs.base_url,
                field_writer(|provider, value| provider.base_url = value),
            ),
            cx.subscribe(
                &inputs.api_key,
                field_writer(|provider, value| provider.api_key = value),
            ),
            cx.subscribe(
                &inputs.proxy_host,
                field_writer(|provider, value| provider.proxy.host = value),
            ),
            cx.subscribe(
                &inputs.proxy_port,
                field_writer(|provider, value| {
                    provider.proxy.port = value.trim().parse::<u16>().unwrap_or(0);
                }),
            ),
            cx.subscribe(
                &inputs.proxy_username,
                field_writer(|provider, value| provider.proxy.username = value),
            ),
            cx.subscribe(
                &inputs.proxy_password,
                field_writer(|provider, value| provider.proxy.password = value),
            ),
        ];

        Self {
            focus_handle: cx.focus_handle(),
            _appearance,
            _activation,
            search,
            _search_sub,
            selected_id,
            inputs,
            _input_subs,
            syncing: false,
            test_status: HashMap::new(),
            test_seq: HashMap::new(),
            active_sheet: None,
        }
    }

    /// 当前选中的那一家服务商；若 id 已不存在，自动回退到第一家。
    pub(crate) fn current_provider(&self) -> Option<Provider> {
        let config = assistant_config::global();
        if let Some(id) = self.selected_id.as_deref()
            && let Some(found) = config.providers.iter().find(|p| p.id == id)
        {
            return Some(found.clone());
        }
        config.providers.first().cloned()
    }

    /// 选中某一家服务商：重填全部受控输入，并关闭已打开的模型抽屉。
    pub(crate) fn select_provider(
        &mut self,
        id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_id = Some(id);
        self.close_model_sheet(window, cx);
        let provider = self.current_provider();
        self.fill_inputs(provider.as_ref(), window, cx);
        cx.notify();
    }

    fn fill_inputs(&mut self, provider: Option<&Provider>, window: &mut Window, cx: &mut Context<Self>) {
        self.syncing = true;
        self.inputs.fill(provider, window, cx);
        self.syncing = false;
    }

    /// 添加一家服务商（内置预填或空白自定义），选中并把焦点落进第一格待填项。
    pub(crate) fn add_provider(
        &mut self,
        preset: Option<&'static ProviderPreset>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let provider = match preset {
            Some(preset) => preset.provider(),
            None => Provider {
                id: new_id("provider"),
                ..Default::default()
            },
        };
        let id = provider.id.clone();
        let mut config = assistant_config::global();
        // 第一家且自带预填模型时顺便设好默认模型，减少一次点击。
        if config.default_model.is_empty()
            && let Some(first_model) = provider.models.first()
        {
            config.default_model = first_model.id.clone();
        }
        config.providers.push(provider);
        persist_assistant_config(config, cx);
        self.select_provider(id, window, cx);
        // 预填服务商只需要补 API Key，光标直接落在密钥格；自定义落在名称格。
        let target = if preset.is_some() {
            &self.inputs.api_key
        } else {
            &self.inputs.name
        };
        target.update(cx, |input, cx| input.focus(window, cx));
    }

    /// 切换接口协议。
    pub(crate) fn set_protocol(
        &mut self,
        protocol: ProviderProtocol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(provider) = self.current_provider() else {
            return;
        };
        if provider.protocol == protocol {
            return;
        }
        let id = provider.id.clone();
        update_provider(&id, cx, |p| p.protocol = protocol);
        self.test_status.remove(&id);
        if let Some(updated) = self.current_provider() {
            self.inputs.sync_placeholders(&updated, window, cx);
        }
        cx.notify();
    }

    /// 切换 Chat Completions 下的思考参数开关写法。
    pub(crate) fn set_thinking_switch(
        &mut self,
        switch: ThinkingSwitch,
        cx: &mut Context<Self>,
    ) {
        let Some(provider) = self.current_provider() else {
            return;
        };
        if provider.thinking_switch == switch {
            return;
        }
        let id = provider.id.clone();
        update_provider(&id, cx, |p| p.thinking_switch = switch);
        self.test_status.remove(&id);
        cx.notify();
    }

    /// 切换服务商维度的代理档位（保留自定义字段不清空）。
    pub(crate) fn set_proxy_mode(
        &mut self,
        mode: ProviderProxyMode,
        cx: &mut Context<Self>,
    ) {
        let Some(provider) = self.current_provider() else {
            return;
        };
        if provider.proxy.mode == mode {
            return;
        }
        let id = provider.id.clone();
        update_provider(&id, cx, |p| p.proxy.mode = mode);
        self.test_status.remove(&id);
        cx.notify();
    }

    /// 切换自定义代理协议（SOCKS5 / HTTP）。
    pub(crate) fn set_proxy_scheme(
        &mut self,
        scheme: ProviderProxyScheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(provider) = self.current_provider() else {
            return;
        };
        if provider.proxy.scheme == scheme {
            return;
        }
        let id = provider.id.clone();
        update_provider(&id, cx, |p| p.proxy.scheme = scheme);
        self.test_status.remove(&id);
        if let Some(updated) = self.current_provider() {
            self.inputs.sync_placeholders(&updated, window, cx);
        }
        cx.notify();
    }

    /// 显式指定新对话的默认模型。
    pub(crate) fn set_default_model(&mut self, model_id: String, cx: &mut Context<Self>) {
        let mut config = assistant_config::global();
        if config.default_model == model_id {
            return;
        }
        config.default_model = model_id;
        persist_assistant_config(config, cx);
        cx.notify();
    }

    /// 定位到当前默认模型所属的服务商。
    fn jump_to_default_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let config = assistant_config::global();
        let Some((owner, _)) = config.resolve_model("") else {
            return;
        };
        let owner_id = owner.id.clone();
        self.select_provider(owner_id, window, cx);
    }

    /// 发起一次轻量连通性测试（经当前服务商配置的协议与代理发 `verify()`）。
    fn test_connection(&mut self, cx: &mut Context<Self>) {
        let Some(provider) = self.current_provider() else {
            return;
        };
        let id = provider.id.clone();
        if provider.api_key.trim().is_empty() {
            self.test_status.insert(
                id,
                TestStatus::Err(t!("llm_config.test_key_required").into()),
            );
            cx.notify();
            return;
        }
        if provider.proxy.mode == ProviderProxyMode::Custom
            && let Err(reason) = provider.proxy.check_custom()
        {
            self.test_status.insert(id, TestStatus::Err(reason));
            cx.notify();
            return;
        }
        if provider.proxy.mode == ProviderProxyMode::Clash && proxy::clash_proxy().is_none() {
            self.test_status.insert(
                id,
                TestStatus::Err(t!("llm_config.status_clash_off").into()),
            );
            cx.notify();
            return;
        }

        let seq = self.test_seq.entry(id.clone()).or_insert(0);
        *seq += 1;
        let current_seq = *seq;
        self.test_status.insert(id.clone(), TestStatus::Testing);
        cx.notify();

        let provider_for_test = provider.clone();
        cx.spawn(async move |this, cx| {
            let outcome = crate::db::run(async move {
                crate::assistant::test_provider(provider_for_test).await
            })
            .await;
            _ = this.update(cx, |this, cx| {
                if this.test_seq.get(&id).copied() != Some(current_seq) {
                    return;
                }
                match outcome {
                    Ok(ms) => {
                        this.test_status.insert(id, TestStatus::Ok(ms));
                    }
                    Err(error) => {
                        this.test_status
                            .insert(id, TestStatus::Err(SharedString::from(error.to_string())));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 二次确认删除当前服务商。
    fn confirm_delete_provider(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(provider) = self.current_provider() else {
            return;
        };
        let this = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let this = this.clone();
            let id = provider.id.clone();
            alert
                .title(t!("settings.assistant_delete_provider_title"))
                .description(SharedString::from(t!(
                    "settings.assistant_delete_provider_body",
                    name => provider.display_name(),
                )))
                .confirm()
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(t!("settings.assistant_delete"))
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text(t!("settings.assistant_cancel"))
                        .show_cancel(true),
                )
                .on_ok(move |_, window, cx| {
                    _ = this.update(cx, |this, cx| {
                        this.delete_provider(&id, window, cx);
                    });
                    true
                })
        });
    }

    pub(crate) fn delete_provider(
        &mut self,
        id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut config = assistant_config::global();
        config.providers.retain(|p| p.id != id);
        if config.find_model(&config.default_model).is_none() {
            let next_default = config
                .models()
                .next()
                .map(|(_, model)| model.id.clone())
                .unwrap_or_default();
            config.default_model = next_default;
        }
        persist_assistant_config(config, cx);
        self.test_status.remove(id);
        self.close_model_sheet(window, cx);
        let next = self.current_provider();
        self.selected_id = next.as_ref().map(|p| p.id.clone());
        self.fill_inputs(next.as_ref(), window, cx);
        cx.notify();
    }

    /// 删除某个模型。若该模型正打开在右侧抽屉里，顺手收起抽屉。
    pub(crate) fn delete_model(
        &mut self,
        provider_id: &str,
        model_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut config = assistant_config::global();
        if let Some(provider) = config.providers.iter_mut().find(|p| p.id == provider_id) {
            provider.models.retain(|known| known.id != model_id);
        }
        if config.default_model == model_id {
            let next_default = config
                .models()
                .next()
                .map(|(_, model)| model.id.clone())
                .unwrap_or_default();
            config.default_model = next_default;
        }
        persist_assistant_config(config, cx);
        if self
            .active_sheet
            .as_ref()
            .is_some_and(|s| s.provider_id == provider_id && s.model_id == model_id)
        {
            self.close_model_sheet(window, cx);
        }
        cx.notify();
    }

    /// 打开右侧滑出抽屉（[`Sheet`](gpui_kit::component::sheet::Sheet)）以添加或编辑模型。
    pub(crate) fn open_model_sheet(
        &mut self,
        provider_id: String,
        model: Option<ModelConfig>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let config = assistant_config::global();
        let Some(provider) = config.providers.iter().find(|p| p.id == provider_id) else {
            return;
        };
        let is_new = model.is_none();
        let editing_id = model.as_ref().map(|m| m.id.clone());
        let taken = provider
            .models
            .iter()
            .filter(|known| Some(&known.id) != editing_id.as_ref())
            .map(|known| known.name.clone())
            .collect();
        let protocol = provider.protocol;
        let provider_subtitle: SharedString =
            format!("{} · {}", provider.display_name(), protocol.short_label()).into();

        let on_saved: ModelSavedHandler = {
            let this = cx.entity().downgrade();
            let provider_id = provider_id.clone();
            Rc::new(move |saved_model, window, cx| {
                let mut config = assistant_config::global();
                if let Some(provider) = config.providers.iter_mut().find(|p| p.id == provider_id) {
                    match provider
                        .models
                        .iter_mut()
                        .find(|known| known.id == saved_model.id)
                    {
                        Some(known) => *known = saved_model.clone(),
                        None => provider.models.push(saved_model.clone()),
                    }
                }
                if config.default_model.is_empty()
                    || config.find_model(&config.default_model).is_none()
                {
                    config.default_model = saved_model.id;
                }
                persist_assistant_config(config, cx);
                _ = this.update(cx, |this, cx| {
                    this.active_sheet = None;
                    cx.notify();
                });
                window.close_sheet(cx);
                window.refresh();
            })
        };
        let on_cancel: ModelCancelHandler = {
            let this = cx.entity().downgrade();
            Rc::new(move |window, cx| {
                _ = this.update(cx, |this, cx| {
                    this.active_sheet = None;
                    cx.notify();
                });
                window.close_sheet(cx);
                window.refresh();
            })
        };

        let form = cx.new(|cx| {
            ModelForm::new(model, protocol, taken, on_saved, on_cancel, window, cx).without_footer()
        });
        let model_id = form.read(cx).model_id().to_string();
        self.active_sheet = Some(ActiveModelSheet {
            provider_id,
            model_id,
            #[cfg(test)]
            form: form.clone(),
        });

        let title_text: SharedString = if is_new {
            t!("model_form.title_new")
        } else {
            t!("model_form.title_edit")
        }
        .into();
        let save_text: SharedString = if is_new {
            t!("model_form.save_add")
        } else {
            t!("model_form.save_changes")
        }
        .into();
        let initial_focus = Cell::new(true);
        let this = cx.entity().downgrade();

        window.open_sheet(cx, move |sheet, window, cx| {
            if initial_focus.replace(false) {
                form.update(cx, |form, cx| form.focus_first(window, cx));
            }
            let tone = palette::blue();
            let save_variant = ButtonCustomVariant::new(cx)
                .color(tone)
                .foreground(palette::on_accent())
                .hover(tone.lighten(0.08))
                .active(tone.darken(0.08));
            let form_for_cancel = form.clone();
            let form_for_save = form.clone();
            let this_for_close = this.clone();

            sheet
                .size(MODEL_SHEET_WIDTH)
                .resizable(false)
                .title(
                    v_flex()
                        .gap_0p5()
                        .child(div().text_sm().font_semibold().child(title_text.clone()))
                        .child(
                            div()
                                .text_xs()
                                .font_normal()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(provider_subtitle.clone()),
                        ),
                )
                .on_close(move |_, _, cx| {
                    _ = this_for_close.update(cx, |this, cx| {
                        this.active_sheet = None;
                        cx.notify();
                    });
                })
                .child(form.clone())
                .footer(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("llm-sheet-cancel")
                                .outline()
                                .small()
                                .label(t!("model_form.cancel"))
                                .on_click(move |_, window, cx| {
                                    form_for_cancel
                                        .update(cx, |form, cx| form.cancel(window, cx));
                                }),
                        )
                        .child(
                            Button::new("llm-sheet-save")
                                .custom(save_variant)
                                .small()
                                .bg(tone)
                                .rounded(cx.theme().radius)
                                .label(save_text.clone())
                                .on_click(move |_, window, cx| {
                                    form_for_save
                                        .update(cx, |form, cx| form.submit(window, cx));
                                }),
                        ),
                )
        });
        cx.notify();
    }

    fn close_model_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_sheet.take().is_some() {
            window.close_sheet(cx);
        }
    }
}

impl Focusable for LlmConfigWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for LlmConfigWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let config = assistant_config::global();
        let total_providers = config.providers.len();
        let total_models: usize = config.providers.iter().map(|p| p.models.len()).sum();
        let summary: SharedString = if total_providers == 0 {
            t!("llm_config.summary_empty").into()
        } else {
            t!(
                "llm_config.summary",
                providers => total_providers,
                models => total_models
            )
            .into()
        };

        let body: AnyElement = if config.providers.is_empty() {
            self.render_onboarding(cx).into_any_element()
        } else {
            let selected = self
                .current_provider()
                .unwrap_or_else(|| config.providers[0].clone());
            self.render_master_detail(&config, &selected, cx)
                .into_any_element()
        };

        v_flex()
            .id("llm-config-window")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(self.render_title_bar(summary, cx))
            .child(div().flex_1().min_h_0().w_full().child(body))
    }
}

impl LlmConfigWindow {
    /// 顶部原生标题栏：中置品牌图标 + 标题，右端低调汇总读数。
    fn render_title_bar(&self, summary: SharedString, cx: &App) -> impl IntoElement {
        TitleBar::new().child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .pr_3()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(
                            Icon::new(AppIcon::Sparkles)
                                .with_size(px(14.))
                                .text_color(palette::teal()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .child(SharedString::from(t!("llm_config.window_title"))),
                        ),
                )
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .text_size(px(10.5))
                        .text_color(palette::idle(cx))
                        .child(summary),
                ),
        )
    }

    /// 零服务商时的首次起手面板：6 格内置预设 + 自定义，一点即建。
    fn render_onboarding(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let mut cards: Vec<AnyElement> = PRESETS
            .iter()
            .map(|preset| {
                let host = Provider {
                    protocol: preset.protocol,
                    base_url: preset.base_url.to_owned(),
                    ..Default::default()
                }
                .display_host();
                div()
                    .id(SharedString::from(format!("llm-onboard-{}", preset.id)))
                    .w(px(184.))
                    .px_3()
                    .py_2p5()
                    .rounded(px(8.))
                    .bg(palette::surface(cx))
                    .border_1()
                    .border_color(cx.theme().border)
                    .cursor_pointer()
                    .hover(|this| {
                        this.border_color(palette::blue())
                            .bg(palette::surface_strong(cx))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.add_provider(Some(preset), window, cx);
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .truncate()
                                    .child(preset.name),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(10.))
                                    .text_color(palette::sky())
                                    .child(preset.protocol.rail_label()),
                            ),
                    )
                    .child(
                        div()
                            .mt_1()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.5))
                            .text_color(palette::idle(cx))
                            .child(host),
                    )
                    .into_any_element()
            })
            .collect();

        cards.push(
            div()
                .id("llm-onboard-custom")
                .w(px(184.))
                .px_3()
                .py_2p5()
                .rounded(px(8.))
                .bg(palette::surface(cx))
                .border_1()
                .border_color(cx.theme().border)
                .cursor_pointer()
                .hover(|this| {
                    this.border_color(palette::blue())
                        .bg(palette::surface_strong(cx))
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    this.add_provider(None, window, cx);
                }))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .child(SharedString::from(t!("llm_config.onboard_custom_title"))),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(px(10.))
                                .text_color(muted)
                                .child(SharedString::from(t!("llm_config.onboard_custom_tag"))),
                        ),
                )
                .child(
                    div()
                        .mt_1()
                        .truncate()
                        .text_size(px(10.5))
                        .text_color(palette::idle(cx))
                        .child(SharedString::from(t!("llm_config.onboard_custom_desc"))),
                )
                .into_any_element(),
        );

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .px_8()
            .gap_3()
            .child(
                div()
                    .size(px(40.))
                    .rounded(px(10.))
                    .bg(palette::teal().opacity(0.12))
                    .border_1()
                    .border_color(palette::teal().opacity(0.28))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        Icon::new(AppIcon::Sparkles)
                            .with_size(px(20.))
                            .text_color(palette::teal()),
                    ),
            )
            .child(
                div()
                    .text_base()
                    .font_semibold()
                    .child(SharedString::from(t!("llm_config.onboard_title"))),
            )
            .child(
                div()
                    .max_w(px(480.))
                    .text_center()
                    .text_xs()
                    .text_color(muted)
                    .child(SharedString::from(t!("llm_config.onboard_desc"))),
            )
            .child(
                h_flex()
                    .mt_2()
                    .max_w(px(584.))
                    .flex_wrap()
                    .justify_center()
                    .gap_2p5()
                    .children(cards),
            )
    }

    /// 主从双栏：左服务商列表栏 + 右详情工作台。
    fn render_master_detail(
        &self,
        config: &AssistantConfig,
        selected: &Provider,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .size_full()
            .min_h_0()
            .child(self.render_rail(config, &selected.id, cx))
            .child(self.render_detail(config, selected, cx))
    }

    /// 左栏（248px）：筛选 + 添加预填、单底色服务商列表、底部默认模型锚点。
    fn render_rail(
        &self,
        config: &AssistantConfig,
        selected_id: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let default_owner = config
            .resolve_model("")
            .map(|(owner, model)| (owner.id.clone(), model.name.clone()));

        let filtered: Vec<&Provider> = config
            .providers
            .iter()
            .filter(|p| {
                if query.is_empty() {
                    return true;
                }
                p.name.to_lowercase().contains(&query)
                    || p.base_url.to_lowercase().contains(&query)
                    || p.models
                        .iter()
                        .any(|m| m.name.to_lowercase().contains(&query))
            })
            .collect();

        let default_model_name: SharedString = default_owner
            .as_ref()
            .map(|(_, name)| SharedString::from(name.clone()))
            .unwrap_or_else(|| t!("llm_config.default_model_none").into());

        v_flex()
            .id("llm-config-rail")
            .flex_shrink_0()
            .w(RAIL_WIDTH)
            .h_full()
            .min_h_0()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .child(
                h_flex()
                    .flex_shrink_0()
                    .px_2p5()
                    .pt_2p5()
                    .pb_2()
                    .gap_1p5()
                    .items_center()
                    .border_b_1()
                    .border_color(cx.theme().sidebar_border)
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.search)
                                .small()
                                .prefix(
                                    Icon::new(IconName::Search)
                                        .with_size(px(13.))
                                        .text_color(palette::idle(cx)),
                                ),
                        ),
                    )
                    .child(Self::render_add_provider_button(cx.entity().downgrade())),
            )
            .child(
                div()
                    .id("llm-rail-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_1p5()
                    .child(if filtered.is_empty() {
                        div()
                            .w_full()
                            .py_6()
                            .px_3()
                            .text_center()
                            .text_xs()
                            .text_color(palette::idle(cx))
                            .child(SharedString::from(t!("llm_config.empty_filter")))
                            .into_any_element()
                    } else {
                        v_flex()
                            .w_full()
                            .gap_0p5()
                            .children(filtered.into_iter().map(|provider| {
                                let is_selected = provider.id == selected_id;
                                let owns_default = default_owner
                                    .as_ref()
                                    .is_some_and(|(owner_id, _)| owner_id == &provider.id);
                                self.render_rail_row(provider, is_selected, owns_default, cx)
                            }))
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .p_2()
                    .border_t_1()
                    .border_color(cx.theme().sidebar_border)
                    .child(
                        h_flex()
                            .id("llm-default-jump")
                            .w_full()
                            .px_2()
                            .py_1p5()
                            .gap_2()
                            .items_center()
                            .rounded(px(6.))
                            .bg(palette::surface(cx))
                            .border_1()
                            .border_color(cx.theme().sidebar_border)
                            .cursor_pointer()
                            .hover(|this| {
                                this.bg(palette::surface_strong(cx))
                                    .border_color(cx.theme().ring)
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.jump_to_default_model(window, cx);
                            }))
                            .child(
                                Icon::new(IconName::StarFill)
                                    .with_size(px(12.))
                                    .flex_shrink_0()
                                    .text_color(palette::teal()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(palette::idle(cx))
                                            .child(SharedString::from(t!(
                                                "llm_config.default_model_label"
                                            ))),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .font_family(cx.theme().mono_font_family.clone())
                                            .text_size(px(11.5))
                                            .text_color(cx.theme().foreground)
                                            .child(default_model_name),
                                    ),
                            )
                            .child(
                                Icon::new(IconName::ChevronRight)
                                    .with_size(px(12.))
                                    .flex_shrink_0()
                                    .text_color(palette::idle(cx)),
                            ),
                    ),
            )
    }

    /// 左栏单条服务商行：定高 52px，左侧 3px 蓝条表选中，二行展示协议 / 域名 / 代理微标。
    fn render_rail_row(
        &self,
        provider: &Provider,
        selected: bool,
        owns_default: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let health = provider_health(provider);
        let id = provider.id.clone();
        let dot_color = if health.ready {
            palette::green()
        } else {
            palette::amber()
        };
        let proxy_tag = proxy_rail_tag(provider.proxy.mode);

        div()
            .id(SharedString::from(format!("llm-rail-row-{}", provider.id)))
            .relative()
            .w_full()
            .h(PROVIDER_ROW_HEIGHT)
            .px_2p5()
            .py_1p5()
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |this| this.bg(palette::surface_strong(cx)))
            .when(!selected, |this| {
                this.hover(|hover| hover.bg(palette::surface(cx)))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_provider(id.clone(), window, cx);
            }))
            .when(selected, |this| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(10.))
                        .bottom(px(10.))
                        .w(px(3.))
                        .rounded_r(px(2.))
                        .bg(palette::blue()),
                )
            })
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_1p5()
                    .child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(dot_color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.5))
                            .when(selected, |this| {
                                this.font_semibold().text_color(cx.theme().foreground)
                            })
                            .when(!selected, |this| {
                                this.font_medium().text_color(cx.theme().foreground.opacity(0.88))
                            })
                            .child(provider.display_name()),
                    )
                    .when(owns_default, |this| {
                        this.child(
                            Icon::new(IconName::StarFill)
                                .with_size(px(10.))
                                .flex_shrink_0()
                                .text_color(palette::teal()),
                        )
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .h(px(17.))
                            .rounded(px(4.))
                            .bg(palette::surface(cx))
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.5))
                            .text_color(palette::idle(cx))
                            .child(provider.models.len().to_string()),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .mt_0p5()
                    .pl(px(12.))
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.))
                            .text_color(palette::idle(cx))
                            .child(provider.protocol.rail_label()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.))
                            .text_color(palette::idle(cx).opacity(0.6))
                            .child("·"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(10.5))
                            .text_color(palette::idle(cx).opacity(0.85))
                            .child(provider.display_host()),
                    )
                    .when_some(proxy_tag, |this, tag| {
                        let tone = if health.proxy_warn {
                            palette::amber()
                        } else {
                            palette::sky()
                        };
                        this.child(
                            div()
                                .flex_shrink_0()
                                .px_1()
                                .rounded(px(3.))
                                .bg(tone.opacity(0.12))
                                .border_1()
                                .border_color(tone.opacity(0.28))
                                .text_size(px(9.5))
                                .text_color(tone)
                                .child(tag),
                        )
                    }),
            )
    }

    /// 左栏顶部的「+ 添加」预填下拉按钮。
    fn render_add_provider_button(this: WeakEntity<Self>) -> impl IntoElement {
        let menu_builder = move |menu: PopupMenu, _: &mut Window, _: &mut Context<PopupMenu>| {
            let mut menu = menu
                .min_w(px(210.))
                .item(PopupMenuItem::label(t!("llm_config.preset_section")));
            for preset in &PRESETS {
                let this = this.clone();
                let name = SharedString::from(preset.name);
                let proto = preset.protocol.rail_label();
                menu = menu.item(
                    PopupMenuItem::element(move |_, cx| {
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(div().text_xs().child(name.clone()))
                            .child(
                                div()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(10.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(proto),
                            )
                    })
                    .on_click(move |_, window, cx| {
                        _ = this.update(cx, |this, cx| {
                            this.add_provider(Some(preset), window, cx);
                        });
                    }),
                );
            }
            let this = this.clone();
            menu.separator().item(
                PopupMenuItem::element(move |_, cx| {
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .text_xs()
                                .child(SharedString::from(t!("llm_config.custom_provider"))),
                        )
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(cx.theme().muted_foreground)
                                .child(SharedString::from(t!("llm_config.custom_blank"))),
                        )
                })
                .on_click(move |_, window, cx| {
                    _ = this.update(cx, |this, cx| {
                        this.add_provider(None, window, cx);
                    });
                }),
            )
        };

        Button::new("llm-provider-add")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label(t!("llm_config.add_short"))
            .dropdown_menu_with_anchor(Anchor::TopRight, menu_builder)
    }

    /// 右主区：吸顶头 + 可滚动连接配置与模型列表。
    fn render_detail(
        &self,
        config: &AssistantConfig,
        provider: &Provider,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .min_h_0()
            .bg(cx.theme().background)
            .child(self.render_detail_header(provider, cx))
            .child(
                div()
                    .id("llm-detail-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .px_6()
                    .pt_5()
                    .pb_6()
                    .child(
                        v_flex()
                            .w_full()
                            .gap_5()
                            .child(self.render_connection_section(provider, cx))
                            .child(div().w_full().h(px(1.)).bg(cx.theme().border.opacity(0.7)))
                            .child(self.render_models_section(config, provider, cx)),
                    ),
            )
    }

    /// 详情吸顶头：服务商徽标 + 名称 + 状态药丸 + 副标题（协议 · 模型数 · 代理）+ 测试连接 + 删除。
    fn render_detail_header(
        &self,
        provider: &Provider,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let display_name = provider.display_name();
        let health = provider_health(provider);
        let status_tone = if health.ready {
            palette::green()
        } else {
            palette::amber()
        };
        let subtitle: SharedString = format!(
            "{} · {} · {}",
            provider.protocol.label(),
            t!("settings.assistant_models_count", count => provider.models.len()),
            proxy_subtitle(&provider.proxy),
        )
        .into();

        let test_status = self.test_status.get(&provider.id).cloned();
        let test_button = self.render_test_button(test_status.as_ref(), cx);

        h_flex()
            .flex_shrink_0()
            .w_full()
            .h(DETAIL_HEAD_HEIGHT)
            .px_6()
            .gap_3()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2p5()
                    .items_center()
                    .child(
                        div()
                            .size(px(32.))
                            .flex_shrink_0()
                            .rounded(px(7.))
                            .bg(palette::surface(cx))
                            .border_1()
                            .border_color(cx.theme().border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_xs()
                            .font_semibold()
                            .child(provider_monogram(&display_name)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_sm()
                                            .font_semibold()
                                            .child(display_name),
                                    )
                                    .child(
                                        h_flex()
                                            .flex_shrink_0()
                                            .h(px(19.))
                                            .px_2()
                                            .gap_1()
                                            .items_center()
                                            .rounded_full()
                                            .bg(status_tone.opacity(0.11))
                                            .border_1()
                                            .border_color(status_tone.opacity(0.28))
                                            .child(
                                                div()
                                                    .size(px(5.5))
                                                    .rounded_full()
                                                    .bg(status_tone),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(10.5))
                                                    .font_medium()
                                                    .text_color(status_tone)
                                                    .child(health.label),
                                            ),
                                    ),
                            )
                            .child(
                                div()
                                    .mt_0p5()
                                    .truncate()
                                    .text_size(px(11.5))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(subtitle),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1p5()
                    .child(test_button)
                    .child(
                        Button::new("llm-provider-delete")
                            .ghost()
                            .small()
                            .icon(Icon::new(AppIcon::Trash))
                            .tooltip(t!("settings.assistant_delete_provider"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm_delete_provider(window, cx);
                            })),
                    ),
            )
    }

    fn render_test_button(
        &self,
        status: Option<&TestStatus>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        match status {
            Some(TestStatus::Testing) => Button::new("llm-test-connection")
                .outline()
                .small()
                .disabled(true)
                .icon(IconName::LoaderCircle)
                .label(t!("llm_config.test_running")),
            Some(TestStatus::Ok(ms)) => {
                let green = palette::green();
                let variant = ButtonCustomVariant::new(cx)
                    .color(green.opacity(0.10))
                    .foreground(green)
                    .hover(green.opacity(0.16))
                    .active(green.opacity(0.22));
                Button::new("llm-test-connection")
                    .custom(variant)
                    .small()
                    .border_1()
                    .border_color(green.opacity(0.35))
                    .icon(Icon::new(AppIcon::Activity))
                    .label(t!("llm_config.test_ok", ms => ms))
                    .on_click(cx.listener(|this, _, _, cx| this.test_connection(cx)))
            }
            Some(TestStatus::Err(reason)) => {
                let danger = cx.theme().danger;
                let variant = ButtonCustomVariant::new(cx)
                    .color(danger.opacity(0.10))
                    .foreground(danger)
                    .hover(danger.opacity(0.16))
                    .active(danger.opacity(0.22));
                let short = clip_error_label(reason);
                Button::new("llm-test-connection")
                    .custom(variant)
                    .small()
                    .border_1()
                    .border_color(danger.opacity(0.35))
                    .icon(Icon::new(AppIcon::Activity))
                    .label(short)
                    .tooltip(reason.clone())
                    .on_click(cx.listener(|this, _, _, cx| this.test_connection(cx)))
            }
            None => Button::new("llm-test-connection")
                .outline()
                .small()
                .icon(Icon::new(AppIcon::Activity))
                .label(t!("llm_config.test_connection"))
                .on_click(cx.listener(|this, _, _, cx| this.test_connection(cx))),
        }
    }

    /// 设计稿 `.seg-control`：等宽单选分段控件（浅底槽 + 抬起的选中块）。
    ///
    /// 不用 `TabBar::segmented()`：它的选中块底色钉死在全局 `tokens.background`、
    /// 内块高度与字号也由组件库的尺寸档固定，应用侧改不出设计稿这种「输入框同底色的
    /// 浅槽 + 比槽更亮一档的选中块」效果（改 `refs/` 被禁止）。这里用 gpui 原语照
    /// 设计稿拼一个等宽单选组：32px 高、3px 内边距、6px 圆角、1px 边框，选中块 4px
    /// 圆角加一层浅阴影。`mono` 用于 SOCKS5/HTTP、`thinking.type` 这类技术等宽标签。
    fn segmented_control<L, F>(
        &self,
        id: &'static str,
        labels: L,
        selected: usize,
        mono: bool,
        cx: &mut Context<Self>,
        on_select: F,
    ) -> impl IntoElement + use<L, F>
    where
        L: IntoIterator<Item = SharedString>,
        F: Fn(&mut Self, usize, &mut Window, &mut Context<Self>) + 'static,
    {
        let on_select = Rc::new(on_select);
        let mono_font = cx.theme().mono_font_family.clone();
        let idle = palette::idle(cx);
        let fg = cx.theme().foreground;
        let active_bg = cx.theme().secondary;
        let mut bar = h_flex()
            .id(id)
            .w_full()
            .h(px(32.))
            .flex_shrink_0()
            .p(px(3.))
            .gap(px(2.))
            .rounded(px(6.))
            .bg(cx.theme().input_background())
            .border_1()
            .border_color(cx.theme().input);
        for (ix, label) in labels.into_iter().enumerate() {
            let on_select = on_select.clone();
            let is_on = ix == selected;
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("{id}-{ix}")))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .overflow_hidden()
                    .text_size(px(11.5))
                    .font_medium()
                    .when(mono, |this| this.font_family(mono_font.clone()))
                    .when(is_on, |this| this.bg(active_bg).text_color(fg).shadow_sm())
                    .when(!is_on, |this| {
                        this.text_color(idle).hover(|hover| hover.text_color(fg))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        on_select(this, ix, window, cx);
                    }))
                    .child(div().min_w_0().truncate().child(label)),
            );
        }
        bar
    }

    /// 分区 1：连接配置（名称 / 协议 / Base URL 与实时路径 / API Key / 条件思考开关 / 网络代理）。
    fn render_connection_section(
        &self,
        provider: &Provider,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (ep_base, ep_suffix) = provider.effective_endpoint();
        let key_empty = provider.api_key.trim().is_empty();
        // 思考开关只在 Chat Completions 下出现；先建好元素，避免在 `.when` 闭包里再借 cx。
        let thinking_switch_seg = self.segmented_control(
            "llm-thinking-switch-seg",
            ThinkingSwitch::ALL.into_iter().map(thinking_switch_label),
            provider.thinking_switch.index(),
            true,
            cx,
            |this, ix, _, cx| this.set_thinking_switch(ThinkingSwitch::from_index(ix), cx),
        );

        v_flex()
            .w_full()
            .gap_3p5()
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(t!("settings.assistant_connection"))),
            )
            .child(
                // 行 1：名称 + 接口协议（3 段式 Segmented Control）
                h_flex()
                    .w_full()
                    .gap_3p5()
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(140.))
                            .gap_1p5()
                            .child(form_label(t!("settings.assistant_name").into(), cx))
                            .child(Input::new(&self.inputs.name).w_full()),
                    )
                    .child(
                        // 协议段比名称段宽（设计稿 0.9fr : 1.45fr），但都随窗口伸缩，
                        // 窄到最小窗宽时三段标签靠 ellipsis 收口，不撑破整行。
                        v_flex()
                            .flex_1()
                            .min_w(px(240.))
                            .flex_grow(1.6)
                            .gap_1p5()
                            .child(form_label(t!("settings.assistant_protocol").into(), cx))
                            .child(self.segmented_control(
                                "llm-protocol-seg",
                                ProviderProtocol::ALL
                                    .into_iter()
                                    .map(|proto| SharedString::from(proto.short_label())),
                                provider.protocol.index(),
                                false,
                                cx,
                                |this, ix, window, cx| {
                                    this.set_protocol(
                                        ProviderProtocol::from_index(ix),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                    ),
            )
            .child(
                // 行 2：Base URL + 实时请求路径预览
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(form_label(t!("settings.assistant_base_url").into(), cx))
                    .child(
                        Input::new(&self.inputs.base_url)
                            .font_family(cx.theme().mono_font_family.clone())
                            .w_full(),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            .items_center()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_1()
                                    .rounded(px(3.))
                                    .bg(palette::sky().opacity(0.14))
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(9.5))
                                    .font_semibold()
                                    .text_color(palette::sky())
                                    .child("POST"),
                            )
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(11.))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_color(palette::idle(cx))
                                            .child(ep_base),
                                    )
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(ep_suffix),
                                    ),
                            ),
                    ),
            )
            .child(
                // 行 3：API Key（通栏密码框 + 显隐切换 + 缺密钥温和提示）
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(form_label(t!("settings.assistant_api_key").into(), cx))
                            .when(key_empty, |this| {
                                this.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(palette::amber())
                                        .child(SharedString::from(t!(
                                            "llm_config.key_required_hint"
                                        ))),
                                )
                            }),
                    )
                    .child(
                        Input::new(&self.inputs.api_key)
                            .font_family(cx.theme().mono_font_family.clone())
                            .content_type(InputContentType::Password)
                            .mask_toggle()
                            .w_full(),
                    ),
            )
            .when(provider.protocol == ProviderProtocol::OpenAi, |this| {
                // 行 4（条件）：Chat Completions 协议下的思考参数开关
                this.child(
                    v_flex()
                        .w_full()
                        .gap_1p5()
                        .child(form_label(
                            t!("settings.assistant_thinking_switch").into(),
                            cx,
                        ))
                        .child(thinking_switch_seg)
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(thinking_switch_hint(provider.thinking_switch)),
                        ),
                )
            })
            .child(self.render_proxy_section(provider, cx))
    }

    /// 供应商维度网络代理配置（4 档分段 + 状态回显或紧凑 2 行自定义表单）。
    fn render_proxy_section(
        &self,
        provider: &Provider,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let proxy_cfg = &provider.proxy;
        let detail: AnyElement = match proxy_cfg.mode {
            ProviderProxyMode::Disabled => render_proxy_status_bar(
                palette::idle(cx),
                false,
                t!("llm_config.proxy_hint_disabled").into(),
                cx,
            )
            .into_any_element(),
            ProviderProxyMode::Global => {
                let global = proxy::global();
                if global.enabled {
                    let addr = global.config.address();
                    render_proxy_status_bar(
                        palette::green(),
                        false,
                        t!("llm_config.proxy_hint_global_on", address => addr).into(),
                        cx,
                    )
                    .into_any_element()
                } else {
                    render_proxy_status_bar(
                        palette::idle(cx),
                        false,
                        t!("llm_config.proxy_hint_global_off").into(),
                        cx,
                    )
                    .into_any_element()
                }
            }
            ProviderProxyMode::Clash => match proxy::clash_proxy() {
                Some(entry) => {
                    let addr = format!("{}:{}", entry.host, entry.port);
                    render_proxy_status_bar(
                        palette::green(),
                        false,
                        t!("llm_config.proxy_hint_clash_on", address => addr).into(),
                        cx,
                    )
                    .into_any_element()
                }
                None => render_proxy_status_bar(
                    palette::amber(),
                    true,
                    t!("llm_config.proxy_hint_clash_off").into(),
                    cx,
                )
                .into_any_element(),
            },
            ProviderProxyMode::Custom => self.render_custom_proxy_panel(provider, cx).into_any_element(),
        };

        v_flex()
            .w_full()
            .gap_1p5()
            .child(form_label(t!("llm_config.proxy_label").into(), cx))
            .child(self.segmented_control(
                "llm-proxy-mode-seg",
                ProviderProxyMode::ALL.into_iter().map(|mode| mode.label()),
                proxy_cfg.mode.index(),
                false,
                cx,
                |this, ix, _, cx| this.set_proxy_mode(ProviderProxyMode::from_index(ix), cx),
            ))
            .child(detail)
    }

    /// 自定义代理展开面板：行 1（协议 + 服务器 + 端口），行 2（用户名 + 密码），底部地址预览。
    fn render_custom_proxy_panel(
        &self,
        provider: &Provider,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let preview = provider.proxy.preview_url();
        let optional = SharedString::from(t!("llm_config.proxy_optional"));

        v_flex()
            .w_full()
            .mt_0p5()
            .p_3()
            .gap_2p5()
            .rounded(px(7.))
            .bg(palette::surface(cx))
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .w_full()
                    .gap_2p5()
                    .items_end()
                    .child(
                        v_flex()
                            .w(px(128.))
                            .flex_shrink_0()
                            .gap_1()
                            .child(sub_field_label(t!("llm_config.proxy_scheme").into(), None, cx))
                            .child(self.segmented_control(
                                "llm-proxy-scheme-seg",
                                ProviderProxyScheme::ALL
                                    .into_iter()
                                    .map(|scheme| SharedString::from(scheme.label())),
                                provider.proxy.scheme.index(),
                                true,
                                cx,
                                |this, ix, window, cx| {
                                    this.set_proxy_scheme(
                                        ProviderProxyScheme::from_index(ix),
                                        window,
                                        cx,
                                    );
                                },
                            )),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(120.))
                            .gap_1()
                            .child(sub_field_label(t!("llm_config.proxy_host").into(), None, cx))
                            .child(
                                Input::new(&self.inputs.proxy_host)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .w_full(),
                            ),
                    )
                    .child(
                        v_flex()
                            .w(px(92.))
                            .flex_shrink_0()
                            .gap_1()
                            .child(sub_field_label(t!("llm_config.proxy_port").into(), None, cx))
                            .child(
                                Input::new(&self.inputs.proxy_port)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .w_full(),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap_2p5()
                    .items_end()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(sub_field_label(
                                t!("llm_config.proxy_username").into(),
                                Some(optional.clone()),
                                cx,
                            ))
                            .child(
                                Input::new(&self.inputs.proxy_username)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .w_full(),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(sub_field_label(
                                t!("llm_config.proxy_password").into(),
                                Some(optional),
                                cx,
                            ))
                            .child(
                                Input::new(&self.inputs.proxy_password)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .content_type(InputContentType::Password)
                                    .mask_toggle()
                                    .w_full(),
                            ),
                    ),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(cx.theme().muted_foreground)
                    .child(SharedString::from(t!(
                        "llm_config.proxy_custom_preview",
                        url => preview
                    ))),
            )
    }

    /// 分区 2：模型列表（表格化单容器 + 星标默认 + 能力微章 + 抽屉编辑）。
    fn render_models_section(
        &self,
        config: &AssistantConfig,
        provider: &Provider,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let provider_id = provider.id.clone();
        let default_id = config
            .resolve_model("")
            .map(|(_, model)| model.id.clone());

        v_flex()
            .w_full()
            .gap_2p5()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(SharedString::from(t!("settings.assistant_models"))),
                            )
                            .child(
                                div()
                                    .px_1p5()
                                    .h(px(18.))
                                    .rounded(px(4.))
                                    .bg(palette::surface(cx))
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .font_family(cx.theme().mono_font_family.clone())
                                    .text_size(px(10.5))
                                    .text_color(palette::idle(cx))
                                    .child(provider.models.len().to_string()),
                            ),
                    )
                    .child({
                        let pid = provider_id.clone();
                        Button::new("llm-model-add")
                            .outline()
                            .small()
                            .icon(IconName::Plus)
                            .label(t!("settings.assistant_add_model"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_model_sheet(pid.clone(), None, window, cx);
                            }))
                    }),
            )
            .child(
                div()
                    .w_full()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_hidden()
                    .child(if provider.models.is_empty() {
                        let pid = provider_id.clone();
                        v_flex()
                            .w_full()
                            .py_6()
                            .px_4()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(SharedString::from(t!("llm_config.models_empty_title"))),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(palette::idle(cx))
                                    .child(SharedString::from(t!("llm_config.models_empty_hint"))),
                            )
                            .child(
                                Button::new("llm-model-add-first")
                                    .outline()
                                    .small()
                                    .mt_1()
                                    .icon(IconName::Plus)
                                    .label(t!("llm_config.add_first_model"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_model_sheet(pid.clone(), None, window, cx);
                                    })),
                            )
                            .into_any_element()
                    } else {
                        let total = provider.models.len();
                        v_flex()
                            .w_full()
                            .children(provider.models.iter().enumerate().map(|(ix, model)| {
                                let is_default = default_id.as_deref() == Some(model.id.as_str());
                                let is_last = ix + 1 == total;
                                self.render_model_row(
                                    provider,
                                    model,
                                    is_default,
                                    is_last,
                                    cx,
                                )
                            }))
                            .into_any_element()
                    }),
            )
    }

    fn render_model_row(
        &self,
        provider: &Provider,
        model: &ModelConfig,
        is_default: bool,
        is_last: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let provider_id = provider.id.clone();
        let model_for_edit = model.clone();
        let model_id_for_default = model.id.clone();
        let model_id_for_delete = model.id.clone();
        let provider_id_for_delete = provider.id.clone();

        let thinking_label = format_efforts_badge(&model.efforts);
        let token_label: Option<(SharedString, bool)> = match model.max_tokens {
            Some(value) => Some((short_tokens(value).into(), false)),
            None if provider.protocol == ProviderProtocol::Anthropic => {
                Some((t!("llm_config.cap_default_8k").into(), true))
            }
            None => None,
        };

        let star_tone = if is_default {
            palette::teal()
        } else {
            palette::idle(cx)
        };
        let star_variant = ButtonCustomVariant::new(cx)
            .color(cx.theme().transparent)
            .foreground(star_tone)
            .hover(palette::surface(cx))
            .active(palette::surface_strong(cx));

        h_flex()
            .id(SharedString::from(format!("llm-model-row-{}", model.id)))
            .w_full()
            .min_h(MODEL_ROW_HEIGHT)
            .px_2p5()
            .py_1p5()
            .gap_2()
            .items_center()
            .when(!is_last, |this| {
                this.border_b_1().border_color(cx.theme().border.opacity(0.65))
            })
            .hover(|this| this.bg(palette::surface(cx)))
            .child(
                Button::new(SharedString::from(format!("llm-model-star-{}", model.id)))
                    .custom(star_variant)
                    .xsmall()
                    .icon(if is_default {
                        IconName::StarFill
                    } else {
                        IconName::Star
                    })
                    .tooltip(if is_default {
                        t!("llm_config.is_default_tooltip")
                    } else {
                        t!("llm_config.set_default_tooltip")
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_default_model(model_id_for_default.clone(), cx);
                    })),
            )
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .truncate()
                            .font_family(cx.theme().mono_font_family.clone())
                            .text_size(px(12.5))
                            .font_medium()
                            .child(SharedString::from(model.name.clone())),
                    )
                    .when(is_default, |this| {
                        let teal = palette::teal();
                        this.child(
                            div()
                                .flex_shrink_0()
                                .px_1p5()
                                .h(px(17.))
                                .rounded(px(4.))
                                .bg(teal.opacity(0.12))
                                .border_1()
                                .border_color(teal.opacity(0.28))
                                .text_size(px(10.))
                                .font_medium()
                                .text_color(teal)
                                .child(SharedString::from(t!("llm_config.default_badge"))),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1p5()
                    .when(model.vision, |this| {
                        this.child(capability_tag(
                            Some(Icon::new(IconName::Eye)),
                            t!("llm_config.cap_vision").into(),
                            palette::teal(),
                            false,
                            cx,
                        ))
                    })
                    .when_some(thinking_label, |this, label| {
                        this.child(capability_tag(
                            Some(Icon::new(AppIcon::Brain)),
                            label,
                            palette::sky(),
                            false,
                            cx,
                        ))
                    })
                    .when_some(token_label, |this, (label, is_fallback)| {
                        let color = if is_fallback {
                            palette::idle(cx)
                        } else {
                            cx.theme().muted_foreground
                        };
                        this.child(capability_tag(None, label, color, true, cx))
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_0p5()
                    .child(
                        Button::new(SharedString::from(format!("llm-model-edit-{}", model.id)))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(AppIcon::Pencil))
                            .tooltip(t!("settings.assistant_edit_model"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_model_sheet(
                                    provider_id.clone(),
                                    Some(model_for_edit.clone()),
                                    window,
                                    cx,
                                );
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "llm-model-delete-{}",
                            model.id
                        )))
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(AppIcon::Trash))
                        .tooltip(t!("settings.assistant_delete_model"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.delete_model(
                                &provider_id_for_delete,
                                &model_id_for_delete,
                                window,
                                cx,
                            );
                        })),
                    ),
            )
    }
}

// ─── 纯展示与校验辅助函数 ─────────────────────────────────────────────────────

fn form_label(label: SharedString, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .font_medium()
        .text_color(cx.theme().foreground)
        .child(label)
}

fn sub_field_label(
    label: SharedString,
    optional: Option<SharedString>,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap_1()
        .child(
            div()
                .text_size(px(11.))
                .font_medium()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .when_some(optional, |this, opt| {
            this.child(
                div()
                    .text_size(px(10.5))
                    .text_color(palette::idle(cx))
                    .child(opt),
            )
        })
}

fn render_proxy_status_bar(
    dot_color: Hsla,
    warn: bool,
    text: SharedString,
    cx: &App,
) -> impl IntoElement {
    let (bg, border, fg) = if warn {
        (
            palette::amber().opacity(0.07),
            palette::amber().opacity(0.32),
            cx.theme().foreground,
        )
    } else {
        (
            palette::surface(cx),
            cx.theme().border.opacity(0.65),
            cx.theme().muted_foreground,
        )
    };
    h_flex()
        .w_full()
        .px_2p5()
        .py_1p5()
        .gap_2()
        .items_center()
        .rounded(px(6.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .child(div().size(px(6.)).flex_shrink_0().rounded_full().bg(dot_color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(11.5))
                .text_color(fg)
                .child(text),
        )
}

fn capability_tag(
    icon: Option<Icon>,
    label: SharedString,
    tone: Hsla,
    mono: bool,
    cx: &App,
) -> impl IntoElement {
    let (bg, border) = if mono {
        (palette::surface(cx), cx.theme().border)
    } else {
        (tone.opacity(0.10), tone.opacity(0.25))
    };
    h_flex()
        .h(px(20.))
        .px_1p5()
        .gap_1()
        .items_center()
        .rounded(px(4.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .when_some(icon, |this, icon| {
            this.child(icon.with_size(px(11.)).flex_shrink_0().text_color(tone))
        })
        .child(
            div()
                .text_size(px(10.5))
                .text_color(tone)
                .when(mono, |this| {
                    this.font_family(cx.theme().mono_font_family.clone())
                })
                .child(label),
        )
}

fn thinking_switch_label(switch: ThinkingSwitch) -> SharedString {
    match switch {
        ThinkingSwitch::ThinkingType => "thinking.type".into(),
        ThinkingSwitch::EnableThinking => "enable_thinking".into(),
        ThinkingSwitch::Off => t!("settings.assistant_thinking_switch_off").into(),
    }
}

fn thinking_switch_hint(switch: ThinkingSwitch) -> SharedString {
    match switch {
        ThinkingSwitch::ThinkingType => t!("llm_config.thinking_hint_thinking_type").into(),
        ThinkingSwitch::EnableThinking => t!("llm_config.thinking_hint_enable_thinking").into(),
        ThinkingSwitch::Off => t!("llm_config.thinking_hint_off").into(),
    }
}

/// 评估一家服务商的就绪状态（密钥、代理、模型）。
fn provider_health(provider: &Provider) -> ProviderHealth {
    let proxy_warn = match provider.proxy.mode {
        ProviderProxyMode::Custom => provider.proxy.check_custom().is_err(),
        ProviderProxyMode::Clash => proxy::clash_proxy().is_none(),
        ProviderProxyMode::Disabled | ProviderProxyMode::Global => false,
    };

    if provider.api_key.trim().is_empty() {
        return ProviderHealth {
            ready: false,
            label: t!("llm_config.status_no_key").into(),
            proxy_warn,
        };
    }
    if provider.proxy.mode == ProviderProxyMode::Custom && proxy_warn {
        return ProviderHealth {
            ready: false,
            label: t!("llm_config.status_proxy_invalid").into(),
            proxy_warn: true,
        };
    }
    if provider.proxy.mode == ProviderProxyMode::Clash && proxy_warn {
        return ProviderHealth {
            ready: false,
            label: t!("llm_config.status_clash_off").into(),
            proxy_warn: true,
        };
    }
    if provider.models.is_empty() {
        return ProviderHealth {
            ready: false,
            label: t!("llm_config.status_no_models").into(),
            proxy_warn,
        };
    }
    ProviderHealth {
        ready: true,
        label: t!("llm_config.status_ready").into(),
        proxy_warn: false,
    }
}

fn proxy_rail_tag(mode: ProviderProxyMode) -> Option<SharedString> {
    match mode {
        ProviderProxyMode::Disabled => None,
        ProviderProxyMode::Global => Some(t!("llm_config.proxy_rail_global").into()),
        ProviderProxyMode::Clash => Some(t!("llm_config.proxy_rail_clash").into()),
        ProviderProxyMode::Custom => Some(t!("llm_config.proxy_rail_custom").into()),
    }
}

fn proxy_subtitle(cfg: &crate::assistant::ProviderProxy) -> SharedString {
    match cfg.mode {
        ProviderProxyMode::Disabled => t!("llm_config.proxy_sub_disabled").into(),
        ProviderProxyMode::Global => {
            if proxy::global().enabled {
                t!("llm_config.proxy_sub_global_on").into()
            } else {
                t!("llm_config.proxy_sub_global_off").into()
            }
        }
        ProviderProxyMode::Clash => {
            if proxy::clash_proxy().is_some() {
                t!("llm_config.proxy_sub_clash_on").into()
            } else {
                t!("llm_config.proxy_sub_clash_off").into()
            }
        }
        ProviderProxyMode::Custom => t!(
            "llm_config.proxy_sub_custom",
            scheme => cfg.scheme.label()
        )
        .into(),
    }
}

/// 服务商头像里的极简一到两字缩写。
fn provider_monogram(name: &str) -> SharedString {
    let trimmed = name.trim();
    let Some(first) = trimmed.chars().next() else {
        return "AI".into();
    };
    if !first.is_ascii() {
        return first.to_string().into();
    }
    let words: Vec<&str> = trimmed
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect();
    if words.len() >= 2 {
        let a = words[0].chars().next().unwrap_or('A').to_ascii_uppercase();
        let b = words[1].chars().next().unwrap_or('I').to_ascii_uppercase();
        return format!("{a}{b}").into();
    }
    let mono: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(2)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if mono.is_empty() {
        "AI".into()
    } else {
        mono.into()
    }
}

/// 思考强度在模型行上的紧凑文案；空列表返回 `None`（不画微章）。
fn format_efforts_badge(efforts: &[ThinkingEffort]) -> Option<SharedString> {
    if efforts.is_empty() {
        return None;
    }
    if efforts.len() == 2
        && efforts.contains(&ThinkingEffort::None)
        && efforts.contains(&ThinkingEffort::High)
    {
        return Some(t!("llm_config.cap_thinking_on_off").into());
    }
    if efforts.len() <= 2 {
        let joined = efforts
            .iter()
            .map(ThinkingEffort::as_str)
            .collect::<Vec<_>>()
            .join(" / ");
        return Some(joined.into());
    }
    let first = efforts.first()?.as_str();
    let last = efforts.last()?.as_str();
    Some(
        t!(
            "llm_config.cap_thinking_levels",
            count => efforts.len(),
            first => first,
            last => last
        )
        .into(),
    )
}

/// 最大输出在模型列表里的简写：整千与默认 8192 写成 `8k` / `64k` / `128k`。
fn short_tokens(value: u64) -> String {
    if value == DEFAULT_MAX_TOKENS {
        "8k".into()
    } else if value % 1_000 == 0 {
        format!("{}k", value / 1_000)
    } else {
        value.to_string()
    }
}

/// 测试按钮上展示的短错误文本（完整报错放在 tooltip 里）。
fn clip_error_label(reason: &str) -> SharedString {
    let first_line = reason.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        return t!("llm_config.test_failed_short").into();
    }
    if first_line.chars().count() <= 18 {
        return first_line.to_owned().into();
    }
    let mut clipped: String = first_line.chars().take(17).collect();
    clipped.push('…');
    clipped.into()
}

#[cfg(test)]
#[path = "../../tests/ui/windows/llm_config.rs"]
mod tests;
