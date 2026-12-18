//! 智能助手的模型配置。
//!
//! 一份配置是一串**服务商**（[`Provider`]），每家下面挂几个**模型**（[`ModelConfig`]）。
//! 服务商管"怎么连"：协议（openai / responses / anthropic）、Base URL、API Key，
//! 以及 Completions 协议下思考开关的写法（[`ThinkingSwitch`]）；模型管"它能干
//! 什么"：看不看得了图（[`ModelConfig::vision`]，开着时输入行才收剪贴板里的图）、
//! 认哪几档思考强度（[`ModelConfig::efforts`]）。同一家中转站下的 A、B、C 三个
//! 模型共用一份地址与密钥，各记各的能力 —— 看图与思考说的都是**这个模型**，
//! 同一个 Base URL 下换个模型名答案就反过来，从地址上猜不出来。
//!
//! 对话用哪个模型、哪一档思考强度是**按对话记的**（[`Conversation::model_id`]）。
//! 这里的 [`AssistantConfig::default_model`] / [`AssistantConfig::default_effort`]
//! 只是新对话的起点：输入框里最近一次挑的那个。外加一位全局开关：命令执行
//! 模式 —— "自动执行"时助手在服务器上执行命令不再逐条送审（见 [`crate::agent`]
//! 的审核门）。
//!
//! 库是正本（`settings` 表的 `assistant.config` 一行，JSON 编码），进程里
//! 留一份缓存：设置窗口在 gpui 线程上读写，助手面板按下"发送"那一刻也要
//! 同步拿到 —— 两处都等不起一次查库。启动时 [`crate::service::SettingService::prime`]
//! 灌一次，之后每次保存两边一起写，模式同全局代理（[`crate::proxy`]）。
//!
//! 只有一个模型的老配置（协议、地址、密钥、模型名平铺在顶层）读回来时就地
//! 迁成一家服务商加一个模型（[`decode`]），id 是定死的 —— 迁移在每次启动时
//! 都会再做一遍（直到用户在设置里改动一次、按新格式存回去），id 要是每次都
//! 现生成，这期间新建的对话记下的模型 id 下次启动就找不到了。
//!
//! 内置的供应商预填（[`PRESETS`]）只是"添加服务商"时的一键填表：选中一家就把
//! 名称、协议、Base URL、开关写法与几个常用模型填好，API Key 永远要用户自己给。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, RwLock};

use gpui_kit::SharedString;
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use crate::thinking::{self, ThinkingEffort, ThinkingSwitch};
use crate::{ChatImage, TransferCard};

/// 模型供应商说话用的协议。国内外主流厂商基本都兼容这几种之一。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderProtocol {
    /// OpenAI Chat Completions 协议（`/chat/completions`）。
    /// DeepSeek、Zhipu、千问的兼容端点都讲这一种。
    #[default]
    OpenAi,
    /// OpenAI Responses 协议（`/responses`）。OpenAI 自家主推的新接口，
    /// 兼容端点里讲它的还是少数，所以不是缺省档。
    #[serde(rename = "responses")]
    OpenAiResponses,
    /// Anthropic Messages 协议（`/v1/messages`）。
    Anthropic,
}

impl ProviderProtocol {
    pub const ALL: [Self; 3] = [Self::OpenAi, Self::OpenAiResponses, Self::Anthropic];

    /// 落库与下拉用的 ascii 词。和 serde 的那个词保持一致。
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::OpenAiResponses => "responses",
            Self::Anthropic => "anthropic",
        }
    }

    /// 认不出的按缺省档（openai）读回：兼容端点里它是多数派。
    pub fn from_str_or_default(value: &str) -> Self {
        match value {
            "responses" => Self::OpenAiResponses,
            "anthropic" => Self::Anthropic,
            _ => Self::OpenAi,
        }
    }

    /// 界面上的展示名。协议名是专有名词，不进 i18n。两档 OpenAI 按接口名
    /// 区分 —— 同一个 Base URL 下两种都可能讲，光写"OpenAI"分不出来。
    pub fn label(&self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI Chat Completions",
            Self::OpenAiResponses => "OpenAI Responses",
            Self::Anthropic => "Anthropic",
        }
    }

    /// 紧凑分段切换与列表副标题用的短名。
    pub fn short_label(&self) -> &'static str {
        match self {
            Self::OpenAi => "Chat Completions",
            Self::OpenAiResponses => "Responses",
            Self::Anthropic => "Anthropic",
        }
    }

    /// 左栏列表里更紧凑的一词短标。
    pub fn rail_label(&self) -> &'static str {
        match self {
            Self::OpenAi => "Completions",
            Self::OpenAiResponses => "Responses",
            Self::Anthropic => "Anthropic",
        }
    }

    /// Base URL 留空时该协议实际请求的官方根地址。
    pub fn default_base_url(&self) -> &'static str {
        match self {
            Self::OpenAi | Self::OpenAiResponses => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com",
        }
    }

    /// 这一协议对应的推理路径后缀，供界面实时预览最终请求路径。
    pub fn endpoint_suffix(&self) -> &'static str {
        match self {
            Self::OpenAi => "/chat/completions",
            Self::OpenAiResponses => "/responses",
            Self::Anthropic => "/v1/messages",
        }
    }

    pub fn index(&self) -> usize {
        Self::ALL
            .iter()
            .position(|candidate| candidate == self)
            .unwrap_or_default()
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL.get(index).copied().unwrap_or_default()
    }
}

/// 供应商维度的代理选择：这一家服务商的所有请求（对话、生成标题、测试连接）经过谁。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderProxyMode {
    /// 不使用代理：直连，忽略全局代理与系统环境变量。老配置默认直连，避免升级后意外断连。
    #[default]
    Disabled,
    /// 跟随全局：复用设置里的 [`winssh_proxy::GlobalProxy`]，它没开就是直连。
    Global,
    /// 经 Clash 代理：走本应用内置 mihomo 混合入口（未运行则报错）。
    Clash,
    /// 自定义代理：走这一家服务商自己的代理配置（SOCKS5 或 HTTP）。
    Custom,
}

impl ProviderProxyMode {
    pub const ALL: [Self; 4] = [Self::Disabled, Self::Global, Self::Clash, Self::Custom];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Global => "global",
            Self::Clash => "clash",
            Self::Custom => "custom",
        }
    }

    pub fn from_str_or_default(value: &str) -> Self {
        match value {
            "global" => Self::Global,
            "clash" => Self::Clash,
            "custom" => Self::Custom,
            _ => Self::Disabled,
        }
    }

    pub fn index(&self) -> usize {
        Self::ALL
            .iter()
            .position(|candidate| candidate == self)
            .unwrap_or_default()
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL.get(index).copied().unwrap_or_default()
    }

    pub fn label(&self) -> SharedString {
        match self {
            Self::Disabled => t!("llm_config.proxy_mode_disabled"),
            Self::Global => t!("llm_config.proxy_mode_global"),
            Self::Clash => t!("llm_config.proxy_mode_clash"),
            Self::Custom => t!("llm_config.proxy_mode_custom"),
        }
        .into()
    }
}

/// 自定义代理协议。大模型接口走 HTTP/HTTPS，同时支持 SOCKS5 与 HTTP 代理。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderProxyScheme {
    /// SOCKS5 代理（连接时按 `socks5h://` 由代理端解析域名，防止目标域名本地解析失败）。
    #[default]
    Socks5,
    /// HTTP 代理（`http://`，用于常见本地代理工具与企业内网 HTTP 网关）。
    Http,
}

impl ProviderProxyScheme {
    pub const ALL: [Self; 2] = [Self::Socks5, Self::Http];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Socks5 => "socks5",
            Self::Http => "http",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Socks5 => "SOCKS5",
            Self::Http => "HTTP",
        }
    }

    /// 喂给 `reqwest::Proxy` 的协议前缀。SOCKS5 一律用 `socks5h` 做远端 DNS 解析。
    pub fn url_scheme(&self) -> &'static str {
        match self {
            Self::Socks5 => "socks5h",
            Self::Http => "http",
        }
    }

    pub fn default_port(&self) -> u16 {
        match self {
            Self::Socks5 => winssh_proxy::DEFAULT_PORT,
            Self::Http => 7890,
        }
    }

    pub fn index(&self) -> usize {
        Self::ALL
            .iter()
            .position(|candidate| candidate == self)
            .unwrap_or_default()
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL.get(index).copied().unwrap_or_default()
    }
}

/// 一家服务商的网络代理配置。
///
/// 切换档位不清空自定义字段：从「自定义」切到「直连」再切回，已填的地址、端口、
/// 账号密码仍在，同主机代理 [`winssh_proxy::HostProxy`]。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderProxy {
    pub mode: ProviderProxyMode,
    pub scheme: ProviderProxyScheme,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
}

impl ProviderProxy {
    /// 自定义档是否填全：地址非空、端口非 0。
    pub fn check_custom(&self) -> Result<(), SharedString> {
        if self.host.trim().is_empty() {
            return Err(t!("proxy.check_host").into());
        }
        if self.port == 0 {
            return Err(t!("proxy.check_port").into());
        }
        Ok(())
    }

    /// 喂给 `reqwest::Proxy::all` 的无凭证地址；账号密码另走 `basic_auth`，
    /// 避免密码里含 `@` / `:` / `#` 时拼坏 URL。
    pub fn request_url(&self) -> String {
        let host = self.host.trim();
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        format!("{}://{}:{}", self.scheme.url_scheme(), host, self.port)
    }

    /// 界面上展示的脱敏代理预览地址（隐藏密码，空项用默认值占位）。
    pub fn preview_url(&self) -> String {
        let host = match self.host.trim() {
            "" => "127.0.0.1",
            value => value,
        };
        let port = match self.port {
            0 => self.scheme.default_port(),
            value => value,
        };
        let auth = match self.username.trim() {
            "" => String::new(),
            user => format!("{user}:***@"),
        };
        format!("{}://{auth}{host}:{port}", self.scheme.url_scheme())
    }
}

/// 一家服务商：怎么连，以及它下面挂着的那几个模型。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Provider {
    /// 稳定的标识，配置页按它认"选中的是哪一家"。
    #[serde(default)]
    pub id: String,
    /// 展示名，用户自己起。空着时界面上写 Base URL。
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub protocol: ProviderProtocol,
    /// 供应商的 API 根地址，例如 `https://api.openai.com/v1`。空着走各协议的
    /// 默认地址。
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    /// Completions 协议下思考开关怎么写（见 [`crate::thinking`]）。别的协议不看它。
    #[serde(default)]
    pub thinking_switch: ThinkingSwitch,
    /// 这一家服务商使用的网络代理（直连 / 跟随全局 / 经 Clash / 自定义）。
    #[serde(default)]
    pub proxy: ProviderProxy,
    /// 这一家下面的模型，顺序就是输入框模型菜单里的顺序。
    #[serde(default)]
    pub models: Vec<ModelConfig>,
}

impl Provider {
    /// 界面上叫它什么：名字，没起名就是 Base URL，再没有就是"自定义"。
    pub fn display_name(&self) -> SharedString {
        if !self.name.trim().is_empty() {
            return self.name.trim().to_owned().into();
        }
        if !self.base_url.trim().is_empty() {
            return self.base_url.trim().to_owned().into();
        }
        t!("settings.assistant_custom").into()
    }

    /// 实际请求的 `(根地址, 路径后缀)`。与 `rig` 保持一致：Anthropic 会剥掉末尾
    /// 多粘的 `/v1/messages` 或 `/v1`，避免界面预览出 `/v1/v1/messages`。
    pub fn effective_endpoint(&self) -> (String, &'static str) {
        let mut base = match self.base_url.trim() {
            "" => self.protocol.default_base_url(),
            value => value,
        }
        .trim_end_matches('/')
        .to_owned();
        if self.protocol == ProviderProtocol::Anthropic {
            let lower = base.to_ascii_lowercase();
            if lower.ends_with("/v1/messages") {
                base.truncate(base.len() - "/v1/messages".len());
            } else if lower.ends_with("/v1") {
                base.truncate(base.len() - "/v1".len());
            }
        }
        (base, self.protocol.endpoint_suffix())
    }

    /// 左栏副行展示的主机名（去掉 scheme 与路径），解析不出时原样回退。
    pub fn display_host(&self) -> String {
        let raw = match self.base_url.trim() {
            "" => self.protocol.default_base_url(),
            value => value,
        };
        let without_scheme = raw.split_once("://").map(|(_, rest)| rest).unwrap_or(raw);
        let host = without_scheme
            .split('/')
            .next()
            .unwrap_or(without_scheme)
            .trim();
        if host.is_empty() {
            raw.to_owned()
        } else {
            host.to_owned()
        }
    }
}

/// 服务商下面的一个模型。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelConfig {
    /// 稳定的标识，对话按它记"用的是哪个模型"（[`Conversation::model_id`]）。
    /// 改模型名不换 id，所以改完名的模型，记着它的对话照样认得。
    #[serde(default)]
    pub id: String,
    /// 发给服务商的模型名，例如 `gpt-4o` / `claude-sonnet-4-5`。
    #[serde(default)]
    pub name: String,
    /// 模型能不能看图。开着时输入框才收贴进来的图（Ctrl+V），图随提问一起
    /// 发过去（见 [`crate::image`]）。
    ///
    /// 出厂档关着，而且得用户自己说：兼容端点里不认图片的是多数（DeepSeek、
    /// GLM-4.5、qwen-plus 都是纯文本模型），发过去就是一条 400。
    #[serde(default)]
    pub vision: bool,
    /// 这个模型认哪几档思考强度，按 [`ThinkingEffort::ALL`] 的顺序。空的就是
    /// 不发思考参数，输入框上也不摆强度键。
    #[serde(default)]
    pub efforts: Vec<ThinkingEffort>,
    /// 一次回复最多输出多少 token（请求里的 `max_tokens`）。`None` 是没填：
    /// Anthropic 协议按 [`DEFAULT_MAX_TOKENS`] 发（它的接口必填这一项），别的
    /// 协议不发、用服务商自己的默认。
    #[serde(default)]
    pub max_tokens: Option<u64>,
}

/// Anthropic 协议下模型没填"最大输出 tokens"时用的数。
///
/// Messages 接口的 `max_tokens` 是必填的，rig 只认得 Claude 4 系列几个名字前缀
/// 的上限，别的名字一律不填，请求在发出去之前就报 "max_tokens must be set for
/// Anthropic"（线上踩过：中转站改过名的 Claude、走兼容端点的 GLM / Kimi）。
/// 8192 是这类模型里最常见的输出上限的下沿（Claude 3.5、deepseek-chat 都是它）：
/// 填大了，上限小的模型直接 400；填小了只是特别长的回复被截断 —— 要更长的
/// 在模型表单里一键改成 64k / 128k。
pub const DEFAULT_MAX_TOKENS: u64 = 8_192;

impl ModelConfig {
    /// 想要 `wanted` 时这个模型实际用哪一档，规则见 [`thinking::fallback`]。
    pub fn effort(&self, wanted: Option<ThinkingEffort>) -> Option<ThinkingEffort> {
        thinking::fallback(&self.efforts, wanted)
    }
}

/// 智能助手的一整份配置。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AssistantConfig {
    #[serde(default)]
    pub providers: Vec<Provider>,
    /// 新对话起步用哪个模型（[`ModelConfig::id`]）：输入框里最近一次挑的那个。
    /// 空着或者那个模型已经删了，就用排在最前面的那个。
    #[serde(default)]
    pub default_model: String,
    /// 新对话起步用哪一档思考强度，同上。
    #[serde(default)]
    pub default_effort: Option<ThinkingEffort>,
    /// 命令执行模式：开着是"自动执行"，在服务器上执行命令不再触发人工审核；
    /// 关着是"手动确认"。出厂档关着 —— 每一条命令都要先经用户批准。
    ///
    /// 两处能拨它：设置页的开关，和助手输入行左下角那颗模式键。审核门每一条
    /// 命令都现读缓存里这一位，所以跑到一半拨过去也当场生效。
    #[serde(default)]
    pub auto_execute: bool,
}

impl AssistantConfig {
    /// 按 id 找一个模型，连同它所属的那一家。
    pub fn find_model(&self, id: &str) -> Option<(&Provider, &ModelConfig)> {
        self.models().find(|(_, model)| model.id == id)
    }

    /// 全部模型，按服务商、再按服务商内的先后。
    pub fn models(&self) -> impl Iterator<Item = (&Provider, &ModelConfig)> {
        self.providers
            .iter()
            .flat_map(|provider| provider.models.iter().map(move |model| (provider, model)))
    }

    /// 对话记着 `id` 时实际用哪个模型：找得到就是它；找不到（空着、或者那个
    /// 模型删了）退到新对话的起点 [`Self::default_model`]，再退到排在最前面的
    /// 那个。一个模型都没配就是 `None`。
    pub fn resolve_model(&self, id: &str) -> Option<(&Provider, &ModelConfig)> {
        self.find_model(id)
            .or_else(|| self.find_model(&self.default_model))
            .or_else(|| self.models().next())
    }

    /// 一场运行要用的那个模型，连同实际生效的思考强度。
    pub fn target(&self, model_id: &str, effort: Option<ThinkingEffort>) -> Option<ModelTarget> {
        let (provider, model) = self.resolve_model(model_id)?;
        Some(ModelTarget {
            protocol: provider.protocol,
            base_url: provider.base_url.clone(),
            api_key: provider.api_key.clone(),
            thinking_switch: provider.thinking_switch,
            proxy: provider.proxy.clone(),
            model: model.name.clone(),
            vision: model.vision,
            effort: model.effort(effort),
            max_tokens: model.max_tokens,
        })
    }

    /// 自动生成对话标题用的模型目标：复用当前模型，但把思考强度压到该模型认的
    /// 最低档（支持 `none` 就关掉，避免十几个字的标题白烧思考 token）。
    pub fn title_target(&self, model_id: &str) -> Option<ModelTarget> {
        let (provider, model) = self.resolve_model(model_id)?;
        Some(ModelTarget {
            protocol: provider.protocol,
            base_url: provider.base_url.clone(),
            api_key: provider.api_key.clone(),
            thinking_switch: provider.thinking_switch,
            proxy: provider.proxy.clone(),
            model: model.name.clone(),
            vision: false,
            effort: model.efforts.iter().copied().min(),
            max_tokens: model.max_tokens,
        })
    }
}

/// 一场运行实际要连的那个模型：所属服务商的连接信息，加上模型本身与这一场
/// 的思考强度。运行侧只认它，不再回头读配置。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelTarget {
    pub protocol: ProviderProtocol,
    pub base_url: String,
    pub api_key: String,
    pub thinking_switch: ThinkingSwitch,
    /// 这一家服务商的网络代理设置。
    pub proxy: ProviderProxy,
    /// 发给服务商的模型名。
    pub model: String,
    pub vision: bool,
    /// 已经按模型认的档位退过的那一档；`None` 是不发思考参数。
    pub effort: Option<ThinkingEffort>,
    /// 模型表单里填的最大输出 tokens，没填是 `None`（见 [`Self::max_tokens`]）。
    pub max_tokens: Option<u64>,
}

impl ModelTarget {
    /// 请求里实际带的 `max_tokens`：填了就是它；没填时 Anthropic 协议用
    /// [`DEFAULT_MAX_TOKENS`]（它的接口必填），别的协议不带。
    pub fn request_max_tokens(&self) -> Option<u64> {
        self.max_tokens.or(match self.protocol {
            ProviderProtocol::Anthropic => Some(DEFAULT_MAX_TOKENS),
            ProviderProtocol::OpenAi | ProviderProtocol::OpenAiResponses => None,
        })
    }

    /// 缺了哪一样就没法发起对话。Base URL 空着可以（各协议有各自的默认地址），
    /// API Key 与模型名没有默认可言。
    pub fn ready(&self) -> bool {
        !self.api_key.trim().is_empty() && !self.model.trim().is_empty()
    }
}

/// 生成一个新的服务商/模型 id：前缀 + 纳秒时间戳 + 进程内计数。计数是给同一
/// 纳秒里连生几个的（一键填表一次加好几个模型）。
pub fn new_id(prefix: &str) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!(
        "{prefix}-{nanos:x}-{}",
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// 预填里的一个模型。
pub struct PresetModel {
    pub name: &'static str,
    pub vision: bool,
    pub efforts: &'static [ThinkingEffort],
    pub max_tokens: Option<u64>,
}

/// "添加服务商"一键填表用的一家供应商。
pub struct ProviderPreset {
    /// 菜单里认它的那个词，稳定不随语言变。
    pub id: &'static str,
    /// 展示名。厂商名是专有名词，不进 i18n。
    pub name: &'static str,
    pub protocol: ProviderProtocol,
    pub base_url: &'static str,
    pub thinking_switch: ThinkingSwitch,
    /// 预填时的建议代理档位：海外官方默认「跟随全局」（未开全局时仍直连），国内默认「不使用代理」。
    pub default_proxy: ProviderProxyMode,
    /// 这家的几个常用模型，填进去当起点，用户可以改。
    pub models: &'static [PresetModel],
}

impl ProviderPreset {
    /// 照这一家填一份服务商，id 现生成。API Key 空着。
    pub fn provider(&self) -> Provider {
        Provider {
            id: new_id("provider"),
            name: self.name.to_owned(),
            protocol: self.protocol,
            base_url: self.base_url.to_owned(),
            api_key: String::new(),
            thinking_switch: self.thinking_switch,
            proxy: ProviderProxy {
                mode: self.default_proxy,
                ..Default::default()
            },
            models: self
                .models
                .iter()
                .map(|model| ModelConfig {
                    id: new_id("model"),
                    name: model.name.to_owned(),
                    vision: model.vision,
                    efforts: model.efforts.to_vec(),
                    max_tokens: model.max_tokens,
                })
                .collect(),
        }
    }
}

/// 只认开/关两档的混合思考模型：`none` 关，`high` 开。
const ON_OFF: &[ThinkingEffort] = &[ThinkingEffort::None, ThinkingEffort::High];

/// 内置的主流厂商预填。顺序就是"添加服务商"菜单里的顺序。
///
/// OpenAI 官方不认 `thinking` / `enable_thinking` 两个字段，开关那一格是"不发"；
/// 千问是 `enable_thinking`；别的国内厂商是 `thinking.type`。
pub const PRESETS: [ProviderPreset; 5] = [
    ProviderPreset {
        id: "openai",
        name: "OpenAI",
        protocol: ProviderProtocol::OpenAi,
        base_url: "https://api.openai.com/v1",
        thinking_switch: ThinkingSwitch::Off,
        default_proxy: ProviderProxyMode::Global,
        models: &[PresetModel {
            name: "gpt-4o",
            vision: true,
            efforts: &[],
            max_tokens: None,
        }],
    },
    ProviderPreset {
        id: "anthropic",
        name: "Anthropic",
        protocol: ProviderProtocol::Anthropic,
        base_url: "https://api.anthropic.com",
        thinking_switch: ThinkingSwitch::ThinkingType,
        default_proxy: ProviderProxyMode::Global,
        models: &[PresetModel {
            name: "claude-sonnet-4-5",
            vision: true,
            efforts: &[],
            // Claude Sonnet 4.5 的输出上限；不填的话按 8k 发，长回复会被截断。
            max_tokens: Some(64_000),
        }],
    },
    // DeepSeek 靠换模型名切思考：`deepseek-reasoner` 是思考版。
    ProviderPreset {
        id: "deepseek",
        name: "DeepSeek",
        protocol: ProviderProtocol::OpenAi,
        base_url: "https://api.deepseek.com/v1",
        thinking_switch: ThinkingSwitch::ThinkingType,
        default_proxy: ProviderProxyMode::Disabled,
        models: &[
            PresetModel {
                name: "deepseek-chat",
                vision: false,
                efforts: &[],
                max_tokens: None,
            },
            PresetModel {
                name: "deepseek-reasoner",
                vision: false,
                efforts: &[],
                max_tokens: None,
            },
        ],
    },
    // 下面两家的招牌模型是纯文本的；看图要换成同家的视觉模型
    // （`glm-4.5v`、`qwen-vl-plus`），再在设置里把"支持图片"打开。
    ProviderPreset {
        id: "zhipu",
        name: "Zhipu",
        protocol: ProviderProtocol::OpenAi,
        base_url: "https://open.bigmodel.cn/api/paas/v4",
        thinking_switch: ThinkingSwitch::ThinkingType,
        default_proxy: ProviderProxyMode::Disabled,
        models: &[PresetModel {
            name: "glm-4.5",
            vision: false,
            efforts: ON_OFF,
            max_tokens: None,
        }],
    },
    ProviderPreset {
        id: "qwen",
        name: "千问",
        protocol: ProviderProtocol::OpenAi,
        base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        thinking_switch: ThinkingSwitch::EnableThinking,
        default_proxy: ProviderProxyMode::Disabled,
        models: &[PresetModel {
            name: "qwen-plus",
            vision: false,
            efforts: ON_OFF,
            max_tokens: None,
        }],
    },
];

/// 按 id 找一家预填。
pub fn preset(id: &str) -> Option<&'static ProviderPreset> {
    PRESETS.iter().find(|preset| preset.id == id)
}

/// 一组连接信息长得最像哪一家：协议与 Base URL 都对得上才算。
pub fn matching_preset(
    protocol: ProviderProtocol,
    base_url: &str,
) -> Option<&'static ProviderPreset> {
    PRESETS
        .iter()
        .find(|preset| preset.protocol == protocol && preset.base_url == base_url)
}

/// 配置编码成落库的那一串 JSON。
pub fn encode(config: &AssistantConfig) -> String {
    serde_json::to_string(config).unwrap_or_default()
}

/// 只有一个模型那一版的配置：连接信息与模型名平铺在顶层。
#[derive(Default, Deserialize)]
struct LegacyConfig {
    #[serde(default)]
    protocol: ProviderProtocol,
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    vision: bool,
}

/// 老配置迁过来的那一家与那个模型的 id。定死的理由见模块文档。
pub const LEGACY_PROVIDER_ID: &str = "provider-legacy";
pub const LEGACY_MODEL_ID: &str = "model-legacy";

/// 从库里那一串读回配置。空串或坏 JSON 都是出厂档 —— 库坏了不该让助手
/// 面板打不开，用户在设置里重新配一次就修好了。
///
/// 只有一个模型的老配置就地迁成一家服务商加一个模型，名字与开关写法照着
/// 对得上的那一家预填来。
pub fn decode(raw: &str) -> AssistantConfig {
    if raw.trim().is_empty() {
        return AssistantConfig::default();
    }
    let mut config: AssistantConfig = serde_json::from_str(raw).unwrap_or_default();
    if config.providers.is_empty()
        && let Ok(legacy) = serde_json::from_str::<LegacyConfig>(raw)
        && !(legacy.base_url.trim().is_empty()
            && legacy.api_key.trim().is_empty()
            && legacy.model.trim().is_empty())
    {
        let preset = matching_preset(legacy.protocol, &legacy.base_url);
        config.providers.push(Provider {
            id: LEGACY_PROVIDER_ID.to_owned(),
            name: preset
                .map(|preset| preset.name.to_owned())
                .unwrap_or_default(),
            protocol: legacy.protocol,
            base_url: legacy.base_url,
            api_key: legacy.api_key,
            thinking_switch: preset
                .map(|preset| preset.thinking_switch)
                .unwrap_or_default(),
            proxy: ProviderProxy::default(),
            models: match legacy.model.trim().is_empty() {
                true => Vec::new(),
                false => vec![ModelConfig {
                    id: LEGACY_MODEL_ID.to_owned(),
                    name: legacy.model,
                    vision: legacy.vision,
                    efforts: Vec::new(),
                    max_tokens: None,
                }],
            },
        });
        config.default_model = LEGACY_MODEL_ID.to_owned();
    }
    config
}

static GLOBAL: LazyLock<RwLock<AssistantConfig>> =
    LazyLock::new(|| RwLock::new(AssistantConfig::default()));

/// 进程里那份缓存。
pub fn global() -> AssistantConfig {
    GLOBAL
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 换掉进程里那份缓存。落库归 [`crate::service::SettingService`]。
pub fn set_global(value: AssistantConfig) {
    *GLOBAL
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = value;
}

/// 动全局缓存的测试串行跑，退出时恢复出厂档。模式同 `winssh-proxy`。
///
/// 不用 `#[cfg(test)]` 门：上层 crate（根包的助手面板测试）也要用它，而
/// `#[cfg(test)]` 的东西链进下游就没了。改成始终编进来、`#[doc(hidden)]` 不进文档。
#[doc(hidden)]
pub fn exclusive_for_test() -> impl Drop {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct Restore(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_global(AssistantConfig::default());
        }
    }
    Restore(
        SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}

/// 测试用的一份配置：一家服务商、一个模型，密钥模型名都填好。
#[doc(hidden)]
pub fn single_model_for_test(model: &str, vision: bool) -> AssistantConfig {
    AssistantConfig {
        providers: vec![Provider {
            id: "provider-test".into(),
            name: "Test".into(),
            api_key: "sk-test".into(),
            models: vec![ModelConfig {
                id: "model-test".into(),
                name: model.into(),
                vision,
                efforts: Vec::new(),
                max_tokens: None,
            }],
            ..Default::default()
        }],
        default_model: "model-test".into(),
        ..Default::default()
    }
}

/// 助手对话在界面上的一行。数据库是正本（`ai_messages` 表），界面持有快照。
#[derive(Clone, Debug, PartialEq)]
pub struct ChatMessage {
    pub id: SharedString,
    pub role: ChatRole,
    pub body: MessageBody,
}

/// 谁说的。工具执行卡片归助手 —— 命令是它要跑的。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatRole {
    User,
    Assistant,
}

impl ChatRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }

    pub fn from_str_or_default(value: &str) -> Self {
        match value {
            "user" => Self::User,
            _ => Self::Assistant,
        }
    }
}

/// 一行消息的内容：一段话（可能带着几张图）、模型开口之前的一段思考、
/// 一次服务器命令的执行卡片，或者一次文件传输的卡片。
#[derive(Clone, Debug, PartialEq)]
pub enum MessageBody {
    Text {
        /// 可以是空串：只发了图、一个字没写也是一次提问。
        text: SharedString,
        /// 随这段话一起发的图（用户贴的截图），按贴进来的先后。助手的话
        /// 现在总是空的。
        images: Vec<ChatImage>,
        /// 模型说这段话时每秒吐了多少 token（见 [`crate::agent`] 的测速）。
        /// 用户的话、供应商没报用量的回复、以及量不准的极短回复都是 `None`。
        tokens_per_sec: Option<f32>,
        /// 哪个模型说的（发给服务商的模型名），写在回复脚注里。用户的话、
        /// 以及这一列出现之前的回复都是 `None`。
        model: Option<SharedString>,
    },
    /// 模型开口之前的那段思考（推理模型的 `reasoning_content`、Anthropic 的
    /// thinking）。只给人看，不进下一轮的历史 —— 模型要的是它自己的结论，
    /// 而结论在紧跟着的那条 [`Self::Text`] 里。
    Reasoning { text: SharedString },
    Command {
        command: SharedString,
        /// 在哪台机器上跑的（会话显示名）。
        session: SharedString,
        /// 执行输出（stdout / stderr 合并后的展示文本）。被拒绝时是空串。
        output: SharedString,
        status: CommandStatus,
    },
    /// 一次上传或下载（见 [`crate::transfer`]）。和命令卡片一样不进历史。
    Transfer(TransferCard),
    /// 对话中由大模型询问并经用户确认后的主机绑定留痕行（不进模型历史）。
    /// 空列表代表用户选择了"仅纯对话"。
    HostBinding { hosts: Vec<SharedString> },
}

impl MessageBody {
    /// 一段不带图、没测过速的话 —— 大多数提问，以及量不出速度的回复。
    pub fn text(text: impl Into<SharedString>) -> Self {
        Self::reply(text, None)
    }

    /// 模型的一条回复，连同说它时的输出速度。
    pub fn reply(text: impl Into<SharedString>, tokens_per_sec: Option<f32>) -> Self {
        Self::Text {
            text: text.into(),
            images: Vec::new(),
            tokens_per_sec,
            model: None,
        }
    }

    /// 记上这段话是哪个模型说的。只对 [`Self::Text`] 有意义，别的原样返回。
    pub fn with_model(mut self, name: impl Into<SharedString>) -> Self {
        if let Self::Text { model, .. } = &mut self {
            *model = Some(name.into());
        }
        self
    }
}

/// 一次命令执行的下场。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandStatus {
    /// 退出码 0（或对端没报）。
    Ok,
    /// 跑了，但失败：非零退出码，或通道层面的错误。
    Failed,
    /// 用户在审核时拒绝了，压根没跑。
    Denied,
}

impl CommandStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Denied => "denied",
        }
    }

    pub fn from_str_or_default(value: &str) -> Self {
        match value {
            "failed" => Self::Failed,
            "denied" => Self::Denied,
            _ => Self::Ok,
        }
    }
}

/// 对话绑定的一台主机快照：主机 id 与最近一次已知的显示名。
///
/// 记住显示名是为了在未打开该主机终端标签页（或重启应用后）依然能在侧边
/// 会话栏的会话标题下方画出可读的主机名。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundHost {
    pub id: SharedString,
    pub name: SharedString,
}

impl BoundHost {
    pub fn new(id: impl Into<SharedString>, name: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
        }
    }
}

/// 一段对话（侧边会话管理里的"一个会话"）。
#[derive(Clone, Debug, PartialEq)]
pub struct Conversation {
    pub id: SharedString,
    pub title: SharedString,
    /// 这段对话绑定的主机列表（0..N 台，按绑定顺序）。
    /// 空列表代表无主机纯对话（仍可使用本机工具）。
    pub hosts: Vec<BoundHost>,
    /// 是否置顶在侧边会话栏顶部。
    pub pinned: bool,
    /// 最近更新时间（`YYYY-MM-DD HH:MM:SS`），用于侧边栏时间分组与展示。
    pub updated_at: SharedString,
    /// 这段对话用的模型（[`ModelConfig::id`]）。空串是还没挑过（升级前的旧
    /// 对话），按 [`AssistantConfig::resolve_model`] 的规矩退。
    pub model_id: SharedString,
    /// 这段对话用的思考强度。`None` 是还没挑过。
    pub effort: Option<ThinkingEffort>,
}

impl Conversation {
    /// 这段对话是否绑定了 `host_id`。
    pub fn has_host(&self, host_id: &str) -> bool {
        self.hosts.iter().any(|host| host.id.as_ref() == host_id)
    }
}

#[cfg(test)]
#[path = "tests/assistant/config.rs"]
mod tests;
