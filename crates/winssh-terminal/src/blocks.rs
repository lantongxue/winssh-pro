//! 终端内的命令折叠。只索引主屏已有的回显，不保存用户按键、输出副本或第二份 Term。
//! 坐标从回卷区头部起算，软换行仍属同一条命令。末尾提示符和光标永远留在原网格。

use alacritty_terminal::{
    grid::Dimensions,
    index::{Column, Line, Point},
    term::{Term, TermMode, cell::Flags},
};

use winssh_domain::command_history::should_record;

use super::{
    cwd::{parse_prompt_directories, split_shell_prompt},
    emulator::EventProxy,
    projection::Projection,
};

const MAX_BLOCKS: usize = 500;
const MAX_COMMAND_ROWS: i32 = 32;

/// 一帧内可见的命令块区域。`row` 是命令提示符的屏幕行（没有可见提示符时
/// 回退为区域起始行），`arrow_row` 才是折叠箭头实际应当绘制的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandFold {
    pub id: u64,
    pub row: usize,
    /// 命令提示符所在行在当前视口内的位置。提示符滚出视口时为 `None`，但
    /// `start_row` / `end_row` 仍用于给视口中残留的输出画背景。
    pub arrow_row: Option<usize>,
    /// 当前投影中的命令块起始显示行（含命令提示符）。
    pub start_row: usize,
    /// 当前投影中的命令行表头结束显示行（不含首行输出）。
    /// 支持软换行跨多行的命令；表头整段滚出视口上方时等于 `start_row`。
    pub header_end_row: usize,
    /// 当前投影中的命令块结束显示行（不含下一条命令提示符）。
    /// 折叠时只覆盖命令行，展开时还包括输出行。
    pub end_row: usize,
    /// 命令块顶部已超出视口上沿，绘制时上圆角与上边线切平。
    pub clipped_top: bool,
    /// 命令块底部已超出视口下沿，绘制时下圆角与下边线切平。
    pub clipped_bottom: bool,
    pub collapsed: bool,
    pub lines: usize,
}

/// 正在执行中的命令块区域（用户已按回车提交，尚未看到下一条命令提示符）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunningFold {
    pub start_row: usize,
    pub header_end_row: usize,
    pub end_row: usize,
    pub clipped_top: bool,
    pub clipped_bottom: bool,
}

struct Header {
    start: i32,
    output: i32,
    marker: char,
    bare: bool,
    submitted: bool,
    cwd: Option<String>,
}

struct Block {
    id: u64,
    header: Header,
    end: i32,
    collapsed: bool,
}

#[derive(Default)]
pub(crate) struct BlockTracker {
    pub enabled: bool,
    next_id: u64,
    blocks: Vec<Block>,
    /// 尚未解析的第一个逻辑行。正在编辑的一行不会被当作已提交的命令。
    scan_from: i32,
    pending: Option<Header>,
    /// 回车时只记行号和目录，等 SSH 回显到齐后再读命令。
    submitted: Option<(i32, Option<String>)>,
    /// 最后一包恰好以 "$ " 结束时还不能断言是提示符。下次输入确认，继续输出则复查。
    provisional: bool,
}

type Screen = Term<EventProxy>;

fn history(term: &Screen) -> i32 {
    term.history_size() as i32
}

fn cursor(term: &Screen) -> i32 {
    history(term) + term.grid().cursor.point.line.0
}

fn wraps(term: &Screen, row: i32) -> bool {
    term.grid()[Line(row - history(term))][term.last_column()]
        .flags
        .contains(Flags::WRAPLINE)
}

/// 仅当调用者已确认整个范围还在网格里时取文本。保留宽字符和组合字符。
fn text(term: &Screen, start: i32, end: i32) -> String {
    let h = history(term);
    term.bounds_to_string(
        Point::new(Line(start - h), Column(0)),
        Point::new(Line(end - h - 1), term.last_column()),
    )
}

fn main_screen(term: &Screen) -> bool {
    !term
        .mode()
        .intersects(TermMode::ALT_SCREEN | TermMode::MOUSE_MODE)
}

fn project_header_end(
    header_last: i32,
    first: i32,
    last: i32,
    h: i32,
    offset: i32,
    start_row: usize,
    end_row: usize,
    view: &Projection,
) -> usize {
    if header_last < first {
        start_row
    } else if header_last > last {
        end_row
    } else {
        view.visual(header_last - h)
            .map_or(start_row, |line| (line + offset + 1).max(0) as usize)
            .clamp(start_row, end_row)
    }
}

impl BlockTracker {
    pub fn clear(&mut self) {
        self.blocks.clear();
        self.provisional = false;
        self.scan_from = 0;
        self.pending = None;
        self.submitted = None;
    }

    pub fn input(&mut self, term: &Screen, submit: bool, cwd: impl FnOnce() -> Option<String>) {
        if !self.enabled || !main_screen(term) {
            return;
        }
        self.provisional = false;
        if !submit {
            return;
        }
        let mut row = cursor(term);
        while row > 0 && wraps(term, row - 1) {
            row -= 1;
            if cursor(term) - row >= MAX_COMMAND_ROWS {
                return;
            }
        }
        // 无回显密码、交互式程序的输入都不能单独开块。
        if split_shell_prompt(&text(term, row, cursor(term) + 1)).is_some() {
            self.submitted = Some((row, cwd()));
        }
    }

    /// 只检查新完成的逻辑行和光标行。启用时也能从已有回卷中识别成对的提示符。
    pub fn sync(&mut self, term: &Screen) {
        if !self.enabled || !main_screen(term) {
            return;
        }
        let last = cursor(term);
        if self.provisional {
            self.provisional = false;
            if self.blocks.last().is_some_and(|b| b.end == self.scan_from) && last >= self.scan_from
            {
                let current = text(term, self.scan_from, self.scan_from + 1);
                if split_shell_prompt(&current).is_some_and(|(_, command)| command.is_empty()) {
                    // 分隔符、空格和颜色复位可能各在一个包，等后续键入或换行再确认。
                    self.provisional = last == self.scan_from;
                } else {
                    self.pending = self.blocks.pop().map(|b| b.header);
                }
            }
        }
        if last < self.scan_from {
            // 光标被地址指令移回了旧内容，不能让已折叠的输出盖住编辑行。
            self.blocks.retain(|b| b.end <= last);
            self.scan_from = last;
            self.pending = None;
            self.submitted = None;
        }
        while self.scan_from <= last {
            let start = self.scan_from;
            let mut end = start;
            while end < last && wraps(term, end) {
                end += 1;
            }
            let editing = end == last;
            if !editing {
                self.scan_from = end + 1;
            }
            // 已知用户按下了回车：中途输出里的 "$ example"、"# 注释" 不能另开块。
            let is_output = self.pending.as_ref().is_some_and(|p| p.submitted)
                && !editing
                && !self
                    .submitted
                    .as_ref()
                    .is_some_and(|(row, _)| *row == start);
            if !is_output && end - start < MAX_COMMAND_ROWS && (!editing || self.pending.is_some())
            {
                self.observe_line(term, start, end, editing);
            }
            if editing {
                break;
            }
        }
    }

    fn observe_line(&mut self, term: &Screen, start: i32, end: i32, editing: bool) {
        // 普通日志行绝大部分不含分隔符，不必给每行分配字符串。
        let h = history(term);
        if !(start..=end).any(|row| {
            term.grid()[Line(row - h)][..Column(term.columns())]
                .iter()
                .any(|c| matches!(c.c, '$' | '#' | '%' | '>' | '❯' | '➜'))
        }) {
            return;
        }
        let line = text(term, start, end + 1);
        let Some((prefix, command)) = split_shell_prompt(&line) else {
            return;
        };
        let Some(marker) = prefix.chars().last() else {
            return;
        };
        let bare = prefix.len() == marker.len_utf8();
        let submitted = self
            .submitted
            .as_ref()
            .is_some_and(|(row, _)| *row == start);
        if let Some(previous) = &self.pending
            && !submitted
            && (previous.marker != marker
                || previous.bare != bare
                || (editing && previous.submitted && !command.is_empty()))
        {
            return;
        }
        if let Some(header) = self.pending.take()
            && header.output < start
        {
            self.provisional = editing && header.submitted;
            self.next_id = self.next_id.wrapping_add(1);
            self.blocks.push(Block {
                id: self.next_id,
                header,
                end: start,
                collapsed: false,
            });
            if self.blocks.len() > MAX_BLOCKS {
                self.blocks.remove(0);
            }
        }
        if editing {
            return;
        }
        let cwd = if submitted {
            self.submitted.take().and_then(|(_, cwd)| cwd)
        } else {
            None
        };
        if should_record(command) {
            self.pending = Some(Header {
                start,
                output: end + 1,
                marker,
                bare,
                submitted,
                cwd: cwd.or_else(|| parse_prompt_directories(&[prefix]).into_iter().next()),
            });
        }
    }

    /// 缓冲区满时被挤掉的行要从所有锚点扣掉，表头已经滚出的块直接失效。
    pub fn evict(&mut self, count: i32) {
        if count == 0 {
            return;
        }
        self.blocks.retain_mut(|b| {
            b.header.start -= count;
            b.header.output -= count;
            b.end -= count;
            b.header.start >= 0
        });
        self.pending = self
            .pending
            .take()
            .filter(|p| p.start >= count)
            .map(|mut p| {
                p.start -= count;
                p.output -= count;
                p
            });
        self.submitted = self
            .submitted
            .take()
            .filter(|(r, _)| *r >= count)
            .map(|(r, cwd)| (r - count, cwd));
        self.scan_from = (self.scan_from - count).max(0);
    }

    /// 改变列数会重排软换行。以光标为基准对齐新旧逻辑行的起点，丢弃已被挤出的块。
    pub fn logical_starts(&self, term: &Screen) -> Vec<i32> {
        if !self.enabled || !main_screen(term) {
            return Vec::new();
        }
        (0..=cursor(term))
            .rev()
            .filter(|&i| i == 0 || !wraps(term, i - 1))
            .collect()
    }

    pub fn reflow(&mut self, term: &Screen, old: &[i32]) {
        let new = self.logical_starts(term);
        let remap = |row: i32| {
            let i = old.binary_search_by(|n| row.cmp(n)).ok()?;
            new.get(i).copied()
        };
        let Some(start) = remap(self.scan_from) else {
            self.clear();
            self.sync(term);
            return;
        };
        self.scan_from = start;
        self.blocks.retain_mut(|b| {
            let (Some(start), Some(output), Some(end)) =
                (remap(b.header.start), remap(b.header.output), remap(b.end))
            else {
                return false;
            };
            b.header.start = start;
            b.header.output = output;
            b.end = end;
            true
        });
        self.pending = self.pending.take().and_then(|mut p| {
            p.start = remap(p.start)?;
            p.output = remap(p.output)?;
            Some(p)
        });
        self.submitted = self
            .submitted
            .take()
            .and_then(|(row, cwd)| Some((remap(row)?, cwd)));
    }

    pub fn projection(&self, term: &Screen, search: bool) -> Projection {
        let grid = term.grid();
        let h = history(term);
        let hidden = self
            .blocks
            .iter()
            .filter(|b| b.collapsed && b.end <= cursor(term))
            .map(|b| b.header.output - h..b.end - h);
        if self.enabled && !search && main_screen(term) {
            Projection::new(
                grid.history_size(),
                grid.screen_lines(),
                grid.display_offset(),
                hidden,
            )
        } else {
            Projection::new(
                grid.history_size(),
                grid.screen_lines(),
                grid.display_offset(),
                std::iter::empty(),
            )
        }
    }

    pub fn visible(
        &self,
        term: &Screen,
        view: &Projection,
        search: bool,
        folds: &mut Vec<CommandFold>,
    ) {
        folds.clear();
        if !self.enabled || search || !main_screen(term) {
            return;
        }
        let h = history(term);
        let visible_rows = view.visible_rows();
        if visible_rows == 0 {
            return;
        }
        let offset = view.offset() as i32;
        let first_display = -offset;
        let last_display = visible_rows as i32 - 1 - offset;
        let first = view.physical(first_display) + h;
        let last = view.physical(last_display) + h;
        // 输出可能还在视口里，而它所属的命令提示符已经滚到上方。保留这类
        // 块的背景区域，但不在输出行上凭空放一个折叠箭头。
        let index = self.blocks.partition_point(|b| b.end <= first);
        for block in &self.blocks[index..] {
            if block.header.start > last {
                break;
            }
            if block.end > cursor(term) {
                break;
            }
            let region_end = if block.collapsed {
                block.header.output - 1
            } else {
                block.end - 1
            };
            if region_end < first {
                continue;
            }
            let start_row = view
                .visual(block.header.start - h)
                .map_or(0, |line| (line + offset).max(0) as usize)
                .min(visible_rows);
            let Some(last_line) = view.visual(region_end - h) else {
                continue;
            };
            let end_row = ((last_line + offset + 1).max(0) as usize).min(visible_rows);
            let arrow_row = view.visual(block.header.start - h).and_then(|line| {
                let row = line + offset;
                (0..visible_rows as i32)
                    .contains(&row)
                    .then_some(row as usize)
            });
            if end_row <= start_row {
                continue;
            }
            let header_end_row = project_header_end(
                block.header.output - 1,
                first,
                last,
                h,
                offset,
                start_row,
                end_row,
                view,
            );
            folds.push(CommandFold {
                id: block.id,
                row: arrow_row.unwrap_or(start_row),
                arrow_row,
                start_row,
                header_end_row,
                end_row,
                clipped_top: block.header.start < first,
                clipped_bottom: region_end > last,
                collapsed: block.collapsed,
                lines: (block.end - block.header.output) as usize,
            });
        }
    }

    /// 正在执行的命令在当前视口内的可见范围。仅对用户显式按回车提交的命令生效。
    pub fn running(&self, term: &Screen, view: &Projection, search: bool) -> Option<RunningFold> {
        if !self.enabled || search || !main_screen(term) {
            return None;
        }
        let pending = self.pending.as_ref().filter(|p| p.submitted)?;
        let cur = cursor(term);
        if cur < pending.output {
            return None;
        }
        let visible_rows = view.visible_rows();
        if visible_rows == 0 {
            return None;
        }
        let h = history(term);
        let offset = view.offset() as i32;
        let first = view.physical(-offset) + h;
        let last = view.physical(visible_rows as i32 - 1 - offset) + h;
        if pending.start > last || cur < first {
            return None;
        }
        let start_row = view
            .visual(pending.start - h)
            .map_or(0, |line| (line + offset).max(0) as usize)
            .min(visible_rows);
        let end_line = view.visual(cur - h)?;
        let end_row = ((end_line + offset + 1).max(0) as usize).min(visible_rows);
        if end_row <= start_row {
            return None;
        }
        let header_end_row = project_header_end(
            pending.output - 1,
            first,
            last,
            h,
            offset,
            start_row,
            end_row,
            view,
        );
        Some(RunningFold {
            start_row,
            header_end_row,
            end_row,
            clipped_top: pending.start < first,
            clipped_bottom: cur > last,
        })
    }

    pub fn toggle(&mut self, term: &mut Screen, id: Option<u64>, collapsed: bool) {
        if !self.enabled || !main_screen(term) {
            return;
        }
        let old = self.projection(term, false);
        let mut anchor = None;
        for b in &mut self.blocks {
            if let Some(id) = id {
                if b.id != id {
                    continue;
                }
                anchor = Some(b.header.start - history(term));
                b.collapsed = !b.collapsed;
            } else {
                b.collapsed = collapsed;
            }
        }
        term.selection = None;
        let new = self.projection(term, false);
        // 展开长输出时尽量让按下的箭头留在原位，避免整块瞬间滑出视口。
        let offset = anchor
            .and_then(|line| Some(old.visual(line)? + old.offset() as i32 - new.visual(line)?))
            .map_or(new.offset(), |n| n.max(0) as usize);
        let delta = new.raw_offset(offset) as i32 - term.grid().display_offset() as i32;
        term.scroll_display(alacritty_terminal::grid::Scroll::Delta(delta));
    }

    fn block_at(&self, term: &Screen, line: i32) -> Option<&Block> {
        let row = line + history(term);
        let i = self.blocks.partition_point(|b| b.header.start <= row);
        self.blocks[..i]
            .last()
            .filter(|b| row < b.end && b.end <= cursor(term))
    }

    pub fn cwd_at(&self, term: &Screen, line: i32) -> Option<&str> {
        self.block_at(term, line)?.header.cwd.as_deref()
    }

    pub fn at(&self, term: &Screen, line: i32) -> Option<(u64, bool)> {
        let block = self.block_at(term, line)?;
        Some((block.id, block.collapsed))
    }

    pub fn copy(
        &self,
        term: &Screen,
        id: u64,
        include_command: bool,
        include_output: bool,
    ) -> Option<String> {
        let b = self
            .blocks
            .iter()
            .find(|b| b.id == id && b.end <= cursor(term))?;
        let mut result = String::new();
        if include_command {
            let line = text(term, b.header.start, b.header.output);
            result.push_str(split_shell_prompt(&line)?.1);
        }
        if include_output {
            if include_command {
                result.push('\n');
            }
            result.push_str(&text(term, b.header.output, b.end));
        }
        Some(result)
    }

    /// 供长输出吸顶条展示的单行命令摘要：将软换行与多余空白压成单空格。
    pub fn command_preview(&self, term: &Screen, id: u64) -> Option<String> {
        let raw = self.copy(term, id, true, false)?;
        let compact = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        (!compact.is_empty()).then_some(compact)
    }

    /// 将指定命令块的命令行滚动到视口顶部第一行。
    pub fn scroll_to_header(&self, term: &mut Screen, id: u64) -> bool {
        if !self.enabled || !main_screen(term) {
            return false;
        }
        let Some(block) = self
            .blocks
            .iter()
            .find(|b| b.id == id && b.end <= cursor(term))
        else {
            return false;
        };
        let view = self.projection(term, false);
        let Some(line) = view.visual(block.header.start - history(term)) else {
            return false;
        };
        let target_offset = (-line).max(0) as usize;
        let raw = view.raw_offset(target_offset);
        let delta = raw as i32 - term.grid().display_offset() as i32;
        if delta != 0 {
            term.scroll_display(alacritty_terminal::grid::Scroll::Delta(delta));
        }
        true
    }

    /// 当前已完成命令块的 `(总数, 已折叠数)`，供状态栏展示与一键切换。
    pub fn counts(&self, term: &Screen) -> (usize, usize) {
        if !self.enabled || !main_screen(term) {
            return (0, 0);
        }
        let cur = cursor(term);
        let mut total = 0;
        let mut collapsed = 0;
        for block in &self.blocks {
            if block.end <= cur {
                total += 1;
                if block.collapsed {
                    collapsed += 1;
                }
            }
        }
        (total, collapsed)
    }
}

#[cfg(test)]
#[path = "tests/terminal/blocks.rs"]
mod tests;
