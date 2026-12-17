//! 本地阈值告警引擎与事件时间线。
//!
//! 纯状态机，无 I/O，支持按持续时间窗口防抖（例如 `CPU > 90% 持续 30s`）
//! 以及单条告警的 1 小时静默。

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use chrono::Local;
use gpui_kit::SharedString;
use rust_i18n::t;
use winssh_domain::probe::{AlertRule, AlertRuleKind};

/// 最大保留的监测事件时间线条数。
pub const MAX_EVENTS: usize = 120;

/// 告警严重级别。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertSeverity {
    Critical,
    Warning,
    Info,
}

/// 一条当前活跃的告警。
#[derive(Clone, Debug)]
pub struct ActiveAlert {
    pub id: SharedString,
    pub node_id: Option<SharedString>,
    pub rule_kind: AlertRuleKind,
    pub severity: AlertSeverity,
    pub title: SharedString,
    pub detail: SharedString,
    pub triggered_at: SharedString,
    pub muted: bool,
}

/// 监测事件时间线的一条记录。
#[derive(Clone, Debug)]
pub struct ProbeEvent {
    pub time: SharedString,
    pub severity: AlertSeverity,
    pub target: SharedString,
    pub message: SharedString,
}

/// 喂给告警引擎的单台主机评估输入。
#[derive(Clone, Debug)]
pub struct NodeAlertInput<'a> {
    pub host_id: &'a str,
    pub name: &'a str,
    pub city: &'a str,
    pub consecutive_failures: u32,
    pub cpu_percent: Option<f32>,
    pub mem_percent: Option<f32>,
    pub disk_percent: Option<f32>,
    pub rtt_ms: Option<u32>,
    pub offline_secs: u64,
}

/// 喂给告警引擎的网络拨测评估输入（TLS 证书临期）。
#[derive(Clone, Debug)]
pub struct NetProbeAlertInput<'a> {
    pub probe_id: &'a str,
    pub name: &'a str,
    pub target: &'a str,
    pub cert_days_left: Option<i64>,
}

/// 有状态的本地告警评估器。
pub struct AlertEngine {
    /// `(alert_id) -> 首次越过阈值的时刻`，用于持续时间窗口防抖。
    pending_since: HashMap<String, Instant>,
    /// 当前活跃告警表，按 `alert_id` 索引。
    active: HashMap<String, ActiveAlert>,
    /// 静默截止时间：`(alert_id) -> muted_until`。
    muted_until: HashMap<String, Instant>,
    /// 按最新在前排列的事件日志。
    events: VecDeque<ProbeEvent>,
}

impl Default for AlertEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AlertEngine {
    pub fn new() -> Self {
        Self {
            pending_since: HashMap::new(),
            active: HashMap::new(),
            muted_until: HashMap::new(),
            events: VecDeque::with_capacity(MAX_EVENTS),
        }
    }

    /// 记一条普通/状态事件。
    pub fn push_event(
        &mut self,
        severity: AlertSeverity,
        target: impl Into<SharedString>,
        message: impl Into<SharedString>,
    ) {
        let now = Local::now().format("%H:%M:%S").to_string();
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_back();
        }
        self.events.push_front(ProbeEvent {
            time: now.into(),
            severity,
            target: target.into(),
            message: message.into(),
        });
    }

    /// 切换某条告警的 1 小时静默状态。
    pub fn toggle_mute(&mut self, alert_id: &str, now: Instant) -> bool {
        let currently_muted = self
            .muted_until
            .get(alert_id)
            .is_some_and(|until| *until > now);
        if currently_muted {
            self.muted_until.remove(alert_id);
            if let Some(alert) = self.active.get_mut(alert_id) {
                alert.muted = false;
            }
            false
        } else {
            self.muted_until
                .insert(alert_id.to_owned(), now + Duration::from_secs(3600));
            if let Some(alert) = self.active.get_mut(alert_id) {
                alert.muted = true;
            }
            true
        }
    }

    /// 清理已移出监测的主机或拨测任务遗留的活跃告警、防抖窗口与静默记录。
    ///
    /// 即使采集暂停或最后一台主机被移出（不再触发 `poll_once`），也应立即消除其告警状态。
    pub fn retain_targets(
        &mut self,
        valid_hosts: &HashSet<SharedString>,
        valid_probes: &HashSet<SharedString>,
    ) {
        let keep_key = |key: &str| -> bool {
            if let Some(probe_id) = key.strip_prefix("tls:") {
                valid_probes.contains(probe_id)
            } else if let Some((_, host_id)) = key.split_once(':') {
                valid_hosts.contains(host_id)
            } else {
                true
            }
        };
        self.active.retain(|key, _| keep_key(key));
        self.pending_since.retain(|key, _| keep_key(key));
        self.muted_until.retain(|key, _| keep_key(key));
    }

    /// 按当前规则集与采样快照重算全部活跃告警。返回新触发的告警（供桌面通知去重使用）。
    pub fn evaluate(
        &mut self,
        rules: &[AlertRule],
        nodes: &[NodeAlertInput<'_>],
        net_probes: &[NetProbeAlertInput<'_>],
        now: Instant,
    ) -> Vec<ActiveAlert> {
        // 清理已过期的静默记录。
        self.muted_until.retain(|_, until| *until > now);

        let mut seen_keys = std::collections::HashSet::new();
        let mut newly_fired = Vec::new();

        for rule in rules.iter().filter(|r| r.enabled) {
            match rule.kind {
                AlertRuleKind::Offline => {
                    let threshold = rule.threshold.max(1.).round() as u32;
                    for node in nodes {
                        let key = format!("offline:{}", node.host_id);
                        seen_keys.insert(key.clone());
                        let breached = node.consecutive_failures >= threshold;
                        let title = t!("probe.alert_offline_title", name => node.name).to_string();
                        let mins = (node.offline_secs / 60).max(1);
                        let detail = t!(
                            "probe.alert_offline_detail",
                            city => node.city,
                            count => node.consecutive_failures,
                            mins => mins
                        )
                        .to_string();
                        if let Some(fired) = self.apply_check(
                            &key,
                            Some(node.host_id),
                            node.name,
                            rule,
                            AlertSeverity::Critical,
                            breached,
                            title,
                            detail,
                            now,
                        ) {
                            newly_fired.push(fired);
                        }
                    }
                }
                AlertRuleKind::CpuHigh => {
                    for node in nodes {
                        let key = format!("cpu:{}", node.host_id);
                        seen_keys.insert(key.clone());
                        let breached = node
                            .cpu_percent
                            .is_some_and(|v| v >= rule.threshold && node.consecutive_failures == 0);
                        let val = node.cpu_percent.unwrap_or(0.);
                        let title = t!(
                            "probe.alert_cpu_title",
                            name => node.name,
                            pct => format!("{val:.1}")
                        )
                        .to_string();
                        let detail = t!(
                            "probe.alert_cpu_detail",
                            city => node.city,
                            threshold => format!("{:.0}", rule.threshold),
                            secs => rule.duration_secs
                        )
                        .to_string();
                        if let Some(fired) = self.apply_check(
                            &key,
                            Some(node.host_id),
                            node.name,
                            rule,
                            AlertSeverity::Warning,
                            breached,
                            title,
                            detail,
                            now,
                        ) {
                            newly_fired.push(fired);
                        }
                    }
                }
                AlertRuleKind::MemHigh => {
                    for node in nodes {
                        let key = format!("mem:{}", node.host_id);
                        seen_keys.insert(key.clone());
                        let breached = node
                            .mem_percent
                            .is_some_and(|v| v >= rule.threshold && node.consecutive_failures == 0);
                        let val = node.mem_percent.unwrap_or(0.);
                        let title = t!(
                            "probe.alert_mem_title",
                            name => node.name,
                            pct => format!("{val:.1}")
                        )
                        .to_string();
                        let detail = t!(
                            "probe.alert_mem_detail",
                            city => node.city,
                            threshold => format!("{:.0}", rule.threshold),
                            secs => rule.duration_secs
                        )
                        .to_string();
                        if let Some(fired) = self.apply_check(
                            &key,
                            Some(node.host_id),
                            node.name,
                            rule,
                            AlertSeverity::Warning,
                            breached,
                            title,
                            detail,
                            now,
                        ) {
                            newly_fired.push(fired);
                        }
                    }
                }
                AlertRuleKind::DiskHigh => {
                    for node in nodes {
                        let key = format!("disk:{}", node.host_id);
                        seen_keys.insert(key.clone());
                        let breached = node
                            .disk_percent
                            .is_some_and(|v| v >= rule.threshold && node.consecutive_failures == 0);
                        let val = node.disk_percent.unwrap_or(0.);
                        let title = t!(
                            "probe.alert_disk_title",
                            name => node.name,
                            pct => format!("{val:.1}")
                        )
                        .to_string();
                        let detail = t!(
                            "probe.alert_disk_detail",
                            city => node.city,
                            threshold => format!("{:.0}", rule.threshold)
                        )
                        .to_string();
                        if let Some(fired) = self.apply_check(
                            &key,
                            Some(node.host_id),
                            node.name,
                            rule,
                            AlertSeverity::Warning,
                            breached,
                            title,
                            detail,
                            now,
                        ) {
                            newly_fired.push(fired);
                        }
                    }
                }
                AlertRuleKind::LatencyHigh => {
                    for node in nodes {
                        let key = format!("rtt:{}", node.host_id);
                        seen_keys.insert(key.clone());
                        let breached = node
                            .rtt_ms
                            .is_some_and(|v| (v as f32) >= rule.threshold && node.consecutive_failures == 0);
                        let val = node.rtt_ms.unwrap_or(0);
                        let title = t!(
                            "probe.alert_rtt_title",
                            name => node.name,
                            ms => val
                        )
                        .to_string();
                        let detail = t!(
                            "probe.alert_rtt_detail",
                            city => node.city,
                            threshold => format!("{:.0}", rule.threshold)
                        )
                        .to_string();
                        if let Some(fired) = self.apply_check(
                            &key,
                            Some(node.host_id),
                            node.name,
                            rule,
                            AlertSeverity::Warning,
                            breached,
                            title,
                            detail,
                            now,
                        ) {
                            newly_fired.push(fired);
                        }
                    }
                }
                AlertRuleKind::TlsExpiry => {
                    for probe in net_probes {
                        let key = format!("tls:{}", probe.probe_id);
                        seen_keys.insert(key.clone());
                        let breached = probe
                            .cert_days_left
                            .is_some_and(|days| (days as f32) <= rule.threshold);
                        let days = probe.cert_days_left.unwrap_or(0);
                        let title = t!(
                            "probe.alert_tls_title",
                            name => probe.name,
                            days => days
                        )
                        .to_string();
                        let detail = t!(
                            "probe.alert_tls_detail",
                            target => probe.target,
                            threshold => format!("{:.0}", rule.threshold)
                        )
                        .to_string();
                        if let Some(fired) = self.apply_check(
                            &key,
                            None,
                            probe.name,
                            rule,
                            AlertSeverity::Warning,
                            breached,
                            title,
                            detail,
                            now,
                        ) {
                            newly_fired.push(fired);
                        }
                    }
                }
            }
        }

        // 规则关闭或主机被移除时清除遗留告警。
        self.active.retain(|key, _| seen_keys.contains(key));
        self.pending_since.retain(|key, _| seen_keys.contains(key));

        newly_fired
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_check(
        &mut self,
        key: &str,
        node_id: Option<&str>,
        target_name: &str,
        rule: &AlertRule,
        severity: AlertSeverity,
        breached: bool,
        title: String,
        detail: String,
        now: Instant,
    ) -> Option<ActiveAlert> {
        if !breached {
            self.pending_since.remove(key);
            if self.active.remove(key).is_some() {
                self.push_event(
                    AlertSeverity::Info,
                    target_name.to_owned(),
                    t!("probe.event_recovered", rule => rule.kind.title()).to_string(),
                );
            }
            return None;
        }

        let since = *self.pending_since.entry(key.to_owned()).or_insert(now);
        if now.duration_since(since) < Duration::from_secs(u64::from(rule.duration_secs)) {
            return None;
        }

        let muted = self.muted_until.contains_key(key);
        if let Some(existing) = self.active.get_mut(key) {
            existing.title = title.into();
            existing.detail = detail.into();
            existing.muted = muted;
            return None;
        }

        let alert = ActiveAlert {
            id: key.to_owned().into(),
            node_id: node_id.map(|id| id.to_owned().into()),
            rule_kind: rule.kind,
            severity,
            title: title.clone().into(),
            detail: detail.into(),
            triggered_at: Local::now().format("%H:%M").to_string().into(),
            muted,
        };
        self.active.insert(key.to_owned(), alert.clone());
        self.push_event(severity, target_name.to_owned(), title);
        (!muted).then_some(alert)
    }

    /// 活跃告警列表，按严重程度（严重优先）再按 id 稳定排序。
    pub fn active_alerts(&self) -> Vec<ActiveAlert> {
        let mut list: Vec<ActiveAlert> = self.active.values().cloned().collect();
        list.sort_by(|a, b| {
            let rank = |s: AlertSeverity| match s {
                AlertSeverity::Critical => 0,
                AlertSeverity::Warning => 1,
                AlertSeverity::Info => 2,
            };
            rank(a.severity)
                .cmp(&rank(b.severity))
                .then_with(|| a.muted.cmp(&b.muted))
                .then_with(|| a.id.cmp(&b.id))
        });
        list
    }

    /// 指定主机当前最高严重级别的告警原因（用于卡片与详情抽屉横幅）。
    pub fn primary_alert_for_node(&self, host_id: &str) -> Option<(AlertSeverity, SharedString)> {
        self.active_alerts()
            .into_iter()
            .find(|a| a.node_id.as_deref() == Some(host_id))
            .map(|a| (a.severity, a.title))
    }

    /// 事件时间线（最新在前）。
    pub fn events(&self) -> Vec<ProbeEvent> {
        self.events.iter().cloned().collect()
    }
}

#[cfg(test)]
#[path = "tests/alerts.rs"]
mod tests;
