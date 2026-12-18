//! 会话组多窗格排布：把 1~N 个成员按 [`GroupLayoutMode`] 组装成可拖拽分隔的网格。
//!
//! 全部底层分隔条沿用 `gpui_kit::component::{h_resizable, v_resizable, resizable_panel}`，
//! 与单会话分屏（[`crate::ui::panels::terminal::split`]）的外观、手感与最小尺寸一致。

use std::rc::Rc;

use gpui_kit::base::{ResizeHandleRenderer, ResizeHandleState};
use gpui_kit::component::{
    ActiveTheme as _, ResizableState, h_resizable, resizable_panel, v_resizable,
};
use gpui_kit::{
    AnyElement, App, AppContext as _, Axis, Entity, IntoElement as _, ParentElement as _, Pixels,
    Styled as _, div, prelude::FluentBuilder as _, px,
};

use crate::ui::bars::GroupLayoutMode;

/// 每个窗格的最小宽/高，防止拖到看不见。
const MIN_PANE_SIZE: Pixels = px(60.);

/// 分隔条拖拽指示药丸厚度。
const HANDLE_PILL_THICKNESS: Pixels = px(3.);

/// 计算在 [`GroupLayoutMode::Auto`] 下，每一行应该排几格。
///
/// - 1 台 → `[1]`
/// - 2 台 → `[2]`（左右两列）
/// - 3 台 → 特殊 1+2 布局（左列 1 格占满，右列上下 2 格），与单会话三格排法一致
/// - 4 台 → `[2, 2]`（经典 2×2 四宫格）
/// - 5 台 → `[3, 2]`
/// - 6 台 → `[3, 3]`（3×2 六宫格）
/// - 7~9 台 → 每行 3 格（最多 3 行）
/// - 更多 → 按每行 3 格顺延
pub fn auto_row_counts(total: usize) -> Vec<usize> {
    match total {
        0 => Vec::new(),
        1 => vec![1],
        2 => vec![2],
        3 => vec![1, 2],
        4 => vec![2, 2],
        n => {
            let cols = 3;
            let mut rows = Vec::new();
            let mut rem = n;
            while rem > 0 {
                let take = rem.min(cols);
                rows.push(take);
                rem -= take;
            }
            rows
        }
    }
}

/// 持有当前网格需要的所有 [`ResizableState`]。成员数或布局档位变化时调用
/// [`Self::reset`] 清空旧比例，让各格重新均分。
pub struct GroupSplitStates {
    outer: Entity<ResizableState>,
    inner: Vec<Entity<ResizableState>>,
}

impl GroupSplitStates {
    pub fn new(cx: &mut App) -> Self {
        Self {
            outer: cx.new(|_| ResizableState::default()),
            inner: Vec::new(),
        }
    }

    /// 重置所有分隔条比例（增减成员或切换布局档位时调用）。
    pub fn reset(&mut self, cx: &mut App) {
        self.outer.update(cx, |s, _| s.clear());
        for state in &self.inner {
            state.update(cx, |s, _| s.clear());
        }
        self.inner.clear();
    }

    fn ensure_inner(&mut self, count: usize, cx: &mut App) {
        while self.inner.len() < count {
            self.inner.push(cx.new(|_| ResizableState::default()));
        }
    }

    /// 把一组渲染好的窗格元素排成可拖拽的分屏网格。
    pub fn render_grid(
        &mut self,
        mode: GroupLayoutMode,
        mut cells: Vec<AnyElement>,
        cx: &mut App,
    ) -> AnyElement {
        let total = cells.len();
        if total == 0 {
            return div().size_full().into_any_element();
        }
        if total == 1 {
            return cells.remove(0);
        }

        match mode {
            GroupLayoutMode::Columns => {
                render_strip("session-group-cols", true, &self.outer, cells)
            }
            GroupLayoutMode::Rows => render_strip("session-group-rows", false, &self.outer, cells),
            GroupLayoutMode::Auto => {
                if total == 2 {
                    return render_strip("session-group-auto-2", true, &self.outer, cells);
                }
                if total == 3 {
                    // 三台时与单会话三格一致：左侧 1 格占满，右侧上下 2 格。
                    self.ensure_inner(1, cx);
                    let first = cells.remove(0);
                    let right =
                        render_strip("session-group-auto-3-right", false, &self.inner[0], cells);
                    return render_strip(
                        "session-group-auto-3-outer",
                        true,
                        &self.outer,
                        vec![first, right],
                    );
                }

                let counts = auto_row_counts(total);
                self.ensure_inner(counts.len(), cx);
                let mut rows = Vec::with_capacity(counts.len());
                let mut drain = cells.into_iter();
                for (row_ix, count) in counts.into_iter().enumerate() {
                    let row_cells: Vec<AnyElement> = drain.by_ref().take(count).collect();
                    let row_el = if row_cells.len() == 1 {
                        row_cells.into_iter().next().unwrap()
                    } else {
                        render_strip(
                            ("session-group-auto-row", row_ix),
                            true,
                            &self.inner[row_ix],
                            row_cells,
                        )
                    };
                    rows.push(row_el);
                }
                render_strip("session-group-auto-outer", false, &self.outer, rows)
            }
        }
    }
}

fn render_strip(
    id: impl Into<gpui_kit::ElementId>,
    horizontal: bool,
    state: &Entity<ResizableState>,
    items: Vec<AnyElement>,
) -> AnyElement {
    let mut group = if horizontal {
        h_resizable(id)
    } else {
        v_resizable(id)
    }
    .with_handle_appearance(gap_handle_appearance())
    .with_state(state);

    for item in items {
        group = group.child(
            resizable_panel()
                .size_range(MIN_PANE_SIZE..Pixels::MAX)
                .child(item),
        );
    }
    group.into_any_element()
}

/// 卡片间隙风格的分隔条外观：静默时不画生硬实线（留出卡片间的纯凹陷缝隙），
/// 悬停、按下或拖拽时在缝隙正中浮现柔和圆角药丸提示可拖调比例。
fn gap_handle_appearance() -> ResizeHandleRenderer {
    Rc::new(|handle, _, cx| {
        let axis = handle.axis();
        let (pill_length, pill_opacity) = match handle.state() {
            ResizeHandleState::Idle => (px(0.), 0.),
            ResizeHandleState::Hovered => (px(24.), 0.45),
            ResizeHandleState::Pressed => (px(32.), 0.7),
            ResizeHandleState::Dragging => (px(48.), 0.92),
        };
        Some(
            div()
                .flex_none()
                .flex()
                .map(|track| match axis {
                    Axis::Horizontal => track.w(px(1.)).h_full().items_center(),
                    Axis::Vertical => track.h(px(1.)).w_full().items_start().justify_center(),
                })
                .when(pill_length > px(0.5), |track| {
                    track.child(
                        div()
                            .flex_none()
                            .rounded_full()
                            .bg(cx.theme().muted_foreground)
                            .opacity(pill_opacity)
                            .map(|pill| match axis {
                                Axis::Horizontal => pill
                                    .w(HANDLE_PILL_THICKNESS)
                                    .h(pill_length)
                                    .ml((HANDLE_PILL_THICKNESS - px(1.)) * -0.5),
                                Axis::Vertical => pill
                                    .h(HANDLE_PILL_THICKNESS)
                                    .w(pill_length)
                                    .mt((HANDLE_PILL_THICKNESS - px(1.)) * -0.5),
                            }),
                    )
                })
                .into_any_element(),
        )
    })
}

#[cfg(test)]
#[path = "../../../tests/ui/panels/session_group_layout.rs"]
mod tests;
