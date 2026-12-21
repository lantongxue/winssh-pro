//! 全球监测核心运行时：SSH 复用连接池、并发采集调度、持续网络拨测与告警联动。

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};

use chrono::Local;
use gpui_kit::SharedString;
use russh::client::Handle;
use rust_i18n::t;
use tokio::sync::{Notify, Semaphore, watch};
use winssh_domain::{
    host::{Host, HostKind, resolve_jump_chain},
    probe::{
        GlobalProbeConfig, NetProbeKind, NetProbeTarget, ProbeGeo, ProbeLinkKind, VantageMode,
    },
    trusted_host::TrustPolicy,
};
use winssh_monitor::{MonitorCollector, ProbeOptions, parse_probe, probe};
use winssh_ssh::{JumpHop, SshConnection, SshHandler, exec_script};

use crate::{
    alerts::{
        ActiveAlert, AlertEngine, AlertSeverity, NetProbeAlertInput, NodeAlertInput, ProbeEvent,
    },
    geo::infer_geo,
    net_probe::{VantageProbeResult, probe_local, probe_via_ssh},
    sysinfo::{HostSysInfo, SYSINFO_SCRIPT, parse_sysinfo},
};

/// 单次 SSH 采集命令超时。
const SSH_EXEC_TIMEOUT: Duration = Duration::from_secs(10);
/// SSH 拨号超时。
const SSH_DIAL_TIMEOUT: Duration = Duration::from_secs(10);
/// 持续拨测状态条最大格数（对应视觉稿 48 格）。
pub const UPTIME_BAR_SLOTS: usize = 48;
/// 持续拨测多地折线保留点数。
pub const NET_SERIES_POINTS: usize = 24;

/// 节点当前在线与告警状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeStatus {
    /// 首次加入尚未完成首轮采样。
    Pending,
    /// 在线且无触发告警。
    Online,
    /// 在线但存在活跃告警（如 CPU/内存/磁盘/高延迟）。
    Warn,
    /// 连续采集失败或不可达。
    Offline,
}

/// 渲染给界面的单台被监测主机快照（不可变、可廉价克隆）。
#[derive(Clone, Debug)]
pub struct ProbeNodeSnapshot {
    pub host_id: SharedString,
    pub name: SharedString,
    pub hostname: SharedString,
    pub port: u16,
    pub group_name: SharedString,
    pub link_kind: ProbeLinkKind,
    pub geo: ProbeGeo,
    pub status: NodeStatus,
    pub sysinfo: HostSysInfo,
    pub cpu_percent: f32,
    pub cpu_per_core: Vec<f32>,
    pub mem_percent: f32,
    pub mem_used_gb: f32,
    pub mem_total_gb: f32,
    pub disk_percent: f32,
    pub disk_used_gb: f32,
    pub disk_total_gb: f32,
    pub load_avg: [f32; 3],
    pub net_in_kbps: f32,
    pub net_out_kbps: f32,
    /// 来自 `/proc/net/dev` 的本次开机累计收发字节。
    pub boot_rx_bytes: u64,
    pub boot_tx_bytes: u64,
    pub rtt_ms: Option<u32>,
    pub loss_percent: f32,
    pub uptime: SharedString,
    pub cpu_history: Vec<f32>,
    pub mem_history: Vec<f32>,
    pub net_in_history: Vec<f32>,
    pub net_out_history: Vec<f32>,
    pub rtt_history: Vec<u32>,
    /// 当前是否正在复用活跃终端的 SSH 会话。
    pub reused_terminal: bool,
    /// 最近一次报错或告警摘要。
    pub alert_reason: Option<SharedString>,
    pub last_error: Option<SharedString>,
}

/// 持续网络拨测的一格状态条。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UptimeSlotState {
    Ok,
    Warn,
    Down,
}

#[derive(Clone, Debug)]
pub struct UptimeSlot {
    pub state: UptimeSlotState,
    pub rtt_ms: Option<u32>,
    pub time: SharedString,
}

/// 持续拨测中某个观测点的延迟历史序列。
#[derive(Clone, Debug)]
pub struct VantageLatencySeries {
    pub vantage_id: SharedString,
    pub label: SharedString,
    pub points: Vec<u32>,
}

/// 渲染给界面的单条持续网络拨测状态快照。
#[derive(Clone, Debug)]
pub struct NetProbeSnapshot {
    pub target: NetProbeTarget,
    pub status: NodeStatus,
    pub uptime_percent: f32,
    pub avg_rtt_ms: Option<u32>,
    pub cert_days_left: Option<i64>,
    pub vantage_count: usize,
    pub bars: Vec<UptimeSlot>,
    pub series: Vec<VantageLatencySeries>,
    pub latest_results: Vec<VantageProbeResult>,
}

/// 全球监测整屏状态快照。
#[derive(Clone, Debug)]
pub struct GlobalProbeSnapshot {
    pub version: u64,
    pub running: bool,
    pub last_sync_time: SharedString,
    pub local_geo: ProbeGeo,
    pub nodes: Vec<ProbeNodeSnapshot>,
    pub net_probes: Vec<NetProbeSnapshot>,
    pub alerts: Vec<ActiveAlert>,
    pub events: Vec<ProbeEvent>,
}

impl Default for GlobalProbeSnapshot {
    fn default() -> Self {
        Self {
            version: 0,
            running: true,
            last_sync_time: "—".into(),
            local_geo: ProbeGeo::default_local(),
            nodes: Vec::new(),
            net_probes: Vec::new(),
            alerts: Vec::new(),
            events: Vec::new(),
        }
    }
}

/// 异步查询某 `hostname:port` 在本地 `trusted_hosts` 表里已保存的指纹。
pub type TrustLookup =
    Arc<dyn Fn(String, u16) -> Pin<Box<dyn Future<Output = Option<String>> + Send>> + Send + Sync>;

/// 运行时内部维护的单主机状态。
struct NodeState {
    collector: MonitorCollector,
    sysinfo: Option<HostSysInfo>,
    boot_rx_bytes: u64,
    boot_tx_bytes: u64,
    net_in_history: VecDeque<f32>,
    net_out_history: VecDeque<f32>,
    last_telemetry: Option<winssh_monitor::MonitorTelemetry>,
    consecutive_failures: u32,
    offline_since: Option<Instant>,
    total_checks: u64,
    failed_checks: u64,
    last_error: Option<SharedString>,
    reused_terminal: bool,
}

impl NodeState {
    fn new(history_cap: usize) -> Self {
        Self {
            collector: MonitorCollector::new(),
            sysinfo: None,
            boot_rx_bytes: 0,
            boot_tx_bytes: 0,
            net_in_history: VecDeque::with_capacity(history_cap),
            net_out_history: VecDeque::with_capacity(history_cap),
            last_telemetry: None,
            consecutive_failures: 0,
            offline_since: None,
            total_checks: 0,
            failed_checks: 0,
            last_error: None,
            reused_terminal: false,
        }
    }
}

/// 运行时内部维护的单条持续拨测状态。
struct NetProbeState {
    last_run: Option<Instant>,
    bars: VecDeque<UptimeSlot>,
    series: HashMap<SharedString, (SharedString, VecDeque<u32>)>,
    latest_results: Vec<VantageProbeResult>,
    cert_days_left: Option<i64>,
}

impl Default for NetProbeState {
    fn default() -> Self {
        Self {
            last_run: None,
            bars: VecDeque::with_capacity(UPTIME_BAR_SLOTS),
            series: HashMap::new(),
            latest_results: Vec::new(),
            cert_days_left: None,
        }
    }
}

/// 缓存的独立后台 SSH 探针连接。
struct PooledConn {
    addr_key: String,
    handle: Arc<Handle<SshHandler>>,
}

/// 进程级全球监测运行时。
pub struct ProbeRuntime {
    config: RwLock<GlobalProbeConfig>,
    /// 本机主机库快照：`host_id -> (Host, group_name)`。
    catalog: RwLock<HashMap<SharedString, (Host, SharedString)>>,
    /// 中心区活跃终端借出的 SSH 句柄：`host_id -> Handle`。
    active_sessions: RwLock<HashMap<SharedString, Arc<Handle<SshHandler>>>>,
    /// 后台自建的 SSH 探针复用连接池。
    ssh_pool: tokio::sync::Mutex<HashMap<SharedString, PooledConn>>,
    /// 各节点采集累加态。
    nodes: Mutex<HashMap<SharedString, NodeState>>,
    /// 各持续拨测累加态。
    net_probes: Mutex<HashMap<SharedString, NetProbeState>>,
    /// 告警与事件引擎。
    alerts: Mutex<AlertEngine>,
    /// 主机指纹查询回调（由服务层注入 `TrustedHostService`）。
    trust_lookup: TrustLookup,
    /// 全局代理是否开启（用于计算 `ProbeLinkKind`）。
    global_proxy_enabled: AtomicBool,
    /// 是否正在运行采集。
    running: AtomicBool,
    /// 中心「全球监测」面板当前是否开着（影响退回低频后台模式还是暂停）。
    panel_open: AtomicBool,
    /// 单调递增的快照版本号。
    version: AtomicU64,
    /// 唤醒调度器立即采一轮。
    wake: Notify,
    /// 最新不可变快照，供 UI 无锁/轻锁直读。
    snapshot: RwLock<Arc<GlobalProbeSnapshot>>,
    /// 变化广播（UI 订阅后按需刷新，不空转）。
    tx: watch::Sender<u64>,
    /// 调度循环是否已启动。
    started: AtomicBool,
}

impl ProbeRuntime {
    pub fn new(config: GlobalProbeConfig, trust_lookup: TrustLookup) -> Arc<Self> {
        let (tx, _) = watch::channel(0u64);
        let initial = Arc::new(GlobalProbeSnapshot {
            local_geo: config.local_geo.clone(),
            ..Default::default()
        });
        Arc::new(Self {
            config: RwLock::new(config),
            catalog: RwLock::new(HashMap::new()),
            active_sessions: RwLock::new(HashMap::new()),
            ssh_pool: tokio::sync::Mutex::new(HashMap::new()),
            nodes: Mutex::new(HashMap::new()),
            net_probes: Mutex::new(HashMap::new()),
            alerts: Mutex::new(AlertEngine::new()),
            trust_lookup,
            global_proxy_enabled: AtomicBool::new(false),
            running: AtomicBool::new(true),
            panel_open: AtomicBool::new(false),
            version: AtomicU64::new(0),
            wake: Notify::new(),
            snapshot: RwLock::new(initial),
            tx,
            started: AtomicBool::new(false),
        })
    }

    /// 订阅快照版本号变化。
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.tx.subscribe()
    }

    /// 拿当前最新快照（零拷贝 `Arc`）。
    pub fn snapshot(&self) -> Arc<GlobalProbeSnapshot> {
        self.snapshot.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// 拿当前持久化配置副本。
    pub fn config(&self) -> GlobalProbeConfig {
        self.config.read().map(|g| g.clone()).unwrap_or_default()
    }

    fn is_host_monitored(&self, host_id: &str) -> bool {
        self.config
            .read()
            .map(|cfg| cfg.is_host_monitored(host_id))
            .unwrap_or(false)
    }

    fn prune_runtime_state(
        &self,
        valid_hosts: &HashSet<SharedString>,
        valid_probes: &HashSet<SharedString>,
    ) {
        if let Ok(mut nodes) = self.nodes.lock() {
            nodes.retain(|id, _| valid_hosts.contains(id));
        }
        if let Ok(mut probes) = self.net_probes.lock() {
            probes.retain(|id, _| valid_probes.contains(id));
        }
        if let Ok(mut alerts) = self.alerts.lock() {
            alerts.retain_targets(valid_hosts, valid_probes);
        }
        if let Ok(mut pool) = self.ssh_pool.try_lock() {
            pool.retain(|id, conn| valid_hosts.contains(id) && !conn.handle.is_closed());
        }
    }

    async fn prune_ssh_pool(&self, valid_hosts: &HashSet<SharedString>) {
        let mut pool = self.ssh_pool.lock().await;
        pool.retain(|id, conn| valid_hosts.contains(id) && !conn.handle.is_closed());
    }

    /// 更新持久化配置并立刻重算快照、唤醒采集。
    pub fn apply_config(&self, mut next: GlobalProbeConfig) {
        next.policy = next.policy.clamped();
        let valid_hosts: HashSet<SharedString> =
            next.hosts.iter().map(|h| h.host_id.clone()).collect();
        let valid_probes: HashSet<SharedString> =
            next.net_probes.iter().map(|p| p.id.clone()).collect();
        if let Ok(mut cfg) = self.config.write() {
            *cfg = next;
        }
        self.prune_runtime_state(&valid_hosts, &valid_probes);
        self.rebuild_snapshot();
        self.wake.notify_one();
    }

    /// 同步本机主机库最新列表。
    pub fn sync_catalog(&self, hosts: Vec<(Host, SharedString)>, global_proxy_enabled: bool) {
        self.global_proxy_enabled
            .store(global_proxy_enabled, Ordering::Relaxed);
        let valid_ids: HashSet<SharedString> = hosts.iter().map(|(h, _)| h.id.clone()).collect();
        if let Ok(mut map) = self.catalog.write() {
            map.clear();
            for (host, group) in hosts {
                map.insert(host.id.clone(), (host, group));
            }
        }
        let pruned_targets = self.config.write().ok().map(|mut cfg| {
            cfg.retain_existing_hosts(&valid_ids);
            (
                cfg.hosts
                    .iter()
                    .map(|h| h.host_id.clone())
                    .collect::<HashSet<_>>(),
                cfg.net_probes
                    .iter()
                    .map(|p| p.id.clone())
                    .collect::<HashSet<_>>(),
            )
        });
        if let Some((valid_hosts, valid_probes)) = pruned_targets {
            self.prune_runtime_state(&valid_hosts, &valid_probes);
        }
        self.rebuild_snapshot();
    }

    /// 更新中心区当前已打开终端的 SSH 句柄（供零额外握手复用）。
    pub fn update_active_sessions(&self, sessions: HashMap<SharedString, Arc<Handle<SshHandler>>>) {
        if let Ok(mut map) = self.active_sessions.write() {
            *map = sessions;
        }
    }

    /// 标记中心「全球监测」面板是否处于打开状态。
    pub fn set_panel_open(&self, open: bool) {
        self.panel_open.store(open, Ordering::Relaxed);
        if open {
            self.wake.notify_one();
        }
    }

    /// 暂停或恢复全局采集。
    pub fn set_running(&self, running: bool) {
        self.running.store(running, Ordering::Relaxed);
        self.rebuild_snapshot();
        if running {
            self.wake.notify_one();
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    /// 立即触发一轮全量刷新。
    pub fn trigger_refresh(&self) {
        self.wake.notify_one();
    }

    /// 切换某条告警的 1 小时静默。
    pub fn toggle_mute_alert(&self, alert_id: &str) -> bool {
        let muted = self
            .alerts
            .lock()
            .map(|mut eng| eng.toggle_mute(alert_id, Instant::now()))
            .unwrap_or(false);
        self.rebuild_snapshot();
        muted
    }

    /// 启动后台调度循环（幂等，只起一次）。必须在 tokio runtime 上调用。
    pub fn ensure_started(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let runtime = Arc::clone(self);
        tokio::spawn(async move {
            runtime.run_loop().await;
        });
    }

    /// 一次性全球即时拨测：本机 + 符合地域筛选的已连接 SSH 节点并发探测目标。
    pub async fn run_instant_probe(
        self: &Arc<Self>,
        kind: NetProbeKind,
        target: String,
        vantage: VantageMode,
    ) -> Vec<VantageProbeResult> {
        let cfg = self.config();
        let mut handles = Vec::new();

        // 1. 本机直测始终参与。
        {
            let target = target.clone();
            let cc = cfg.local_geo.country_code.to_string();
            let label = format!("{} ({})", cfg.local_geo.city, t!("probe.local_tag"));
            handles.push(tokio::spawn(async move {
                probe_local(kind, &target, &cc, &label).await
            }));
        }

        // 2. 借用已在线的纳管 SSH 节点并发探测。
        if vantage != VantageMode::LocalOnly {
            let vantages = self.collect_online_ssh_vantages(vantage).await;
            for (host_id, cc, label, handle) in vantages.into_iter().take(12) {
                let target = target.clone();
                handles.push(tokio::spawn(async move {
                    probe_via_ssh(&handle, &host_id, &cc, &label, kind, &target).await
                }));
            }
        }

        let mut results = Vec::with_capacity(handles.len());
        for task in handles {
            if let Ok(res) = task.await {
                results.push(res);
            }
        }
        results
    }

    async fn run_loop(self: Arc<Self>) {
        loop {
            let cfg = self.config();
            let running = self.running.load(Ordering::Relaxed);
            let panel_open = self.panel_open.load(Ordering::Relaxed);
            let should_poll = running && (panel_open || cfg.policy.background_monitor);

            if should_poll && (!cfg.hosts.is_empty() || !cfg.net_probes.is_empty()) {
                self.poll_once(&cfg).await;
            } else {
                // 即使暂停或全部主机已被移出监测，也要释放残留的后台 SSH 连接池句柄。
                let monitored_ids: HashSet<SharedString> =
                    cfg.hosts.iter().map(|h| h.host_id.clone()).collect();
                self.prune_ssh_pool(&monitored_ids).await;
            }

            let wait_secs = if !should_poll {
                30
            } else if panel_open {
                cfg.policy.interval_secs
            } else {
                cfg.policy.background_interval_secs
            };
            let sleep = tokio::time::sleep(Duration::from_secs(u64::from(wait_secs.max(2))));
            tokio::select! {
                _ = sleep => {}
                _ = self.wake.notified() => {}
            }
        }
    }

    async fn poll_once(self: &Arc<Self>, cfg: &GlobalProbeConfig) {
        let sem = Arc::new(Semaphore::new(cfg.policy.max_concurrency.max(1)));
        let catalog = self.catalog.read().map(|g| g.clone()).unwrap_or_default();
        let active_map = self
            .active_sessions
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        // 1. 并发采集全部已纳管本机主机。
        let mut tasks = Vec::new();
        for item in &cfg.hosts {
            let Some((host, _group)) = catalog.get(&item.host_id).cloned() else {
                continue;
            };
            let rt = Arc::clone(self);
            let sem = Arc::clone(&sem);
            let reuse = cfg.policy.reuse_active_sessions;
            let active_handle = active_map.get(&host.id).cloned();
            let history_cap = cfg.policy.history_points;

            tasks.push(tokio::spawn(async move {
                let Ok(_permit) = sem.acquire().await else {
                    return;
                };
                rt.poll_single_host(host, reuse, active_handle, history_cap)
                    .await;
            }));
        }
        for task in tasks {
            let _ = task.await;
        }

        // 2. 用最新配置清理已移出监测的节点态、告警与后台 SSH 连接，避免采集中途移出后回写残留。
        let latest_cfg = self.config();
        let monitored_ids: HashSet<SharedString> =
            latest_cfg.hosts.iter().map(|h| h.host_id.clone()).collect();
        let probe_ids: HashSet<SharedString> =
            latest_cfg.net_probes.iter().map(|p| p.id.clone()).collect();
        if let Ok(mut nodes) = self.nodes.lock() {
            nodes.retain(|id, _| monitored_ids.contains(id));
        }
        if let Ok(mut alerts) = self.alerts.lock() {
            alerts.retain_targets(&monitored_ids, &probe_ids);
        }
        self.prune_ssh_pool(&monitored_ids).await;

        // 3. 调度到期的持续网络拨测任务。
        self.poll_due_net_probes(&latest_cfg).await;

        // 4. 评估阈值告警并发布不可变快照。
        self.evaluate_alerts_and_publish();
    }

    async fn poll_single_host(
        self: &Arc<Self>,
        host: Host,
        reuse_active: bool,
        active_handle: Option<Arc<Handle<SshHandler>>>,
        history_cap: usize,
    ) {
        if host.kind != HostKind::Ssh {
            // 非 SSH 主机（如 RDP / VNC / FTP 等）：执行轻量 TCP 连通性探活。
            let rtt = probe_tcp_rtt(&host.hostname, host.port).await;
            let mut map = self.nodes.lock().unwrap();
            let st = map
                .entry(host.id.clone())
                .or_insert_with(|| NodeState::new(history_cap));
            st.total_checks += 1;
            st.reused_terminal = false;
            match rtt {
                Some(ms) => {
                    st.consecutive_failures = 0;
                    st.offline_since = None;
                    st.last_error = None;
                    if let Some(t) = st.last_telemetry.as_mut() {
                        t.latency_ms = ms;
                        t.latency_history.push(ms);
                        if t.latency_history.len() > history_cap {
                            t.latency_history.remove(0);
                        }
                    } else {
                        st.last_telemetry = Some(winssh_monitor::MonitorTelemetry {
                            cpu_percent: 0.,
                            cpu_per_core: Vec::new(),
                            cpu_history: Vec::new(),
                            memory_history: Vec::new(),
                            memory_used_gb: 0.,
                            memory_total_gb: 0.,
                            disk_used_gb: 0.,
                            disk_total_gb: 0.,
                            net_in_kbps: 0.,
                            net_out_kbps: 0.,
                            uptime: host.kind.label(),
                            load_avg: [0.; 3],
                            latency_ms: ms,
                            latency_history: vec![ms],
                            processes: Vec::new(),
                            process_total: None,
                        });
                    }
                }
                None => {
                    st.failed_checks += 1;
                    st.consecutive_failures += 1;
                    st.offline_since.get_or_insert_with(Instant::now);
                    st.last_error = Some(t!("probe.err_tcp_timeout").into());
                }
            }
            return;
        }

        // SSH 主机：优先复用活跃终端会话，其次复用后台连接池，最后按需建连。
        let (handle, reused_terminal) = match self
            .acquire_ssh_handle(&host, reuse_active, active_handle)
            .await
        {
            Ok(pair) => pair,
            Err(err) => {
                let mut map = self.nodes.lock().unwrap();
                let st = map
                    .entry(host.id.clone())
                    .or_insert_with(|| NodeState::new(history_cap));
                st.total_checks += 1;
                st.failed_checks += 1;
                st.consecutive_failures += 1;
                st.offline_since.get_or_insert_with(Instant::now);
                st.reused_terminal = false;
                st.last_error = Some(err.into());
                return;
            }
        };

        // 首次连上时补采一次静态系统规格（OS / 内核 / CPU 型号 / vCPU）。
        let need_sysinfo = self
            .nodes
            .lock()
            .map(|m| m.get(&host.id).and_then(|s| s.sysinfo.as_ref()).is_none())
            .unwrap_or(true);
        let fetched_sysinfo = if need_sysinfo {
            exec_script(&handle, SYSINFO_SCRIPT, SSH_EXEC_TIMEOUT)
                .await
                .ok()
                .map(|out| parse_sysinfo(&out.stdout))
        } else {
            None
        };

        // 复用 winssh-monitor 轻量 /proc 脚本（几百字节往返，零部署）。
        let script = probe::script(&ProbeOptions::light());
        let started = Instant::now();
        let exec_res = exec_script(&handle, &script, SSH_EXEC_TIMEOUT).await;
        let elapsed = started.elapsed();

        match exec_res {
            Ok(output) => match parse_probe(&output.stdout) {
                Ok(sample) => {
                    let window = Duration::from_secs_f64(sample.window_secs.clamp(0., 5.));
                    let latency_ms = elapsed
                        .saturating_sub(window)
                        .as_millis()
                        .min(u32::MAX as u128) as u32;
                    let boot_rx = sample.net.rx_bytes;
                    let boot_tx = sample.net.tx_bytes;

                    let mut map = self.nodes.lock().unwrap();
                    let st = map
                        .entry(host.id.clone())
                        .or_insert_with(|| NodeState::new(history_cap));
                    st.total_checks += 1;
                    st.consecutive_failures = 0;
                    st.offline_since = None;
                    st.last_error = None;
                    st.reused_terminal = reused_terminal;
                    if let Some(info) = fetched_sysinfo {
                        st.sysinfo = Some(info);
                    }
                    st.boot_rx_bytes = boot_rx;
                    st.boot_tx_bytes = boot_tx;
                    let telemetry = st.collector.ingest(sample, latency_ms.max(1));
                    push_ring(&mut st.net_in_history, telemetry.net_in_kbps, history_cap);
                    push_ring(&mut st.net_out_history, telemetry.net_out_kbps, history_cap);
                    st.last_telemetry = Some(telemetry);
                }
                Err(err) => {
                    let mut map = self.nodes.lock().unwrap();
                    let st = map
                        .entry(host.id.clone())
                        .or_insert_with(|| NodeState::new(history_cap));
                    st.total_checks += 1;
                    st.failed_checks += 1;
                    st.consecutive_failures += 1;
                    st.offline_since.get_or_insert_with(Instant::now);
                    st.reused_terminal = reused_terminal;
                    st.last_error = Some(err.to_string().into());
                }
            },
            Err(err) => {
                // 通道失效时移出后台池，下轮重拨。
                if !reused_terminal {
                    self.ssh_pool.lock().await.remove(&host.id);
                }
                let mut map = self.nodes.lock().unwrap();
                let st = map
                    .entry(host.id.clone())
                    .or_insert_with(|| NodeState::new(history_cap));
                st.total_checks += 1;
                st.failed_checks += 1;
                st.consecutive_failures += 1;
                st.offline_since.get_or_insert_with(Instant::now);
                st.reused_terminal = false;
                st.last_error = Some(err.to_string().into());
            }
        }
    }

    async fn acquire_ssh_handle(
        &self,
        host: &Host,
        reuse_active: bool,
        active_handle: Option<Arc<Handle<SshHandler>>>,
    ) -> Result<(Arc<Handle<SshHandler>>, bool), String> {
        if reuse_active
            && let Some(handle) = active_handle
            && !handle.is_closed()
        {
            return Ok((handle, true));
        }

        let jump_hosts = {
            let catalog = self.catalog.read().unwrap();
            resolve_jump_chain(host, |id| catalog.get(id).map(|(h, _)| h))
                .map_err(|err| err.to_string())?
        };

        let mut addr_key = String::new();
        for hop in &jump_hosts {
            addr_key.push_str(&format!("{}@{}:{}->", hop.user, hop.hostname, hop.port));
        }
        addr_key.push_str(&format!("{}@{}:{}", host.user, host.hostname, host.port));

        {
            let pool = self.ssh_pool.lock().await;
            if let Some(existing) = pool.get(&host.id)
                && existing.addr_key == addr_key
                && !existing.handle.is_closed()
            {
                return Ok((existing.handle.clone(), false));
            }
        }

        // 安全检查：跳板链与目标均仅对已信任主机走指纹校验，任一节点未信任都不静默放行，
        // 提示用户先连一次终端确认指纹。
        let capture = Arc::new(Mutex::new(None));
        let mut jump_hops = Vec::with_capacity(jump_hosts.len());
        for hop in jump_hosts {
            let Some(expected_fp) = (self.trust_lookup)(hop.hostname.to_string(), hop.port).await
            else {
                return Err(t!("probe.err_untrusted_host").to_string());
            };
            jump_hops.push(JumpHop {
                host: hop,
                trust: TrustPolicy::Verify {
                    expected: expected_fp,
                    capture: capture.clone(),
                },
            });
        }
        let Some(expected_fp) = (self.trust_lookup)(host.hostname.to_string(), host.port).await
        else {
            return Err(t!("probe.err_untrusted_host").to_string());
        };
        let trust = TrustPolicy::Verify {
            expected: expected_fp,
            capture,
        };

        let session = tokio::time::timeout(
            SSH_DIAL_TIMEOUT,
            SshConnection::connect_session_trusted_via(host, trust, &jump_hops),
        )
        .await
        .map_err(|_| t!("probe.err_dial_timeout").to_string())?
        .map_err(|err| format!("{err:#}"))?;

        let handle = session.handle;
        if self.is_host_monitored(&host.id) {
            self.ssh_pool.lock().await.insert(
                host.id.clone(),
                PooledConn {
                    addr_key,
                    handle: handle.clone(),
                },
            );
        }
        Ok((handle, false))
    }

    async fn poll_due_net_probes(self: &Arc<Self>, cfg: &GlobalProbeConfig) {
        let now = Instant::now();
        let due: Vec<NetProbeTarget> = {
            let map = self.net_probes.lock().unwrap();
            cfg.net_probes
                .iter()
                .filter(|p| p.enabled && !p.target.trim().is_empty())
                .filter(|p| {
                    map.get(&p.id)
                        .and_then(|st| st.last_run)
                        .is_none_or(|last| {
                            now.duration_since(last)
                                >= Duration::from_secs(u64::from(p.clamped_interval_secs()))
                        })
                })
                .cloned()
                .collect()
        };

        for probe_target in due {
            let results = self
                .run_instant_probe(
                    probe_target.kind,
                    probe_target.target.to_string(),
                    probe_target.vantage,
                )
                .await;
            let ok_count = results.iter().filter(|r| r.ok).count();
            let avg_rtt = {
                let rtts: Vec<u32> = results.iter().filter_map(|r| r.rtt_ms).collect();
                (!rtts.is_empty()).then(|| {
                    (rtts.iter().map(|&v| u64::from(v)).sum::<u64>() / rtts.len() as u64) as u32
                })
            };
            let cert_days = results.iter().find_map(|r| r.cert_days_left);
            let slot_state = if results.is_empty() || ok_count == 0 {
                UptimeSlotState::Down
            } else if ok_count < results.len() || avg_rtt.is_some_and(|ms| ms >= 250) {
                UptimeSlotState::Warn
            } else {
                UptimeSlotState::Ok
            };

            let mut map = self.net_probes.lock().unwrap();
            let st = map.entry(probe_target.id.clone()).or_default();
            st.last_run = Some(Instant::now());
            if cert_days.is_some() {
                st.cert_days_left = cert_days;
            }
            let slot = UptimeSlot {
                state: slot_state,
                rtt_ms: avg_rtt,
                time: Local::now().format("%H:%M:%S").to_string().into(),
            };
            if st.bars.len() >= UPTIME_BAR_SLOTS {
                st.bars.pop_front();
            }
            st.bars.push_back(slot);

            for r in &results {
                let entry = st.series.entry(r.vantage_id.clone()).or_insert_with(|| {
                    (r.label.clone(), VecDeque::with_capacity(NET_SERIES_POINTS))
                });
                entry.0 = r.label.clone();
                if entry.1.len() >= NET_SERIES_POINTS {
                    entry.1.pop_front();
                }
                entry.1.push_back(r.rtt_ms.unwrap_or(0));
            }
            st.latest_results = results;
        }
    }

    async fn collect_online_ssh_vantages(
        &self,
        mode: VantageMode,
    ) -> Vec<(
        SharedString,
        SharedString,
        SharedString,
        Arc<Handle<SshHandler>>,
    )> {
        let cfg = self.config();
        let catalog = self.catalog.read().map(|g| g.clone()).unwrap_or_default();
        let active = self
            .active_sessions
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();
        let pool = self.ssh_pool.lock().await;

        let mut out = Vec::new();
        for item in &cfg.hosts {
            let Some((host, group_name)) = catalog.get(&item.host_id) else {
                continue;
            };
            if host.kind != HostKind::Ssh {
                continue;
            }
            let geo = item
                .geo_override
                .clone()
                .unwrap_or_else(|| infer_geo(host, group_name.as_ref(), cfg.policy.auto_geo));
            let matches_region = match mode {
                VantageMode::AllNodes => true,
                VantageMode::LocalOnly => false,
                VantageMode::ApacOnly => matches!(
                    geo.region,
                    winssh_domain::probe::ProbeRegion::Apac | winssh_domain::probe::ProbeRegion::Cn
                ),
                VantageMode::WesternOnly => matches!(
                    geo.region,
                    winssh_domain::probe::ProbeRegion::Eu | winssh_domain::probe::ProbeRegion::Na
                ),
            };
            if !matches_region {
                continue;
            }
            let handle = active
                .get(&host.id)
                .filter(|h| !h.is_closed())
                .cloned()
                .or_else(|| {
                    pool.get(&host.id)
                        .filter(|c| !c.handle.is_closed())
                        .map(|c| c.handle.clone())
                });
            if let Some(handle) = handle {
                let label: SharedString = if geo.city.is_empty() {
                    host.name.clone()
                } else {
                    format!("{} · {}", geo.city, host.name).into()
                };
                out.push((host.id.clone(), geo.country_code.clone(), label, handle));
            }
        }
        out
    }

    fn evaluate_alerts_and_publish(&self) {
        let cfg = self.config();
        let catalog = self.catalog.read().map(|g| g.clone()).unwrap_or_default();

        // 先收集评估输入（不嵌套持两把锁）。
        let node_records: Vec<(
            String,
            String,
            String,
            u32,
            Option<f32>,
            Option<f32>,
            Option<f32>,
            Option<u32>,
            u64,
        )> = {
            let nodes_map = self.nodes.lock().unwrap();
            let now = Instant::now();
            cfg.hosts
                .iter()
                .filter_map(|item| {
                    let (host, group_name) = catalog.get(&item.host_id)?;
                    let geo = item.geo_override.clone().unwrap_or_else(|| {
                        infer_geo(host, group_name.as_ref(), cfg.policy.auto_geo)
                    });
                    let st = nodes_map.get(&item.host_id);
                    let failures = st.map_or(0, |s| s.consecutive_failures);
                    let offline_secs = st
                        .and_then(|s| s.offline_since)
                        .map_or(0, |since| now.duration_since(since).as_secs());
                    let tele = st.and_then(|s| s.last_telemetry.as_ref());
                    Some((
                        host.id.to_string(),
                        host.name.to_string(),
                        geo.city.to_string(),
                        failures,
                        tele.map(|t| t.cpu_percent),
                        tele.map(|t| t.memory_percent()),
                        tele.map(|t| t.disk_percent()),
                        tele.map(|t| t.latency_ms),
                        offline_secs,
                    ))
                })
                .collect()
        };

        let probe_records: Vec<(String, String, String, Option<i64>)> = {
            let probes_map = self.net_probes.lock().unwrap();
            cfg.net_probes
                .iter()
                .map(|p| {
                    let days = probes_map.get(&p.id).and_then(|s| s.cert_days_left);
                    (
                        p.id.to_string(),
                        p.name.to_string(),
                        p.target.to_string(),
                        days,
                    )
                })
                .collect()
        };

        let node_inputs: Vec<NodeAlertInput<'_>> = node_records
            .iter()
            .map(|r| NodeAlertInput {
                host_id: &r.0,
                name: &r.1,
                city: &r.2,
                consecutive_failures: r.3,
                cpu_percent: r.4,
                mem_percent: r.5,
                disk_percent: r.6,
                rtt_ms: r.7,
                offline_secs: r.8,
            })
            .collect();

        let probe_inputs: Vec<NetProbeAlertInput<'_>> = probe_records
            .iter()
            .map(|r| NetProbeAlertInput {
                probe_id: &r.0,
                name: &r.1,
                target: &r.2,
                cert_days_left: r.3,
            })
            .collect();

        if let Ok(mut engine) = self.alerts.lock() {
            let _ = engine.evaluate(
                &cfg.alert_rules,
                &node_inputs,
                &probe_inputs,
                Instant::now(),
            );
        }

        self.rebuild_snapshot();
    }

    fn rebuild_snapshot(&self) {
        let cfg = self.config();
        let catalog = self.catalog.read().map(|g| g.clone()).unwrap_or_default();
        let global_proxy = self.global_proxy_enabled.load(Ordering::Relaxed);

        let (alerts, events, alert_by_node) = {
            let eng = self.alerts.lock().unwrap();
            let list = eng.active_alerts();
            let evs = eng.events();
            let mut by_node: HashMap<SharedString, (AlertSeverity, SharedString)> = HashMap::new();
            for item in &cfg.hosts {
                if let Some(primary) = eng.primary_alert_for_node(item.host_id.as_ref()) {
                    by_node.insert(item.host_id.clone(), primary);
                }
            }
            (list, evs, by_node)
        };

        let nodes_snap: Vec<ProbeNodeSnapshot> = {
            let nodes_map = self.nodes.lock().unwrap();
            cfg.hosts
                .iter()
                .filter_map(|item| {
                    let (host, group_name) = catalog.get(&item.host_id)?;
                    let geo = item.geo_override.clone().unwrap_or_else(|| {
                        infer_geo(host, group_name.as_ref(), cfg.policy.auto_geo)
                    });
                    let link_kind = ProbeLinkKind::from_host(host, global_proxy);
                    let st = nodes_map.get(&item.host_id);
                    let tele = st.and_then(|s| s.last_telemetry.as_ref());
                    let failures = st.map_or(0, |s| s.consecutive_failures);
                    let primary_alert = alert_by_node.get(&item.host_id);

                    let status = if st.is_none() || (st.is_some_and(|s| s.total_checks == 0)) {
                        NodeStatus::Pending
                    } else if failures >= 1 && tele.is_none() || failures >= 3 {
                        NodeStatus::Offline
                    } else if primary_alert.is_some() {
                        NodeStatus::Warn
                    } else {
                        NodeStatus::Online
                    };

                    let loss_percent = st.map_or(0., |s| {
                        if s.total_checks == 0 {
                            0.
                        } else {
                            (s.failed_checks as f32 / s.total_checks as f32 * 100.).clamp(0., 100.)
                        }
                    });

                    let alert_reason = primary_alert
                        .map(|(_, msg)| msg.clone())
                        .or_else(|| st.and_then(|s| s.last_error.clone()));

                    let mut sysinfo = st.and_then(|s| s.sysinfo.clone()).unwrap_or_default();
                    if sysinfo.os.is_empty() && !host.platform.is_empty() {
                        sysinfo.os = host.platform.clone();
                    }

                    Some(ProbeNodeSnapshot {
                        host_id: host.id.clone(),
                        name: host.name.clone(),
                        hostname: host.hostname.clone(),
                        port: host.port,
                        group_name: group_name.clone(),
                        link_kind,
                        geo,
                        status,
                        sysinfo,
                        cpu_percent: tele.map_or(0., |t| t.cpu_percent),
                        cpu_per_core: tele.map_or_else(Vec::new, |t| t.cpu_per_core.clone()),
                        mem_percent: tele.map_or(0., |t| t.memory_percent()),
                        mem_used_gb: tele.map_or(0., |t| t.memory_used_gb),
                        mem_total_gb: tele.map_or(0., |t| t.memory_total_gb),
                        disk_percent: tele.map_or(0., |t| t.disk_percent()),
                        disk_used_gb: tele.map_or(0., |t| t.disk_used_gb),
                        disk_total_gb: tele.map_or(0., |t| t.disk_total_gb),
                        load_avg: tele.map_or([0.; 3], |t| t.load_avg),
                        net_in_kbps: tele.map_or(0., |t| t.net_in_kbps),
                        net_out_kbps: tele.map_or(0., |t| t.net_out_kbps),
                        boot_rx_bytes: st.map_or(0, |s| s.boot_rx_bytes),
                        boot_tx_bytes: st.map_or(0, |s| s.boot_tx_bytes),
                        rtt_ms: if status == NodeStatus::Offline {
                            None
                        } else {
                            tele.map(|t| t.latency_ms)
                        },
                        loss_percent,
                        uptime: tele
                            .map(|t| t.uptime.clone())
                            .unwrap_or_else(|| SharedString::from("—")),
                        cpu_history: tele.map_or_else(Vec::new, |t| t.cpu_history.clone()),
                        mem_history: tele.map_or_else(Vec::new, |t| t.memory_history.clone()),
                        net_in_history: st
                            .map(|s| s.net_in_history.iter().copied().collect())
                            .unwrap_or_default(),
                        net_out_history: st
                            .map(|s| s.net_out_history.iter().copied().collect())
                            .unwrap_or_default(),
                        rtt_history: tele.map_or_else(Vec::new, |t| t.latency_history.clone()),
                        reused_terminal: st.is_some_and(|s| s.reused_terminal),
                        alert_reason,
                        last_error: st.and_then(|s| s.last_error.clone()),
                    })
                })
                .collect()
        };

        let net_probes_snap: Vec<NetProbeSnapshot> = {
            let map = self.net_probes.lock().unwrap();
            cfg.net_probes
                .iter()
                .map(|target| {
                    let st = map.get(&target.id);
                    let bars: Vec<UptimeSlot> = st
                        .map(|s| s.bars.iter().cloned().collect())
                        .unwrap_or_default();
                    let ok_bars = bars
                        .iter()
                        .filter(|b| b.state != UptimeSlotState::Down)
                        .count();
                    let uptime_percent = if bars.is_empty() {
                        100.0
                    } else {
                        ok_bars as f32 / bars.len() as f32 * 100.0
                    };
                    let status = match bars.last().map(|b| b.state) {
                        None => NodeStatus::Pending,
                        Some(UptimeSlotState::Ok) => NodeStatus::Online,
                        Some(UptimeSlotState::Warn) => NodeStatus::Warn,
                        Some(UptimeSlotState::Down) => NodeStatus::Offline,
                    };
                    let avg_rtt_ms = {
                        let rtts: Vec<u32> = bars.iter().filter_map(|b| b.rtt_ms).collect();
                        (!rtts.is_empty()).then(|| {
                            (rtts.iter().map(|&v| u64::from(v)).sum::<u64>() / rtts.len() as u64)
                                as u32
                        })
                    };
                    let mut series: Vec<VantageLatencySeries> = st
                        .map(|s| {
                            s.series
                                .iter()
                                .map(|(id, (label, pts))| VantageLatencySeries {
                                    vantage_id: id.clone(),
                                    label: label.clone(),
                                    points: pts.iter().copied().collect(),
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    series.sort_by(|a, b| a.vantage_id.cmp(&b.vantage_id));
                    let latest_results = st.map(|s| s.latest_results.clone()).unwrap_or_default();
                    NetProbeSnapshot {
                        target: target.clone(),
                        status,
                        uptime_percent,
                        avg_rtt_ms,
                        cert_days_left: st.and_then(|s| s.cert_days_left),
                        vantage_count: latest_results.len().max(1),
                        bars,
                        series,
                        latest_results,
                    }
                })
                .collect()
        };

        let ver = self.version.fetch_add(1, Ordering::SeqCst) + 1;
        let next = Arc::new(GlobalProbeSnapshot {
            version: ver,
            running: self.running.load(Ordering::Relaxed),
            last_sync_time: Local::now().format("%H:%M:%S").to_string().into(),
            local_geo: cfg.local_geo,
            nodes: nodes_snap,
            net_probes: net_probes_snap,
            alerts,
            events,
        });

        if let Ok(mut slot) = self.snapshot.write() {
            *slot = next;
        }
        let _ = self.tx.send(ver);
    }
}

async fn probe_tcp_rtt(host: &str, port: u16) -> Option<u32> {
    if host.trim().is_empty() || port == 0 {
        return None;
    }
    let started = Instant::now();
    match tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::TcpStream::connect((host, port)),
    )
    .await
    {
        Ok(Ok(_)) => Some((started.elapsed().as_millis().min(u32::MAX as u128) as u32).max(1)),
        _ => None,
    }
}

fn push_ring(ring: &mut VecDeque<f32>, value: f32, cap: usize) {
    let cap = cap.max(1);
    while ring.len() >= cap {
        ring.pop_front();
    }
    ring.push_back(value);
}

#[cfg(test)]
#[path = "tests/pool.rs"]
mod tests;
