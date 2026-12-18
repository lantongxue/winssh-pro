//! 单进程详情的采集脚本、解析器与趋势累加器。
//!
//! 职责边界与整机采集（[`super::probe`] / [`super::sample`] / [`super::collector`]）
//! 相同：这一层没有 I/O，只做三件纯函数工作：
//!
//! 1. [`detail_script`]：拼出面向单个 PID 的 POSIX sh 采集脚本，尽量从 `/proc/<pid>`
//!    内核 ABI 拿全量事实，仅在需要元数据时补调 `systemctl show` / `docker inspect` /
//!    `podman inspect` / `ss`；
//! 2. [`parse_detail`]：把脚本输出拆段解析成 [`ProcessDetailProbe`]（可逐段单测，
//!    挡住不同 Linux 发行版、BusyBox/Alpine、cgroup v1/v2、无权限读取等差异）；
//! 3. [`ProcessDetailCollector`]：按次吸收采样，合并静态元数据与实时读数，计算 CPU%
//!    与磁盘 I/O 速率，并维护给趋势图用的历史曲线。

use std::collections::VecDeque;

use anyhow::{Result, bail};
use gpui_kit::SharedString;
use rust_i18n::t;

use super::{
    collector::HISTORY_LEN,
    probe::{SECTION_END, SECTION_PREFIX, SPLIT},
    sample::split_sections,
};

/// 两次单进程采样间隔超过这么久就不再相减算 CPU% 与 I/O 速率（抽屉暂停过、
/// 或者对端卡顿过，中间一大段的平均值会失真）。
const MAX_DELTA_SECS: f64 = 30.;

/// 趋势曲线上的一个采样点：同时服务 `MonitorCollector` 的后台预热与
/// `ProcessDetailCollector` 的实时轮询。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProcessTrendPoint {
    /// CPU 占用百分比（单核满载 100%，与 `top` 口径一致）。
    pub cpu_percent: f32,
    /// 常驻内存占整机物理内存的百分比。
    pub mem_percent: f32,
    /// 常驻内存大小（KiB）。
    pub rss_kb: u64,
    /// 磁盘读取速率（KB/s），仅详情页采样且可读 `/proc/<pid>/io` 时有值。
    pub io_read_kbps: Option<f32>,
    /// 磁盘写入速率（KB/s），仅详情页采样且可读 `/proc/<pid>/io` 时有值。
    pub io_write_kbps: Option<f32>,
}

/// `/proc/<pid>/stat` 第 3 字段的进程状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessState {
    Running,
    Sleeping,
    DiskSleep,
    Zombie,
    Stopped,
    Idle,
    Dead,
    Unknown(char),
}

impl ProcessState {
    pub fn from_code(code: &str) -> Self {
        match code.trim().chars().next() {
            Some('R') => Self::Running,
            Some('S') => Self::Sleeping,
            Some('D') => Self::DiskSleep,
            Some('Z') => Self::Zombie,
            Some('T' | 't') => Self::Stopped,
            Some('I') => Self::Idle,
            Some('X' | 'x') => Self::Dead,
            Some(c) => Self::Unknown(c),
            None => Self::Unknown('?'),
        }
    }

    pub fn code(self) -> char {
        match self {
            Self::Running => 'R',
            Self::Sleeping => 'S',
            Self::DiskSleep => 'D',
            Self::Zombie => 'Z',
            Self::Stopped => 'T',
            Self::Idle => 'I',
            Self::Dead => 'X',
            Self::Unknown(c) => c,
        }
    }
}

/// 读取 `/proc/<pid>/{cwd,exe,root}` 这类符号链接的结果。
///
/// 非 root 用户看其它用户的进程时，符号链接本身存在但 `readlink` 会 `EACCES`；
/// 把它与"没有/不可用"分开，界面上才能告诉用户"需要权限"而不是留一片空白。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum PathRead {
    Available(SharedString),
    PermissionDenied,
    #[default]
    Unavailable,
}

impl PathRead {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Available(path) => Some(path.as_str()),
            Self::PermissionDenied | Self::Unavailable => None,
        }
    }
}

/// 进程所属容器运行时。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerRuntime {
    Docker,
    Containerd,
    Podman,
    Crio,
    Kubernetes,
    Lxc,
    Unknown,
}

impl ContainerRuntime {
    pub fn label(self) -> &'static str {
        match self {
            Self::Docker => "Docker",
            Self::Containerd => "containerd",
            Self::Podman => "Podman",
            Self::Crio => "CRI-O",
            Self::Kubernetes => "Kubernetes",
            Self::Lxc => "LXC",
            Self::Unknown => "Container",
        }
    }
}

/// 进程所属容器信息：从 `/proc/<pid>/cgroup` 识别，并在宿主机具备对应 CLI 时补全名称/镜像/Compose 标签。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessContainerInfo {
    pub runtime: ContainerRuntime,
    /// 完整容器 ID（通常是 64 位十六进制；LXC 为容器名）。
    pub id: SharedString,
    /// 展示用短 ID（前 12 位）。
    pub short_id: SharedString,
    /// 容器名称（已去掉前导 `/`）。
    pub name: Option<SharedString>,
    /// 容器镜像。
    pub image: Option<SharedString>,
    /// 容器运行状态（例如 `running`）。
    pub status: Option<SharedString>,
    /// Docker Compose 项目名。
    pub compose_project: Option<SharedString>,
    /// Docker Compose 服务名。
    pub compose_service: Option<SharedString>,
    /// 容器镜像/配置里的 WorkingDir。
    pub working_dir: Option<SharedString>,
    /// Kubernetes Pod UID（从 `kubepods` cgroup 路径解析）。
    pub pod_uid: Option<SharedString>,
}

/// 进程所属 systemd 服务或作用域。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessServiceInfo {
    /// 单元名称，例如 `nginx.service`、`session-42.scope`。
    pub unit: SharedString,
    /// 所属 slice，例如 `system.slice`、`user-1000.slice`。
    pub slice: Option<SharedString>,
    /// 是否为用户级 systemd 单元（位于 `user@<uid>.service` 之下）。
    pub user_unit: bool,
    /// `systemctl show` 返回的单元描述。
    pub description: Option<SharedString>,
    /// `ActiveState`，例如 `active`、`activating`、`failed`。
    pub active_state: Option<SharedString>,
    /// `SubState`，例如 `running`、`listening`。
    pub sub_state: Option<SharedString>,
    /// `UnitFileState`，例如 `enabled`、`static`、`disabled`。
    pub enabled_state: Option<SharedString>,
    /// 单元定义文件路径，例如 `/lib/systemd/system/nginx.service`。
    pub fragment_path: Option<SharedString>,
    /// 该服务的主进程 PID。
    pub main_pid: Option<u32>,
}

/// 进程内存细分（单位 KiB）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessMemoryInfo {
    pub rss_kb: u64,
    pub vmsize_kb: u64,
    pub swap_kb: u64,
    pub rss_anon_kb: Option<u64>,
    pub rss_file_kb: Option<u64>,
    pub rss_shmem_kb: Option<u64>,
    pub system_total_kb: u64,
}

impl ProcessMemoryInfo {
    pub fn percent(&self) -> f32 {
        if self.system_total_kb == 0 {
            return 0.;
        }
        (self.rss_kb as f64 / self.system_total_kb as f64 * 100.).clamp(0., 100.) as f32
    }
}

/// `/proc/<pid>/io` 原始累计字节数。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProcessIoInfo {
    /// 实际从存储层读出的字节数（`read_bytes`）。
    pub read_bytes: u64,
    /// 实际写入存储层的字节数（`write_bytes`）。
    pub write_bytes: u64,
    /// 含页缓存的总读字节数（`rchar`）。
    pub rchar: u64,
    /// 含页缓存的总写字节数（`wchar`）。
    pub wchar: u64,
}

/// 进程正在监听的网络端口。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessPort {
    pub protocol: SharedString,
    pub local_address: SharedString,
}

/// 可快捷打开的相关目录类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelatedDirectoryKind {
    WorkingDir,
    ExecutableDir,
    ServiceUnitDir,
    RootDir,
}

/// 进程相关的可快捷打开目录条目。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelatedDirectory {
    pub kind: RelatedDirectoryKind,
    pub path: SharedString,
    /// 若目录由文件路径推导（如可执行文件或 systemd 单元文件），记下原文件路径。
    pub source_file: Option<SharedString>,
}

/// 单次 `/proc/<pid>/stat` 原始解析结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcStatSnapshot {
    pub pid: u32,
    pub comm: SharedString,
    pub state: char,
    pub ppid: u32,
    pub utime: u64,
    pub stime: u64,
    pub priority: i32,
    pub nice: i32,
    pub threads: u32,
    pub start_ticks: u64,
    pub vsize_bytes: u64,
    pub rss_pages: u64,
}

impl ProcStatSnapshot {
    pub fn cpu_ticks(&self) -> u64 {
        self.utime.saturating_add(self.stime)
    }
}

/// 单次采集得到的原始进程详情样本。
#[derive(Clone, Debug)]
pub struct ProcessDetailSample {
    pub clock_ticks: f64,
    pub page_kb: u64,
    pub uptime_secs: f64,
    pub window_secs: f64,
    pub boot_epoch_secs: Option<i64>,
    pub mem_total_kb: u64,
    pub stat: ProcStatSnapshot,
    pub stat_after: Option<ProcStatSnapshot>,
    pub name: Option<SharedString>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub user: Option<SharedString>,
    pub group: Option<SharedString>,
    pub parent_name: Option<SharedString>,
    pub memory: ProcessMemoryInfo,
    pub io: Option<ProcessIoInfo>,
    pub open_fds: Option<u64>,
    pub fd_soft_limit: Option<SharedString>,
    pub fd_hard_limit: Option<SharedString>,
    pub cwd: PathRead,
    pub exe: PathRead,
    pub exe_deleted: bool,
    pub root: PathRead,
    pub args: Option<Vec<SharedString>>,
    pub container: Option<ProcessContainerInfo>,
    pub service: Option<ProcessServiceInfo>,
    pub cgroup_path: Option<SharedString>,
    pub inside_container_host: bool,
    pub listening_ports: Option<Vec<ProcessPort>>,
    pub has_metadata: bool,
}

/// 解析一次单进程采集脚本的结果。
#[derive(Clone, Debug)]
pub enum ProcessDetailProbe {
    Alive(Box<ProcessDetailSample>),
    /// `/proc/<pid>` 已不存在（进程已退出）。
    Missing,
}

/// 面向界面的进程详情快照。
#[derive(Clone, Debug)]
pub struct ProcessDetail {
    pub pid: u32,
    pub ppid: u32,
    pub parent_name: Option<SharedString>,
    pub name: SharedString,
    pub state: ProcessState,
    pub user: SharedString,
    pub group: Option<SharedString>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub args: Vec<SharedString>,
    pub command_line: SharedString,
    pub cwd: PathRead,
    pub exe: PathRead,
    pub exe_deleted: bool,
    pub root: PathRead,
    pub threads: u32,
    pub nice: i32,
    pub priority: i32,
    pub open_fds: Option<u64>,
    pub fd_soft_limit: Option<SharedString>,
    pub fd_hard_limit: Option<SharedString>,
    pub elapsed_secs: Option<f64>,
    pub start_epoch_secs: Option<i64>,
    pub total_cpu_secs: f64,
    pub cpu_percent: f32,
    pub mem_percent: f32,
    pub memory: ProcessMemoryInfo,
    pub io: Option<ProcessIoInfo>,
    pub io_read_kbps: Option<f32>,
    pub io_write_kbps: Option<f32>,
    pub container: Option<ProcessContainerInfo>,
    pub service: Option<ProcessServiceInfo>,
    pub cgroup_path: Option<SharedString>,
    pub inside_container_host: bool,
    pub listening_ports: Vec<ProcessPort>,
    pub trend: Vec<ProcessTrendPoint>,
}

impl ProcessDetail {
    /// 汇总该进程相关的可快捷打开目录（按优先级：工作目录 → 可执行文件目录 → 服务配置目录 → 非根 Root）。
    pub fn related_directories(&self) -> Vec<RelatedDirectory> {
        let mut dirs = Vec::new();
        if let PathRead::Available(cwd) = &self.cwd {
            dirs.push(RelatedDirectory {
                kind: RelatedDirectoryKind::WorkingDir,
                path: cwd.clone(),
                source_file: None,
            });
        }
        if let PathRead::Available(exe) = &self.exe
            && let Some(parent) = parent_dir(exe.as_str())
        {
            dirs.push(RelatedDirectory {
                kind: RelatedDirectoryKind::ExecutableDir,
                path: SharedString::from(parent),
                source_file: Some(exe.clone()),
            });
        }
        if let Some(service) = &self.service
            && let Some(fragment) = &service.fragment_path
            && let Some(parent) = parent_dir(fragment.as_str())
        {
            dirs.push(RelatedDirectory {
                kind: RelatedDirectoryKind::ServiceUnitDir,
                path: SharedString::from(parent),
                source_file: Some(fragment.clone()),
            });
        }
        if let PathRead::Available(root) = &self.root
            && root.as_str() != "/"
        {
            dirs.push(RelatedDirectory {
                kind: RelatedDirectoryKind::RootDir,
                path: root.clone(),
                source_file: None,
            });
        }
        dirs
    }
}

/// 一次详情轮询经累加器处理后的输出。
#[derive(Clone, Debug)]
pub enum ProcessDetailUpdate {
    Alive(Box<ProcessDetail>),
    Exited,
}

#[derive(Clone, Debug)]
struct CachedMetadata {
    user: Option<SharedString>,
    group: Option<SharedString>,
    parent_name: Option<SharedString>,
    exe: PathRead,
    exe_deleted: bool,
    root: PathRead,
    args: Vec<SharedString>,
    fd_soft_limit: Option<SharedString>,
    fd_hard_limit: Option<SharedString>,
    container: Option<ProcessContainerInfo>,
    service: Option<ProcessServiceInfo>,
    cgroup_path: Option<SharedString>,
    inside_container_host: bool,
    listening_ports: Vec<ProcessPort>,
}

/// 单进程详情的累加器：持有前一次累计计数、静态元数据缓存与资源趋势队列。
pub struct ProcessDetailCollector {
    fallback_user: SharedString,
    fallback_command: SharedString,
    last_cpu: f32,
    start_ticks: Option<u64>,
    previous_cpu: Option<(u64, f64)>,
    previous_io: Option<(u64, u64, f64)>,
    metadata: Option<CachedMetadata>,
    trend: VecDeque<ProcessTrendPoint>,
}

impl ProcessDetailCollector {
    /// 创建一个累加器。可由主监控列表传入初始的用户名、命令行、当前 CPU% 以及
    /// `MonitorCollector` 已攒好的历史趋势，让详情抽屉一打开就有连贯曲线。
    pub fn new(
        fallback_user: impl Into<SharedString>,
        fallback_command: impl Into<SharedString>,
        initial_cpu: f32,
        seeded_trend: Vec<ProcessTrendPoint>,
    ) -> Self {
        let mut trend = VecDeque::with_capacity(HISTORY_LEN);
        let skip = seeded_trend.len().saturating_sub(HISTORY_LEN);
        trend.extend(seeded_trend.into_iter().skip(skip));
        Self {
            fallback_user: fallback_user.into(),
            fallback_command: fallback_command.into(),
            last_cpu: initial_cpu,
            start_ticks: None,
            previous_cpu: None,
            previous_io: None,
            metadata: None,
            trend,
        }
    }

    /// 是否需要完整采集一次元数据（首次，或检测到 PID 被系统复用后）。
    pub fn needs_metadata(&self) -> bool {
        self.metadata.is_none()
    }

    /// 吸收一次采集结果，产出最新详情快照。
    pub fn ingest(&mut self, probe: ProcessDetailProbe) -> ProcessDetailUpdate {
        let ProcessDetailProbe::Alive(sample) = probe else {
            return ProcessDetailUpdate::Exited;
        };

        // `starttime` 变了说明旧进程已退出、同一 PID 被内核复给了新进程：
        // 之前的计数器与曲线全部作废。
        if let Some(prev_start) = self.start_ticks
            && prev_start != sample.stat.start_ticks
        {
            self.previous_cpu = None;
            self.previous_io = None;
            self.metadata = None;
            self.trend.clear();
        }
        self.start_ticks = Some(sample.stat.start_ticks);

        if sample.has_metadata {
            self.metadata = Some(CachedMetadata {
                user: sample.user.clone(),
                group: sample.group.clone(),
                parent_name: sample.parent_name.clone(),
                exe: sample.exe.clone(),
                exe_deleted: sample.exe_deleted,
                root: sample.root.clone(),
                args: sample.args.clone().unwrap_or_default(),
                fd_soft_limit: sample.fd_soft_limit.clone(),
                fd_hard_limit: sample.fd_hard_limit.clone(),
                container: sample.container.clone(),
                service: sample.service.clone(),
                cgroup_path: sample.cgroup_path.clone(),
                inside_container_host: sample.inside_container_host,
                listening_ports: sample.listening_ports.clone().unwrap_or_default(),
            });
        }

        let latest_stat = sample.stat_after.as_ref().unwrap_or(&sample.stat);
        let cpu_percent = self.compute_cpu(&sample, latest_stat);
        let (io_read_kbps, io_write_kbps) = self.compute_io_rates(&sample);

        let mem_percent = sample.memory.percent();
        let point = ProcessTrendPoint {
            cpu_percent,
            mem_percent,
            rss_kb: sample.memory.rss_kb,
            io_read_kbps,
            io_write_kbps,
        };
        if self.trend.len() >= HISTORY_LEN {
            self.trend.pop_front();
        }
        self.trend.push_back(point);

        let hz = if sample.clock_ticks > 0. {
            sample.clock_ticks
        } else {
            100.
        };
        let start_after_boot_secs = latest_stat.start_ticks as f64 / hz;
        let elapsed_secs =
            (sample.uptime_secs > 0.).then(|| (sample.uptime_secs - start_after_boot_secs).max(0.));
        let start_epoch_secs = sample
            .boot_epoch_secs
            .map(|btime| btime.saturating_add(start_after_boot_secs.round() as i64));
        let total_cpu_secs = latest_stat.cpu_ticks() as f64 / hz;

        let name = sample
            .name
            .clone()
            .filter(|s| !s.is_empty())
            .or_else(|| (!latest_stat.comm.is_empty()).then(|| latest_stat.comm.clone()))
            .unwrap_or_else(|| SharedString::from("-"));

        let cached = self.metadata.as_ref();
        let user = sample
            .user
            .clone()
            .or_else(|| cached.and_then(|m| m.user.clone()))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.fallback_user.clone());
        let group = sample
            .group
            .clone()
            .or_else(|| cached.and_then(|m| m.group.clone()));
        let parent_name = sample
            .parent_name
            .clone()
            .or_else(|| cached.and_then(|m| m.parent_name.clone()));
        let exe = if sample.has_metadata {
            sample.exe.clone()
        } else {
            cached.map_or(PathRead::Unavailable, |m| m.exe.clone())
        };
        let exe_deleted = if sample.has_metadata {
            sample.exe_deleted
        } else {
            cached.is_some_and(|m| m.exe_deleted)
        };
        let root = if sample.has_metadata {
            sample.root.clone()
        } else {
            cached.map_or(PathRead::Unavailable, |m| m.root.clone())
        };
        let args = sample
            .args
            .clone()
            .or_else(|| cached.map(|m| m.args.clone()))
            .unwrap_or_default();
        let command_line = if !args.is_empty() {
            format_command_line(&args, name.as_str())
        } else if !self.fallback_command.is_empty() && !sample.has_metadata {
            self.fallback_command.clone()
        } else {
            format_command_line(&args, name.as_str())
        };

        let detail = ProcessDetail {
            pid: latest_stat.pid,
            ppid: latest_stat.ppid,
            parent_name,
            name,
            state: ProcessState::from_code(&latest_stat.state.to_string()),
            user,
            group,
            uid: sample.uid,
            gid: sample.gid,
            args,
            command_line,
            cwd: sample.cwd,
            exe,
            exe_deleted,
            root,
            threads: latest_stat.threads,
            nice: latest_stat.nice,
            priority: latest_stat.priority,
            open_fds: sample.open_fds,
            fd_soft_limit: sample
                .fd_soft_limit
                .or_else(|| cached.and_then(|m| m.fd_soft_limit.clone())),
            fd_hard_limit: sample
                .fd_hard_limit
                .or_else(|| cached.and_then(|m| m.fd_hard_limit.clone())),
            elapsed_secs,
            start_epoch_secs,
            total_cpu_secs,
            cpu_percent,
            mem_percent,
            memory: sample.memory,
            io: sample.io,
            io_read_kbps,
            io_write_kbps,
            container: sample
                .container
                .or_else(|| cached.and_then(|m| m.container.clone())),
            service: sample
                .service
                .or_else(|| cached.and_then(|m| m.service.clone())),
            cgroup_path: sample
                .cgroup_path
                .or_else(|| cached.and_then(|m| m.cgroup_path.clone())),
            inside_container_host: sample.inside_container_host
                || cached.is_some_and(|m| m.inside_container_host),
            listening_ports: sample
                .listening_ports
                .or_else(|| cached.map(|m| m.listening_ports.clone()))
                .unwrap_or_default(),
            trend: self.trend.iter().copied().collect(),
        };

        ProcessDetailUpdate::Alive(Box::new(detail))
    }

    fn compute_cpu(&mut self, sample: &ProcessDetailSample, latest: &ProcStatSnapshot) -> f32 {
        let hz = if sample.clock_ticks > 0. {
            sample.clock_ticks
        } else {
            100.
        };
        let computed = if let Some(after) = sample.stat_after.as_ref()
            && sample.window_secs > 0.02
        {
            let dticks = after.cpu_ticks().saturating_sub(sample.stat.cpu_ticks());
            Some((dticks as f64 * 100. / (hz * sample.window_secs)) as f32)
        } else if let Some((prev_ticks, prev_uptime)) = self.previous_cpu {
            let elapsed = sample.uptime_secs - prev_uptime;
            if elapsed > 0.05 && elapsed <= MAX_DELTA_SECS {
                let dticks = latest.cpu_ticks().saturating_sub(prev_ticks);
                Some((dticks as f64 * 100. / (hz * elapsed)) as f32)
            } else {
                None
            }
        } else {
            None
        };

        self.previous_cpu = Some((latest.cpu_ticks(), sample.uptime_secs));

        if let Some(pct) = computed {
            let rounded = (pct.max(0.) * 10.).round() / 10.;
            self.last_cpu = rounded;
            rounded
        } else {
            self.last_cpu
        }
    }

    fn compute_io_rates(&mut self, sample: &ProcessDetailSample) -> (Option<f32>, Option<f32>) {
        let Some(io) = sample.io else {
            self.previous_io = None;
            return (None, None);
        };
        let rates = match self.previous_io {
            Some((prev_r, prev_w, prev_uptime)) => {
                let elapsed = sample.uptime_secs - prev_uptime;
                if elapsed > 0.05 && elapsed <= MAX_DELTA_SECS {
                    let r_kbps = io
                        .read_bytes
                        .checked_sub(prev_r)
                        .map_or(0., |d| (d as f64 / 1024. / elapsed) as f32);
                    let w_kbps = io
                        .write_bytes
                        .checked_sub(prev_w)
                        .map_or(0., |d| (d as f64 / 1024. / elapsed) as f32);
                    (Some(r_kbps), Some(w_kbps))
                } else {
                    (None, None)
                }
            }
            None => (None, None),
        };
        self.previous_io = Some((io.read_bytes, io.write_bytes, sample.uptime_secs));
        rates
    }
}

/// 拼出单进程详情的 POSIX sh 采集脚本。
///
/// - `with_metadata`：首次打开与手动刷新时为真，补采 `cmdline`、`exe`、`root`、`cgroup`、
///   `limits`、`user`、父进程、`systemctl show`、`docker/podman inspect` 与 `ss` 监听端口；
///   周期刷新时为假，只采轻量实时指标，把远端 CPU 压到最低。
/// - `with_window`：当调用方手里还没有现成的初始 CPU%（例如从父进程链接跳转）时为真，
///   在远端睡 0.25s 采两次 `stat` 立即算出实时 CPU%。
pub fn detail_script(pid: u32, with_metadata: bool, with_window: bool) -> String {
    let mut script = String::with_capacity(if with_metadata { 3072 } else { 1280 });
    script.push_str(DETAIL_PRELUDE);
    script.push_str("pid=");
    script.push_str(&pid.to_string());
    script.push('\n');
    script.push_str(DETAIL_CHECK_EXISTS);

    if with_window {
        script.push_str(DETAIL_WINDOW);
    }

    script.push_str(DETAIL_CORE);

    if with_metadata {
        script.push_str(DETAIL_METADATA);
    }

    script.push_str("echo '");
    script.push_str(SECTION_PREFIX);
    script.push_str(SECTION_END);
    script.push_str("'\n");
    script
}

const DETAIL_PRELUDE: &str = "\
LC_ALL=C
export LC_ALL
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:$PATH
export PATH
";

const DETAIL_CHECK_EXISTS: &str = "\
if [ ! -d \"/proc/$pid\" ]; then
  echo '##missing'
  echo '##end'
  exit 0
fi
hz=$(getconf CLK_TCK 2>/dev/null)
case \"$hz\" in ''|*[!0-9]*) hz=100 ;; esac
pg=$(getconf PAGESIZE 2>/dev/null)
case \"$pg\" in ''|*[!0-9]*) pg=4096 ;; esac
pgkb=$((pg / 1024))
u1=$(cut -d' ' -f1 /proc/uptime 2>/dev/null)
s1=$(cat \"/proc/$pid/stat\" 2>/dev/null)
if [ -z \"$s1\" ]; then
  echo '##missing'
  echo '##end'
  exit 0
fi
";

const DETAIL_WINDOW: &str = "\
sleep 0.25 2>/dev/null || sleep 1
u2=$(cut -d' ' -f1 /proc/uptime 2>/dev/null)
s2=$(cat \"/proc/$pid/stat\" 2>/dev/null)
";

const DETAIL_CORE: &str = "\
echo '##hz'
echo \"$hz $pgkb\"
echo '##window'
echo \"$u1 ${u2:-$u1}\"
echo '##uptime'
cat /proc/uptime 2>/dev/null
echo '##btime'
awk '/^btime / { print $2; exit }' /proc/stat 2>/dev/null
echo '##memtotal'
awk '/^MemTotal:/ { print $2; exit }' /proc/meminfo 2>/dev/null
echo '##stat'
printf '%s\\n' \"$s1\"
echo '@@'
printf '%s\\n' \"$s2\"
echo '##status'
grep -E '^(Name|State|PPid|Uid|Gid|Threads|VmSize|VmRSS|VmSwap|RssAnon|RssFile|RssShmem):' \"/proc/$pid/status\" 2>/dev/null
echo '##io'
cat \"/proc/$pid/io\" 2>/dev/null
echo '##fd'
if [ -r \"/proc/$pid/fd\" ]; then
  ls -1 \"/proc/$pid/fd\" 2>/dev/null | wc -l
elif [ -d \"/proc/$pid/fd\" ]; then
  echo 'denied'
fi
echo '##cwd'
if cwd=$(readlink \"/proc/$pid/cwd\" 2>/dev/null) && [ -n \"$cwd\" ]; then
  printf 'ok:%s\\n' \"$cwd\"
elif [ -L \"/proc/$pid/cwd\" ]; then
  echo 'denied'
fi
";

/// 静态元数据段：仅首次打开与手动刷新时执行。
///
/// 特别注意 awk 兼容性：Debian/Ubuntu 默认的 `mawk` 不稳定支持 `{64}` 量词正则，
/// 因此识别 64 位容器 ID 改用 `split` + `length == 64` + 字符集校验，通吃 mawk / gawk / BusyBox awk。
const DETAIL_METADATA: &str = "\
echo '##meta'
echo '1'
echo '##exe'
if exe=$(readlink \"/proc/$pid/exe\" 2>/dev/null) && [ -n \"$exe\" ]; then
  printf 'ok:%s\\n' \"$exe\"
elif [ -L \"/proc/$pid/exe\" ]; then
  echo 'denied'
fi
echo '##root'
if rt=$(readlink \"/proc/$pid/root\" 2>/dev/null) && [ -n \"$rt\" ]; then
  printf 'ok:%s\\n' \"$rt\"
elif [ -L \"/proc/$pid/root\" ]; then
  echo 'denied'
fi
echo '##cmdline'
tr '\\n\\r\\000' '  \\037' < \"/proc/$pid/cmdline\" 2>/dev/null
echo
echo '##limits'
grep '^Max open files' \"/proc/$pid/limits\" 2>/dev/null
echo '##user'
u=$(ps -p \"$pid\" -o user=,group= 2>/dev/null)
if [ -n \"$u\" ]; then
  printf '%s\\n' \"$u\"
else
  uid=$(awk '/^Uid:/ { print $2; exit }' \"/proc/$pid/status\" 2>/dev/null)
  gid=$(awk '/^Gid:/ { print $2; exit }' \"/proc/$pid/status\" 2>/dev/null)
  un=$(awk -F: -v id=\"$uid\" '$3 == id { print $1; exit }' /etc/passwd 2>/dev/null)
  gn=$(awk -F: -v id=\"$gid\" '$3 == id { print $1; exit }' /etc/group 2>/dev/null)
  printf '%s %s\\n' \"${un:-$uid}\" \"${gn:-$gid}\"
fi
echo '##parent'
ppid=$(awk '/^PPid:/ { print $2; exit }' \"/proc/$pid/status\" 2>/dev/null)
if [ -n \"$ppid\" ] && [ \"$ppid\" -gt 0 ] 2>/dev/null; then
  pcomm=$(cat \"/proc/$ppid/comm\" 2>/dev/null)
  printf '%s\\t%s\\n' \"$ppid\" \"$pcomm\"
fi
echo '##cgroup'
cg=$(cat \"/proc/$pid/cgroup\" 2>/dev/null)
printf '%s\\n' \"$cg\"
echo '##containerenv'
[ -f /.dockerenv ] && echo 'dockerenv'
[ -f /run/.containerenv ] && echo 'containerenv'
unit=$(printf '%s\\n' \"$cg\" | awk -F: '{\
  n = split($3, parts, \"/\");\
  for (i = n; i >= 1; i--) {\
    if (parts[i] ~ /\\.service$/) { print parts[i]; exit }\
  }\
}')
echo '##systemd'
if [ -n \"$unit\" ] && command -v systemctl >/dev/null 2>&1; then
  systemctl show --no-pager -p Id,Description,ActiveState,SubState,LoadState,UnitFileState,FragmentPath,MainPID -- \"$unit\" 2>/dev/null
fi
cid=$(printf '%s\\n' \"$cg\" | awk '{\
  n = split($0, a, /[\\/:\\-\\.]/);\
  for (i = 1; i <= n; i++) {\
    if (length(a[i]) == 64 && a[i] ~ /^[0-9a-fA-F]+$/) { print a[i]; exit }\
  }\
}')
echo '##container'
if [ -n \"$cid\" ]; then
  cout=''
  if command -v docker >/dev/null 2>&1 && { [ -S /var/run/docker.sock ] || [ -n \"$DOCKER_HOST\" ]; }; then
    cout=$(docker inspect --format '{{.Name}}\t{{.Config.Image}}\t{{.State.Status}}\t{{with .Config.Labels}}{{index . \"com.docker.compose.project\"}}{{end}}\t{{with .Config.Labels}}{{index . \"com.docker.compose.service\"}}{{end}}\t{{.Config.WorkingDir}}' \"$cid\" 2>/dev/null)
    if [ -n \"$cout\" ]; then
      printf 'docker\\t%s\\t%s\\n' \"$cid\" \"$cout\"
    fi
  fi
  if [ -z \"$cout\" ] && command -v podman >/dev/null 2>&1; then
    cout=$(podman inspect --format '{{.Name}}\t{{.ImageName}}\t{{.State.Status}}\t{{with .Config.Labels}}{{index . \"com.docker.compose.project\"}}{{end}}\t{{with .Config.Labels}}{{index . \"com.docker.compose.service\"}}{{end}}\t{{.Config.WorkingDir}}' \"$cid\" 2>/dev/null)
    if [ -n \"$cout\" ]; then
      printf 'podman\\t%s\\t%s\\n' \"$cid\" \"$cout\"
    fi
  fi
fi
echo '##ports'
if command -v ss >/dev/null 2>&1; then
  ss -H -tulpn 2>/dev/null | grep \"pid=$pid,\" | head -n 32
fi
";

/// 解析 [`detail_script`] 的 stdout。
pub fn parse_detail(stdout: &str) -> Result<ProcessDetailProbe> {
    let mut finished = false;
    let mut missing = false;
    let mut clock_ticks = 100.;
    let mut page_kb = 4u64;
    let mut uptime_secs = 0.;
    let mut window_secs = 0.;
    let mut boot_epoch_secs = None;
    let mut mem_total_kb = 0u64;
    let mut stat: Option<ProcStatSnapshot> = None;
    let mut stat_after: Option<ProcStatSnapshot> = None;
    let mut status_parsed = StatusFields::default();
    let mut io = None;
    let mut open_fds = None;
    let mut fd_soft_limit = None;
    let mut fd_hard_limit = None;
    let mut cwd = PathRead::Unavailable;
    let mut exe = PathRead::Unavailable;
    let mut exe_deleted = false;
    let mut root = PathRead::Unavailable;
    let mut args = None;
    let mut user = None;
    let mut group = None;
    let mut parent_name = None;
    let mut cgroup_raw = "";
    let mut systemd_raw = "";
    let mut container_raw = "";
    let mut inside_container_host = false;
    let mut listening_ports = None;
    let mut has_metadata = false;

    for (name, body) in split_sections(stdout) {
        match name {
            "missing" => missing = true,
            "meta" => has_metadata = body.trim() == "1",
            "hz" => {
                let mut parts = body.split_whitespace();
                if let Some(hz) = parts.next().and_then(|v| v.parse::<f64>().ok())
                    && hz > 0.
                {
                    clock_ticks = hz;
                }
                if let Some(pg) = parts.next().and_then(|v| v.parse::<u64>().ok())
                    && pg > 0
                {
                    page_kb = pg;
                }
            }
            "window" => {
                let mut parts = body
                    .split_whitespace()
                    .filter_map(|v| v.parse::<f64>().ok());
                if let (Some(u1), Some(u2)) = (parts.next(), parts.next()) {
                    window_secs = (u2 - u1).max(0.);
                }
            }
            "uptime" => {
                if let Some(secs) = body
                    .split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<f64>().ok())
                {
                    uptime_secs = secs;
                }
            }
            "btime" => {
                boot_epoch_secs = body.trim().parse::<i64>().ok();
            }
            "memtotal" => {
                mem_total_kb = body.trim().parse::<u64>().unwrap_or(0);
            }
            "stat" => {
                let (before, after) = body
                    .split_once(&format!("\n{SPLIT}\n"))
                    .unwrap_or((body, ""));
                stat = parse_proc_stat(before);
                stat_after = parse_proc_stat(after);
            }
            "status" => {
                status_parsed = parse_proc_status(body);
            }
            "io" => {
                io = parse_proc_io(body);
            }
            "fd" => {
                let trimmed = body.trim();
                if trimmed != "denied" {
                    open_fds = trimmed.parse::<u64>().ok();
                }
            }
            "limits" => {
                let (soft, hard) = parse_fd_limits(body);
                fd_soft_limit = soft;
                fd_hard_limit = hard;
            }
            "cwd" => {
                cwd = parse_path_read(body);
            }
            "exe" => {
                let raw = parse_path_read(body);
                match raw {
                    PathRead::Available(path) => {
                        let (clean, deleted) = strip_deleted_suffix(path.as_str());
                        exe_deleted = deleted;
                        exe = PathRead::Available(SharedString::from(clean.to_owned()));
                    }
                    other => exe = other,
                }
            }
            "root" => {
                root = parse_path_read(body);
            }
            "cmdline" => {
                args = Some(parse_cmdline(body));
            }
            "user" => {
                let mut parts = body.split_whitespace();
                if let Some(u) = parts.next()
                    && !u.is_empty()
                {
                    user = Some(SharedString::from(u.to_owned()));
                }
                if let Some(g) = parts.next()
                    && !g.is_empty()
                {
                    group = Some(SharedString::from(g.to_owned()));
                }
            }
            "parent" => {
                if let Some((_, comm)) = body.trim_end().split_once('\t') {
                    let comm = comm.trim();
                    if !comm.is_empty() {
                        parent_name = Some(SharedString::from(comm.to_owned()));
                    }
                }
            }
            "cgroup" => {
                cgroup_raw = body;
            }
            "containerenv" => {
                inside_container_host = body
                    .lines()
                    .any(|line| matches!(line.trim(), "dockerenv" | "containerenv"));
            }
            "systemd" => {
                systemd_raw = body;
            }
            "container" => {
                container_raw = body;
            }
            "ports" => {
                listening_ports = Some(parse_listening_ports(body));
            }
            SECTION_END => finished = true,
            _ => {}
        }
    }

    if !finished {
        bail!("{}", t!("monitor.probe_incomplete"));
    }
    if missing {
        return Ok(ProcessDetailProbe::Missing);
    }

    let Some(stat) = stat else {
        return Ok(ProcessDetailProbe::Missing);
    };

    let latest_stat = stat_after.as_ref().unwrap_or(&stat);
    let rss_kb = status_parsed
        .vm_rss_kb
        .unwrap_or_else(|| latest_stat.rss_pages.saturating_mul(page_kb));
    let vmsize_kb = status_parsed
        .vm_size_kb
        .unwrap_or_else(|| latest_stat.vsize_bytes / 1024);

    let memory = ProcessMemoryInfo {
        rss_kb,
        vmsize_kb,
        swap_kb: status_parsed.vm_swap_kb.unwrap_or(0),
        rss_anon_kb: status_parsed.rss_anon_kb,
        rss_file_kb: status_parsed.rss_file_kb,
        rss_shmem_kb: status_parsed.rss_shmem_kb,
        system_total_kb: mem_total_kb,
    };

    let (cgroup_path, mut container, mut service) = if has_metadata {
        parse_cgroup(cgroup_raw)
    } else {
        (None, None, None)
    };

    if has_metadata {
        if let Some(inspected) = parse_container_inspect(container_raw) {
            merge_container_inspect(&mut container, inspected);
        }
        if let Some(unit_props) = parse_systemd_show(systemd_raw) {
            merge_systemd_show(&mut service, unit_props);
        }
    }

    Ok(ProcessDetailProbe::Alive(Box::new(ProcessDetailSample {
        clock_ticks,
        page_kb,
        uptime_secs,
        window_secs,
        boot_epoch_secs,
        mem_total_kb,
        stat,
        stat_after,
        name: status_parsed.name,
        uid: status_parsed.uid,
        gid: status_parsed.gid,
        user,
        group,
        parent_name,
        memory,
        io,
        open_fds,
        fd_soft_limit,
        fd_hard_limit,
        cwd,
        exe,
        exe_deleted,
        root,
        args,
        container,
        service,
        cgroup_path,
        inside_container_host,
        listening_ports,
        has_metadata,
    })))
}

/// 解析单行 `/proc/<pid>/stat`。进程名里可含空格和括号，因此找第一个 `(` 与最后一个 `)`。
pub(crate) fn parse_proc_stat(line: &str) -> Option<ProcStatSnapshot> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let open = line.find('(')?;
    let close = line.rfind(')')?;
    if close <= open {
        return None;
    }
    let pid = line[..open].trim().parse::<u32>().ok()?;
    let comm = line[open + 1..close].to_owned();
    let rest = line.get(close + 1..)?.trim_start();
    let fields: Vec<&str> = rest.split_whitespace().collect();
    if fields.len() < 22 {
        return None;
    }
    Some(ProcStatSnapshot {
        pid,
        comm: SharedString::from(comm),
        state: fields[0].chars().next().unwrap_or('?'),
        ppid: fields[1].parse().unwrap_or(0),
        utime: fields[11].parse().unwrap_or(0),
        stime: fields[12].parse().unwrap_or(0),
        priority: fields[15].parse().unwrap_or(0),
        nice: fields[16].parse().unwrap_or(0),
        threads: fields[17].parse().unwrap_or(1),
        start_ticks: fields[19].parse().unwrap_or(0),
        vsize_bytes: fields[20].parse().unwrap_or(0),
        rss_pages: fields[21].parse().unwrap_or(0),
    })
}

#[derive(Default)]
struct StatusFields {
    name: Option<SharedString>,
    uid: Option<u32>,
    gid: Option<u32>,
    vm_size_kb: Option<u64>,
    vm_rss_kb: Option<u64>,
    vm_swap_kb: Option<u64>,
    rss_anon_kb: Option<u64>,
    rss_file_kb: Option<u64>,
    rss_shmem_kb: Option<u64>,
}

fn parse_proc_status(body: &str) -> StatusFields {
    let mut out = StatusFields::default();
    for line in body.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let rest = rest.trim();
        match key.trim() {
            "Name" if !rest.is_empty() => out.name = Some(SharedString::from(rest.to_owned())),
            "Uid" => out.uid = rest.split_whitespace().next().and_then(|v| v.parse().ok()),
            "Gid" => out.gid = rest.split_whitespace().next().and_then(|v| v.parse().ok()),
            "VmSize" => out.vm_size_kb = first_u64(rest),
            "VmRSS" => out.vm_rss_kb = first_u64(rest),
            "VmSwap" => out.vm_swap_kb = first_u64(rest),
            "RssAnon" => out.rss_anon_kb = first_u64(rest),
            "RssFile" => out.rss_file_kb = first_u64(rest),
            "RssShmem" => out.rss_shmem_kb = first_u64(rest),
            _ => {}
        }
    }
    out
}

fn first_u64(s: &str) -> Option<u64> {
    s.split_whitespace().next()?.parse().ok()
}

fn parse_proc_io(body: &str) -> Option<ProcessIoInfo> {
    let mut info = ProcessIoInfo::default();
    let mut saw_any = false;
    for line in body.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(val) = first_u64(rest) else {
            continue;
        };
        match key.trim() {
            "rchar" => {
                info.rchar = val;
                saw_any = true;
            }
            "wchar" => {
                info.wchar = val;
                saw_any = true;
            }
            "read_bytes" => {
                info.read_bytes = val;
                saw_any = true;
            }
            "write_bytes" => {
                info.write_bytes = val;
                saw_any = true;
            }
            _ => {}
        }
    }
    saw_any.then_some(info)
}

/// `/proc/<pid>/limits` 的 `Max open files` 行：`Max open files  1024  1048576  files`。
fn parse_fd_limits(body: &str) -> (Option<SharedString>, Option<SharedString>) {
    let Some(line) = body.lines().find(|l| l.starts_with("Max open files")) else {
        return (None, None);
    };
    let rest = line.trim_start_matches("Max open files").trim();
    let mut parts = rest.split_whitespace();
    let soft = parts.next().map(|s| SharedString::from(s.to_owned()));
    let hard = parts.next().map(|s| SharedString::from(s.to_owned()));
    (soft, hard)
}

fn parse_path_read(body: &str) -> PathRead {
    let trimmed = body.trim();
    if let Some(path) = trimmed.strip_prefix("ok:") {
        let path = path.trim();
        if !path.is_empty() {
            return PathRead::Available(SharedString::from(path.to_owned()));
        }
    }
    if trimmed == "denied" {
        return PathRead::PermissionDenied;
    }
    PathRead::Unavailable
}

/// 解析经 `tr '\n\r\000' '  \037'` 转义后的 `/proc/<pid>/cmdline`。
pub(crate) fn parse_cmdline(body: &str) -> Vec<SharedString> {
    let line = body.trim_end_matches(['\r', '\n']);
    if line.is_empty() {
        return Vec::new();
    }
    let mut parts: Vec<&str> = line.split('\x1f').collect();
    // Linux `/proc/<pid>/cmdline` 末尾通常带一个 `\0`，切完最后多出一个空元素。
    while parts.last().is_some_and(|s| s.is_empty()) {
        parts.pop();
    }
    parts
        .into_iter()
        .map(|s| SharedString::from(s.to_owned()))
        .collect()
}

/// 去掉内核对已替换可执行文件加的 ` (deleted)` 后缀，并返回是否被标记过。
pub fn strip_deleted_suffix(raw: &str) -> (&str, bool) {
    match raw.strip_suffix(" (deleted)") {
        Some(stripped) => (stripped, true),
        None => (raw, false),
    }
}

/// 计算 POSIX 绝对路径的父目录；对 `/` 本身返回 `None`。
pub fn parent_dir(path: &str) -> Option<String> {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let slash = trimmed.rfind('/')?;
    if slash == 0 {
        Some("/".to_owned())
    } else {
        Some(trimmed[..slash].to_owned())
    }
}

/// 把 NUL 切分后的参数数组拼成可直接粘贴到终端执行的完整命令行。
pub fn format_command_line(args: &[SharedString], fallback_name: &str) -> SharedString {
    if args.is_empty() {
        return SharedString::from(format!("[{fallback_name}]"));
    }
    let mut out = String::new();
    for (ix, arg) in args.iter().enumerate() {
        if ix > 0 {
            out.push(' ');
        }
        out.push_str(&shell_quote(arg.as_str()));
    }
    SharedString::from(out)
}

/// POSIX shell 安全单引号转义：只含常规字符原样返回，含空格或元字符用单引号包裹。
pub fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'/' | b'.' | b'_' | b'-' | b'+' | b':' | b'=' | b',' | b'@'
                )
        })
    {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// 解析 `/proc/<pid>/cgroup`：同时提取展示用 cgroup 路径、所属容器（如有）与所属 systemd 服务（如有）。
pub(crate) fn parse_cgroup(
    body: &str,
) -> (
    Option<SharedString>,
    Option<ProcessContainerInfo>,
    Option<ProcessServiceInfo>,
) {
    let mut entries: Vec<(&str, &str)> = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(3, ':');
        let Some(_id) = parts.next() else {
            continue;
        };
        let Some(controllers) = parts.next() else {
            continue;
        };
        let Some(path) = parts.next() else {
            continue;
        };
        entries.push((controllers, path));
    }

    if entries.is_empty() {
        return (None, None, None);
    }

    // 优先选 cgroup v2 统一层级（controllers 为空），再选 systemd 层级，最后退回任意非根路径。
    let primary_path = entries
        .iter()
        .find(|(ctrl, _)| ctrl.is_empty())
        .or_else(|| entries.iter().find(|(ctrl, _)| ctrl.contains("systemd")))
        .or_else(|| entries.iter().find(|(_, path)| *path != "/"))
        .map(|(_, path)| *path);

    let container = entries
        .iter()
        .find_map(|(_, path)| detect_container_from_cgroup(path));

    let systemd_path = entries
        .iter()
        .find(|(ctrl, _)| ctrl.is_empty() || ctrl.contains("systemd"))
        .map(|(_, path)| *path)
        .or(primary_path);
    let service = systemd_path.and_then(detect_service_from_cgroup);

    let cgroup_path = primary_path
        .filter(|p| !p.is_empty())
        .map(|p| SharedString::from(p.to_owned()));

    (cgroup_path, container, service)
}

fn detect_container_from_cgroup(path: &str) -> Option<ProcessContainerInfo> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return None;
    }

    let is_kubepods = segments
        .iter()
        .any(|seg| seg.starts_with("kubepods") || seg.contains("kubepods"));
    let pod_uid = if is_kubepods {
        extract_k8s_pod_uid(&segments)
    } else {
        None
    };

    for (ix, seg) in segments.iter().enumerate() {
        // Docker systemd cgroup 驱动：`docker-<64hex>.scope`
        if let Some(id) = extract_scoped_hex_id(seg, "docker-") {
            return Some(container_from_id(ContainerRuntime::Docker, id, pod_uid));
        }
        // Docker cgroupfs 驱动：`/docker/<64hex>`
        if *seg == "docker"
            && let Some(next) = segments.get(ix + 1)
            && is_hex_64(next)
        {
            return Some(container_from_id(ContainerRuntime::Docker, next, pod_uid));
        }
        // Podman：`libpod-<64hex>.scope`（跳过 `libpod-conmon-` 监控进程自身）
        if let Some(id) = extract_scoped_hex_id(seg, "libpod-") {
            return Some(container_from_id(ContainerRuntime::Podman, id, pod_uid));
        }
        // containerd / CRI：`cri-containerd-<64hex>.scope`
        if let Some(id) = extract_scoped_hex_id(seg, "cri-containerd-") {
            return Some(container_from_id(ContainerRuntime::Containerd, id, pod_uid));
        }
        // CRI-O：`crio-<64hex>.scope`
        if let Some(id) = extract_scoped_hex_id(seg, "crio-") {
            return Some(container_from_id(ContainerRuntime::Crio, id, pod_uid));
        }
        // containerd cgroupfs：`/containerd/<64hex>` 或 `/system.slice/containerd.service` 以外的直属段
        if *seg == "containerd"
            && let Some(next) = segments.get(ix + 1)
            && is_hex_64(next)
        {
            return Some(container_from_id(
                ContainerRuntime::Containerd,
                next,
                pod_uid,
            ));
        }
        // Kubernetes 裸 64 位容器 ID 段：`/kubepods/.../pod<uid>/<64hex>`
        if is_kubepods && is_hex_64(seg) {
            return Some(container_from_id(
                ContainerRuntime::Kubernetes,
                seg,
                pod_uid,
            ));
        }
        // LXC / LXD：`lxc.payload.<name>` 或 `/lxc/<name>`
        if let Some(name) = seg.strip_prefix("lxc.payload.")
            && !name.is_empty()
        {
            return Some(ProcessContainerInfo {
                runtime: ContainerRuntime::Lxc,
                id: SharedString::from(name.to_owned()),
                short_id: SharedString::from(name.to_owned()),
                name: Some(SharedString::from(name.to_owned())),
                image: None,
                status: None,
                compose_project: None,
                compose_service: None,
                working_dir: None,
                pod_uid: None,
            });
        }
        if *seg == "lxc"
            && let Some(name) = segments.get(ix + 1)
            && !name.is_empty()
        {
            return Some(ProcessContainerInfo {
                runtime: ContainerRuntime::Lxc,
                id: SharedString::from((*name).to_owned()),
                short_id: SharedString::from((*name).to_owned()),
                name: Some(SharedString::from((*name).to_owned())),
                image: None,
                status: None,
                compose_project: None,
                compose_service: None,
                working_dir: None,
                pod_uid: None,
            });
        }
    }
    None
}

fn container_from_id(
    runtime: ContainerRuntime,
    id: &str,
    pod_uid: Option<SharedString>,
) -> ProcessContainerInfo {
    let short_len = id.len().min(12);
    ProcessContainerInfo {
        runtime,
        id: SharedString::from(id.to_owned()),
        short_id: SharedString::from(id[..short_len].to_owned()),
        name: None,
        image: None,
        status: None,
        compose_project: None,
        compose_service: None,
        working_dir: None,
        pod_uid,
    }
}

fn extract_scoped_hex_id<'a>(segment: &'a str, prefix: &str) -> Option<&'a str> {
    let rest = segment.strip_prefix(prefix)?;
    let id = rest.strip_suffix(".scope").unwrap_or(rest);
    is_hex_64(id).then_some(id)
}

fn is_hex_64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn extract_k8s_pod_uid(segments: &[&str]) -> Option<SharedString> {
    for seg in segments {
        // 典型形态：`kubepods-burstable-pod1234_5678.slice` 或 `pod1234-5678`
        if let Some(pos) = seg.rfind("pod") {
            let candidate = &seg[pos + 3..];
            let candidate = candidate.strip_suffix(".slice").unwrap_or(candidate);
            if candidate.len() >= 8
                && candidate
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() || b == b'-' || b == b'_')
            {
                return Some(SharedString::from(candidate.replace('_', "-")));
            }
        }
    }
    None
}

/// 从 cgroup 路径解析所属 systemd 服务或作用域（排除已被识别为容器的 scope）。
fn detect_service_from_cgroup(path: &str) -> Option<ProcessServiceInfo> {
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if segments.is_empty() {
        return None;
    }

    let unit_idx = segments.iter().rposition(|seg| {
        if seg.ends_with(".service") || seg.ends_with(".socket") || seg.ends_with(".timer") {
            return true;
        }
        if seg.ends_with(".scope") {
            // 容器运行时的 scope 归容器卡展示，不重复算作传统 systemd 服务。
            return !is_container_scope(seg);
        }
        false
    })?;

    let unit = segments[unit_idx];
    // 判断是否在 `user@<uid>.service` 之下的用户级服务。
    let user_unit = segments[..unit_idx]
        .iter()
        .any(|seg| seg.starts_with("user@") && seg.ends_with(".service"));

    let slice = segments[..unit_idx]
        .iter()
        .rev()
        .find(|seg| seg.ends_with(".slice"))
        .map(|s| SharedString::from((*s).to_owned()));

    Some(ProcessServiceInfo {
        unit: SharedString::from(unit.to_owned()),
        slice,
        user_unit,
        description: None,
        active_state: None,
        sub_state: None,
        enabled_state: None,
        fragment_path: None,
        main_pid: None,
    })
}

fn is_container_scope(seg: &str) -> bool {
    extract_scoped_hex_id(seg, "docker-").is_some()
        || extract_scoped_hex_id(seg, "libpod-").is_some()
        || extract_scoped_hex_id(seg, "cri-containerd-").is_some()
        || extract_scoped_hex_id(seg, "crio-").is_some()
}

struct ContainerInspectFields {
    runtime: ContainerRuntime,
    id: SharedString,
    name: Option<SharedString>,
    image: Option<SharedString>,
    status: Option<SharedString>,
    compose_project: Option<SharedString>,
    compose_service: Option<SharedString>,
    working_dir: Option<SharedString>,
}

fn parse_container_inspect(body: &str) -> Option<ContainerInspectFields> {
    let line = body.lines().find(|l| !l.trim().is_empty())?;
    let fields: Vec<&str> = line.split('\t').collect();
    if fields.len() < 3 {
        return None;
    }
    let runtime = match fields[0].trim() {
        "docker" => ContainerRuntime::Docker,
        "podman" => ContainerRuntime::Podman,
        _ => ContainerRuntime::Unknown,
    };
    let id = fields[1].trim();
    if id.is_empty() {
        return None;
    }
    let clean = |idx: usize| -> Option<SharedString> {
        let val = fields.get(idx)?.trim();
        if val.is_empty() || val == "<no value>" {
            None
        } else {
            Some(SharedString::from(val.to_owned()))
        }
    };
    let name = clean(2).map(|n| SharedString::from(n.trim_start_matches('/').to_owned()));
    Some(ContainerInspectFields {
        runtime,
        id: SharedString::from(id.to_owned()),
        name,
        image: clean(3),
        status: clean(4),
        compose_project: clean(5),
        compose_service: clean(6),
        working_dir: clean(7),
    })
}

fn merge_container_inspect(
    slot: &mut Option<ProcessContainerInfo>,
    inspected: ContainerInspectFields,
) {
    let info = slot.get_or_insert_with(|| {
        let short_len = inspected.id.len().min(12);
        ProcessContainerInfo {
            runtime: inspected.runtime,
            short_id: SharedString::from(inspected.id[..short_len].to_owned()),
            id: inspected.id.clone(),
            name: None,
            image: None,
            status: None,
            compose_project: None,
            compose_service: None,
            working_dir: None,
            pod_uid: None,
        }
    });
    if inspected.runtime != ContainerRuntime::Unknown {
        info.runtime = inspected.runtime;
    }
    if inspected.name.is_some() {
        info.name = inspected.name;
    }
    if inspected.image.is_some() {
        info.image = inspected.image;
    }
    if inspected.status.is_some() {
        info.status = inspected.status;
    }
    if inspected.compose_project.is_some() {
        info.compose_project = inspected.compose_project;
    }
    if inspected.compose_service.is_some() {
        info.compose_service = inspected.compose_service;
    }
    if inspected.working_dir.is_some() {
        info.working_dir = inspected.working_dir;
    }
}

#[derive(Default)]
struct SystemdShowFields {
    id: Option<SharedString>,
    description: Option<SharedString>,
    active_state: Option<SharedString>,
    sub_state: Option<SharedString>,
    load_state: Option<SharedString>,
    enabled_state: Option<SharedString>,
    fragment_path: Option<SharedString>,
    main_pid: Option<u32>,
}

fn parse_systemd_show(body: &str) -> Option<SystemdShowFields> {
    let mut fields = SystemdShowFields::default();
    let mut saw_any = false;
    for line in body.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        saw_any = true;
        match key.trim() {
            "Id" => fields.id = Some(SharedString::from(value.to_owned())),
            "Description" => fields.description = Some(SharedString::from(value.to_owned())),
            "ActiveState" => fields.active_state = Some(SharedString::from(value.to_owned())),
            "SubState" => fields.sub_state = Some(SharedString::from(value.to_owned())),
            "LoadState" => fields.load_state = Some(SharedString::from(value.to_owned())),
            "UnitFileState" => fields.enabled_state = Some(SharedString::from(value.to_owned())),
            "FragmentPath" => fields.fragment_path = Some(SharedString::from(value.to_owned())),
            "MainPID" => {
                fields.main_pid = value.parse::<u32>().ok().filter(|&pid| pid > 0);
            }
            _ => {}
        }
    }
    if !saw_any || fields.load_state.as_deref() == Some("not-found") {
        return None;
    }
    Some(fields)
}

fn merge_systemd_show(slot: &mut Option<ProcessServiceInfo>, props: SystemdShowFields) {
    let Some(service) = slot.as_mut() else {
        return;
    };
    if let Some(id) = props.id {
        service.unit = id;
    }
    service.description = props.description;
    service.active_state = props.active_state;
    service.sub_state = props.sub_state;
    service.enabled_state = props.enabled_state;
    service.fragment_path = props.fragment_path;
    service.main_pid = props.main_pid;
}

/// 解析 `ss -H -tulpn` 过滤后的监听端口行。
///
/// 典型行：`tcp   LISTEN 0      511    0.0.0.0:80   0.0.0.0:*   users:(("nginx",pid=1234,fd=6))`
pub(crate) fn parse_listening_ports(body: &str) -> Vec<ProcessPort> {
    let mut ports = Vec::new();
    for line in body.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 5 {
            continue;
        }
        let protocol = fields[0].to_ascii_uppercase();
        let local_address = fields[4];
        if local_address.is_empty() {
            continue;
        }
        let entry = ProcessPort {
            protocol: SharedString::from(protocol),
            local_address: SharedString::from(local_address.to_owned()),
        };
        if !ports.contains(&entry) {
            ports.push(entry);
        }
    }
    ports
}

/// 把 KiB 内存格式化为易读单位（`512 KB` / `248.5 MB` / `1.24 GB`）。
pub fn format_memory_kb(kb: u64) -> String {
    if kb >= 1024 * 1024 {
        format!("{:.2} GB", kb as f64 / (1024. * 1024.))
    } else if kb >= 1024 {
        format!("{:.1} MB", kb as f64 / 1024.)
    } else {
        format!("{kb} KB")
    }
}

/// 把字节数格式化为易读单位（`0 B` / `4.2 KB` / `128.5 MB` / `2.10 GB`）。
pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.;
    const MB: f64 = 1024. * 1024.;
    const GB: f64 = 1024. * 1024. * 1024.;
    const TB: f64 = 1024. * 1024. * 1024. * 1024.;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.2} TB", b / TB)
    } else if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

/// 把运行时长（秒）格式化为紧凑字符串（`42s` / `12m 30s` / `3h 15m` / `5d 14h`）。
pub fn format_duration_secs(secs: f64) -> String {
    let total = secs.max(0.) as u64;
    let days = total / 86_400;
    let hours = total % 86_400 / 3_600;
    let mins = total % 3_600 / 60;
    let rem_secs = total % 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else if mins > 0 {
        format!("{mins}m {rem_secs}s")
    } else {
        format!("{rem_secs}s")
    }
}

/// 把累计 CPU 时间（秒）格式化为紧凑字符串。
pub fn format_cpu_time(secs: f64) -> String {
    if secs < 60. {
        format!("{secs:.1}s")
    } else {
        format_duration_secs(secs)
    }
}

#[cfg(test)]
#[path = "tests/monitor/detail.rs"]
mod tests;
