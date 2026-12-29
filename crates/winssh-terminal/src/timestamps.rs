//! 终端命令执行时间：在命令行左侧独立时间槽（或命令块表头）显示每条命令的
//! 执行时刻、耗时与退出状态。
//!
//! 两条采集通道自动衔接，零侵入即可工作：
//!
//! 1. **OSC 133 语义标记（优先）**：对端 shell 发出 `133;C`（开始）与 `133;D;code`
//!    （结束 + 退出码）时，精确锁定命令起止行、毫秒级耗时与真实退出码；
//! 2. **本地提交回显（兜底）**：裸连未装 shell 集成的服务器时，在用户按下回车
//!    （或发送单行命令片段）那一刻记录命令起始行与开始时刻，等到主屏光标落回
//!    下一条空提示符时结算结束时刻与耗时。
//!
//! 坐标口径与 [`super::blocks::BlockTracker`] 一致：从回卷区头部起算逻辑行号，
//! 随回卷驱逐（`evict`）与窗口列数重排（`reflow`）保持精确对齐；进入 `ALT_SCREEN`
//! （`btop`、`vim`、`tmux` 等全屏程序）时渲染层自动收起时间槽，将 100% 宽度还给程序。
//!
//! 全局默认开关的缓存与落库分工同 [`super::smart_drop`]：库是正本，进程里留一份缓存
//! （[`global`]），启动时由 `SettingService::prime` 灌一次，设置里改一次写一次；
//! 单个窗格可随时临时切换，不影响后台继续记录本会话的命令时间。

use std::{
    sync::{LazyLock, RwLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use alacritty_terminal::{
    grid::Dimensions,
    index::{Column, Line, Point},
    term::{Term, TermMode, cell::Flags},
};
use chrono::{Local, TimeZone as _};
use gpui_kit::SharedString;

use winssh_domain::command_history::should_record;

use super::{cwd::split_shell_prompt, emulator::EventProxy, projection::Projection};

const MAX_ENTRIES: usize = 500;
const MAX_COMMAND_ROWS: i32 = 32;
const PREVIEW_MAX_CHARS: usize = 80;

/// 命令执行时间全局默认开关（出厂默认开启，对应方案 A 极简时间槽）。
static GLOBAL: LazyLock<RwLock<bool>> = LazyLock::new(|| RwLock::new(true));

/// 新开终端是否默认显示命令执行时间。
pub fn global() -> bool {
    *GLOBAL
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 更新进程级默认开关缓存。落库归 `SettingService`。
pub fn set_global(enabled: bool) {
    *GLOBAL
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = enabled;
}

/// 写成 `settings` 表里的布尔串。
pub fn encode(enabled: bool) -> String {
    enabled.to_string()
}

/// 从 `settings` 表读回开关。未写过或无法识别时回退到出厂默认（开启）。
pub fn decode(raw: &str) -> bool {
    match raw.trim() {
        "false" => false,
        _ => true,
    }
}

/// 测试用：串行修改全局命令执行时间开关，并在守卫 drop 时恢复默认值。
// 不用 `#[cfg(test)]` 门：上层 crate（根包 / service）的测试也要用它。
#[doc(hidden)]
pub fn exclusive_for_test() -> impl Drop {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct Restore(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_global(true);
        }
    }
    Restore(
        SERIAL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    )
}

/// 一帧渲染快照中可见的一条命令执行时间锚点。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleTimestamp {
    /// 稳定单调递增 ID（跨帧用作交互元素 ID，滚动或新命令加入不跳变）。
    pub id: u64,
    /// 当前投影中的屏幕行号（`0..screen_lines`）。
    pub row: usize,
    /// 开始执行的本地 Unix 毫秒时间戳。
    pub started_at_ms: i64,
    /// 结束执行的本地 Unix 毫秒时间戳；命令仍在运行时为 `None`。
    pub ended_at_ms: Option<i64>,
    /// 单调时钟测得的耗时（毫秒）；运行中时为实时已耗时，结束时锁定。
    pub duration_ms: u64,
    /// OSC 133;D 上报的退出码；未装 shell 集成或仍在运行时为 `None`。
    pub exit_code: Option<i32>,
    /// 命令是否仍在执行中。
    pub running: bool,
    /// 压缩后的单行命令摘要（供悬停详情浮层展示）。
    pub command: SharedString,
}

impl VisibleTimestamp {
    /// 命令是否已结束且返回非零退出码。
    pub fn failed(&self) -> bool {
        !self.running && self.exit_code.is_some_and(|code| code != 0)
    }
}

/// 按本地时区将 Unix 毫秒时间戳格式化为 `HH:MM:SS`。
pub fn format_hms(epoch_ms: i64) -> String {
    match Local.timestamp_millis_opt(epoch_ms).single() {
        Some(dt) => dt.format("%H:%M:%S").to_string(),
        None => "--:--:--".to_string(),
    }
}

/// 按本地时区将 Unix 毫秒时间戳格式化为完整 `YYYY-MM-DD HH:MM:SS`（供悬停与复制）。
pub fn format_date_time(epoch_ms: i64) -> String {
    match Local.timestamp_millis_opt(epoch_ms).single() {
        Some(dt) => dt.format("%Y-%m-%d %H:%M:%S").to_string(),
        None => "--".to_string(),
    }
}

/// 将毫秒耗时格式化为紧凑易读串（`18ms` / `4.82s` / `14.2s` / `2m 18s` / `1h 05m 12s`）。
pub fn format_duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 10_000 {
        format!("{:.2}s", ms as f64 / 1_000.0)
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else if ms < 3_600_000 {
        let total_secs = ms / 1_000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("{mins}m {secs:02}s")
    } else {
        let total_secs = ms / 1_000;
        let hours = total_secs / 3_600;
        let mins = (total_secs % 3_600) / 60;
        let secs = total_secs % 60;
        format!("{hours}h {mins:02}m {secs:02}s")
    }
}

/// 把可能跨软换行或含多余空白的命令压成单行摘要，按字符边界安全截断。
pub fn compact_command_preview(raw: &str) -> SharedString {
    let mut compact = String::new();
    let mut chars = 0usize;
    let mut truncated = false;
    for part in raw.split_whitespace() {
        if !compact.is_empty() {
            if chars >= PREVIEW_MAX_CHARS {
                truncated = true;
                break;
            }
            compact.push(' ');
            chars += 1;
        }
        for ch in part.chars() {
            if chars >= PREVIEW_MAX_CHARS {
                truncated = true;
                break;
            }
            compact.push(ch);
            chars += 1;
        }
        if truncated {
            break;
        }
    }
    if truncated {
        compact.push('…');
    }
    SharedString::from(compact)
}

/// 判断非 OSC 133 模式下新出现的提示符是否与提交命令时的提示符形态相容。
///
/// 允许非裸提示符在 `$` 与 `#` 之间切换（例如执行 `sudo -i` / `su` / `exit` 后
/// 用户身份由普通用户切到 root 或切回），同时挡住日志正文里偶发的裸 `# 注释` 或 `$ val`。
pub(crate) fn prompts_compatible(expected: (char, bool), actual: (char, bool)) -> bool {
    let (exp_marker, exp_bare) = expected;
    let (act_marker, act_bare) = actual;
    if exp_bare != act_bare {
        return false;
    }
    if exp_marker == act_marker {
        return true;
    }
    !exp_bare && matches!((exp_marker, act_marker), ('$', '#') | ('#', '$'))
}

/// 从单次提交字节（例如命令片段、历史记录直接发送 `"df -h\n"`）中提取首行命令文本。
/// 排除以 ESC 起头的控制序列（方向键、括号粘贴等）。
pub(crate) fn extract_inline_submitted_command(bytes: &[u8]) -> Option<&str> {
    if bytes.is_empty() || bytes[0] == 0x1b {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let first_line = text.split(['\r', '\n']).next()?.trim();
    if first_line.is_empty() || first_line.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(first_line)
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// 为一行文本计算轻量 FNV-1a 指纹（去首尾空白），供极端场景下退出备用屏后校验行对齐。
fn line_fingerprint(line: &str) -> u64 {
    const OFFSET: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;
    let mut hash = OFFSET;
    for byte in line.trim().bytes().take(64) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

type Screen = Term<EventProxy>;

fn history(term: &Screen) -> i32 {
    term.history_size() as i32
}

fn cursor(term: &Screen) -> i32 {
    history(term) + term.grid().cursor.point.line.0
}

fn wraps(term: &Screen, row: i32) -> bool {
    let line = row - history(term);
    if line < term.topmost_line().0 || line >= term.screen_lines() as i32 {
        return false;
    }
    term.grid()[Line(line)][term.last_column()]
        .flags
        .contains(Flags::WRAPLINE)
}

fn text(term: &Screen, start: i32, end: i32) -> String {
    let h = history(term);
    term.bounds_to_string(
        Point::new(Line(start - h), Column(0)),
        Point::new(Line(end - h - 1), term.last_column()),
    )
}

fn row_fingerprint(term: &Screen, row: i32) -> u64 {
    let h = history(term);
    let line = row - h;
    if line < term.topmost_line().0 || line >= term.screen_lines() as i32 {
        return 0;
    }
    line_fingerprint(&text(term, row, row + 1))
}

fn main_screen(term: &Screen) -> bool {
    !term
        .mode()
        .intersects(TermMode::ALT_SCREEN | TermMode::MOUSE_MODE)
}

struct CompletedEntry {
    id: u64,
    row: i32,
    fingerprint: u64,
    started_at_ms: i64,
    ended_at_ms: i64,
    duration_ms: u64,
    exit_code: Option<i32>,
    command: SharedString,
}

struct RunningEntry {
    id: u64,
    row: i32,
    fingerprint: u64,
    started_at_ms: i64,
    started_instant: Instant,
    prompt_hint: Option<(char, bool)>,
    from_osc133: bool,
    command: SharedString,
}

struct ProvisionalFinish {
    row_after: i32,
    started_instant: Instant,
    prompt_hint: Option<(char, bool)>,
}

/// 单条终端会话的命令执行时间追踪器。
///
/// 与 [`super::blocks::BlockTracker`] 并列挂在 [`super::Emulator`] 上：
/// 即使 `enabled`（显示开关）暂时关闭，仍持续轻量记录本会话的命令时间，
/// 让用户在随时点亮顶部「执行时间」按钮后立刻看到此前所有命令的时刻与耗时。
pub(crate) struct TimestampTracker {
    pub enabled: bool,
    next_id: u64,
    entries: Vec<CompletedEntry>,
    running: Option<RunningEntry>,
    provisional: Option<ProvisionalFinish>,
    /// 进入备用屏前主屏的列数，用于退出备用屏且未改变窗口宽度时保持零漂移。
    alt_screen_saved_cols: Option<usize>,
}

impl Default for TimestampTracker {
    fn default() -> Self {
        Self::new(global())
    }
}

impl TimestampTracker {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            next_id: 0,
            entries: Vec::new(),
            running: None,
            provisional: None,
            alt_screen_saved_cols: None,
        }
    }

    /// 是否已有需要跟随回卷驱逐与重排的记录。
    pub fn has_records(&self) -> bool {
        !self.entries.is_empty() || self.running.is_some()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.running = None;
        self.provisional = None;
        self.alt_screen_saved_cols = None;
    }

    fn alloc_id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }

    fn push_completed(&mut self, entry: CompletedEntry) {
        // 保持按行号递增且同一行不重复落两条。
        if let Some(pos) = self.entries.iter().position(|e| e.row == entry.row) {
            self.entries[pos] = entry;
            return;
        }
        let pos = self.entries.partition_point(|e| e.row < entry.row);
        self.entries.insert(pos, entry);
        if self.entries.len() > MAX_ENTRIES {
            self.entries.remove(0);
        }
    }

    fn finish_running(&mut self, exit_code: Option<i32>, ended_at_ms: i64) -> Option<CompletedEntry> {
        let run = self.running.take()?;
        let duration_ms = run.started_instant.elapsed().as_millis() as u64;
        let entry = CompletedEntry {
            id: run.id,
            row: run.row,
            fingerprint: run.fingerprint,
            started_at_ms: run.started_at_ms,
            ended_at_ms: ended_at_ms.max(run.started_at_ms),
            duration_ms,
            exit_code,
            command: run.command,
        };
        Some(entry)
    }

    /// 键盘输入 / 粘贴 / 单行片段发送时观察是否提交了一条新命令。
    /// 返回是否新建了一条运行中的命令记录（供外层决定是否立刻请求重绘）。
    pub fn on_input(&mut self, term: &Screen, bytes: &[u8]) -> bool {
        if !main_screen(term) || bytes.is_empty() {
            return false;
        }
        // 用户已经开始在新提示符上继续敲字，上一条暂定结算即可落定。
        self.provisional = None;
        if !matches!(bytes.last(), Some(b'\r' | b'\n')) {
            return false;
        }
        let cur = cursor(term);
        let mut row = cur;
        while row > 0 && wraps(term, row - 1) {
            row -= 1;
            if cur - row >= MAX_COMMAND_ROWS {
                return false;
            }
        }
        let line = text(term, row, cur + 1);
        let Some((prefix, screen_cmd)) = split_shell_prompt(&line) else {
            return false;
        };
        let command = if !screen_cmd.trim().is_empty() {
            screen_cmd
        } else if let Some(inline_cmd) = extract_inline_submitted_command(bytes) {
            inline_cmd
        } else {
            return false;
        };
        if !should_record(command) {
            return false;
        }
        if self.running.as_ref().is_some_and(|r| r.row == row) {
            return false;
        }
        let now = now_epoch_ms();
        if let Some(finished) = self.finish_running(None, now) {
            self.push_completed(finished);
        }
        let prompt_hint = prefix
            .chars()
            .last()
            .map(|marker| (marker, prefix.len() == marker.len_utf8()));
        let id = self.alloc_id();
        self.running = Some(RunningEntry {
            id,
            row,
            fingerprint: line_fingerprint(&line),
            started_at_ms: now,
            started_instant: Instant::now(),
            prompt_hint,
            from_osc133: false,
            command: compact_command_preview(command),
        });
        true
    }

    /// `OSC 133;C` 到达：精确记录或升级命令起点。
    pub fn on_osc133_start(&mut self, term: &Screen, start_row: i32, command: &str) {
        if !should_record(command) {
            return;
        }
        self.provisional = None;
        let preview = compact_command_preview(command);
        let fp = row_fingerprint(term, start_row);
        // 若刚在回车时经 `on_input` 建过同一条命令，直接无缝升级为 OSC 133，避免重复。
        if let Some(run) = self.running.as_mut()
            && !run.from_osc133
            && (run.row - start_row).abs() <= 2
        {
            run.row = start_row;
            run.fingerprint = fp;
            run.from_osc133 = true;
            run.command = preview;
            return;
        }
        let now = now_epoch_ms();
        if let Some(finished) = self.finish_running(None, now) {
            self.push_completed(finished);
        }
        let id = self.alloc_id();
        self.running = Some(RunningEntry {
            id,
            row: start_row,
            fingerprint: fp,
            started_at_ms: now,
            started_instant: Instant::now(),
            prompt_hint: None,
            from_osc133: true,
            command: preview,
        });
    }

    /// `OSC 133;D[;code]` 或 `OSC 133;A` 到达：结算正在运行的命令。
    pub fn on_osc133_end(&mut self, exit_code: Option<i32>) {
        self.provisional = None;
        let now = now_epoch_ms();
        if let Some(finished) = self.finish_running(exit_code, now) {
            self.push_completed(finished);
        }
    }

    /// 会话断开或子进程退出时结算仍在运行的命令。
    pub fn finish_on_exit(&mut self) {
        self.provisional = None;
        let now = now_epoch_ms();
        if let Some(finished) = self.finish_running(None, now) {
            self.push_completed(finished);
        }
    }

    /// 每批字节解析后同步状态：记录备用屏切换、清理清屏残留、为非 OSC 133 命令结算结束时刻。
    pub fn sync(&mut self, term: &Screen) {
        if term.mode().contains(TermMode::ALT_SCREEN) {
            self.alt_screen_saved_cols.get_or_insert(term.columns());
            return;
        }
        if !main_screen(term) {
            return;
        }
        // 离开备用屏后若列数本来就没变（例如时间槽关闭时进出 btop），立刻清掉标记，
        // 免得以后用户拖窗口时误走备用屏恢复分支。
        if self.alt_screen_saved_cols == Some(term.columns()) {
            self.alt_screen_saved_cols = None;
        }

        let cur = cursor(term);

        // 检查上一次暂定结算的新提示符行是否被后续输出改写。
        if let Some(prov) = self.provisional.take() {
            if cur >= prov.row_after
                && self
                    .entries
                    .last()
                    .is_some_and(|e| e.row < prov.row_after)
            {
                let line = text(term, prov.row_after, prov.row_after + 1);
                if split_shell_prompt(&line).is_some_and(|(_, cmd)| cmd.is_empty()) {
                    if cur == prov.row_after {
                        self.provisional = Some(prov);
                    }
                } else if let Some(entry) = self.entries.pop() {
                    self.running = Some(RunningEntry {
                        id: entry.id,
                        row: entry.row,
                        fingerprint: entry.fingerprint,
                        started_at_ms: entry.started_at_ms,
                        started_instant: prov.started_instant,
                        prompt_hint: prov.prompt_hint,
                        from_osc133: false,
                        command: entry.command,
                    });
                }
            }
        }

        // 光标被清屏指令（如 `CSI 2 J` + `CSI H`）移回旧位置上方时，丢弃已失效的锚点。
        if self.entries.last().is_some_and(|e| e.row > cur) {
            self.entries.retain(|e| e.row <= cur);
        }
        if self.running.as_ref().is_some_and(|r| r.row > cur) {
            self.running = None;
            self.provisional = None;
        }

        // 非 OSC 133 运行中命令：等待光标落到后续某条独立逻辑行的空提示符上。
        let Some(run) = self.running.as_ref() else {
            return;
        };
        if run.from_osc133 || cur <= run.row || (cur > 0 && wraps(term, cur - 1)) {
            return;
        }

        // 快速预检：绝大部分输出行不含提示符尾符，不必每包分配 String。
        let h = history(term);
        let has_marker = term.grid()[Line(cur - h)][..Column(term.columns())]
            .iter()
            .any(|c| matches!(c.c, '$' | '#' | '%' | '>' | '❯' | '➜'));
        if !has_marker {
            return;
        }

        let line = text(term, cur, cur + 1);
        let Some((prefix, cmd)) = split_shell_prompt(&line) else {
            return;
        };
        if !cmd.is_empty() {
            return;
        }
        let Some(marker) = prefix.chars().last() else {
            return;
        };
        let bare = prefix.len() == marker.len_utf8();
        if let Some(expected) = run.prompt_hint
            && !prompts_compatible(expected, (marker, bare))
        {
            return;
        }

        let started_instant = run.started_instant;
        let prompt_hint = run.prompt_hint;
        let now = now_epoch_ms();
        if let Some(finished) = self.finish_running(None, now) {
            self.push_completed(finished);
            self.provisional = Some(ProvisionalFinish {
                row_after: cur,
                started_instant,
                prompt_hint,
            });
        }
    }

    /// 缓冲区满时被挤掉的行从所有锚点扣除，滚出历史顶部的记录自然淘汰。
    pub fn evict(&mut self, count: i32) {
        if count == 0 {
            return;
        }
        self.entries.retain_mut(|e| {
            e.row -= count;
            e.row >= 0
        });
        if let Some(run) = &mut self.running {
            run.row -= count;
            if run.row < 0 {
                self.running = None;
            }
        }
        if let Some(prov) = &mut self.provisional {
            prov.row_after -= count;
            if prov.row_after < 0 {
                self.provisional = None;
            }
        }
    }

    /// 列数变化前采集所有逻辑行起点，供 [`Self::reflow`] 重映射。
    pub fn logical_starts(&self, term: &Screen) -> Vec<i32> {
        if !self.has_records() || term.mode().contains(TermMode::ALT_SCREEN) {
            return Vec::new();
        }
        (0..=cursor(term))
            .rev()
            .filter(|&i| i == 0 || !wraps(term, i - 1))
            .collect()
    }

    /// 终端列数变化后重映射命令起始行。
    pub fn reflow(&mut self, term: &Screen, old: &[i32]) {
        if !self.has_records() || term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        // 从备用屏返回主屏后的首次宽度恢复（例如 `btop` 退出后左槽重新展开）：
        // 备用屏期间主屏列数曾被拉宽但未记录中间映射，回到原列数时锚点天然与原行号一致；
        // 若用户在备用屏期间拖变了窗口宽度，则按行指纹就近重新锁定，避免串行。
        if let Some(saved_cols) = self.alt_screen_saved_cols.take() {
            if saved_cols == term.columns() {
                return;
            }
            self.relocate_by_fingerprint(term);
            return;
        }

        if old.is_empty() {
            return;
        }
        let new = self.logical_starts(term);
        let remap = |row: i32| {
            let i = old.binary_search_by(|n| row.cmp(n)).ok()?;
            new.get(i).copied()
        };
        self.entries.retain_mut(|e| {
            let Some(mapped) = remap(e.row) else {
                return false;
            };
            e.row = mapped;
            true
        });
        if let Some(mut run) = self.running.take()
            && let Some(mapped) = remap(run.row)
        {
            run.row = mapped;
            self.running = Some(run);
        }
        self.provisional = self.provisional.take().and_then(|mut prov| {
            prov.row_after = remap(prov.row_after)?;
            Some(prov)
        });
    }

    fn relocate_by_fingerprint(&mut self, term: &Screen) {
        let max_row = cursor(term);
        let search = |hint: i32, fp: u64| -> Option<i32> {
            if fp == 0 {
                return None;
            }
            let lo = (hint - 32).max(0);
            let hi = (hint + 32).min(max_row);
            // 从原行号向两侧扩散查找，优先命中最近的一条逻辑行首。
            for delta in 0..=(hi - lo) {
                for cand in [hint - delta, hint + delta] {
                    if cand < lo || cand > hi || (cand > 0 && wraps(term, cand - 1)) {
                        continue;
                    }
                    if row_fingerprint(term, cand) == fp {
                        return Some(cand);
                    }
                }
            }
            None
        };
        self.entries.retain_mut(|e| {
            let Some(found) = search(e.row, e.fingerprint) else {
                return false;
            };
            e.row = found;
            true
        });
        if let Some(mut run) = self.running.take()
            && let Some(found) = search(run.row, run.fingerprint)
        {
            run.row = found;
            self.running = Some(run);
        }
        self.provisional = None;
    }

    /// 生成当前投影视口中可见的时间锚点列表（按屏幕行号升序）。
    pub fn visible(&self, term: &Screen, view: &Projection, out: &mut Vec<VisibleTimestamp>) {
        out.clear();
        if !self.enabled || term.mode().contains(TermMode::ALT_SCREEN) {
            return;
        }
        let visible_rows = view.visible_rows();
        if visible_rows == 0 {
            return;
        }
        let h = history(term);
        let offset = view.offset() as i32;
        let first = view.physical(-offset) + h;
        let last = view.physical(visible_rows as i32 - 1 - offset) + h;

        let start_idx = self.entries.partition_point(|e| e.row < first);
        for entry in &self.entries[start_idx..] {
            if entry.row > last {
                break;
            }
            let Some(visual_line) = view.visual(entry.row - h) else {
                continue;
            };
            let screen_row = visual_line + offset;
            if !(0..visible_rows as i32).contains(&screen_row) {
                continue;
            }
            out.push(VisibleTimestamp {
                id: entry.id,
                row: screen_row as usize,
                started_at_ms: entry.started_at_ms,
                ended_at_ms: Some(entry.ended_at_ms),
                duration_ms: entry.duration_ms,
                exit_code: entry.exit_code,
                running: false,
                command: entry.command.clone(),
            });
        }

        if let Some(run) = &self.running
            && run.row >= first
            && run.row <= last
            && let Some(visual_line) = view.visual(run.row - h)
        {
            let screen_row = visual_line + offset;
            if (0..visible_rows as i32).contains(&screen_row) {
                let row = screen_row as usize;
                let item = VisibleTimestamp {
                    id: run.id,
                    row,
                    started_at_ms: run.started_at_ms,
                    ended_at_ms: None,
                    duration_ms: run.started_instant.elapsed().as_millis() as u64,
                    exit_code: None,
                    running: true,
                    command: run.command.clone(),
                };
                if let Some(pos) = out.iter().position(|t| t.row == row) {
                    out[pos] = item;
                } else {
                    let pos = out.partition_point(|t| t.row < row);
                    out.insert(pos, item);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/terminal/timestamps.rs"]
mod tests;
