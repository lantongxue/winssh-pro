//! 全球监测（探针）后端：纯本机主机库零侵入复用采集、全球多点拨测与本地阈值告警。
//!
//! 依赖方向严格向下：仅依赖 `winssh-domain`、`winssh-monitor`、`winssh-ssh`、
//! `winssh-proxy`，不触碰数据库、服务层或界面层。

rust_i18n::i18n!("../../locales", fallback = "en");
const _: &str = include_str!("../../../locales/app.yml");

pub mod alerts;
pub mod geo;
pub mod net_probe;
pub mod pool;
pub mod sysinfo;

pub use alerts::{ActiveAlert, AlertEngine, AlertSeverity, ProbeEvent};
pub use geo::{infer_geo, preset_cities};
pub use net_probe::{
    VantageProbeResult, build_remote_probe_script, cert_days_left_from_der, normalize_https_url,
    parse_host_port, parse_ping_rtt_ms, parse_remote_probe_output, probe_local, probe_via_ssh,
};
pub use pool::{
    GlobalProbeSnapshot, NET_SERIES_POINTS, NetProbeSnapshot, NodeStatus, ProbeNodeSnapshot,
    ProbeRuntime, TrustLookup, UPTIME_BAR_SLOTS, UptimeSlot, UptimeSlotState,
    VantageLatencySeries,
};
pub use sysinfo::{HostSysInfo, SYSINFO_SCRIPT, parse_sysinfo};
