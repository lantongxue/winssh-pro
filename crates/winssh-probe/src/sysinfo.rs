//! 远端静态系统信息采集（连接建立后只跑一次）与网卡开机累计统计。
//!
//! 实时资源（CPU/内存/磁盘/网速/负载/在线时长）直接复用 `winssh-monitor` 的
//! `/proc` 探针脚本和解析器，不重复造轮子。这里补的是详情抽屉里展示一次就不变
//! 的硬件与内核规格：发行版名、内核版本、架构、CPU 型号与核心数。

use gpui_kit::SharedString;

/// 远端主机的静态规格，连接后采一次即可。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostSysInfo {
    pub os: SharedString,
    pub kernel: SharedString,
    pub arch: SharedString,
    pub cpu_model: SharedString,
    pub vcpu: u32,
}

/// 一次性 POSIX sh 脚本：一次 exec 取回 OS / kernel / arch / cpu_model / vcpu。
pub const SYSINFO_SCRIPT: &str = "\
LC_ALL=C
export LC_ALL
echo '##os'
if [ -r /etc/os-release ]; then
  awk -F= '/^PRETTY_NAME=/{gsub(/\"/,\"\",$2); print $2; exit}' /etc/os-release 2>/dev/null
else
  uname -s 2>/dev/null
fi
echo '##kernel'
uname -r 2>/dev/null
echo '##arch'
uname -m 2>/dev/null
echo '##cpu'
awk -F: '/^(model name|Hardware|Processor)[[:space:]]*:/{gsub(/^[[:space:]]+/,\"\",$2); print $2; exit}' /proc/cpuinfo 2>/dev/null
echo '##vcpu'
nproc 2>/dev/null || grep -c '^processor' /proc/cpuinfo 2>/dev/null || echo 0
echo '##end'
";

/// 解析 [`SYSINFO_SCRIPT`] 的 stdout。
pub fn parse_sysinfo(stdout: &str) -> HostSysInfo {
    let mut info = HostSysInfo::default();
    let mut current = "";
    for raw_line in stdout.lines() {
        let line = raw_line.trim();
        if let Some(section) = line.strip_prefix("##") {
            current = section;
            continue;
        }
        if line.is_empty() {
            continue;
        }
        match current {
            "os" if info.os.is_empty() => info.os = line.to_owned().into(),
            "kernel" if info.kernel.is_empty() => info.kernel = line.to_owned().into(),
            "arch" if info.arch.is_empty() => info.arch = line.to_owned().into(),
            "cpu" if info.cpu_model.is_empty() => info.cpu_model = line.to_owned().into(),
            "vcpu" if info.vcpu == 0 => {
                info.vcpu = line.parse::<u32>().unwrap_or(0);
            }
            _ => {}
        }
    }
    info
}

#[cfg(test)]
#[path = "tests/sysinfo.rs"]
mod tests;
