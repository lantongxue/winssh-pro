
use std::time::Duration;

use gpui_kit::{
    Context, ListAlignment, ParentElement as _, Render, Styled as _, TestAppContext,
    VisualTestContext, div, list,
};

use super::*;

/// 一格滚轮的位移应当分散在多帧里平滑推进，累计总位移与目标一致、不丢像素。
#[test]
fn smooth_wheel_interpolates_across_frames_without_losing_pixels() {
    let smooth = SmoothScrollState::new();
    smooth.push_wheel(60.0);
    assert!(smooth.is_active());

    let mut now = Instant::now();
    let mut steps = Vec::new();
    while smooth.is_active() {
        let step = smooth.step(now).expect("活动状态下每帧该产出位移");
        assert!(step > 0.0 && step < 60.0, "单帧位移不该一次跳满: {step}");
        steps.push(step);
        now += Duration::from_millis(8);
        assert!(steps.len() < 120, "平滑滚动未在合理帧数内落定");
    }

    assert!(
        steps.len() >= 6,
        "60px 滚轮应拆成多帧平滑过渡，实际 {} 帧",
        steps.len()
    );
    let total: f32 = steps.iter().sum();
    assert!(
        (total - 60.0).abs() < 1e-3,
        "平滑推进累计位移应等于目标 60px，实际 {total}"
    );
}

/// 滚动中途反向拨滚轮：立刻丢弃原方向的残余，转向零滞后。
#[test]
fn reversing_wheel_direction_cancels_opposite_momentum() {
    let smooth = SmoothScrollState::new();
    smooth.push_wheel(120.0);
    let now = Instant::now();
    let first = smooth.step(now).unwrap();
    assert!(first > 0.0);

    smooth.push_wheel(-60.0);
    let reversed = smooth.step(now + Duration::from_millis(8)).unwrap();
    assert!(
        reversed < 0.0,
        "反向滚轮后下一帧必须立刻朝新方向移动，实际 {reversed}"
    );
}

/// 连续快滚时未消化位移封顶，防止疯狂甩滚轮后一直滑行。
#[test]
fn wheel_backlog_is_clamped_to_max_pending() {
    let smooth = SmoothScrollState::new();
    for _ in 0..100 {
        smooth.push_wheel(200.0);
    }
    let mut now = Instant::now();
    let mut total = 0.0;
    while let Some(step) = smooth.step(now) {
        total += step;
        now += Duration::from_millis(8);
    }
    assert!((total - MAX_PENDING_PX).abs() < 1e-2, "累计位移 {total}");
}

struct ListHarness {
    list_state: ListState,
    smooth: SmoothScrollState,
    heights: Vec<f32>,
}

impl Render for ListHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let heights = self.heights.clone();
        let list_el = list(self.list_state.clone(), move |ix, _, _| {
            div().w_full().h(px(heights[ix])).into_any_element()
        })
        .size_full();
        div().w(px(300.)).h(px(400.)).child(SmoothListElement::new(
            "smooth-list-test",
            self.list_state.clone(),
            self.smooth.clone(),
            list_el,
        ))
    }
}

fn mount_list(
    cx: &mut TestAppContext,
    heights: Vec<f32>,
) -> (ListState, SmoothScrollState, &mut VisualTestContext) {
    let list_state = ListState::new(heights.len(), ListAlignment::Top, px(400.)).measure_all();
    list_state.set_follow_mode(FollowMode::Tail);
    let smooth = SmoothScrollState::new();
    let (_, cx) = cx.add_window_view({
        let list_state = list_state.clone();
        let smooth = smooth.clone();
        move |_, _| ListHarness {
            list_state,
            smooth,
            heights,
        }
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (list_state, smooth, cx)
}

/// 线上踩过的坑：从列表最底端用小于 1px 的触控板增量往上滑，GPUI 的
/// `set_offset_from_scrollbar` 会因 `scroll_max - 1px` 判定把列表重新拉回底部。
/// `apply_list_scroll_delta` 必须稳稳脱离尾端而不回弹。
#[gpui_kit::test]
fn tiny_upward_pixel_scroll_from_tail_escapes_bottom_snap(cx: &mut TestAppContext) {
    let (list_state, _, cx) = mount_list(cx, vec![120.; 15]);
    assert!(list_state.is_following_tail());

    cx.simulate_event(ScrollEvent {
        position: point(px(150.), px(200.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(0.5))),
        ..Default::default()
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        !list_state.is_following_tail(),
        "向上微滚后不该被尾端吸附拉回跟尾"
    );
    assert!(is_list_scrolled_up(&list_state));
}

/// 离散鼠标滚轮（`ScrollDelta::Lines`）在真实元素树里应跨帧平滑滚动而非一帧瞬移，
/// 并且最终累计位移准确落到目标位置。
#[gpui_kit::test]
fn line_wheel_scrolls_smoothly_across_animation_frames(cx: &mut TestAppContext) {
    let (list_state, smooth, cx) = mount_list(cx, vec![100.; 20]);
    let start = -list_state.scroll_px_offset_for_scrollbar().y;
    assert_eq!(
        start,
        px(1600.),
        "measure_all 应让总高与最大偏移在首帧就准确"
    );

    cx.simulate_event(ScrollEvent {
        position: point(px(150.), px(200.)),
        delta: ScrollDelta::Lines(point(0.0, 3.0)),
        ..Default::default()
    });
    // 首帧推进一小步，仍处于平滑动画中，不是一步跳完。
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let after_first = -list_state.scroll_px_offset_for_scrollbar().y;
    assert!(
        after_first < start && start - after_first < px(30.),
        "首帧应当平滑起步而非瞬移：start={start:?} after_first={after_first:?}"
    );
    assert!(smooth.is_active(), "首帧之后应仍在平滑过渡中");

    let mut frames = 1usize;
    while smooth.is_active() && frames < 120 {
        cx.executor().advance_clock(Duration::from_millis(8));
        cx.update(|window, cx| {
            window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
        });
        frames += 1;
    }
    assert!(!smooth.is_active(), "平滑滚动应在有限帧内落定");
    assert!(frames >= 6, "应当经历多帧平滑过渡，实际 {frames} 帧");
    let end = -list_state.scroll_px_offset_for_scrollbar().y;
    assert!(
        end < after_first,
        "后续帧应继续向上平滑移动：after_first={after_first:?} end={end:?}"
    );
}

/// 多轮长对话：开启 `measure_all` 后从底部一路向上滚到第 0 行，最大偏移全程恒定、
/// 不撞 0 高死墙，位置严格单调递减、不跳动。
#[gpui_kit::test]
fn scrolling_across_many_variable_height_rows_is_monotonic_without_jumps(cx: &mut TestAppContext) {
    let heights = vec![
        40., 520., 40., 26., 680., 40., 26., 26., 450., 40., 610., 40., 26., 380.,
    ];
    let total_height: f32 = heights.iter().sum();
    let (list_state, _, cx) = mount_list(cx, heights);
    let expected_max = px(total_height - 400.);
    assert_eq!(list_state.max_offset_for_scrollbar().y, expected_max);

    let mut prev_offset = -list_state.scroll_px_offset_for_scrollbar().y;
    assert_eq!(prev_offset, expected_max);

    while prev_offset > px(0.) {
        let step = px(90.);
        cx.simulate_event(ScrollEvent {
            position: point(px(150.), px(200.)),
            delta: ScrollDelta::Pixels(point(px(0.), step)),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let max_now = list_state.max_offset_for_scrollbar().y;
        assert_eq!(
            max_now, expected_max,
            "滚动过程中总高度绝不该随着离屏项补量而跳变"
        );
        let next_offset = -list_state.scroll_px_offset_for_scrollbar().y;
        let expected = (prev_offset - step).max(px(0.));
        assert!(
            (next_offset - expected).abs() < px(0.5),
            "每次滚动应精确移动请求距离、无卡死或跳动：prev={prev_offset:?} next={next_offset:?} expected={expected:?}"
        );
        prev_offset = next_offset;
    }
    assert_eq!(list_state.logical_scroll_top().item_ix, 0);
    assert_eq!(list_state.logical_scroll_top().offset_in_item, px(0.));
}
