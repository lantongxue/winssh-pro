//! 在原终端网格上折叠输出。物理行和显示行都以各自贴底时的首行为 0，
//! 回卷区为负数。只记录折叠区间和累计长度，取一屏快照时无需遍历回卷区。

use std::ops::Range;

#[derive(Debug)]
struct Gap {
    raw: Range<i32>,
    /// 从缓冲顶部到这个区间末尾（含本区间）一共藏了多少行。
    removed: i32,
}

#[derive(Debug, Default)]
pub(crate) struct Projection {
    gaps: Vec<Gap>,
    /// 折叠后能从回卷区补进屏幕的行数，也是两个坐标系原点的偏移。
    shift: i32,
    rows: usize,
    history: usize,
    offset: usize,
}

impl Projection {
    /// `hidden` 按物理行号从小到大排列，区间左闭右开。
    pub(crate) fn new(
        history: usize,
        rows: usize,
        raw_offset: usize,
        hidden: impl Iterator<Item = Range<i32>>,
    ) -> Self {
        let mut gaps = Vec::new();
        let mut removed = 0;
        let mut previous_end = -(history as i32);
        // 以视口底边为锚。底边以下剩多少可见行，滚动条就离底部多少行。
        // 这样折叠当前屏幕上方的大段输出时，贴底状态和正在阅读的内容都不动。
        let mut offset = raw_offset.min(history);
        let bottom = rows as i32 - offset as i32;
        for range in hidden {
            let raw = range.start.max(previous_end)..range.end.min(rows as i32);
            if raw.is_empty() {
                continue;
            }
            previous_end = raw.end;
            removed += raw.end - raw.start;
            if raw.end > bottom {
                offset -= (raw.end - raw.start.max(bottom)) as usize;
            }
            gaps.push(Gap { raw, removed });
        }

        let shift = history.min(removed as usize);
        let history = history - shift;
        Self {
            gaps,
            shift: shift as i32,
            rows,
            history,
            offset: offset.min(history),
        }
    }

    pub(crate) fn is_identity(&self) -> bool {
        self.gaps.is_empty()
    }

    pub(crate) fn history(&self) -> usize {
        self.history
    }

    pub(crate) fn offset(&self) -> usize {
        self.offset
    }

    /// 回卷区不够补齐一屏时，屏幕下方留白，PTY 的行数保持不变。
    pub(crate) fn visible_rows(&self) -> usize {
        let removed = self.gaps.last().map_or(0, |gap| gap.removed);
        self.rows - (removed - self.shift) as usize
    }

    /// 把滚轮或滚动条指定的显示偏移换回 Alacritty 的偏移。
    pub(crate) fn raw_offset(&self, offset: usize) -> usize {
        let offset = offset.min(self.history);
        if offset == 0 || self.is_identity() {
            return offset;
        }
        let last = self.rows as i32 - 1;
        (last - self.physical(last - offset as i32)) as usize
    }

    /// 显示行 → 物理行。拖选伸到屏幕下方留白时，停在最后一行。
    pub(crate) fn physical(&self, line: i32) -> i32 {
        if self.is_identity() {
            return line;
        }
        let last = self.visible_rows() as i32 - 1;
        if last < 0 {
            return self.rows.saturating_sub(1) as i32;
        }
        let line = line.min(last).max(-(self.history as i32)) - self.shift;
        // 每个区间之后的第一行在压紧后的序号为 raw.end - removed。
        let index = self
            .gaps
            .partition_point(|gap| gap.raw.end - gap.removed <= line);
        line + self.gaps[..index].last().map_or(0, |gap| gap.removed)
    }

    /// 物理行 → 显示行。隐藏的输出没有对应的显示行。
    pub(crate) fn visual(&self, line: i32) -> Option<i32> {
        let index = self.gaps.partition_point(|gap| gap.raw.start <= line);
        match self.gaps[..index].last() {
            Some(gap) if line < gap.raw.end => None,
            Some(gap) => Some(line + self.shift - gap.removed),
            None => Some(line + self.shift),
        }
    }

    pub(crate) fn hidden(&self) -> impl Iterator<Item = Range<i32>> + '_ {
        self.gaps.iter().map(|gap| gap.raw.clone())
    }
}

#[cfg(test)]
#[path = "tests/terminal/projection.rs"]
mod tests;
