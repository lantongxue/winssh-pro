//! 全球监测（探针）服务：UI 层操作全球监测的唯一入口。
//!
//! 进程内共享一份单例 [`ProbeRuntime`]，让左侧边栏 [`crate::ui::views::ProbeView`]
//! 与中心大盘 [`crate::ui::panels::GlobalProbePanel`] 看到完全一致的实时采样、
//! 告警列表与连接池状态，不重复建连也不重复轮询。
//!
//! 所有配置（纳入监测的本机主机、持续网络拨测、阈值规则、采集策略）经
//! [`SettingService`] 持久化到同一座 SQLite 库，随全量备份自动同步。

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use anyhow::Result;
use gpui_kit::SharedString;
use russh::client::Handle;
use tokio::sync::watch;
use winssh_domain::{
    host::{Host, HostGroup},
    probe::{GlobalProbeConfig, NetProbeKind, NetProbeTarget, ProbeGeo, ProbePolicy, VantageMode},
};
use winssh_probe::{GlobalProbeSnapshot, ProbeRuntime, TrustLookup, VantageProbeResult};
use winssh_repository::TrustedHostRepository;
use winssh_ssh::SshHandler;

use crate::{SettingService, db, proxy};

static RUNTIME: OnceLock<Arc<ProbeRuntime>> = OnceLock::new();

/// 全球监测业务服务。廉价克隆，共享进程级 [`ProbeRuntime`]。
#[derive(Clone)]
pub struct ProbeService {
    settings: SettingService,
    runtime: Arc<ProbeRuntime>,
}

impl ProbeService {
    /// 打开全局监测服务（绑定应用数据库与进程级运行时）。
    pub fn open() -> Self {
        let settings = SettingService::open();
        let runtime = RUNTIME
            .get_or_init(|| {
                let initial = db::runtime()
                    .block_on(settings.load_probe_config())
                    .unwrap_or_default();
                let db_conn = db::app().conn.clone();
                let trust_lookup: TrustLookup = Arc::new(move |hostname: String, port: u16| {
                    let conn = db_conn.clone();
                    Box::pin(async move {
                        TrustedHostRepository
                            .find_by_addr(&conn, &hostname, port)
                            .await
                            .ok()
                            .flatten()
                            .map(|row| row.fingerprint)
                    })
                });
                let rt = ProbeRuntime::new(initial, trust_lookup);
                let _guard = db::runtime().enter();
                rt.ensure_started();
                rt
            })
            .clone();

        Self { settings, runtime }
    }

    #[cfg(test)]
    async fn in_memory() -> Result<Self> {
        let settings = SettingService::in_memory().await?;
        let trust_lookup: TrustLookup = Arc::new(|_, _| Box::pin(async { None }));
        let runtime = ProbeRuntime::new(GlobalProbeConfig::default(), trust_lookup);
        Ok(Self { settings, runtime })
    }

    /// 拿最新不可变快照。
    pub fn snapshot(&self) -> Arc<GlobalProbeSnapshot> {
        self.runtime.snapshot()
    }

    /// 拿当前配置副本。
    pub fn config(&self) -> GlobalProbeConfig {
        self.runtime.config()
    }

    /// 订阅快照版本号变化。
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.runtime.subscribe()
    }

    /// 同步本机主机库的最新分组与主机清单（过滤无效或已删主机）。
    pub fn sync_host_groups(&self, groups: &[HostGroup]) {
        let mut flat = Vec::new();
        for group in groups {
            for host in &group.hosts {
                flat.push((host.clone(), group.name.clone()));
            }
        }
        let global_proxy_enabled = proxy::global().enabled;
        self.runtime.sync_catalog(flat, global_proxy_enabled);
    }

    /// 同步当前中心区所有活跃 SSH 终端句柄（复用连接不重复握手）。
    pub fn update_active_sessions(&self, sessions: HashMap<SharedString, Arc<Handle<SshHandler>>>) {
        self.runtime.update_active_sessions(sessions);
    }

    /// 通知运行时中心「全球监测」大盘的开合状态。
    pub fn set_panel_open(&self, open: bool) {
        self.runtime.set_panel_open(open);
    }

    /// 暂停 / 恢复全局采集。
    pub fn set_running(&self, running: bool) {
        self.runtime.set_running(running);
    }

    pub fn is_running(&self) -> bool {
        self.runtime.is_running()
    }

    /// 立即触发一轮采集刷新。
    pub fn trigger_refresh(&self) {
        self.runtime.trigger_refresh();
    }

    /// 保存完整配置并落库。
    pub async fn save_config(&self, mut config: GlobalProbeConfig) -> Result<()> {
        config.policy = config.policy.clamped();
        self.runtime.apply_config(config.clone());
        self.settings.save_probe_config(&config).await
    }

    /// 更新被纳入监测的本机主机 ID 集合并落库。
    pub async fn set_monitored_hosts(&self, host_ids: Vec<SharedString>) -> Result<()> {
        let mut cfg = self.config();
        cfg.set_monitored_host_ids(&host_ids);
        self.save_config(cfg).await
    }

    /// 将指定主机移出全球监测清单并落库（不删除主机库里的主机配置）。
    pub async fn remove_monitored_host(&self, host_id: &str) -> Result<bool> {
        let mut cfg = self.config();
        if !cfg.remove_monitored_host(host_id) {
            return Ok(false);
        }
        self.save_config(cfg).await?;
        Ok(true)
    }

    /// 为某台被监测主机更新手动地理覆盖并落库。
    pub async fn set_host_geo(&self, host_id: &str, geo: Option<ProbeGeo>) -> Result<()> {
        let mut cfg = self.config();
        if let Some(entry) = cfg.hosts.iter_mut().find(|h| h.host_id.as_ref() == host_id) {
            entry.geo_override = geo;
            self.save_config(cfg).await?;
        }
        Ok(())
    }

    /// 新增一条持续网络拨测任务并落库。
    pub async fn add_net_probe(&self, mut target: NetProbeTarget) -> Result<()> {
        if target.id.is_empty() {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default();
            target.id = format!("np-{nanos}").into();
        }
        target.interval_secs = target.clamped_interval_secs();
        let mut cfg = self.config();
        cfg.net_probes.insert(0, target);
        self.save_config(cfg).await
    }

    /// 删除一条持续网络拨测任务并落库。
    pub async fn remove_net_probe(&self, probe_id: &str) -> Result<()> {
        let mut cfg = self.config();
        cfg.net_probes.retain(|p| p.id.as_ref() != probe_id);
        self.save_config(cfg).await
    }

    /// 开关一条告警规则并落库。
    pub async fn toggle_alert_rule(&self, rule_id: &str) -> Result<bool> {
        let mut cfg = self.config();
        let mut next_state = false;
        if let Some(rule) = cfg
            .alert_rules
            .iter_mut()
            .find(|r| r.id.as_ref() == rule_id)
        {
            rule.enabled = !rule.enabled;
            next_state = rule.enabled;
        }
        self.save_config(cfg).await?;
        Ok(next_state)
    }

    /// 保存采集与保活策略并落库。
    pub async fn save_policy(&self, policy: ProbePolicy) -> Result<()> {
        let mut cfg = self.config();
        cfg.policy = policy.clamped();
        self.save_config(cfg).await
    }

    /// 切换某条活跃告警的 1 小时静默。
    pub fn toggle_mute_alert(&self, alert_id: &str) -> bool {
        self.runtime.toggle_mute_alert(alert_id)
    }

    /// 执行一次即时全球多点网络拨测。
    pub async fn run_instant_probe(
        &self,
        kind: NetProbeKind,
        target: String,
        vantage: VantageMode,
    ) -> Vec<VantageProbeResult> {
        let rt = self.runtime.clone();
        db::run(async move { rt.run_instant_probe(kind, target, vantage).await }).await
    }

    /// 辅助：按 host_id 从传入分组里查回完整 [`Host`]。
    pub fn find_host(groups: &[HostGroup], host_id: &str) -> Option<Host> {
        groups
            .iter()
            .flat_map(|g| g.hosts.iter())
            .find(|h| h.id.as_ref() == host_id)
            .cloned()
    }
}

#[cfg(test)]
#[path = "tests/service/probe_service.rs"]
mod tests;
