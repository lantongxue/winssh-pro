//! 虚拟列表平滑滚动包装元素：接管 [`gpui_kit::list`] 的垂直滚轮输入，让离散鼠标滚轮
//! 在 120fps 动画帧上平滑推进，同时保留触控板 1:1 精确跟手与跟尾语义。
//!
//! 为什么不直接套组件库的 `MessageScroller` / `ScrollBounce`：
//! 1. `MessageScrollerState` 内部的 `ListState` 未开启 `measure_all()`，离屏消息高度记为 0，
//!    向上滚动跨过 400px overdraw 时 `Bias::Right` 会撞上 0 高项停死，滚动条与内容反复跳动；
//! 2. `ScrollBounce` 把所有滚轮事件转成 `ListState::set_offset_from_scrollbar`，其中
//!    `new_scroll_top >= scroll_max - 1px` 会把尾端微小的向上滚动拉回底部；
//! 3. 离散鼠标滚轮（`ScrollDelta::Lines`）默认一格跳 60px，没有平滑插值。
//!
//! 本元素直接包在 `gpui_kit::list` 外层：先画子元素再在 Capture 阶段挂滚轮监听，
//! 因此 Markdown 宽表内部的横向 `ScrollableMask` 依然优先接管横向手势；垂直滚轮则
//! 由此处统一处理并 `stop_propagation()`，不再落回 `List` 自带的离散 Bubble 监听。

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui_kit::component::OngoingScrollExt as _;
use gpui_kit::{
    AnyElement, App, Bounds, ContentMask, DispatchPhase, Element, ElementId, FollowMode,
    GlobalElementId, Hitbox, HitboxBehavior, InspectorElementId, IntoElement, LayoutId, ListOffset,
    ListState, OngoingScroll, Pixels, ScrollDelta, ScrollEvent, Window, point, px,
};

/// 离散滚轮平滑衰减的时间常数（秒）：120fps 下约 150–200ms 干脆落定，
/// 既跟手又消除一格 60px 的生硬跳跃。
const SMOOTH_TAU_SECS: f32 = 0.055;

/// 从静止启动平滑滚动的第一帧步进时间（秒），保证滚轮触发后的首帧立即有可见位移。
const FIRST_FRAME_DT_SECS: f32 = 1.0 / 120.0;

/// 帧间隔上下限：防止同时间戳双帧停滞或切后台回来后一步瞬移。
const MIN_DT_SECS: f32 = 1.0 / 240.0;
const MAX_DT_SECS: f32 = 0.05;

/// 剩余位移小于此阈值（逻辑像素）时一次性吸平收尾，停掉动画帧请求。
const SETTLE_EPSILON_PX: f32 = 0.5;

/// 连续快滚时允许积攒的最大未消化距离，避免疯狂甩滚轮后惯性滑行过久。
const MAX_PENDING_PX: f32 = 2_400.0;

/// GPUI `ListState` 在 `scroll_offset >= scroll_max - 1px` 时会自动重接 `FollowMode::Tail`。
/// 从底部向上离开时至少越过该死区，避免微小的向上触控板或平滑首帧被立即拉回底部。
const TAIL_ESCAPE_PX: Pixels = px(1.5);

/// 向下滚到距离底部不足 1 像素即视为抵底（与 GPUI `ListState` 的尾端吸附口径一致），
/// 恢复跟尾并收起"回到最新"按钮。
const TAIL_RESUME_PX: Pixels = px(1.0);

#[derive(Default)]
struct SmoothScrollInner {
    /// 尚未消化完的滚动距离（沿 GPUI 滚轮符号：`> 0` 向上看旧内容，`< 0` 向下看新内容）。
    remaining: f32,
    last_frame: Option<Instant>,
}

/// 跨帧共享的离散滚轮平滑状态，由持有 `ListState` 的面板保存。
///
/// 切换对话、点"回到最新"或开始拖拽滚动条时调 [`Self::cancel`]，立即清空残余位移。
#[derive(Clone, Default)]
pub struct SmoothScrollState(Rc<RefCell<SmoothScrollInner>>);

impl SmoothScrollState {
    pub fn new() -> Self {
        Self::default()
    }

    /// 立即中止尚未完成的平滑滚轮动画。
    pub fn cancel(&self) {
        let mut inner = self.0.borrow_mut();
        inner.remaining = 0.0;
        inner.last_frame = None;
    }

    /// 当前是否仍有未消化完的平滑滚动。
    pub fn is_active(&self) -> bool {
        self.0.borrow().remaining != 0.0
    }

    /// 叠加一格离散鼠标滚轮的目标位移（像素）。反向滚动时立即覆盖残余，转向零延迟。
    pub(crate) fn push_wheel(&self, delta_y: f32) {
        if !delta_y.is_finite() || delta_y == 0.0 {
            return;
        }
        let mut inner = self.0.borrow_mut();
        if inner.remaining * delta_y < 0.0 {
            inner.remaining = delta_y.clamp(-MAX_PENDING_PX, MAX_PENDING_PX);
            inner.last_frame = None;
        } else {
            inner.remaining = (inner.remaining + delta_y).clamp(-MAX_PENDING_PX, MAX_PENDING_PX);
        }
    }

    /// 按当前时间戳推进一步指数衰减，返回本帧应应用的位移（像素）。
    pub(crate) fn step(&self, now: Instant) -> Option<f32> {
        let mut inner = self.0.borrow_mut();
        if inner.remaining == 0.0 {
            inner.last_frame = None;
            return None;
        }
        if inner.remaining.abs() <= SETTLE_EPSILON_PX {
            let rest = std::mem::take(&mut inner.remaining);
            inner.last_frame = None;
            return Some(rest);
        }
        let dt = match inner.last_frame.replace(now) {
            Some(prev) => now
                .saturating_duration_since(prev)
                .as_secs_f32()
                .clamp(MIN_DT_SECS, MAX_DT_SECS),
            None => FIRST_FRAME_DT_SECS,
        };
        let alpha = 1.0 - (-dt / SMOOTH_TAU_SECS).exp();
        let step = inner.remaining * alpha;
        let next = inner.remaining - step;
        if next.abs() <= SETTLE_EPSILON_PX || step.abs() < 0.01 {
            let rest = std::mem::take(&mut inner.remaining);
            inner.last_frame = None;
            Some(rest)
        } else {
            inner.remaining = next;
            Some(step)
        }
    }
}

/// 列表是否已离开最新尾端（决定是否显示底部渐隐与"回到最新"按钮）。
pub fn is_list_scrolled_up(list_state: &ListState) -> bool {
    list_state.max_offset_for_scrollbar().y > px(0.)
        && !list_state.is_following_tail()
        && !list_state.is_scrolled_to_end().unwrap_or(false)
}

/// 该方向上是否还有继续滚动的空间，避免抵边时白排动画帧。
pub(crate) fn can_scroll_list(list_state: &ListState, delta_y: Pixels) -> bool {
    let max = list_state.max_offset_for_scrollbar().y;
    if max <= px(0.) || delta_y == px(0.) {
        return false;
    }
    let current = (-list_state.scroll_px_offset_for_scrollbar().y).clamp(px(0.), max);
    if delta_y > px(0.) {
        current > px(0.)
    } else {
        current < max || !list_state.is_following_tail()
    }
}

/// 按 GPUI 滚轮符号（`delta_y > 0` 向上，`< 0` 向下）推进 [`ListState`]。
///
/// 返回 `true` 表示位置或跟尾态确有变化；撞顶或抵底时返回 `false`。
pub fn apply_list_scroll_delta(list_state: &ListState, delta_y: Pixels) -> bool {
    if delta_y == px(0.) {
        return false;
    }
    let max = list_state.max_offset_for_scrollbar().y;
    if max <= px(0.) {
        return false;
    }
    let was_following = list_state.is_following_tail();
    let current = (-list_state.scroll_px_offset_for_scrollbar().y).clamp(px(0.), max);

    if delta_y > px(0.) {
        // 向上滚（查看更早的消息）。
        if current <= px(0.) {
            return false;
        }
        let mut target = (current - delta_y).max(px(0.));
        if target > max - TAIL_ESCAPE_PX {
            target = (max - TAIL_ESCAPE_PX).max(px(0.));
        }
        if target <= px(0.) {
            // `scroll_max <= 1px` 时 `set_offset_from_scrollbar(0)` 仍会命中 GPUI 的
            // `dragged_to_end` 判定；直达第 0 行可确保在任意高度下都能离开跟尾并到顶。
            list_state.scroll_to(ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
        } else {
            list_state.set_offset_from_scrollbar(point(px(0.), -target));
        }
        target != current || was_following
    } else {
        // 向下滚（回到较新的消息）。
        if current >= max && was_following {
            return false;
        }
        let target = (current - delta_y).min(max);
        if target >= max - TAIL_RESUME_PX {
            list_state.set_follow_mode(FollowMode::Tail);
            list_state.scroll_to_end();
            current < max || !was_following
        } else {
            list_state.set_offset_from_scrollbar(point(px(0.), -target));
            target != current
        }
    }
}

/// 包在 `gpui_kit::list` 外层的零额外排版开销平滑滚动容器。
pub struct SmoothListElement {
    id: ElementId,
    list_state: ListState,
    smooth: SmoothScrollState,
    child: AnyElement,
}

impl SmoothListElement {
    pub fn new(
        id: impl Into<ElementId>,
        list_state: ListState,
        smooth: SmoothScrollState,
        child: impl IntoElement,
    ) -> Self {
        Self {
            id: id.into(),
            list_state,
            smooth,
            child: child.into_any_element(),
        }
    }
}

pub struct SmoothListPrepaintState {
    hitbox: Hitbox,
    ongoing_scroll: Rc<RefCell<OngoingScroll>>,
}

impl Element for SmoothListElement {
    type RequestLayoutState = ();
    type PrepaintState = SmoothListPrepaintState;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let ongoing_scroll = window.with_element_state(
            id.expect("SmoothListElement has an id"),
            |state: Option<Rc<RefCell<OngoingScroll>>>, _| {
                let state = state.unwrap_or_default();
                (state.clone(), state)
            },
        );

        if self.list_state.is_scrollbar_dragging() {
            self.smooth.cancel();
        } else if self.smooth.is_active() {
            let was_scrolled_up = is_list_scrolled_up(&self.list_state);
            if let Some(step) = self.smooth.step(cx.background_executor().now()) {
                let moved = apply_list_scroll_delta(&self.list_state, px(step));
                if !moved {
                    self.smooth.cancel();
                }
            }
            let now_scrolled_up = is_list_scrolled_up(&self.list_state);
            if self.smooth.is_active() || was_scrolled_up != now_scrolled_up {
                window.request_animation_frame();
            }
        }

        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            self.child.prepaint(window, cx);
        });
        SmoothListPrepaintState {
            hitbox,
            ongoing_scroll,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // 先画子元素，保证内部横向滚动区（如 Markdown 宽表的 `ScrollableMask`）
        // 在 Capture 阶段先拿到横向滚轮事件。
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            self.child.paint(window, cx);
        });

        let hitbox = prepaint.hitbox.id;
        let ongoing_scroll = prepaint.ongoing_scroll.clone();
        let list_state = self.list_state.clone();
        let smooth = self.smooth.clone();
        let view = window.current_view();

        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                return;
            }
            if list_state.max_offset_for_scrollbar().y <= px(0.) {
                smooth.cancel();
                return;
            }
            let mut delta = event.delta.pixel_delta(window.line_height());
            ongoing_scroll
                .borrow_mut()
                .lock_axis(&mut delta, event.touch_phase);
            if delta.x.abs() > delta.y.abs() || delta.y == px(0.) {
                return;
            }
            match event.delta {
                ScrollDelta::Lines(_) if !cx.reduce_motion() => {
                    if can_scroll_list(&list_state, delta.y) {
                        smooth.push_wheel(delta.y.as_f32());
                        cx.notify(view);
                    }
                    cx.stop_propagation();
                }
                _ => {
                    smooth.cancel();
                    let moved = apply_list_scroll_delta(&list_state, delta.y);
                    cx.stop_propagation();
                    if moved {
                        cx.notify(view);
                    }
                }
            }
        });
    }
}

#[cfg(test)]
#[path = "../../tests/ui/elements/smooth_list.rs"]
mod tests;
