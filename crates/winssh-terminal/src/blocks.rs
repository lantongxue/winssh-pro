//! 命令块模型与输出捕获。
//!
//! 命令块模式把交互式 shell 里的每一条命令及其输出切成独立区块：
//! 带着命令文本、目录、开始时间、耗时、退出码，以及保留完整 ANSI 色彩与字形的
//! 输出行。
//!
//! 边界全部来自 OSC 133 语义提示符标记（见 [`super::semantic`]）：
//! - `133;C` 开块：记录命令文本、目录、起始时间戳，并启动一份轻量的捕获用 `Term`；
//! - 运行期间把主屏输出同时喂给捕获 `Term`（备用屏如 `vim`/`htop` 直接跳过，零额外开销）；
//! - `133;D[;code]`（或下一条 `133;A` 兜底）封块：算出耗时、提取带样式行与纯文本，
//!   落成不可变的 [`CommandBlock`]。
//!
//! 用独立捕获 `Term` 而不是事后从主缓冲倒推有两个好处：
//! 1. 主缓冲回卷区打满（10,000 行）时坐标不会漂移；
//! 2. `curl` / `cargo build` 等 `\r` 原地刷新的进度条会被解析器自然收敛成干净的终态行，
//!    同时保留全部 16/256/24-bit 色彩、粗斜体、下划线、反显与宽字符软换行信息。

use std::{
    ops::Range,
    sync::Arc,
    time::{Duration, Instant},
};

use alacritty_terminal::{
    event::VoidListener,
    grid::{Dimensions, Grid},
    index::{Column, Line},
    term::{
        Term,
        cell::{Cell as AlacCell, Flags},
    },
    vte::ansi::{Color as AnsiColor, NamedColor},
};
use gpui_kit::SharedString;

use super::emulator::is_default_background;

/// 单条终端窗格最多保留多少个已完成命令块，防止长会话内存无限增长。
pub const MAX_BLOCKS: usize = 500;

/// 单个命令块最多保留多少行输出历史。
pub const MAX_BLOCK_OUTPUT_LINES: usize = 2_000;

/// 单窗格所有已完成块的总预算。单靠条数无法约束大量彩色、长行输出。
pub(crate) const MAX_RETAINED_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_RETAINED_LINES: usize = 20_000;

/// 单个命令块捕获的原始字节上限（4 MiB）。
///
/// 兜底 `yes` 或 `cat huge.log` 这类巨量刷屏：超过上限后停止喂给捕获 `Term`
/// 并标记 `truncated = true`，不拖慢主终端渲染，也不撑爆内存。
pub const MAX_CAPTURE_BYTES: usize = 4 * 1024 * 1024;

/// 一行输出里连续同样式的一段字节区间。
///
/// 存的是语义化的 [`AnsiColor`] 而不是烘焙好的 `Hsla`：切换终端配色方案或
/// 明暗主题时，所有已经捕获的命令块会立刻跟着换色。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StyledSpan {
    /// 在所属 [`CapturedLine::text`] 中的 UTF-8 字节范围。
    pub range: Range<usize>,
    pub fg: AnsiColor,
    /// `None` 表示沿用终端默认底色。
    pub bg: Option<AnsiColor>,
    pub bold: bool,
    pub italic: bool,
    pub dim: bool,
    pub underline: bool,
    pub undercurl: bool,
    pub strikeout: bool,
}

impl StyledSpan {
    fn same_style(&self, other: &SpanStyle) -> bool {
        self.fg == other.fg
            && self.bg == other.bg
            && self.bold == other.bold
            && self.italic == other.italic
            && self.dim == other.dim
            && self.underline == other.underline
            && self.undercurl == other.undercurl
            && self.strikeout == other.strikeout
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SpanStyle {
    fg: AnsiColor,
    bg: Option<AnsiColor>,
    bold: bool,
    italic: bool,
    dim: bool,
    underline: bool,
    undercurl: bool,
    strikeout: bool,
}

impl SpanStyle {
    fn from_cell(cell: &AlacCell) -> Self {
        let mut fg = cell.fg;
        let mut bg = cell.bg;
        if cell.flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut fg, &mut bg);
        }
        Self {
            fg,
            bg: (!is_default_background(bg)).then_some(bg),
            bold: cell.flags.contains(Flags::BOLD),
            italic: cell.flags.contains(Flags::ITALIC),
            dim: cell.flags.contains(Flags::DIM),
            underline: cell.flags.intersects(Flags::ALL_UNDERLINES),
            undercurl: cell.flags.contains(Flags::UNDERCURL),
            strikeout: cell.flags.contains(Flags::STRIKEOUT),
        }
    }

    fn is_default(&self) -> bool {
        self.fg == AnsiColor::Named(NamedColor::Foreground)
            && self.bg.is_none()
            && !self.bold
            && !self.italic
            && !self.dim
            && !self.underline
            && !self.undercurl
            && !self.strikeout
    }
}

/// 命令块内捕获的一行输出。
///
/// 普通无装饰文本行的 `spans` 为空（零额外分配），渲染直接画 `text`；
/// 带颜色/粗斜体的行只把非默认样式区间记在 `spans` 里，交给 GPUI `StyledText`。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapturedLine {
    pub text: SharedString,
    pub spans: Vec<StyledSpan>,
    /// 该物理行是否通过软换行（`WRAPLINE`）衔接到下一行；复制纯文本时据此拼接。
    pub wrapped: bool,
}

/// 正在执行中的命令块元数据。
#[derive(Clone, Debug)]
pub struct ActiveBlock {
    pub id: u64,
    pub command: SharedString,
    pub cwd: Option<SharedString>,
    pub started_at: Instant,
    /// 开始时刻的本地时钟文本（`HH:MM:SS`）。
    pub started_wall: SharedString,
    pub used_alt_screen: bool,
}

/// 一条已执行完毕的命令块，不可变快照。
#[derive(Clone, Debug)]
pub struct CommandBlock {
    pub id: u64,
    pub command: SharedString,
    pub cwd: Option<SharedString>,
    /// 开始时刻的本地时钟文本（`HH:MM:SS`）。
    pub started_wall: SharedString,
    pub duration: Duration,
    /// `None` 表示对端 shell 未通过 `OSC 133;D;code` 上报退出码。
    pub exit_code: Option<i32>,
    /// 捕获的带样式输出行；`Arc` 共享使界面每帧读取零拷贝。
    pub lines: Arc<[CapturedLine]>,
    /// 预先拼接好的纯文本输出（软换行已合并），"复制输出" O(1) 直取。
    pub plain_output: SharedString,
    /// 输出是否因超过 [`MAX_BLOCK_OUTPUT_LINES`] 或 [`MAX_CAPTURE_BYTES`] 而截断。
    pub truncated: bool,
    /// 该命令运行期间是否切入过备用屏（如 `vim` / `htop` / `less`）。
    pub used_alt_screen: bool,
}

impl CommandBlock {
    pub(crate) fn retained_bytes(&self) -> usize {
        size_of::<Self>()
            + self.command.len()
            + self.cwd.as_ref().map_or(0, |cwd| cwd.len())
            + self.started_wall.len()
            + self.plain_output.len()
            + self.lines.iter().map(CapturedLine::retained_bytes).sum::<usize>()
    }

    /// 这条命令是否执行成功；没有退出码时返回 `None`。
    pub fn succeeded(&self) -> Option<bool> {
        self.exit_code.map(|code| code == 0)
    }

    /// 捕获到的输出行数。
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// 是否有可复制的非空输出。
    pub fn has_output(&self) -> bool {
        !self.plain_output.is_empty()
    }

    /// 拼出「命令 + 输出」整段文本，供右键「复制命令与输出」使用。
    pub fn copy_text_with_command(&self) -> String {
        if self.plain_output.is_empty() {
            format!("$ {}", self.command)
        } else {
            format!("$ {}\n{}", self.command, self.plain_output)
        }
    }
}

impl CapturedLine {
    fn retained_bytes(&self) -> usize {
        size_of::<Self>() + self.text.len() + self.spans.capacity() * size_of::<StyledSpan>()
    }
}

/// 命令块模式底部「实时活动终端」的切片窗口。
///
/// 底层 PTY 仍保持完整窗格行列数（确保 `ls` / `git` / `vim` / `htop` 拿到正确尺寸），
/// 但底部活动区只绘制从当前提示符或运行中命令输出开始的活跃行切片，
/// 绝不把上一条已完成命令的残余行漏进提示符上方。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveSlice {
    /// 切片第 0 行对应的缓冲行号（与 [`Content::cells`] 同一坐标系）。
    pub first_line: i32,
    /// 切片要绘制的行数（至少 1 行）。
    pub rows: usize,
    /// 当前运行中输出是否超出 `rows` 行（底部处于跟随尾端的状态）。
    pub has_more_above: bool,
}

/// 把命令执行耗时格式化成紧凑易读的短文本。
///
/// - `0ms` / `<1ms`（亚毫秒非零）
/// - `1ms` – `999ms`
/// - `1.00s` – `9.99s`（保留两位小数）
/// - `10.0s` – `59.9s`（保留一位小数）
/// - `1m 05s` – `59m 59s`
/// - `1h 02m` 及以上
pub fn format_duration(duration: Duration) -> SharedString {
    if duration.is_zero() {
        return SharedString::new_static("0ms");
    }
    let millis = duration.as_millis();
    if millis == 0 {
        return SharedString::new_static("<1ms");
    }
    if millis < 1_000 {
        return SharedString::from(format!("{millis}ms"));
    }
    let secs = duration.as_secs_f64();
    if secs < 10.0 {
        return SharedString::from(format!("{secs:.2}s"));
    }
    if secs < 60.0 {
        return SharedString::from(format!("{secs:.1}s"));
    }
    let total_secs = duration.as_secs();
    if total_secs < 3_600 {
        let mins = total_secs / 60;
        let rem_secs = total_secs % 60;
        return SharedString::from(format!("{mins}m {rem_secs:02}s"));
    }
    let hours = total_secs / 3_600;
    let rem_mins = (total_secs % 3_600) / 60;
    SharedString::from(format!("{hours}h {rem_mins:02}m"))
}

/// 从子进程上报的窗口标题（通常是 `user@host: /path/to/dir`）里拆出当前目录。
pub fn parse_cwd_from_title(title: Option<&str>) -> Option<SharedString> {
    super::cwd::parse_title_directory(title?).map(SharedString::from)
}

/// 从捕获用 `Term` 中提取带样式的输出行和纯文本。
///
/// 返回 `(lines, plain_output, truncated_by_history)`。
/// `strip_leading_blank` 在少数 shell 先发 `133;C` 再回显 `\r\n` 时剥掉开头那一行空行。
pub(crate) fn extract_captured_output(
    term: &Term<VoidListener>,
    strip_leading_blank: bool,
) -> (Arc<[CapturedLine]>, SharedString, bool) {
    let grid = term.grid();
    let cols = grid.columns();
    let mut history_truncated = grid.history_size() >= MAX_BLOCK_OUTPUT_LINES;
    if cols == 0 {
        return (Arc::from([]), SharedString::default(), history_truncated);
    }

    let top = grid.topmost_line().0;
    let bottom = grid.bottommost_line().0;

    // 找最后一个非空白行：屏幕下方没写到过的空行不算输出。
    let Some(last_non_empty) = (top..=bottom)
        .rev()
        .find(|&line| !row_is_blank(grid, line, cols))
    else {
        return (Arc::from([]), SharedString::default(), history_truncated);
    };

    let mut first = top;
    if strip_leading_blank && first <= last_non_empty && row_is_blank(grid, first, cols) {
        first += 1;
    }
    if first > last_non_empty {
        return (Arc::from([]), SharedString::default(), history_truncated);
    }

    // history_size 只包含屏幕上沿之前的部分，屏幕可见行还得一起算。
    if last_non_empty - first + 1 > MAX_BLOCK_OUTPUT_LINES as i32 {
        first = last_non_empty + 1 - MAX_BLOCK_OUTPUT_LINES as i32;
        history_truncated = true;
    }
    let mut lines = Vec::with_capacity((last_non_empty - first + 1) as usize);
    let mut budget = MAX_RETAINED_BYTES / 2;
    let mut plain = String::new();
    let last_col = cols - 1;

    for line_idx in first..=last_non_empty {
        let row = &grid[Line(line_idx)];
        let wrapped = row[Column(last_col)].flags.contains(Flags::WRAPLINE);

        // 软换行行保留行尾空格（下一行紧接着拼在后面）；硬换行行裁掉行尾默认空白。
        let end_col = if wrapped {
            Some(last_col)
        } else {
            (0..cols).rev().find(|&col| !cell_is_blank(&row[Column(col)]))
        };

        let captured = match end_col {
            None => CapturedLine {
                text: SharedString::default(),
                spans: Vec::new(),
                wrapped,
            },
            Some(end_col) => extract_row(row, end_col, wrapped),
        };

        // 同时计入纯文本副本。极端情况下每个字符各带一段样式，需在分配下一行前停下。
        let Some(left) = budget.checked_sub(captured.retained_bytes() + captured.text.len() + 1) else {
            history_truncated = true;
            break;
        };
        budget = left;
        if !lines.is_empty() && !lines.last().is_some_and(|prev: &CapturedLine| prev.wrapped) {
            plain.push('\n');
        }
        plain.push_str(&captured.text);
        lines.push(captured);
    }

    (
        Arc::from(lines),
        SharedString::from(plain),
        history_truncated,
    )
}

fn extract_row(row: &alacritty_terminal::grid::Row<AlacCell>, end_col: usize, wrapped: bool) -> CapturedLine {
    let mut text = String::new();
    let mut spans: Vec<StyledSpan> = Vec::new();

    for col in 0..=end_col {
        let cell = &row[Column(col)];
        if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        let zero_width = cell.zerowidth().filter(|chars| !chars.is_empty());

        let start = text.len();
        text.push(cell.c);
        if let Some(chars) = zero_width {
            for &ch in chars {
                text.push(ch);
            }
        }
        let end = text.len();

        let style = SpanStyle::from_cell(cell);
        if !style.is_default() {
            match spans.last_mut() {
                Some(last) if last.range.end == start && last.same_style(&style) => {
                    last.range.end = end;
                }
                _ => spans.push(StyledSpan {
                    range: start..end,
                    fg: style.fg,
                    bg: style.bg,
                    bold: style.bold,
                    italic: style.italic,
                    dim: style.dim,
                    underline: style.underline,
                    undercurl: style.undercurl,
                    strikeout: style.strikeout,
                }),
            }
        }
    }

    CapturedLine {
        text: SharedString::from(text),
        spans,
        wrapped,
    }
}

fn cell_is_blank(cell: &AlacCell) -> bool {
    cell.c == ' '
        && is_default_background(cell.bg)
        && !cell
            .flags
            .intersects(Flags::ALL_UNDERLINES | Flags::INVERSE | Flags::STRIKEOUT)
        && !cell.flags.contains(Flags::WIDE_CHAR_SPACER)
        && cell.zerowidth().is_none_or(|z| z.is_empty())
}

fn row_is_blank(grid: &alacritty_terminal::grid::Grid<AlacCell>, line: i32, cols: usize) -> bool {
    let row = &grid[Line(line)];
    (0..cols).all(|col| cell_is_blank(&row[Column(col)]))
}

/// 在 prepaint 取快照之前，从实时网格算这一帧要留给活动区的行数。
/// 通常光标就在底行，不必遍历网格。往上改多行命令时，把光标以下的非空行也算上。
pub(crate) fn compute_live_slice(
    grid: &Grid<AlacCell>,
    anchor_line: i32,
    max_rows: usize,
) -> LiveSlice {
    let offset = grid.display_offset() as i32;
    let bottom = grid.bottommost_line().0 - offset;
    let cap = max_rows.clamp(1, grid.screen_lines()) as i32;
    let cursor = grid.cursor.point.line.0;
    // Ctrl+L 等操作会把光标带回锚点以上，不能让输入行跟着消失。
    let anchor = anchor_line.min(cursor).clamp(-offset, bottom);
    let end = if offset > 0 {
        bottom
    } else {
        (cursor + 1..=bottom)
            .rev()
            .find(|&line| !row_is_blank(grid, line, grid.columns()))
            .unwrap_or(cursor)
    };
    let first_line = anchor.max(end + 1 - cap);
    LiveSlice {
        first_line,
        rows: (end + 1 - first_line) as usize,
        has_more_above: first_line > anchor_line.min(cursor),
    }
}

#[cfg(test)]
#[path = "tests/terminal/blocks.rs"]
mod tests;
