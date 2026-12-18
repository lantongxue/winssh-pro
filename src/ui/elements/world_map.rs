//! 世界点阵态势图自绘元素：单元素一帧画完 700 余个陆地点、链路弧线与节点坐标点。
//!
//! 为什么自绘而不是拼几百个 `div`：一帧预算只有 8.3ms（120fps），700 多个 `div`
//! 会把 Taffy 排版树压出几毫秒；而 `paint_quad` 走 GPU 实例化合批，整张地图零 flex
//! 排版开销，单帧耗时低于 0.3ms。

use std::cell::Cell;
use std::rc::Rc;
use std::sync::OnceLock;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{
    App, Bounds, Corners, CursorStyle, Element, ElementId, GlobalElementId, Hitbox, HitboxBehavior,
    Hsla, InspectorElementId, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    Pixels, Point, SharedString, Style, Window, fill, point, px, relative, size,
};

use crate::probe::NodeStatus;
use crate::ui::theme::palette;

/// 地图上要绘制的一枚节点锚点。
#[derive(Clone, Debug)]
pub struct MapPin {
    pub host_id: SharedString,
    pub lon: f32,
    pub lat: f32,
    pub status: NodeStatus,
    pub rtt_ms: Option<u32>,
    pub selected: bool,
}

type PinClickHandler = Rc<dyn Fn(SharedString, &mut Window, &mut App)>;
type PinHoverHandler = Rc<dyn Fn(Option<(SharedString, Point<Pixels>)>, &mut Window, &mut App)>;

/// 简化版全球大陆经纬度轮廓（与视觉稿 `global_probe.html` 完全一致，坐标与城市点 100% 对齐）。
const CONTINENTS: &[&[(f32, f32)]] = &[
    // 北美
    &[
        (-166., 60.),
        (-160., 70.),
        (-130., 70.),
        (-95., 68.),
        (-80., 62.),
        (-65., 58.),
        (-55., 50.),
        (-67., 44.),
        (-75., 38.),
        (-81., 25.),
        (-83., 30.),
        (-97., 26.),
        (-97., 19.),
        (-87., 21.),
        (-84., 10.),
        (-78., 8.),
        (-88., 14.),
        (-105., 20.),
        (-117., 32.),
        (-124., 42.),
        (-125., 49.),
        (-138., 58.),
        (-152., 60.),
    ],
    // 格陵兰
    &[
        (-52., 60.),
        (-42., 60.),
        (-20., 70.),
        (-18., 80.),
        (-48., 82.),
        (-66., 76.),
        (-56., 68.),
    ],
    // 南美
    &[
        (-78., 9.),
        (-70., 12.),
        (-60., 8.),
        (-50., 0.),
        (-35., -6.),
        (-38., -14.),
        (-42., -23.),
        (-54., -34.),
        (-65., -42.),
        (-68., -54.),
        (-74., -52.),
        (-73., -40.),
        (-71., -18.),
        (-81., -5.),
        (-79., 2.),
    ],
    // 欧洲大陆 + 斯堪的纳维亚
    &[
        (-9., 37.),
        (-9., 43.),
        (-2., 44.),
        (-4., 48.),
        (2., 51.),
        (8., 54.),
        (12., 55.),
        (10., 59.),
        (5., 61.),
        (12., 67.),
        (20., 70.),
        (30., 70.),
        (32., 64.),
        (24., 60.),
        (28., 59.),
        (22., 55.),
        (30., 52.),
        (40., 50.),
        (40., 45.),
        (30., 46.),
        (26., 40.),
        (22., 37.),
        (16., 40.),
        (12., 44.),
        (6., 43.),
        (0., 39.),
        (-5., 36.),
    ],
    // 英国 + 爱尔兰
    &[
        (-9., 52.),
        (-6., 50.),
        (2., 51.),
        (0., 55.),
        (-2., 58.),
        (-6., 58.),
        (-9., 54.),
    ],
    // 非洲
    &[
        (-17., 15.),
        (-13., 28.),
        (-6., 35.),
        (10., 37.),
        (12., 33.),
        (25., 32.),
        (33., 31.),
        (40., 16.),
        (51., 11.),
        (42., -2.),
        (40., -14.),
        (35., -24.),
        (28., -33.),
        (18., -34.),
        (14., -22.),
        (12., -6.),
        (9., 4.),
        (-8., 5.),
        (-16., 11.),
    ],
    // 亚洲主体 + 阿拉伯 + 印度 + 东南亚 + 中国 + 朝鲜半岛
    &[
        (27., 40.),
        (36., 37.),
        (35., 30.),
        (44., 13.),
        (59., 22.),
        (56., 26.),
        (62., 25.),
        (68., 23.),
        (77., 8.),
        (82., 16.),
        (88., 22.),
        (96., 17.),
        (101., 8.),
        (104., 1.),
        (105., 10.),
        (109., 13.),
        (108., 21.),
        (116., 22.),
        (121., 28.),
        (122., 32.),
        (120., 36.),
        (122., 40.),
        (126., 38.),
        (127., 35.),
        (129., 36.),
        (130., 42.),
        (136., 45.),
        (141., 54.),
        (158., 52.),
        (168., 62.),
        (176., 66.),
        (140., 72.),
        (100., 74.),
        (70., 71.),
        (55., 68.),
        (40., 65.),
        (34., 54.),
        (40., 45.),
        (36., 41.),
    ],
    // 日本列岛
    &[
        (130., 31.),
        (134., 33.),
        (139., 35.),
        (141., 38.),
        (145., 44.),
        (141., 44.),
        (139., 39.),
        (135., 36.),
        (131., 34.),
    ],
    // 台湾
    &[(120., 22.), (122., 25.), (121., 25.), (120., 23.)],
    // 菲律宾
    &[(120., 14.), (123., 18.), (126., 9.), (122., 7.)],
    // 苏门答腊 & 爪哇
    &[(96., 5.), (105., -5.), (114., -8.), (105., -7.), (95., 3.)],
    // 婆罗洲
    &[(109., 1.), (118., 6.), (118., -3.), (111., -3.)],
    // 澳大利亚
    &[
        (114., -22.),
        (122., -18.),
        (131., -12.),
        (137., -12.),
        (143., -11.),
        (149., -20.),
        (153., -28.),
        (150., -37.),
        (141., -38.),
        (135., -34.),
        (126., -32.),
        (115., -34.),
        (113., -26.),
    ],
    // 新西兰
    &[
        (167., -46.),
        (172., -42.),
        (178., -37.),
        (174., -36.),
        (170., -43.),
    ],
];

fn point_in_poly(x: f32, y: f32, poly: &[(f32, f32)]) -> bool {
    let mut inside = false;
    let mut j = poly.len().saturating_sub(1);
    for i in 0..poly.len() {
        let (xi, yi) = poly[i];
        let (xj, yj) = poly[j];
        let denom = if (yj - yi).abs() < 1e-6 {
            1e-6
        } else {
            yj - yi
        };
        if ((yi > y) != (yj > y)) && (x < (xj - xi) * (y - yi) / denom + xi) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// 将经纬度投影到 `[0, 1] × [0, 1]` 归一化坐标。
pub fn project_norm(lon: f32, lat: f32) -> (f32, f32) {
    let nx = ((lon + 180.0) / 360.0).clamp(0.0, 1.0);
    let ny = ((74.0 - lat) / 128.0).clamp(0.0, 1.0);
    (nx, ny)
}

/// 进程级预烘焙陆地点阵（归一化坐标），只算一次。
pub fn land_dots() -> &'static [(f32, f32)] {
    static DOTS: OnceLock<Vec<(f32, f32)>> = OnceLock::new();
    DOTS.get_or_init(|| {
        let mut out = Vec::with_capacity(800);
        let mut lat = 70.0_f32;
        while lat >= -50.0 {
            let mut lon = -175.0_f32;
            while lon <= 176.0 {
                if CONTINENTS.iter().any(|p| point_in_poly(lon, lat, p)) {
                    out.push(project_norm(lon, lat));
                }
                lon += 4.6;
            }
            lat -= 4.2;
        }
        out
    })
}

/// 把归一化坐标映到实际绘制矩形（保持地图 3.2:1 纵横比并居中）。
fn map_rect(bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    let bw = f32::from(bounds.size.width).max(1.0);
    let bh = f32::from(bounds.size.height).max(1.0);
    let target_aspect = 3.2_f32;
    let (w, h) = if bw / bh > target_aspect {
        (bh * target_aspect, bh)
    } else {
        (bw, bw / target_aspect)
    };
    let ox = f32::from(bounds.origin.x) + (bw - w) * 0.5;
    let oy = f32::from(bounds.origin.y) + (bh - h) * 0.5;
    Bounds::new(point(px(ox), px(oy)), size(px(w), px(h)))
}

fn to_screen(rect: Bounds<Pixels>, lon: f32, lat: f32) -> Point<Pixels> {
    let (nx, ny) = project_norm(lon, lat);
    point(
        rect.origin.x + rect.size.width * nx,
        rect.origin.y + rect.size.height * ny,
    )
}

/// 全球节点点阵态势图元素。
pub struct WorldMapElement {
    local_lon: f32,
    local_lat: f32,
    pins: Vec<MapPin>,
    hovered_id: Option<SharedString>,
    on_click: Option<PinClickHandler>,
    on_hover: Option<PinHoverHandler>,
    last_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl WorldMapElement {
    pub fn new(local_lon: f32, local_lat: f32, pins: Vec<MapPin>) -> Self {
        Self {
            local_lon,
            local_lat,
            pins,
            hovered_id: None,
            on_click: None,
            on_hover: None,
            last_bounds: Rc::new(Cell::new(None)),
        }
    }

    pub fn hovered(mut self, host_id: Option<SharedString>) -> Self {
        self.hovered_id = host_id;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    pub fn on_hover(
        mut self,
        handler: impl Fn(Option<(SharedString, Point<Pixels>)>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_hover = Some(Rc::new(handler));
        self
    }
}

fn pin_color(status: NodeStatus, rtt_ms: Option<u32>) -> Hsla {
    match status {
        NodeStatus::Offline => gpui_kit::rgb(0xd0605e).into(),
        NodeStatus::Warn => palette::amber(),
        NodeStatus::Pending => palette::sky(),
        NodeStatus::Online => {
            if rtt_ms.is_some_and(|ms| ms >= 160) {
                palette::sky()
            } else {
                palette::teal()
            }
        }
    }
}

fn hit_test_pin(rect: Bounds<Pixels>, pins: &[MapPin], pos: Point<Pixels>) -> Option<SharedString> {
    let mut best: Option<(f32, SharedString)> = None;
    let hit_radius_sq = 15.0_f32 * 15.0;
    for pin in pins {
        let center = to_screen(rect, pin.lon, pin.lat);
        let dx = f32::from(pos.x - center.x);
        let dy = f32::from(pos.y - center.y);
        let dist_sq = dx * dx + dy * dy;
        if dist_sq <= hit_radius_sq && best.as_ref().is_none_or(|(d, _)| dist_sq < *d) {
            best = Some((dist_sq, pin.host_id.clone()));
        }
    }
    best.map(|(_, id)| id)
}

impl Element for WorldMapElement {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<ElementId> {
        Some("probe-world-map".into())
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
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = Style {
            size: size(relative(1.).into(), relative(1.).into()),
            ..Default::default()
        };
        (window.request_layout(style, None, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        self.last_bounds.set(Some(bounds));
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        hitbox: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let rect = map_rect(bounds);
        let grid_color = cx.theme().border.opacity(0.35);
        let dot_color = cx.theme().muted_foreground.opacity(0.28);

        // 1. 极克制的经纬网格参考线（5 条 1px 细线）。
        for yf in [0.28_f32, 0.58] {
            let y = rect.origin.y + rect.size.height * yf;
            window.paint_quad(fill(
                Bounds::new(point(bounds.origin.x, y), size(bounds.size.width, px(1.))),
                grid_color,
            ));
        }
        for xf in [0.25_f32, 0.5, 0.75] {
            let x = rect.origin.x + rect.size.width * xf;
            window.paint_quad(fill(
                Bounds::new(point(x, bounds.origin.y), size(px(1.), bounds.size.height)),
                grid_color,
            ));
        }

        // 2. 预烘焙世界大陆点阵（GPU 实例化合批）。
        let dot_d = px(2.6);
        let dot_r = Corners::all(dot_d * 0.5);
        for &(nx, ny) in land_dots() {
            let cx_p = rect.origin.x + rect.size.width * nx - dot_d * 0.5;
            let cy_p = rect.origin.y + rect.size.height * ny - dot_d * 0.5;
            let mut quad = fill(
                Bounds::new(point(cx_p, cy_p), size(dot_d, dot_d)),
                dot_color,
            );
            quad.corner_radii = dot_r;
            window.paint_quad(quad);
        }

        // 3. 本机到各在线节点的二次贝塞尔虚线弧（同样走合批圆点，零路径三角化开销）。
        let local_pt = to_screen(rect, self.local_lon, self.local_lat);
        for pin in &self.pins {
            if pin.status == NodeStatus::Offline {
                continue;
            }
            let target_pt = to_screen(rect, pin.lon, pin.lat);
            let dx = f32::from(target_pt.x - local_pt.x);
            let dy = f32::from(target_pt.y - local_pt.y);
            let dist = dx.hypot(dy);
            if dist < 14.0 {
                continue;
            }
            let mx = (f32::from(local_pt.x) + f32::from(target_pt.x)) * 0.5;
            let my = f32::from(local_pt.y).min(f32::from(target_pt.y)) - (dist * 0.16).min(46.0);
            let active = pin.selected || self.hovered_id.as_ref() == Some(&pin.host_id);
            let arc_col =
                pin_color(pin.status, pin.rtt_ms).opacity(if active { 0.82 } else { 0.28 });
            let step_d = if active { px(2.4) } else { px(1.8) };
            let step_r = Corners::all(step_d * 0.5);
            let steps = ((dist / 9.0).round() as usize).clamp(8, 28);
            for s in 1..steps {
                let t = s as f32 / steps as f32;
                let omt = 1.0 - t;
                let bx = omt * omt * f32::from(local_pt.x)
                    + 2.0 * omt * t * mx
                    + t * t * f32::from(target_pt.x);
                let by = omt * omt * f32::from(local_pt.y)
                    + 2.0 * omt * t * my
                    + t * t * f32::from(target_pt.y);
                let mut quad = fill(
                    Bounds::new(
                        point(px(bx) - step_d * 0.5, px(by) - step_d * 0.5),
                        size(step_d, step_d),
                    ),
                    arc_col,
                );
                quad.corner_radii = step_r;
                window.paint_quad(quad);
            }
        }

        // 4. 本机观测锚点（品牌蓝）。
        {
            let halo_d = px(16.0);
            let mut halo = fill(
                Bounds::new(
                    point(local_pt.x - halo_d * 0.5, local_pt.y - halo_d * 0.5),
                    size(halo_d, halo_d),
                ),
                palette::blue().opacity(0.26),
            );
            halo.corner_radii = Corners::all(halo_d * 0.5);
            window.paint_quad(halo);

            let core_d = px(7.0);
            let mut core = fill(
                Bounds::new(
                    point(local_pt.x - core_d * 0.5, local_pt.y - core_d * 0.5),
                    size(core_d, core_d),
                ),
                palette::blue(),
            );
            core.corner_radii = Corners::all(core_d * 0.5);
            window.paint_quad(core);
        }

        // 5. 各被监测节点坐标点（外晕 + 实心核）。
        for pin in &self.pins {
            let p = to_screen(rect, pin.lon, pin.lat);
            let col = pin_color(pin.status, pin.rtt_ms);
            let emphasized = pin.selected
                || self.hovered_id.as_ref() == Some(&pin.host_id)
                || matches!(pin.status, NodeStatus::Warn | NodeStatus::Offline);
            let halo_d = if emphasized { px(20.0) } else { px(14.0) };
            let mut halo = fill(
                Bounds::new(
                    point(p.x - halo_d * 0.5, p.y - halo_d * 0.5),
                    size(halo_d, halo_d),
                ),
                col.opacity(if emphasized { 0.34 } else { 0.18 }),
            );
            halo.corner_radii = Corners::all(halo_d * 0.5);
            window.paint_quad(halo);

            let core_d = if emphasized { px(9.0) } else { px(7.0) };
            let mut core = fill(
                Bounds::new(
                    point(p.x - core_d * 0.5, p.y - core_d * 0.5),
                    size(core_d, core_d),
                ),
                col,
            );
            core.corner_radii = Corners::all(core_d * 0.5);
            window.paint_quad(core);
        }

        if self.hovered_id.is_some() {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }

        // 6. 鼠标悬停与点击命中检测。
        let pins_for_move = self.pins.clone();
        let last_hovered = self.hovered_id.clone();
        let hitbox_move = hitbox.clone();
        if let Some(on_hover) = self.on_hover.clone() {
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase != gpui_kit::DispatchPhase::Bubble {
                    return;
                }
                if !hitbox_move.is_hovered(window) {
                    if last_hovered.is_some() {
                        on_hover(None, window, cx);
                    }
                    return;
                }
                let hit = hit_test_pin(rect, &pins_for_move, event.position);
                if hit != last_hovered {
                    let local_pos = point(
                        event.position.x - bounds.origin.x,
                        event.position.y - bounds.origin.y,
                    );
                    on_hover(hit.map(|id| (id, local_pos)), window, cx);
                }
            });
        }

        let pins_for_click = self.pins.clone();
        let hitbox_click = hitbox.clone();
        if let Some(on_click) = self.on_click.clone() {
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != gpui_kit::DispatchPhase::Bubble || event.button != MouseButton::Left {
                    return;
                }
                if !hitbox_click.is_hovered(window) {
                    return;
                }
                if let Some(id) = hit_test_pin(rect, &pins_for_click, event.position) {
                    on_click(id, window, cx);
                }
            });
        }
    }
}

#[cfg(test)]
#[path = "../../tests/ui/elements/world_map.rs"]
mod tests;
