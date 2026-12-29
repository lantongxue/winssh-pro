//! 纯本地终端命令历史采集：零侵入、不依赖 OSC 133 与任何对端脚本注入。
//!
//! 采集口径由“用户真实提交动作 + 主屏提示符行回显”两部分共同锁死：
//!
//! 1. **提交门闩（[`CommandHistoryTracker::on_input`]）**：只在主屏（非备用屏、
//!    非鼠标模式）收到以 `\r` / `\n` 收尾的用户提交，且光标当前所在逻辑行确实
//!    命中 shell 提示符（[`super::cwd::split_shell_prompt`]）时记录待定锚点；
//!    因此备用屏编辑器（`vim`/`btop`/`htop`/`less`/`tmux`）、密码提示
//!    （`Password:`）、续行（`> `）、REPL（`mysql>`/`>>>`）、普通输出中的伪
//!    提示符以及 `Ctrl+C` 取消的编辑行都不会进入历史。
//! 2. **回显定稿（[`CommandHistoryTracker::sync`]）**：不急于在按键瞬间落账，
//!    而是等待对端回显出换行（光标离开该逻辑行）后，直接从 Alacritty 主屏网格
//!    合并软换行读出完整命令 —— 既自动拿到 Tab 补全、上下翻历史、高延迟 SSH 迟到
//!    尾字符后的真实命令，也避免把 `zsh-autosuggestions` 灰字建议或无回显密码
//!    误录进去；遇到全屏程序切入备用屏（`vim`/`btop`）、清屏（`clear` / `CSI 2 J`
//!    / `CSI 3 J` / `ESC c`）或会话直接断开（`exit`/`reboot`）时，再回退到提交
//!    瞬间的屏幕快照或内联发送文本结算，确保不丢命令。

use alacritty_terminal::{
    grid::Dimensions,
    index::{Column, Line, Point},
    term::{Term, TermMode, cell::Flags},
};
use winssh_domain::command_history::{CommandRun, should_record};

use super::{cwd::split_shell_prompt, emulator::EventProxy};

const MAX_COMMAND_ROWS: i32 = 32;

type Screen = Term<EventProxy>;

fn history(term: &Screen) -> i32 {
    term.history_size() as i32
}

fn cursor(term: &Screen) -> i32 {
    history(term) + term.grid().cursor.point.line.0
}

fn bottom_row(term: &Screen) -> i32 {
    history(term) + term.screen_lines().saturating_sub(1) as i32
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

fn logical_bounds(term: &Screen, row: i32) -> Option<(i32, i32)> {
    let mut start = row;
    while start > 0 && wraps(term, start - 1) {
        start -= 1;
        if row - start >= MAX_COMMAND_ROWS {
            return None;
        }
    }
    let bottom = bottom_row(term);
    let mut end = row;
    while end < bottom && wraps(term, end) {
        end += 1;
        if end - start >= MAX_COMMAND_ROWS {
            return None;
        }
    }
    Some((start, end))
}

fn logical_end(term: &Screen, start: i32, limit: i32) -> i32 {
    let max_end = limit
        .min(bottom_row(term))
        .min(start + MAX_COMMAND_ROWS - 1);
    let mut end = start;
    while end < max_end && wraps(term, end) {
        end += 1;
    }
    end
}

fn text(term: &Screen, start: i32, end: i32) -> String {
    if start >= end {
        return String::new();
    }
    let h = history(term);
    let top = term.topmost_line().0;
    let max_line = term.screen_lines().saturating_sub(1) as i32;
    let from = (start - h).clamp(top, max_line);
    let to = (end - h - 1).clamp(from, max_line);
    term.bounds_to_string(
        Point::new(Line(from), Column(0)),
        Point::new(Line(to), term.last_column()),
    )
}

fn main_screen(term: &Screen) -> bool {
    !term
        .mode()
        .intersects(TermMode::ALT_SCREEN | TermMode::MOUSE_MODE)
}

/// 检查光标紧左侧那一格是否为空格，用于把“已敲前缀 + 内联发送片段”拼出准确兜底串。
fn cursor_preceded_by_space(term: &Screen) -> bool {
    let point = term.grid().cursor.point;
    let col = point.column.0;
    if col == 0 || point.line.0 < 0 || point.line.0 >= term.screen_lines() as i32 {
        return false;
    }
    term.grid()[point.line][Column(col - 1)].c == ' '
}

/// 从单次提交字节（例如命令片段、历史回发、非括号粘贴）里提取有效命令行。
/// 排除以 ESC 起头的控制序列（括号粘贴、方向键等）及包含非法控制字符的数据。
pub(crate) fn extract_submitted_lines(bytes: &[u8]) -> Vec<&str> {
    if bytes.is_empty() || bytes[0] == 0x1b {
        return Vec::new();
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
    {
        return Vec::new();
    }
    text.split(['\r', '\n'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect()
}

fn join_prefix_and_inline(prefix: &str, inline: &str, space_before_cursor: bool) -> String {
    if space_before_cursor {
        format!("{prefix} {inline}")
    } else {
        format!("{prefix}{inline}")
    }
}

struct PendingCommand {
    /// 命令所在逻辑行的起始行号（从回卷区头部起算）。
    row: i32,
    /// 按回车瞬间主屏上已可见的命令文本。
    snapshot: Option<String>,
    /// 整行提交（如 `send_line`）带来的内联兜底文本；已与光标前缀拼合。
    inline_fallback: Option<String>,
}

impl PendingCommand {
    fn fallback(self) -> Option<String> {
        self.inline_fallback.or(self.snapshot)
    }
}

/// 单条终端会话的纯本地命令历史追踪器。
#[derive(Default)]
pub(crate) struct CommandHistoryTracker {
    pending: Option<PendingCommand>,
}

impl CommandHistoryTracker {
    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    fn push_if_valid(command: &str, recorded: &mut Vec<CommandRun>) {
        let trimmed = command.trim();
        if should_record(trimmed) {
            recorded.push(CommandRun {
                command: trimmed.to_owned(),
            });
        }
    }

    fn push_fallback(pending: PendingCommand, recorded: &mut Vec<CommandRun>) {
        if let Some(cmd) = pending.fallback() {
            Self::push_if_valid(&cmd, recorded);
        }
    }

    /// 把上一条尚未结算的待定命令尝试从屏幕或兜底快照收口。
    fn flush_pending(&mut self, term: &Screen, recorded: &mut Vec<CommandRun>) {
        let Some(pending) = self.pending.take() else {
            return;
        };
        if main_screen(term) && pending.row >= 0 && pending.row <= bottom_row(term) {
            let end = logical_end(term, pending.row, bottom_row(term));
            let line = text(term, pending.row, end + 1);
            if let Some((_, cmd)) = split_shell_prompt(&line)
                && should_record(cmd)
            {
                Self::push_if_valid(cmd, recorded);
                return;
            }
        }
        Self::push_fallback(pending, recorded);
    }

    /// 观察用户输入。仅在主屏提示符行提交回车时建立或结算记录。
    /// 返回本次调用是否直接向 `recorded` 写入了新命令。
    pub fn on_input(
        &mut self,
        term: &Screen,
        bytes: &[u8],
        recorded: &mut Vec<CommandRun>,
    ) -> bool {
        if !main_screen(term) || bytes.is_empty() {
            return false;
        }
        if !matches!(bytes.last(), Some(b'\r' | b'\n')) {
            return false;
        }

        let before = recorded.len();
        if self.pending.is_some() {
            self.flush_pending(term, recorded);
        }

        let cur = cursor(term);
        let Some((start, end)) = logical_bounds(term, cur) else {
            return recorded.len() != before;
        };
        let line = text(term, start, end + 1);
        let Some((_, screen_cmd)) = split_shell_prompt(&line) else {
            return recorded.len() != before;
        };
        let screen_trimmed = screen_cmd.trim();
        let space_before_cursor = cursor_preceded_by_space(term);
        let submitted_lines = extract_submitted_lines(bytes);

        // 多行内联发送（如多行命令片段或无括号粘贴）：排除 heredoc（`<<`）避免把正文
        // 当成独立命令；常规多行顺序逐条落账。
        if submitted_lines.len() > 1 && !submitted_lines[0].contains("<<") {
            let first = if screen_trimmed.is_empty() {
                submitted_lines[0].to_owned()
            } else {
                join_prefix_and_inline(screen_trimmed, submitted_lines[0], space_before_cursor)
            };
            Self::push_if_valid(&first, recorded);
            for line in &submitted_lines[1..] {
                Self::push_if_valid(line, recorded);
            }
            return recorded.len() != before;
        }

        let snapshot = (!screen_trimmed.is_empty()).then(|| screen_trimmed.to_owned());
        let inline_cmd = submitted_lines.first().copied();
        let inline_fallback = match (snapshot.as_deref(), inline_cmd) {
            (Some(prefix), Some(inline)) => {
                Some(join_prefix_and_inline(prefix, inline, space_before_cursor))
            }
            (None, Some(inline)) => Some(inline.to_owned()),
            (_, None) => None,
        };

        self.pending = Some(PendingCommand {
            row: start,
            snapshot,
            inline_fallback,
        });
        recorded.len() != before
    }

    /// 字节喂入屏幕后同步状态：一旦光标离开提交行、进入备用屏或清屏，立刻定稿。
    pub fn sync(
        &mut self,
        term: &Screen,
        screen_cleared: bool,
        recorded: &mut Vec<CommandRun>,
    ) {
        let Some(pending) = self.pending.as_ref() else {
            return;
        };
        if !main_screen(term) || screen_cleared {
            let pending = self.pending.take().unwrap();
            Self::push_fallback(pending, recorded);
            return;
        }

        let cur = cursor(term);
        if cur < pending.row {
            let pending = self.pending.take().unwrap();
            Self::push_fallback(pending, recorded);
            return;
        }

        let end = logical_end(term, pending.row, cur);
        if cur > end {
            let pending = self.pending.take().unwrap();
            let line = text(term, pending.row, end + 1);
            if let Some((_, cmd)) = split_shell_prompt(&line)
                && should_record(cmd)
            {
                Self::push_if_valid(cmd, recorded);
            } else {
                Self::push_fallback(pending, recorded);
            }
            return;
        }

        // 光标仍在第 `pending.row` 行，但原本可见的命令已被原地清成空提示符
        // （例如第 0 行执行 `clear` 用行擦除重画提示符）。
        if cur == pending.row && pending.snapshot.is_some() {
            let line = text(term, pending.row, end + 1);
            if split_shell_prompt(&line).is_some_and(|(_, cmd)| cmd.trim().is_empty()) {
                let pending = self.pending.take().unwrap();
                Self::push_fallback(pending, recorded);
            }
        }
    }

    /// 回卷驱逐时同步修正行锚点；若待定行被瞬间刷出回卷区则用兜底快照立刻结算。
    pub fn on_evict(&mut self, count: i32, recorded: &mut Vec<CommandRun>) {
        if count == 0 {
            return;
        }
        let Some(pending) = self.pending.as_mut() else {
            return;
        };
        pending.row -= count;
        if pending.row < 0 {
            let pending = self.pending.take().unwrap();
            Self::push_fallback(pending, recorded);
        }
    }

    /// 清屏复位（`CSI 3 J` / `ESC c` / `Emulator::clear`）前先结算待定命令。
    pub fn on_reset(&mut self, recorded: &mut Vec<CommandRun>) {
        if let Some(pending) = self.pending.take() {
            Self::push_fallback(pending, recorded);
        }
    }

    /// 会话断开或子进程退出时结算最后一条待定命令（例如 `exit` / `reboot`）。
    pub fn finish_on_exit(&mut self, term: &Screen, recorded: &mut Vec<CommandRun>) {
        self.flush_pending(term, recorded);
    }

    /// 列数变化前采集逻辑行起点，仅在存在待定命令时工作。
    pub fn logical_starts(&self, term: &Screen) -> Vec<i32> {
        if self.pending.is_none() || term.mode().contains(TermMode::ALT_SCREEN) {
            return Vec::new();
        }
        (0..=cursor(term))
            .rev()
            .filter(|&i| i == 0 || !wraps(term, i - 1))
            .collect()
    }

    /// 列数变化后重映射待定命令的行锚点；若已失效则先用兜底快照结算。
    pub fn reflow(&mut self, term: &Screen, old: &[i32], recorded: &mut Vec<CommandRun>) {
        if self.pending.is_none() || term.mode().contains(TermMode::ALT_SCREEN) || old.is_empty() {
            return;
        }
        let new = self.logical_starts(term);
        let mapped = self.pending.as_ref().and_then(|p| {
            let i = old.binary_search_by(|n| p.row.cmp(n)).ok()?;
            new.get(i).copied()
        });
        match mapped {
            Some(row) => {
                if let Some(p) = self.pending.as_mut() {
                    p.row = row;
                }
            }
            None => {
                if let Some(pending) = self.pending.take() {
                    Self::push_fallback(pending, recorded);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/terminal/history.rs"]
mod tests;
