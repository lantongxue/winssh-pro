//! 全球监测（探针）领域数据模型。
//!
//! 本模块只放**纯数据结构与编解码**，不碰网络、数据库或界面。
//! 监控目标严格来自本机主机库（[`crate::host::Host`]），不引入外部探针数据源。

use gpui_kit::SharedString;
use rust_i18n::t;
use serde::{Deserialize, Serialize};

use crate::{host::Host, proxy::ProxyMode};

/// 全球监测配置在 `settings` 表里的键名。
pub const SETTING_KEY: &str = "probe.global_config";

/// 节点地理大区分类，用于侧边栏分组与中心大盘地域筛选。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeRegion {
    Apac,
    Cn,
    Eu,
    Na,
    #[default]
    Other,
}

impl ProbeRegion {
    pub const ALL: [Self; 5] = [Self::Apac, Self::Cn, Self::Eu, Self::Na, Self::Other];

    pub fn code(self) -> &'static str {
        match self {
            Self::Apac => "apac",
            Self::Cn => "cn",
            Self::Eu => "eu",
            Self::Na => "na",
            Self::Other => "other",
        }
    }

    pub fn label(self) -> SharedString {
        match self {
            Self::Apac => t!("probe.region_apac"),
            Self::Cn => t!("probe.region_cn"),
            Self::Eu => t!("probe.region_eu"),
            Self::Na => t!("probe.region_na"),
            Self::Other => t!("probe.region_other"),
        }
        .into()
    }
}

/// 主机的连接路径类型，全部从本机主机配置派生。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeLinkKind {
    #[default]
    Direct,
    Jump,
    EasyTier,
    Socks5,
    Clash,
}

impl ProbeLinkKind {
    /// 根据主机配置和全局代理开关判定连接路径。
    pub fn from_host(host: &Host, global_proxy_enabled: bool) -> Self {
        if crate::host::normalize_jump_host_id(host.jump_host_id.as_deref()).is_some() {
            return Self::Jump;
        }
        match host.proxy.mode {
            ProxyMode::EasyTier => Self::EasyTier,
            ProxyMode::Clash => Self::Clash,
            ProxyMode::Custom => Self::Socks5,
            ProxyMode::Global if global_proxy_enabled => Self::Socks5,
            ProxyMode::Disabled | ProxyMode::Global => Self::Direct,
        }
    }

    pub fn is_direct(self) -> bool {
        matches!(self, Self::Direct)
    }

    pub fn label(self) -> SharedString {
        match self {
            Self::Direct => t!("probe.link_direct").into(),
            Self::Jump => t!("probe.link_jump").into(),
            Self::EasyTier => SharedString::from("EasyTier"),
            Self::Socks5 => SharedString::from("SOCKS5"),
            Self::Clash => SharedString::from("Clash"),
        }
    }
}

/// 节点的地理与运营商元数据，用于世界点阵图定位与卡片展示。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeGeo {
    /// 两位国家/地区代码（例如 `HK`、`JP`、`US`、`DE`、`CN`）。
    pub country_code: SharedString,
    /// 城市或机房地名。
    pub city: SharedString,
    /// 大区分类。
    pub region: ProbeRegion,
    /// 纬度（-90..=90）。
    pub lat: f32,
    /// 经度（-180..=180）。
    pub lon: f32,
    /// 可选运营商 / 云厂商标识。
    pub isp: SharedString,
}

impl Default for ProbeGeo {
    fn default() -> Self {
        Self {
            country_code: "--".into(),
            city: "".into(),
            region: ProbeRegion::Other,
            lat: 31.2,
            lon: 121.5,
            isp: "".into(),
        }
    }
}

impl ProbeGeo {
    /// 默认的本机观测点坐标（上海，可按需覆盖）。
    pub fn default_local() -> Self {
        Self {
            country_code: "CN".into(),
            city: t!("probe.local_vantage").into(),
            region: ProbeRegion::Cn,
            lat: 31.2,
            lon: 121.5,
            isp: "".into(),
        }
    }
}

/// 纳入全球监测的一台本机已保存主机条目。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitoredHostConfig {
    /// 对应主机库里的 [`Host::id`]。
    pub host_id: SharedString,
    /// 用户手动指定的地理信息；`None` 时走离线启发式识别。
    pub geo_override: Option<ProbeGeo>,
}

impl Default for MonitoredHostConfig {
    fn default() -> Self {
        Self {
            host_id: "".into(),
            geo_override: None,
        }
    }
}

/// 网络拨测协议类型。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetProbeKind {
    #[default]
    Tcp,
    Https,
    Icmp,
    Dns,
}

impl NetProbeKind {
    pub const ALL: [Self; 4] = [Self::Tcp, Self::Https, Self::Icmp, Self::Dns];

    pub fn label(self) -> SharedString {
        match self {
            Self::Tcp => "TCP",
            Self::Https => "HTTPS",
            Self::Icmp => "ICMP",
            Self::Dns => "DNS",
        }
        .into()
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|k| *k == self).unwrap_or(0)
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or_default()
    }
}

/// 网络拨测观测点模式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VantageMode {
    /// 本机 + 全部已在线的纳管 SSH 节点并发探测。
    #[default]
    AllNodes,
    /// 仅本机直测。
    LocalOnly,
    /// 仅亚太地区节点 + 本机。
    ApacOnly,
    /// 仅欧美地区节点 + 本机。
    WesternOnly,
}

impl VantageMode {
    pub const ALL: [Self; 4] = [
        Self::AllNodes,
        Self::LocalOnly,
        Self::ApacOnly,
        Self::WesternOnly,
    ];

    pub fn label(self) -> SharedString {
        match self {
            Self::AllNodes => t!("probe.vantage_all"),
            Self::LocalOnly => t!("probe.vantage_local"),
            Self::ApacOnly => t!("probe.vantage_apac"),
            Self::WesternOnly => t!("probe.vantage_western"),
        }
        .into()
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|v| *v == self).unwrap_or(0)
    }

    pub fn from_index(idx: usize) -> Self {
        Self::ALL.get(idx).copied().unwrap_or_default()
    }
}

/// 一条持续网络拨测任务配置。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetProbeTarget {
    pub id: SharedString,
    pub name: SharedString,
    pub kind: NetProbeKind,
    /// 目标地址：TCP 为 `host:port`，HTTPS 为完整 URL，ICMP / DNS 为域名或 IP。
    pub target: SharedString,
    /// 拨测周期（秒），夹在 `10..=300`。
    pub interval_secs: u32,
    pub vantage: VantageMode,
    pub enabled: bool,
}

impl Default for NetProbeTarget {
    fn default() -> Self {
        Self {
            id: "".into(),
            name: "".into(),
            kind: NetProbeKind::Https,
            target: "".into(),
            interval_secs: 30,
            vantage: VantageMode::AllNodes,
            enabled: true,
        }
    }
}

impl NetProbeTarget {
    pub fn clamped_interval_secs(&self) -> u32 {
        self.interval_secs.clamp(10, 300)
    }
}

/// 告警规则类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertRuleKind {
    Offline,
    CpuHigh,
    MemHigh,
    DiskHigh,
    LatencyHigh,
    TlsExpiry,
}

impl AlertRuleKind {
    pub fn title(self) -> SharedString {
        match self {
            Self::Offline => t!("probe.rule_offline"),
            Self::CpuHigh => t!("probe.rule_cpu_high"),
            Self::MemHigh => t!("probe.rule_mem_high"),
            Self::DiskHigh => t!("probe.rule_disk_high"),
            Self::LatencyHigh => t!("probe.rule_latency_high"),
            Self::TlsExpiry => t!("probe.rule_tls_expiry"),
        }
        .into()
    }
}

/// 一条阈值告警规则。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertRule {
    pub id: SharedString,
    pub kind: AlertRuleKind,
    pub enabled: bool,
    /// 触发阈值：Offline 为连续超时次数，CPU/Mem/Disk 为百分比，Latency 为毫秒，TLS 为剩余天数。
    pub threshold: f32,
    /// 持续秒数防抖窗口（0 表示即时判定）。
    pub duration_secs: u32,
}

impl Default for AlertRule {
    fn default() -> Self {
        Self {
            id: "rule-offline".into(),
            kind: AlertRuleKind::Offline,
            enabled: true,
            threshold: 3.,
            duration_secs: 0,
        }
    }
}

impl AlertRule {
    pub fn condition_summary(&self) -> SharedString {
        match self.kind {
            AlertRuleKind::Offline => {
                t!("probe.rule_cond_offline", count => self.threshold.round() as u32).into()
            }
            AlertRuleKind::CpuHigh => t!(
                "probe.rule_cond_cpu",
                pct => self.threshold.round() as u32,
                secs => self.duration_secs
            )
            .into(),
            AlertRuleKind::MemHigh => t!(
                "probe.rule_cond_mem",
                pct => self.threshold.round() as u32,
                secs => self.duration_secs
            )
            .into(),
            AlertRuleKind::DiskHigh => {
                t!("probe.rule_cond_disk", pct => self.threshold.round() as u32).into()
            }
            AlertRuleKind::LatencyHigh => {
                t!("probe.rule_cond_latency", ms => self.threshold.round() as u32).into()
            }
            AlertRuleKind::TlsExpiry => {
                t!("probe.rule_cond_tls", days => self.threshold.round() as u32).into()
            }
        }
    }
}

/// 全局采集与保活策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbePolicy {
    /// 面板打开时的采集间隔（秒）。
    pub interval_secs: u32,
    /// 后台最大并发 SSH 探针通道数。
    pub max_concurrency: usize,
    /// 同一主机已有活跃终端时，优先共享该 SSH 连接，不再重复拨号。
    pub reuse_active_sessions: bool,
    /// 关闭中心「全球监测」标签页后，是否低频后台静默保活告警。
    pub background_monitor: bool,
    /// 后台静默采集间隔（秒）。
    pub background_interval_secs: u32,
    /// 是否根据主机地址/名称/分组自动离线识别大区与坐标。
    pub auto_geo: bool,
    /// 内存趋势曲线保留采样点数。
    pub history_points: usize,
}

impl Default for ProbePolicy {
    fn default() -> Self {
        Self {
            interval_secs: 3,
            max_concurrency: 8,
            reuse_active_sessions: true,
            background_monitor: false,
            background_interval_secs: 30,
            auto_geo: true,
            history_points: 30,
        }
    }
}

impl ProbePolicy {
    pub const INTERVAL_RANGE: (u32, u32) = (2, 60);
    pub const CONCURRENCY_RANGE: (usize, usize) = (1, 32);
    pub const BG_INTERVAL_RANGE: (u32, u32) = (10, 300);
    pub const HISTORY_RANGE: (usize, usize) = (15, 120);

    pub fn clamped(self) -> Self {
        Self {
            interval_secs: self
                .interval_secs
                .clamp(Self::INTERVAL_RANGE.0, Self::INTERVAL_RANGE.1),
            max_concurrency: self
                .max_concurrency
                .clamp(Self::CONCURRENCY_RANGE.0, Self::CONCURRENCY_RANGE.1),
            reuse_active_sessions: self.reuse_active_sessions,
            background_monitor: self.background_monitor,
            background_interval_secs: self
                .background_interval_secs
                .clamp(Self::BG_INTERVAL_RANGE.0, Self::BG_INTERVAL_RANGE.1),
            auto_geo: self.auto_geo,
            history_points: self
                .history_points
                .clamp(Self::HISTORY_RANGE.0, Self::HISTORY_RANGE.1),
        }
    }
}

/// 全球监测完整持久化配置。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GlobalProbeConfig {
    /// 已纳入全球监测的本机主机清单。
    pub hosts: Vec<MonitoredHostConfig>,
    /// 持续网络拨测目标列表。
    pub net_probes: Vec<NetProbeTarget>,
    /// 阈值告警规则列表。
    pub alert_rules: Vec<AlertRule>,
    /// 采集与保活策略。
    pub policy: ProbePolicy,
    /// 本机观测锚点位置。
    pub local_geo: ProbeGeo,
}

impl Default for GlobalProbeConfig {
    fn default() -> Self {
        Self {
            hosts: Vec::new(),
            net_probes: Vec::new(),
            alert_rules: default_alert_rules(),
            policy: ProbePolicy::default(),
            local_geo: ProbeGeo::default_local(),
        }
    }
}

/// 出厂默认告警规则集。
pub fn default_alert_rules() -> Vec<AlertRule> {
    vec![
        AlertRule {
            id: "r-offline".into(),
            kind: AlertRuleKind::Offline,
            enabled: true,
            threshold: 3.,
            duration_secs: 0,
        },
        AlertRule {
            id: "r-cpu".into(),
            kind: AlertRuleKind::CpuHigh,
            enabled: true,
            threshold: 90.,
            duration_secs: 30,
        },
        AlertRule {
            id: "r-mem".into(),
            kind: AlertRuleKind::MemHigh,
            enabled: true,
            threshold: 90.,
            duration_secs: 30,
        },
        AlertRule {
            id: "r-disk".into(),
            kind: AlertRuleKind::DiskHigh,
            enabled: true,
            threshold: 85.,
            duration_secs: 0,
        },
        AlertRule {
            id: "r-rtt".into(),
            kind: AlertRuleKind::LatencyHigh,
            enabled: true,
            threshold: 250.,
            duration_secs: 0,
        },
        AlertRule {
            id: "r-tls".into(),
            kind: AlertRuleKind::TlsExpiry,
            enabled: false,
            threshold: 21.,
            duration_secs: 0,
        },
    ]
}

impl GlobalProbeConfig {
    /// 序列化为 JSON，供 `settings` 表落库。
    pub fn encode(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// 从 JSON 还原配置；空串或损坏 JSON 退回出厂默认，并确保策略与规则合法。
    pub fn decode(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self::default();
        }
        match serde_json::from_str::<Self>(trimmed) {
            Ok(mut cfg) => {
                cfg.policy = cfg.policy.clamped();
                if cfg.alert_rules.is_empty() {
                    cfg.alert_rules = default_alert_rules();
                }
                cfg
            }
            Err(error) => {
                log::warn!("全球监测配置 JSON 解析失败，回退默认值：{error}");
                Self::default()
            }
        }
    }

    /// 某台主机是否已纳入监测。
    pub fn is_host_monitored(&self, host_id: &str) -> bool {
        self.hosts.iter().any(|h| h.host_id.as_ref() == host_id)
    }

    /// 将指定主机移出全球监测清单，返回是否实际移除了条目。
    pub fn remove_monitored_host(&mut self, host_id: &str) -> bool {
        let before = self.hosts.len();
        self.hosts.retain(|h| h.host_id.as_ref() != host_id);
        self.hosts.len() != before
    }

    /// 替换被监测的主机 id 集合，保留已有主机的手动地理覆盖。
    pub fn set_monitored_host_ids(&mut self, host_ids: &[SharedString]) {
        let mut next = Vec::with_capacity(host_ids.len());
        for id in host_ids {
            if let Some(existing) = self.hosts.iter().find(|h| &h.host_id == id) {
                next.push(existing.clone());
            } else {
                next.push(MonitoredHostConfig {
                    host_id: id.clone(),
                    geo_override: None,
                });
            }
        }
        self.hosts = next;
    }

    /// 清理已被用户删除的主机 id。
    pub fn retain_existing_hosts(&mut self, valid_ids: &std::collections::HashSet<SharedString>) {
        self.hosts.retain(|h| valid_ids.contains(&h.host_id));
    }
}

#[cfg(test)]
#[path = "tests/probe.rs"]
mod tests;
