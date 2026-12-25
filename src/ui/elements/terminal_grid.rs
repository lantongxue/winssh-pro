//! 终端网格元素：把一份 [`Content`] 画成一屏字符。
//!
//! 移植自 zed 的 `crates/terminal_view/src/terminal_element.rs`，去掉了
//! 超链接、搜索高亮与内联模式，留下终端必须有的四层：
//! **底色 → 自绘字形 → 文字 → 光标**。
//!
//! 第二层是 [`crate::ui::elements::boxdraw`]：制表符、块元素与 powerline
//! 分隔符不交给字体，按格子的矩形自己画。理由见那个模块的头注释 ——
//! 一句话是字体的字形按 em 盒设计，而格子是"字号 × 行距"算出来的另一个
//! 尺寸，交给字体画，格与格之间就会露出缝（btop 的边框会变成虚线）。
//!
//! 为什么要自己写一个 `Element`，而不是拿 `div` 拼：
//!
//! - **尺寸反过来决定内容。** 终端有多少行多少列，是"这块地方能放下几个
//!   格子"算出来的，所以必须先拿到布局结果，再回头 resize 网格。这件事
//!   只有 [`Element::prepaint`] 那个位置做得了。
//! - **一屏是几千个格子。** 一格一个 `div` 的话，光是布局树就压死了。
//!   这里按"颜色和字形连续"把一行切成几段，一段调一次 `shape_line`
//!   —— 满屏文本通常几十段，不是几千个。
//!
//! 按键、滚轮、拖选都挂在外面那个 `div` 上（见 [`crate::ui::panels::TerminalPanel`]）。
//! 命令行旁的折叠按钮跟着本帧快照放置，只有它们在网格内接收点击。
//!
//! 输入法算半个例外：组字串（preedit）由外面交进来，元素只负责把它画在
//! 光标那一格上；输入处理器也是外面造的，元素只在 paint 里替它登记 ——
//! `Window::handle_input` 只能在 paint 里调，而候选窗该贴着哪一格，
//! 也只有取完快照的这里才知道。

use std::rc::Rc;

use alacritty_terminal::{index::Direction, term::search::Match, vte::ansi::CursorShape};
use gpui_kit::component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, tooltip::Tooltip,
};
use gpui_kit::{
    AnyElement, App, AvailableSpace, BorderStyle, Bounds, ClipboardItem, Corners, CursorStyle,
    Edges, Element, ElementId, Entity, Font, FontFeatures, FontStyle, FontWeight, GlobalElementId,
    Hitbox, HitboxBehavior, Hsla, InspectorElementId, InteractiveElement as _, IntoElement,
    LayoutId, MouseButton, PaintQuad, Pixels, Point, Rgba, ShapedLine, SharedString,
    StrikethroughStyle, Style, Styled as _, TextAlign, TextRun, UnderlineStyle, Window, div, fill,
    outline, point, px, quad, relative, size, transparent_black,
};
use gpui_kit::{ParentElement as _, StatefulInteractiveElement as _};
use rust_i18n::t;

use crate::{
    terminal::{
        CommandFold, Content, Emulator, GridCell, GridPoint, LinkMatch, SearchState,
        TerminalBounds, VisibleTimestamp, is_default_background, timestamps,
    },
    ui::{
        elements::boxdraw,
        theme::{
            AppIcon,
            ansi::{AnsiPalette, over},
            palette,
        },
    },
};

/// 终端网格左右留空、上下贴边：上下 0 彻底消除与信息栏/状态栏的间距，
/// 左边留 8px 使首列文字不贴着侧边栏边框（截图红框），右侧同样留空保持对称。
/// 原四边 8px 会在上下各留出一条空隙，现仅保留水平方向。
const PADDING_X: Pixels = px(8.);
/// 启用命令块后的左侧固定留白：`4px` 外边距 + `26px` 折叠导轨槽 + `2px` 字符前呼吸间距。
/// 折叠、搜索、滚动都不改变终端列数。
const FOLD_GUTTER: Pixels = px(32.);
/// 方案 A 极简时间槽最小宽度（左留白 + 状态微点 + `HH:MM:SS` + 右留白）。
const TIMESTAMP_GUTTER_MIN_WIDTH: Pixels = px(68.);
/// 方案 A 时间槽内文字与右侧 1px 分隔线的呼吸间距。
const TIMESTAMP_PAD_RIGHT: Pixels = px(8.);
/// 方案 A 时间槽内失败 / 运行态圆点直径与文字间距。
const TIMESTAMP_DOT_SIZE: Pixels = px(4.);
const TIMESTAMP_DOT_GAP: Pixels = px(4.);
/// 命令块左右外边距，让块边线与终端左右边沿拉开微弱空隙，不贴死面板边框。
const BLOCK_MARGIN_X: Pixels = px(4.);
/// 块内左侧导轨槽宽：容纳居中箭头与竖向导轨，右侧仍留 2px 再进入首列字符。
const BLOCK_GUTTER_WIDTH: Pixels = px(26.);
/// 命令块命令行表头的最小高度：即便在 13px 默认字号（18px 行高）下也撑足 40px，
/// 让命令行文字与右侧常驻操作按钮舒展居中、不再拥挤。
const BLOCK_HEADER_MIN_HEIGHT: Pixels = px(40.);
/// 命令块表面与行带上下沿的缩进，避免块底色与相邻命令块黏在一起。
const BLOCK_INSET_Y: Pixels = px(2.);
/// 右侧常驻操作栏的最大高度：表头撑高后按钮与边框之间留出上下呼吸空间。
const DOCK_HEIGHT: Pixels = px(26.);
/// 相邻命令块之间的画布间距（块与块自然断开，不靠裁切字高硬挤）。
const BLOCK_GAP_Y: Pixels = px(6.);
/// 首行命令块距终端顶边的轻微留白。
const BLOCK_TOP_EDGE_GAP: Pixels = px(4.);
/// 展开输出首行与表头分隔线之间的呼吸间距。
const BLOCK_OUTPUT_PAD_TOP: Pixels = px(4.);
/// 展开输出末行与块底边线之间的呼吸间距。
const BLOCK_OUTPUT_PAD_BOTTOM: Pixels = px(5.);
const BLOCK_RADIUS: Pixels = px(6.);
const BLOCK_INNER_RADIUS: Pixels = px(5.);
const BLOCK_RAIL_WIDTH: Pixels = px(2.);
const BLOCK_RAIL_HOVER_WIDTH: Pixels = px(2.5);
const PILL_HEIGHT: Pixels = px(20.);
const ACTION_BUTTON_HEIGHT: Pixels = px(22.);
const ACTION_BUTTON_GAP: Pixels = px(3.);
const STICKY_BAR_HEIGHT: Pixels = px(32.);
const STICKY_BAR_TOP: Pixels = px(6.);
const STICKY_BAR_RIGHT_PAD: Pixels = px(14.);
const PADDING_TOP: Pixels = px(0.);
const PADDING_BOTTOM: Pixels = px(0.);

/// 光标是竖条（`\x1b[5 q`）时它的粗细。
const BAR_WIDTH: Pixels = px(2.);

/// 下划线光标与下划线字形的粗细。
const UNDERLINE_THICKNESS: Pixels = px(1.);

/// 暗色（SGR 2）把前景压到几成。跟着 alacritty 的观感走。
const DIM_ALPHA: f32 = 0.7;

/// 决定一段文字长什么样的几个开关。每格都算一次，所以它必须是几个可以
/// 直接比相等的小字段 —— 不能是 `TextRun`：那玩意儿带 `Font`（内含 `Vec`
/// 的 fallback、`Arc`），每格 clone 一次是刷屏时除快照外最大的一笔拷贝。
/// 真正交给排版的 `TextRun` 只在"一段收尾"时按这个 key 现造一个。
///
/// 在同一个基础 `font` 下，这个 key 相等 ⟺ 造出来的 `TextRun` 相等，
/// 所以用它判断能不能并段，和用 `TextRun` 判断完全等价。
#[derive(PartialEq)]
struct StyleKey {
    color: Hsla,
    bold: bool,
    italic: bool,
    underline: bool,
    undercurl: bool,
    strike: bool,
}

/// 不带任何装饰的一种字形，只有颜色。
fn cell_key(color: Hsla) -> StyleKey {
    StyleKey {
        color,
        bold: false,
        italic: false,
        underline: false,
        undercurl: false,
        strike: false,
    }
}

/// 一段连续的文字：同一行、同一套字形与颜色，紧挨着的若干格。
struct Run {
    /// 这一段第一个字符落在第几行第几列。
    at: GridPoint,
    text: String,
    /// 这一段占了几格。宽字符占两格、零宽字符不占格，
    /// 所以它和 `text` 的长度不是一回事。
    cells: usize,
    key: StyleKey,
    /// 这一段是纯 ASCII，后面还能再接（见 [`Run::accepts`]）。
    ascii: bool,
}

impl Run {
    fn new(at: GridPoint, character: char, key: StyleKey, ascii: bool) -> Self {
        Self {
            at,
            text: String::from(character),
            cells: 1,
            key,
            ascii,
        }
    }

    /// 这个格子能不能接在这一段后面：字形一致，而且位置正好是下一格。
    ///
    /// 只有 ASCII 能并段，别的字符（中文、emoji、带组合符的字母）一个一段。
    /// Windows 上一段文字的行高与基线取的是 DirectWrite 整行的行度量，段里只要
    /// 混进一个靠回退字体（雅黑之类）画的字，整段的基线就跟着回退字体走 —— 同一
    /// 行英文的上下位置于是取决于它和中文分没分在一段。而分段又随光标闪烁、
    /// 随删字在变，结果就是一闪一跳。宽字符还有一层：`force_width` 按"一个字形
    /// 一格"排，汉字占两格，和英文并在一段里位置就算错了。
    fn accepts(&self, at: GridPoint, key: &StyleKey, ascii: bool) -> bool {
        self.ascii
            && ascii
            && self.at.line == at.line
            && self.at.column + self.cells == at.column
            && &self.key == key
    }

    fn push(&mut self, character: char, counts_cell: bool) {
        self.text.push(character);
        if counts_cell {
            self.cells += 1;
        }
    }
}

/// 一块单色的底：同一行里连续若干格同一个底色。
struct Region {
    at: GridPoint,
    cells: usize,
    color: Hsla,
}

/// 一屏格子上"哪些是搜索命中"的查询表。
///
/// 命中在 [`crate::terminal::SearchState`] 里是若干个跨行的区间，而画格子是
/// 一格一问。每帧把区间摊平成一张按屏幕坐标索引的表，逐格 O(1) 查 ——
/// 反过来每格去遍历几千个命中区间，满屏命中时就是平方级的。
///
/// 没开搜索时整张表不分配。
#[derive(Default)]
struct MatchMap {
    /// 每个可见格子一个字节：0 = 不是命中，1 = 命中，2 = 当前那一个。
    flags: Vec<u8>,
    columns: usize,
}

impl MatchMap {
    const HIT: u8 = 1;
    const CURRENT: u8 = 2;

    /// 按快照的可见区域摊平。
    fn new(search: Option<&SearchState>, content: &Content) -> Self {
        let Some(search) = search else {
            return Self::default();
        };
        Self::build(
            search.matches(),
            search.current_index(),
            content.screen_lines,
            content.columns,
            content.display_offset as i32,
        )
    }

    /// 摊平那一步本身。和 [`Self::new`] 分开是为了能直接喂命中来测
    /// —— 跨行的区间、屏幕上下的截断、偏移换算，每一处都差得起一位。
    ///
    /// `offset` 是 `display_offset`：命中的行号是缓冲坐标，加上它才是屏幕行号
    /// —— 和 [`TerminalGridElement::layout_cells`] 里那一步是同一个换算。
    fn build(
        matches: &[Match],
        current: Option<usize>,
        rows: usize,
        columns: usize,
        offset: i32,
    ) -> Self {
        if rows == 0 || columns == 0 || matches.is_empty() {
            return Self::default();
        }

        let mut flags = vec![0u8; rows * columns];
        // 命中按网格顺序排着，所以整段在屏幕上方的是开头连续的一段，
        // 跳过它们；到了第一个落在屏幕下方的就可以收手。
        let skip = matches.partition_point(|m| m.end().line.0 + offset < 0);
        for (index, m) in matches.iter().enumerate().skip(skip) {
            let (start, end) = (*m.start(), *m.end());
            if start.line.0 + offset >= rows as i32 {
                break;
            }
            let value = match current == Some(index) {
                true => Self::CURRENT,
                false => Self::HIT,
            };
            for line in start.line.0..=end.line.0 {
                let row = line + offset;
                if row < 0 || row as usize >= rows {
                    continue;
                }
                // 跨行的命中：第一行从它自己的列起，中间几行整行，
                // 最后一行到它自己的列止。
                let first = match line == start.line.0 {
                    true => start.column.0,
                    false => 0,
                };
                let last = match line == end.line.0 {
                    true => end.column.0,
                    false => columns.saturating_sub(1),
                };
                let base = row as usize * columns;
                for column in first..=last.min(columns.saturating_sub(1)) {
                    flags[base + column] = value;
                }
            }
        }

        Self { flags, columns }
    }

    /// 这一格是不是命中。`at` 是屏幕坐标。
    fn at(&self, at: GridPoint) -> u8 {
        if self.flags.is_empty() || at.line < 0 || at.column >= self.columns {
            return 0;
        }
        let index = at.line as usize * self.columns + at.column;
        self.flags.get(index).copied().unwrap_or(0)
    }
}

/// 一个自己画的格子：制表符、块元素或 powerline 分隔符。`ink` 是它拆出来的
/// 几笔（矩形、半透明矩形、路径），坐标已经是最终的像素位置。
struct Native {
    ink: Vec<boxdraw::Ink>,
    color: Hsla,
}

/// 网格内命令块交互控件（折叠箭头 / 导轨 / 折叠胶囊 / 悬停栏 / 吸顶条）发回窗格的意图。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridBlockAction {
    ToggleFold(u64),
    CopyOutput(u64),
    CopyCommand(u64),
    CopyBoth(u64),
    AskAssistant(u64),
    ScrollToBlock(u64),
}

type BlockActionHandler = Rc<dyn Fn(GridBlockAction, &mut Window, &mut App)>;
type TimestampCopyHandler = Rc<dyn Fn(SharedString, &mut Window, &mut App)>;

/// 方案 A 极简时间槽的表面与语义配色（自动适配任意明暗终端配色方案）。
#[derive(Clone, Copy)]
struct TimestampColors {
    gutter_bg: Hsla,
    divider: Hsla,
    text: Hsla,
    running: Hsla,
    failed: Hsla,
    hover_bg: Hsla,
    beacon: Hsla,
}

impl TimestampColors {
    fn from_palette(pal: &AnsiPalette) -> Self {
        let bg = pal.background();
        let fg = pal.foreground();
        if is_light_background(bg) {
            let teal: Hsla = gpui_kit::rgb(0x158f72).into();
            Self {
                gutter_bg: over(fg.opacity(0.028), bg),
                divider: fg.opacity(0.085),
                text: fg.opacity(0.54),
                running: teal,
                failed: gpui_kit::rgb(0xcd3131).into(),
                hover_bg: fg.opacity(0.055),
                beacon: teal.opacity(0.70),
            }
        } else {
            let teal = palette::teal();
            Self {
                gutter_bg: over(fg.opacity(0.022), bg),
                divider: fg.opacity(0.075),
                text: fg.opacity(0.48),
                running: teal,
                failed: gpui_kit::rgb(0xf14c4c).into(),
                hover_bg: fg.opacity(0.065),
                beacon: teal.opacity(0.70),
            }
        }
    }
}

/// 按命令块稳定 `id` 分配的 6 组低刺激语义色。
/// 相邻命令块（`id` 连续递增）必落不同色相，且滚动、折叠或删旧块都不跳色；
/// 明暗终端底色下分别调校明度，既一眼区分各块，又不干扰终端 ANSI 正文阅读。
fn block_accent(id: u64, light: bool) -> Hsla {
    const DARK_ACCENTS: [u32; 6] = [
        0x4c8dc0, // 天蓝（palette::sky）
        0x43c1a0, // 青碧（palette::teal）
        0xd9a03c, // 琥珀（palette::amber）
        0x9678d8, // 丁香紫
        0xc87d63, // 珊瑚（palette::coral）
        0xc96b98, // 梅红
    ];
    const LIGHT_ACCENTS: [u32; 6] = [
        0x0c64c0, // 品牌蓝（palette::blue）
        0x158f72, // 深青碧
        0xb37412, // 深琥珀
        0x6c4ec4, // 深丁香紫
        0xb25c42, // 深珊瑚
        0xad3f77, // 深梅红
    ];
    let table = if light { &LIGHT_ACCENTS } else { &DARK_ACCENTS };
    gpui_kit::rgb(table[(id as usize) % table.len()]).into()
}

/// 基于终端配色方案与单块语义色自动合成的命令块表面色板。
///
/// 命令块画在终端配色底色上（Dark+ / Light+ / Dracula / Tokyo Night / Solarized Light…），
/// 而非界面中性底色；每条命令块按自己的 `id` 取得独立色相，并依据底色明暗合成全部层次色。
#[derive(Clone, Copy)]
struct BlockChrome {
    body: Hsla,
    body_hover: Hsla,
    header: Hsla,
    header_hover: Hsla,
    divider: Hsla,
    border: Hsla,
    border_hover: Hsla,
    rail: Hsla,
    rail_hover: Hsla,
    chevron: Hsla,
    chevron_hover: Hsla,
    chevron_hover_bg: Hsla,
    pill_bg: Hsla,
    pill_bg_hover: Hsla,
    pill_border: Hsla,
    pill_border_hover: Hsla,
    pill_fg: Hsla,
    pill_fg_hover: Hsla,
    dock_bg: Hsla,
    dock_bg_hover: Hsla,
    dock_border: Hsla,
    dock_border_hover: Hsla,
    dock_fg: Hsla,
    dock_fg_hover: Hsla,
    sticky_bg: Hsla,
    running_border: Hsla,
    running_rail: Hsla,
    accent: Hsla,
    copied: Hsla,
}

impl BlockChrome {
    fn from_accent(pal: &AnsiPalette, accent: Hsla) -> Self {
        let bg = pal.background();
        let fg = pal.foreground();
        let light = is_light_background(bg);
        if light {
            let body = accent.opacity(0.048);
            let body_hover = accent.opacity(0.082);
            let header = accent.opacity(0.105);
            let header_hover = accent.opacity(0.15);
            let header_solid = over(header, over(body, bg));
            let header_solid_hover = over(header_hover, over(body_hover, bg));
            Self {
                body,
                body_hover,
                header,
                header_hover,
                divider: accent.opacity(0.20),
                border: accent.opacity(0.28),
                border_hover: accent.opacity(0.56),
                rail: accent.opacity(0.72),
                rail_hover: accent,
                chevron: accent.opacity(0.84),
                chevron_hover: accent,
                chevron_hover_bg: accent.opacity(0.14),
                pill_bg: over(accent.opacity(0.11), bg),
                pill_bg_hover: over(accent.opacity(0.20), bg),
                pill_border: accent.opacity(0.30),
                pill_border_hover: accent.opacity(0.54),
                pill_fg: fg.opacity(0.82),
                pill_fg_hover: accent,
                dock_bg: over(Hsla::white().opacity(0.55), header_solid),
                dock_bg_hover: over(Hsla::white().opacity(0.82), header_solid_hover),
                dock_border: accent.opacity(0.28),
                dock_border_hover: accent.opacity(0.54),
                dock_fg: fg.opacity(0.78),
                dock_fg_hover: fg.opacity(0.96),
                sticky_bg: over(accent.opacity(0.10), bg).opacity(0.96),
                running_border: palette::teal().opacity(0.44),
                running_rail: palette::teal(),
                accent,
                copied: palette::green(),
            }
        } else {
            let body = accent.opacity(0.055);
            let body_hover = accent.opacity(0.09);
            let header = accent.opacity(0.12);
            let header_hover = accent.opacity(0.17);
            let header_solid = over(header, over(body, bg));
            let header_solid_hover = over(header_hover, over(body_hover, bg));
            Self {
                body,
                body_hover,
                header,
                header_hover,
                divider: accent.opacity(0.20),
                border: accent.opacity(0.28),
                border_hover: accent.opacity(0.58),
                rail: accent.opacity(0.68),
                rail_hover: accent,
                chevron: accent.opacity(0.85),
                chevron_hover: accent,
                chevron_hover_bg: accent.opacity(0.18),
                pill_bg: over(accent.opacity(0.15), bg),
                pill_bg_hover: over(accent.opacity(0.25), bg),
                pill_border: accent.opacity(0.32),
                pill_border_hover: accent.opacity(0.58),
                pill_fg: fg.opacity(0.84),
                pill_fg_hover: fg,
                dock_bg: over(fg.opacity(0.05), header_solid),
                dock_bg_hover: over(fg.opacity(0.10), header_solid_hover),
                dock_border: accent.opacity(0.28),
                dock_border_hover: accent.opacity(0.54),
                dock_fg: fg.opacity(0.80),
                dock_fg_hover: fg.opacity(0.98),
                sticky_bg: over(accent.opacity(0.13), bg).opacity(0.96),
                running_border: palette::teal().opacity(0.42),
                running_rail: palette::teal(),
                accent,
                copied: palette::green(),
            }
        }
    }

    fn for_block(pal: &AnsiPalette, id: u64) -> Self {
        let light = is_light_background(pal.background());
        Self::from_accent(pal, block_accent(id, light))
    }

    fn for_running(pal: &AnsiPalette) -> Self {
        Self::from_accent(pal, palette::teal())
    }
}

/// 命令块的轻量表面层（全部是 GPUI 原生 `PaintQuad`，每块 2~4 个 quad）。
/// 表面底色画在 ANSI 单元底色之前，导轨与状态点画在之后（落在 gutter 内不遮字）。
struct BlockHighlight {
    body: PaintQuad,
    header: Option<PaintQuad>,
    divider: Option<PaintQuad>,
    rail: Option<PaintQuad>,
    gutter_dot: Option<PaintQuad>,
}

/// 一屏内每个显示行的垂直像素布局。
///
/// 无命令块时退化为等距 `origin_y + row * line_height`（零分配）；
/// 有命令块时仅为命令行表头扩展上下呼吸留白（默认撑足 `32px`）、为块间与输出首尾留出舒适空隙，
/// 同一命令块内的相邻输出行仍严丝合缝相接（保证 `│` 等自绘制表符无缝拼接）。
/// 总高度超出视口时平滑上移，确保实时光标与历史顶部都绝不被裁出屏外。
struct RowLayout {
    origin_y: Pixels,
    line_height: Pixels,
    cell_tops: Vec<Pixels>,
    band_tops: Vec<Pixels>,
    band_bottoms: Vec<Pixels>,
}

impl RowLayout {
    fn compute(content: &Content, bounds: &TerminalBounds) -> Self {
        let origin_y = bounds.bounds.origin.y;
        let line_height = bounds.line_height;
        let rows = content.screen_lines;
        if rows == 0 || (content.folds.is_empty() && content.running_fold.is_none()) {
            return Self {
                origin_y,
                line_height,
                cell_tops: Vec::new(),
                band_tops: Vec::new(),
                band_bottoms: Vec::new(),
            };
        }

        let header_pad = header_vertical_pad(line_height);
        let mut gap_before = vec![px(0.); rows];
        let mut pad_top = vec![px(0.); rows];
        let mut pad_bottom = vec![px(0.); rows];

        let mut apply_block = |start: usize,
                               header_end: usize,
                               end: usize,
                               clipped_top: bool,
                               clipped_bottom: bool,
                               collapsed: bool| {
            let start = start.min(rows);
            let end = end.min(rows);
            if start >= end {
                return;
            }
            let header_end = header_end.clamp(start, end);
            if !clipped_top {
                let gap = if start == 0 {
                    BLOCK_TOP_EDGE_GAP
                } else {
                    BLOCK_GAP_Y
                };
                if gap > gap_before[start] {
                    gap_before[start] = gap;
                }
            }
            if !clipped_bottom && end < rows && BLOCK_GAP_Y > gap_before[end] {
                gap_before[end] = BLOCK_GAP_Y;
            }
            if header_end > start {
                if header_pad > pad_top[start] {
                    pad_top[start] = header_pad;
                }
                if header_pad > pad_bottom[header_end - 1] {
                    pad_bottom[header_end - 1] = header_pad;
                }
            }
            if !collapsed && end > header_end {
                if header_end > start && BLOCK_OUTPUT_PAD_TOP > pad_top[header_end] {
                    pad_top[header_end] = BLOCK_OUTPUT_PAD_TOP;
                }
                if !clipped_bottom && BLOCK_OUTPUT_PAD_BOTTOM > pad_bottom[end - 1] {
                    pad_bottom[end - 1] = BLOCK_OUTPUT_PAD_BOTTOM;
                }
            }
        };

        for fold in &content.folds {
            apply_block(
                fold.start_row,
                fold.header_end_row,
                fold.end_row,
                fold.clipped_top,
                fold.clipped_bottom,
                fold.collapsed,
            );
        }
        if let Some(running) = content.running_fold {
            apply_block(
                running.start_row,
                running.header_end_row,
                running.end_row,
                running.clipped_top,
                running.clipped_bottom,
                false,
            );
        }

        let mut cell_tops = Vec::with_capacity(rows);
        let mut band_tops = Vec::with_capacity(rows);
        let mut band_bottoms = Vec::with_capacity(rows);
        let mut y = px(0.);
        for r in 0..rows {
            y += gap_before[r];
            let b_top = y;
            let c_top = b_top + pad_top[r];
            let b_bot = c_top + line_height + pad_bottom[r];
            band_tops.push(b_top);
            cell_tops.push(c_top);
            band_bottoms.push(b_bot);
            y = b_bot;
        }

        let viewport_h = bounds.bounds.size.height;
        let active_bottom = if content.display_offset == 0 {
            let last_row = last_populated_row(content).min(rows - 1);
            band_bottoms[last_row] + px(4.)
        } else {
            band_bottoms[rows - 1]
        };
        let raw_overflow = (active_bottom - viewport_h).max(px(0.));
        let shift_y = if content.display_offset == 0 {
            raw_overflow
        } else {
            let remaining_above = content.history_size.saturating_sub(content.display_offset);
            raw_overflow.min(line_height * remaining_above as f32)
        };

        let offset_y = origin_y - shift_y;
        for r in 0..rows {
            band_tops[r] += offset_y;
            cell_tops[r] += offset_y;
            band_bottoms[r] += offset_y;
        }

        Self {
            origin_y,
            line_height,
            cell_tops,
            band_tops,
            band_bottoms,
        }
    }

    fn cell_top(&self, row: i32) -> Pixels {
        if row >= 0
            && let Some(&y) = self.cell_tops.get(row as usize)
        {
            return y;
        }
        self.origin_y + self.line_height * row as f32
    }

    fn band_top(&self, row: usize) -> Pixels {
        self.band_tops
            .get(row)
            .copied()
            .unwrap_or_else(|| self.origin_y + self.line_height * row as f32)
    }

    fn band_bottom(&self, row: usize) -> Pixels {
        self.band_bottoms
            .get(row)
            .copied()
            .unwrap_or_else(|| self.origin_y + self.line_height * (row + 1) as f32)
    }

    /// 指针纵坐标反查屏幕行号（与渲染坐标严格互逆，保证划词选区与点击链接精准命中）。
    fn row_at_y(&self, y: Pixels, screen_lines: usize) -> usize {
        if screen_lines == 0 {
            return 0;
        }
        if self.band_tops.is_empty() {
            let line = (y - self.origin_y) / self.line_height;
            return (line.floor().max(0.) as usize).min(screen_lines.saturating_sub(1));
        }
        if y <= self.band_tops[0] {
            return 0;
        }
        let last = self.band_bottoms.len().min(screen_lines) - 1;
        if y >= self.band_bottoms[last] {
            return last;
        }
        for r in 0..=last {
            if y < self.band_bottoms[r] {
                return r;
            }
            if r < last && y < self.band_tops[r + 1] {
                // 指针落在两块之间的画布缝隙中：按中点就近吸附。
                let mid = (self.band_bottoms[r] + self.band_tops[r + 1]) * 0.5;
                return if y < mid { r } else { r + 1 };
            }
        }
        last
    }
}

fn header_vertical_pad(line_height: Pixels) -> Pixels {
    let extra = (BLOCK_HEADER_MIN_HEIGHT - line_height).max(px(8.));
    px((f32::from(extra) * 0.5).round())
}

fn last_populated_row(content: &Content) -> usize {
    let mut last = 0usize;
    if let Some(cursor) = content.cursor {
        let row = cursor.point.line + content.display_offset as i32;
        if row >= 0 && (row as usize) < content.screen_lines {
            last = last.max(row as usize);
        }
    }
    if let Some(fold) = content.folds.last() {
        last = last.max(fold.end_row.saturating_sub(1));
    }
    if let Some(running) = content.running_fold {
        last = last.max(running.end_row.saturating_sub(1));
    }
    if content.columns > 0 {
        let total_rows = (content.cells.len() / content.columns).min(content.screen_lines);
        for row in (last + 1..total_rows).rev() {
            let start = row * content.columns;
            if content.cells[start..start + content.columns]
                .iter()
                .any(|cell| !cell.is_blank() && !cell.is_wide_char_spacer())
            {
                last = row;
                break;
            }
        }
    }
    last
}

/// prepaint 算好、paint 直接用的东西。
pub struct GridLayout {
    bounds: TerminalBounds,
    row_layout: RowLayout,
    regions: Vec<Region>,
    natives: Vec<Native>,
    /// 每段文字和它的落笔位置（已经按主字体的基线对齐过）。
    lines: Vec<(Point<Pixels>, ShapedLine)>,
    cursor: Option<Cursor>,
    /// 光标所在的那一格（不管光标此刻亮不亮、是什么形状）。组字串画在这儿，
    /// 输入法候选窗也贴着它弹。光标滚出屏幕时为 `None`。
    caret: Option<Bounds<Pixels>>,
    /// 排好的组字串与它对齐基线要往下挪的量，没在组字时为 `None`。
    preedit: Option<(Pixels, ShapedLine)>,
    /// 组字串垫底的颜色：盖住它压着的那几格原有的字。
    preedit_background: Hsla,
    /// 指针样式挂靠的那块区域。
    hitbox: Hitbox,
    /// 对端此刻自己收鼠标。是的话就不设 I 形指针，让它落回平台默认的箭头
    /// —— 见 [`Element::paint`] 里那一句。
    mouse_reporting: bool,
    /// 悬停 URL 链接的像素范围（已经从缓冲坐标换算过）。armed 时画下划线、
    /// 设手型光标。跨行的链接按行切成多段。
    hover_link: Option<(Vec<Bounds<Pixels>>, bool)>,
    /// 下划线的颜色（前景色），paint 里 `palette` 不在作用域，从 prepaint 带过来。
    link_color: Hsla,
    /// 命令块的圆角表面与居中导轨层，表面位于 ANSI 底色之前、导轨位于之后绘制。
    block_highlights: Vec<BlockHighlight>,
    /// 底部实时输入行的活动指示标（纯回显模式下仅在未落入已完成/运行中块时画）。
    live_beacon: Option<PaintQuad>,
    /// 本屏可见命令块的交互控件（折叠箭头、可点导轨、折叠胶囊、悬停快捷栏、吸顶条）。
    fold_controls: Vec<AnyElement>,
    /// 方案 A 极简时间槽的底色、1px 竖线、状态圆点与实时输入标（全部原生 `PaintQuad`）。
    timestamp_quads: Vec<PaintQuad>,
    /// 方案 A 时间槽内已排版的 `HH:MM:SS` 文本，直接 `ShapedLine::paint` 绘制。
    timestamp_lines: Vec<(Point<Pixels>, ShapedLine)>,
    /// 方案 A 时间槽内可见命令行的悬停详情与点击复制热区。
    timestamp_controls: Vec<AnyElement>,
}

/// 光标画成的那一块。
struct Cursor {
    bounds: Bounds<Pixels>,
    color: Hsla,
    shape: CursorShape,
}

/// 悬停的可点击链接（URL 或文件路径）：要高亮哪些格子，以及修饰键是否按下
/// （按下才画下划线、才设手型光标）。
///
/// `start`/`end` 是缓冲坐标，和 `Content` 里的格子同一个坐标系。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverLink {
    pub match_: LinkMatch,
    /// Ctrl/Cmd 是否按下。按下才 armed：链接画实下划线、指针变手型。
    pub armed: bool,
}

pub struct TerminalGridElement {
    emulator: Entity<Emulator>,
    /// 有焦点时光标按终端要求的形状画，没有焦点时一律是空心框
    /// —— 那时候它说的不是"光标什么样"，而是"敲键盘不会进这里"。
    focused: bool,
    /// 光标这一帧画不画。闪烁的 off 阶段此值为 `false`，光标整个不画
    /// —— 和 `focused = false`（空心框）不是一回事。
    cursor_visible: bool,
    /// 这一格终端归属的主机挑的配色方案 id（空串 = 跟全局）。每帧从窗格
    /// 传进来，取色见 [`AnsiPalette::for_host`]。
    host_scheme: SharedString,
    /// 输入法正在组的那串字（候选还没选定时的 `ni'hao`），空串表示没在组字。
    preedit: SharedString,
    /// paint 末尾调一次，参数是光标那一格：外面在里面登记输入处理器。
    on_input: Option<InputRegistration>,
    /// 鼠标悬停的 URL 链接。`None` 表示没悬停在链接上。每帧从窗格传进来。
    hover_link: Option<HoverLink>,
    /// 鼠标当前悬停的命令块 id（每帧最多 1 枚，用于提亮边框导轨与展示右上角快捷栏）。
    hovered_block: Option<u64>,
    /// 刚刚触发复制的命令块 id（用于短暂显示“已复制”反馈）。
    copied_block: Option<u64>,
    /// ZMODEM 或智能上传顶部进度条可见时抑制命令块吸顶条，避免浮层重叠。
    suppress_sticky: bool,
    /// 网格内命令块交互按钮回调；未接回调时折叠控件回退直接调 `Emulator::toggle_fold`。
    on_block_action: Option<BlockActionHandler>,
    /// 点击时间戳复制完整时间后的回调（供窗格弹出轻量通知）；未接回调时仅写剪贴板。
    on_timestamp_copy: Option<TimestampCopyHandler>,
}

/// 见 [`TerminalGridElement::on_input`]。
type InputRegistration = Box<dyn FnOnce(Option<Bounds<Pixels>>, &mut Window, &mut App)>;

impl TerminalGridElement {
    pub fn new(emulator: Entity<Emulator>, focused: bool, cursor_visible: bool) -> Self {
        Self {
            emulator,
            focused,
            cursor_visible,
            host_scheme: SharedString::default(),
            preedit: SharedString::default(),
            on_input: None,
            hover_link: None,
            hovered_block: None,
            copied_block: None,
            suppress_sticky: false,
            on_block_action: None,
            on_timestamp_copy: None,
        }
    }

    /// 这格终端归属的主机挑的配色方案 id（空串 = 跟全局）。
    pub fn host_scheme(mut self, scheme: SharedString) -> Self {
        self.host_scheme = scheme;
        self
    }

    /// 把输入法的组字串画在光标那一格上。
    pub fn preedit(mut self, text: SharedString) -> Self {
        self.preedit = text;
        self
    }

    /// 在 paint 里登记输入处理器。
    ///
    /// 没有输入处理器，Windows 会把这扇窗的输入法上下文整个摘掉（gpui 的
    /// `update_ime_enabled`）—— 用户切到中文输入法也打不出中文，按键根本
    /// 到不了输入法那里。回调拿到的是光标那一格的矩形（窗口坐标），
    /// 候选窗靠它定位。
    pub fn on_input(
        mut self,
        register: impl FnOnce(Option<Bounds<Pixels>>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_input = Some(Box::new(register));
        self
    }

    /// 鼠标悬停的 URL 链接。每帧从窗格传进来：外面在 `on_mouse_move` 里
    /// 解析出当前格子上的 URL，armed 取决于 Ctrl/Cmd 是否按下。
    pub fn hover_link(mut self, link: Option<HoverLink>) -> Self {
        self.hover_link = link;
        self
    }

    /// 当前指针悬停的命令块 id。
    pub fn hovered_block(mut self, block: Option<u64>) -> Self {
        self.hovered_block = block;
        self
    }

    /// 刚刚复制成功的命令块 id，用于短暂显示绿色打勾反馈。
    pub fn copied_block(mut self, block: Option<u64>) -> Self {
        self.copied_block = block;
        self
    }

    /// 顶部已有其他临时浮条（ZMODEM / 智能上传）时暂时隐藏吸顶条。
    pub fn suppress_sticky(mut self, suppress: bool) -> Self {
        self.suppress_sticky = suppress;
        self
    }

    /// 命令块内交互控件（折叠 / 复制 / 定位顶部）的统一回调。
    pub fn on_block_action(
        mut self,
        handler: impl Fn(GridBlockAction, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_block_action = Some(Rc::new(handler));
        self
    }

    /// 点击左侧时间戳或命令块表头时间胶囊时的回调（已格式化为 `YYYY-MM-DD HH:MM:SS`）。
    pub fn on_timestamp_copy(
        mut self,
        handler: impl Fn(SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_timestamp_copy = Some(Rc::new(handler));
        self
    }

    fn dispatch_block_action(
        emulator: &Entity<Emulator>,
        handler: &Option<BlockActionHandler>,
        action: GridBlockAction,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(handler) = handler {
            handler(action, window, cx);
        } else {
            match action {
                GridBlockAction::ToggleFold(id) => {
                    emulator.update(cx, |emulator, cx| emulator.toggle_fold(id, cx));
                }
                GridBlockAction::ScrollToBlock(id) => {
                    emulator.update(cx, |emulator, cx| emulator.scroll_to_block(id, cx));
                }
                GridBlockAction::CopyOutput(_)
                | GridBlockAction::CopyCommand(_)
                | GridBlockAction::CopyBoth(_)
                | GridBlockAction::AskAssistant(_) => {}
            }
        }
    }

    /// 折叠控件独立排版，不参与网格尺寸计算，只为本屏可见命令块创建。
    /// 绘制与命中顺序：导轨热区 → 折叠箭头 → 折叠胶囊 → 表头时间胶囊 → 右侧常驻快捷栏 → 顶边吸顶条。
    fn prepaint_folds(
        &self,
        bounds: &TerminalBounds,
        row_layout: &RowLayout,
        outer_bounds: Bounds<Pixels>,
        palette: &AnsiPalette,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        let (
            fold_data,
            running_fold,
            visible_timestamps,
            show_timestamps,
            screen_lines,
            pill_cols,
            sticky_preview,
        ) = {
            let emulator = self.emulator.read(cx);
            let content = emulator.content();
            let folds = content.folds.to_vec();
            let running_fold = content.running_fold;
            let show_timestamps = emulator.command_timestamps();
            let visible_timestamps = if show_timestamps {
                content.timestamps.clone()
            } else {
                Vec::new()
            };
            if folds.is_empty() && visible_timestamps.is_empty() {
                return Vec::new();
            }
            let pill_cols: Vec<Option<usize>> = folds
                .iter()
                .map(|fold| {
                    if fold.collapsed && fold.header_end_row > fold.start_row {
                        last_content_column(content, fold.header_end_row - 1)
                    } else {
                        None
                    }
                })
                .collect();
            let sticky_preview = (!self.suppress_sticky)
                .then(|| folds.first().copied())
                .flatten()
                .filter(|fold| fold.arrow_row.is_none() && !fold.collapsed && fold.end_row >= 3)
                .and_then(|fold| {
                    emulator
                        .block_command_preview(fold.id)
                        .map(|cmd| (fold, cmd))
                });
            (
                folds,
                running_fold,
                visible_timestamps,
                show_timestamps,
                content.screen_lines,
                pill_cols,
                sticky_preview,
            )
        };

        let block_left = block_outer_left(bounds);
        let block_right = block_outer_right(bounds, outer_bounds);
        let compact_dock = block_right - bounds.bounds.origin.x < px(260.);
        let ui_font = cx.theme().font_family.clone();
        let mono_font = cx.theme().mono_font_family.clone();
        let mut controls = Vec::with_capacity(fold_data.len() * 3 + 1);

        // 1. 输出区左侧导轨可点击热区（点击导轨即可一键折叠，长输出不必滚回命令行）。
        for fold in &fold_data {
            if fold.collapsed || fold.end_row <= fold.header_end_row {
                continue;
            }
            let id = fold.id;
            let top = row_layout.band_top(fold.header_end_row);
            let height = (row_layout.band_bottom(fold.end_row.saturating_sub(1)) - top).max(px(0.));
            let emulator = self.emulator.clone();
            let handler = self.on_block_action.clone();
            let tooltip_text = SharedString::from(t!("command_blocks.rail_tooltip"));
            let mut rail_hit = div()
                .id(("terminal-fold-rail", id))
                .debug_selector(move || format!("terminal-fold-rail-{id}"))
                .w(BLOCK_GUTTER_WIDTH)
                .h(height)
                .cursor_pointer()
                .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    Self::dispatch_block_action(
                        &emulator,
                        &handler,
                        GridBlockAction::ToggleFold(id),
                        window,
                        cx,
                    );
                })
                .into_any_element();
            rail_hit.prepaint_as_root(
                point(block_left, top),
                size(
                    AvailableSpace::Definite(BLOCK_GUTTER_WIDTH),
                    AvailableSpace::Definite(height),
                ),
                window,
                cx,
            );
            controls.push(rail_hit);
        }

        // 2. 命令行左侧折叠箭头（使用每块自己的色相，严格居中在表头内框中）。
        for fold in &fold_data {
            let Some(row) = fold.arrow_row else {
                continue;
            };
            let id = fold.id;
            let chrome = BlockChrome::for_block(palette, id);
            let hovered = self.hovered_block == Some(id);
            let (inner_top, inner_h) = header_control_band(row_layout, *fold, row);
            let side = (inner_h - px(0.5)).clamp(px(12.), px(18.));
            let icon = if fold.collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            };
            let emulator = self.emulator.clone();
            let handler = self.on_block_action.clone();
            let tooltip_text = SharedString::from(if fold.collapsed {
                t!("command_blocks.expand")
            } else {
                t!("command_blocks.collapse")
            });
            let mut arrow = div()
                .id(("terminal-fold", id))
                .debug_selector(move || format!("terminal-fold-{id}"))
                .size(side)
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .text_color(if hovered {
                    chrome.chevron_hover
                } else {
                    chrome.chevron
                })
                .hover({
                    let bg = chrome.chevron_hover_bg;
                    let fg = chrome.chevron_hover;
                    move |this| this.bg(bg).text_color(fg)
                })
                .cursor_pointer()
                .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                // 禁止这次按下启动外层的终端拖选。右键和滚轮仍交给终端。
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    Self::dispatch_block_action(
                        &emulator,
                        &handler,
                        GridBlockAction::ToggleFold(id),
                        window,
                        cx,
                    );
                })
                .child(Icon::new(icon).with_size((side * 0.72).max(px(10.5))))
                .into_any_element();
            let origin = point(
                gutter_center_x(bounds) - side * 0.5,
                inner_top + (inner_h - side) * 0.5,
            );
            arrow.prepaint_as_root(
                origin,
                size(
                    AvailableSpace::Definite(side),
                    AvailableSpace::Definite(side),
                ),
                window,
                cx,
            );
            controls.push(arrow);
        }

        // 先为本屏每个可见命令头排版右侧常驻操作栏，并记下左边界供时间胶囊与折叠胶囊避让。
        let mut docks: Vec<(u64, usize, Pixels, AnyElement)> = Vec::with_capacity(fold_data.len());
        let mut block_time_chips: Vec<AnyElement> = Vec::new();
        let mut placed_ts_ids: Vec<u64> = Vec::new();
        let ts_colors = TimestampColors::from_palette(palette);
        for fold in &fold_data {
            let Some(row) = fold.arrow_row else {
                continue;
            };
            let id = fold.id;
            let chrome = BlockChrome::for_block(palette, id);
            let hovered = self.hovered_block == Some(id);
            let (inner_top, inner_h) = header_control_band(row_layout, *fold, row);
            let dock_h = (inner_h - px(2.)).clamp(px(13.), DOCK_HEIGHT);
            let mut dock =
                self.build_action_dock(*fold, &chrome, hovered, dock_h, compact_dock, &ui_font);
            let measured = dock.layout_as_root(
                size(AvailableSpace::MaxContent, AvailableSpace::Definite(dock_h)),
                window,
                cx,
            );
            let dock_right = block_right - px(6.);
            let dock_x = (dock_right - measured.width).max(bounds.bounds.origin.x + px(36.));
            let dock_y = inner_top + (inner_h - measured.height) * 0.5;
            dock.prepaint_at(point(dock_x, dock_y), window, cx);

            // 命令块模式下不叠双左槽：将时间融合进命令块表头操作栏左侧的紧凑胶囊。
            let mut left_edge = dock_x;
            if show_timestamps
                && let Some(ts) = visible_timestamps
                    .iter()
                    .find(|ts| ts.row >= fold.start_row && ts.row < fold.header_end_row)
            {
                let chip_h = (inner_h - px(2.)).clamp(px(13.), DOCK_HEIGHT);
                let mut chip = build_block_timestamp_chip(
                    ts,
                    &chrome,
                    &ts_colors,
                    chip_h,
                    &mono_font,
                    self.on_timestamp_copy.clone(),
                );
                let chip_size = chip.layout_as_root(
                    size(AvailableSpace::MaxContent, AvailableSpace::Definite(chip_h)),
                    window,
                    cx,
                );
                let chip_x = dock_x - px(6.) - chip_size.width;
                if chip_x > bounds.bounds.origin.x + px(48.) {
                    let chip_y = inner_top + (inner_h - chip_size.height) * 0.5;
                    chip.prepaint_at(point(chip_x, chip_y), window, cx);
                    left_edge = chip_x;
                    placed_ts_ids.push(ts.id);
                    block_time_chips.push(chip);
                }
            }
            docks.push((id, row, left_edge, dock));
        }

        // 运行中的命令块若处于视口内且开启了时间显示，在表头右端同样放一枚青碧色计时胶囊。
        if show_timestamps
            && let Some(running) = running_fold
            && !running.clipped_top
            && running.header_end_row > running.start_row
            && let Some(ts) = visible_timestamps
                .iter()
                .find(|ts| ts.row >= running.start_row && ts.row < running.header_end_row)
        {
            let chrome = BlockChrome::for_running(palette);
            let row = running.start_row;
            let row_top = row_layout.band_top(row) + BLOCK_INSET_Y + px(1.);
            let row_bottom = row_layout.band_bottom(row) - px(1.);
            let inner_h = (row_bottom - row_top).max(px(10.));
            let chip_h = (inner_h - px(2.)).clamp(px(13.), DOCK_HEIGHT);
            let mut chip = build_block_timestamp_chip(
                ts,
                &chrome,
                &ts_colors,
                chip_h,
                &mono_font,
                self.on_timestamp_copy.clone(),
            );
            let chip_size = chip.layout_as_root(
                size(AvailableSpace::MaxContent, AvailableSpace::Definite(chip_h)),
                window,
                cx,
            );
            let chip_x = block_right - px(6.) - chip_size.width;
            if chip_x > bounds.bounds.origin.x + px(48.) {
                let chip_y = row_top + (inner_h - chip_size.height) * 0.5;
                chip.prepaint_at(point(chip_x, chip_y), window, cx);
                placed_ts_ids.push(ts.id);
                block_time_chips.push(chip);
            }
        }

        // 命令块模式下无输出的短命令（如 `btop -lc`、`cd /tmp`）不会生成可折叠区块，
        // 仍在同行右端补一枚紧凑时间胶囊，避免切换命令块模式后这类命令丢失时间显示。
        if show_timestamps {
            let neutral = BlockChrome::for_running(palette);
            for ts in &visible_timestamps {
                if ts.row >= screen_lines || placed_ts_ids.contains(&ts.id) {
                    continue;
                }
                let row_y = row_layout.cell_top(ts.row as i32);
                let chip_h = (bounds.line_height - px(2.)).clamp(px(13.), PILL_HEIGHT);
                let mut chip = build_block_timestamp_chip(
                    ts,
                    &neutral,
                    &ts_colors,
                    chip_h,
                    &mono_font,
                    self.on_timestamp_copy.clone(),
                );
                let chip_size = chip.layout_as_root(
                    size(AvailableSpace::MaxContent, AvailableSpace::Definite(chip_h)),
                    window,
                    cx,
                );
                let chip_x = block_right - px(6.) - chip_size.width;
                if chip_x > bounds.bounds.origin.x + px(48.) {
                    let chip_y = row_y + (bounds.line_height - chip_size.height) * 0.5;
                    chip.prepaint_at(point(chip_x, chip_y), window, cx);
                    block_time_chips.push(chip);
                }
            }
        }

        // 3. 折叠态行内摘要胶囊（紧跟命令行最后一个非空字符之后，自动避让右侧常驻操作栏）。
        for (fold, end_col) in fold_data.iter().zip(pill_cols.iter()) {
            if !fold.collapsed || fold.header_end_row <= fold.start_row {
                continue;
            }
            let id = fold.id;
            let chrome = BlockChrome::for_block(palette, id);
            let pill_row = fold.header_end_row - 1;
            let (inner_top, inner_h) = header_control_band(row_layout, *fold, pill_row);
            let pill_h = (inner_h - px(1.)).clamp(px(13.), PILL_HEIGHT);
            let label = SharedString::from(format!(
                "··· {}",
                t!("command_blocks.lines_count", count => fold.lines)
            ));
            let tooltip_text = SharedString::from(t!("command_blocks.expand_pill_tooltip"));
            let emulator = self.emulator.clone();
            let handler = self.on_block_action.clone();
            let mut pill = div()
                .id(("terminal-fold-pill", id))
                .debug_selector(move || format!("terminal-fold-pill-{id}"))
                .h(pill_h)
                .px(px(6.))
                .flex()
                .items_center()
                .rounded(px(4.))
                .border_1()
                .border_color(chrome.pill_border)
                .bg(chrome.pill_bg)
                .font_family(mono_font.clone())
                .text_size(px(10.))
                .line_height(px(12.))
                .text_color(chrome.pill_fg)
                .hover({
                    let bg = chrome.pill_bg_hover;
                    let border = chrome.pill_border_hover;
                    let fg = chrome.pill_fg_hover;
                    move |this| this.bg(bg).border_color(border).text_color(fg)
                })
                .cursor_pointer()
                .tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    Self::dispatch_block_action(
                        &emulator,
                        &handler,
                        GridBlockAction::ToggleFold(id),
                        window,
                        cx,
                    );
                })
                .child(label)
                .into_any_element();
            let measured = pill.layout_as_root(
                size(AvailableSpace::MaxContent, AvailableSpace::Definite(pill_h)),
                window,
                cx,
            );
            let right_limit = docks
                .iter()
                .find(|(dock_id, dock_row, _, _)| *dock_id == id && *dock_row == pill_row)
                .map_or(block_right - px(6.), |(_, _, dock_x, _)| *dock_x - px(6.));
            let max_x = right_limit - measured.width;
            if max_x < bounds.bounds.origin.x + px(24.) {
                continue;
            }
            let text_end_x =
                bounds.bounds.origin.x + bounds.cell_width * end_col.unwrap_or(0) as f32 + px(10.);
            let pill_x = text_end_x.min(max_x).max(bounds.bounds.origin.x + px(4.));
            let pill_y = inner_top + (inner_h - measured.height) * 0.5;
            pill.prepaint_at(point(pill_x, pill_y), window, cx);
            controls.push(pill);
        }

        // 4. 表头时间胶囊与右侧常驻快捷操作栏压在折叠胶囊之上。
        controls.extend(block_time_chips);
        for (_, _, _, dock) in docks {
            controls.push(dock);
        }

        // 5. 长输出顶边吸顶浮条（沿用该块自身色相，压在最顶层）。
        if let Some((fold, cmd)) = sticky_preview {
            let sticky_chrome = BlockChrome::for_block(palette, fold.id);
            let sticky_w = (outer_bounds.size.width - BLOCK_MARGIN_X * 2. - STICKY_BAR_RIGHT_PAD)
                .max(px(180.));
            let mut sticky =
                self.build_sticky_bar(fold, cmd, &sticky_chrome, palette, &ui_font, &mono_font);
            let origin = point(
                outer_bounds.origin.x + BLOCK_MARGIN_X + px(4.),
                outer_bounds.origin.y + STICKY_BAR_TOP,
            );
            sticky.prepaint_as_root(
                origin,
                size(
                    AvailableSpace::Definite(sticky_w),
                    AvailableSpace::Definite(STICKY_BAR_HEIGHT),
                ),
                window,
                cx,
            );
            controls.push(sticky);
        }

        controls
    }

    fn build_action_dock(
        &self,
        fold: CommandFold,
        chrome: &BlockChrome,
        hovered: bool,
        dock_h: Pixels,
        compact: bool,
        ui_font: &SharedString,
    ) -> AnyElement {
        let id = fold.id;
        let is_copied = self.copied_block == Some(id);
        let hover_bg = chrome.chevron_hover_bg;
        let idle_fg = if hovered {
            chrome.dock_fg_hover
        } else {
            chrome.dock_fg
        };
        let hover_fg = chrome.dock_fg_hover;
        let btn_h = (dock_h - px(4.))
            .clamp(px(11.), ACTION_BUTTON_HEIGHT)
            .min(dock_h - px(2.));
        let icon_sz = (btn_h - px(5.)).clamp(px(9.), px(13.));

        let copy_output_btn = {
            let emulator = self.emulator.clone();
            let handler = self.on_block_action.clone();
            let tip = SharedString::from(t!("command_blocks.copy_output"));
            let label = SharedString::from(if is_copied {
                t!("command_blocks.copied")
            } else {
                t!("command_blocks.copy_output")
            });
            let icon = if is_copied {
                IconName::Check
            } else {
                IconName::Copy
            };
            let mut btn = div()
                .id(("terminal-fold-copy-output", id))
                .debug_selector(move || format!("terminal-fold-copy-output-{id}"))
                .h(btn_h)
                .px(if compact { px(4.) } else { px(6.) })
                .flex()
                .items_center()
                .gap(px(4.))
                .rounded(px(4.))
                .font_family(ui_font.clone())
                .text_size(px(11.))
                .line_height(px(13.))
                .text_color(if is_copied { chrome.copied } else { idle_fg })
                .hover(move |this| {
                    this.bg(hover_bg)
                        .text_color(if is_copied { chrome.copied } else { hover_fg })
                })
                .cursor_pointer()
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    Self::dispatch_block_action(
                        &emulator,
                        &handler,
                        GridBlockAction::CopyOutput(id),
                        window,
                        cx,
                    );
                })
                .child(Icon::new(icon).with_size(icon_sz));
            if !compact {
                btn = btn.child(label);
            }
            btn
        };

        let icon_btn =
            |prefix: &'static str, icon: AnyElement, tip: SharedString, action: GridBlockAction| {
                let emulator = self.emulator.clone();
                let handler = self.on_block_action.clone();
                div()
                    .id((prefix, id))
                    .debug_selector(move || format!("{prefix}-{id}"))
                    .size(btn_h)
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .text_color(idle_fg)
                    .hover(move |this| this.bg(hover_bg).text_color(hover_fg))
                    .cursor_pointer()
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        Self::dispatch_block_action(&emulator, &handler, action, window, cx);
                    })
                    .child(icon)
            };

        let copy_cmd_btn = icon_btn(
            "terminal-fold-copy-command",
            Icon::new(AppIcon::Terminal)
                .with_size(icon_sz)
                .into_any_element(),
            SharedString::from(t!("command_blocks.copy_command")),
            GridBlockAction::CopyCommand(id),
        );
        let copy_both_btn = icon_btn(
            "terminal-fold-copy-both",
            Icon::new(IconName::FileText)
                .with_size(icon_sz)
                .into_any_element(),
            SharedString::from(t!("command_blocks.copy_both")),
            GridBlockAction::CopyBoth(id),
        );
        let ask_ai_btn = {
            let emulator = self.emulator.clone();
            let handler = self.on_block_action.clone();
            let tip = SharedString::from(t!("command_blocks.ask_ai"));
            let label = SharedString::from(t!("command_blocks.ask_ai"));
            let mut btn = div()
                .id(("terminal-fold-ask-ai", id))
                .debug_selector(move || format!("terminal-fold-ask-ai-{id}"))
                .h(btn_h)
                .px(if compact { px(4.) } else { px(6.) })
                .flex()
                .items_center()
                .gap(px(4.))
                .rounded(px(4.))
                .font_family(ui_font.clone())
                .text_size(px(11.))
                .line_height(px(13.))
                .text_color(idle_fg)
                .hover(move |this| this.bg(hover_bg).text_color(hover_fg))
                .cursor_pointer()
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    Self::dispatch_block_action(
                        &emulator,
                        &handler,
                        GridBlockAction::AskAssistant(id),
                        window,
                        cx,
                    );
                })
                .child(Icon::new(AppIcon::Sparkles).with_size(icon_sz));
            if !compact {
                btn = btn.child(label);
            }
            btn
        };
        let toggle_btn = icon_btn(
            "terminal-fold-dock-toggle",
            Icon::new(IconName::ChevronsUpDown)
                .with_size(icon_sz)
                .into_any_element(),
            SharedString::from(if fold.collapsed {
                t!("command_blocks.expand")
            } else {
                t!("command_blocks.collapse")
            }),
            GridBlockAction::ToggleFold(id),
        );

        div()
            .id(("terminal-fold-dock", id))
            .debug_selector(move || format!("terminal-fold-dock-{id}"))
            .occlude()
            .h(dock_h)
            .px(px(4.))
            .flex()
            .items_center()
            .gap(ACTION_BUTTON_GAP)
            .rounded(px(5.))
            .border_1()
            .border_color(if hovered {
                chrome.dock_border_hover
            } else {
                chrome.dock_border
            })
            .bg(if hovered {
                chrome.dock_bg_hover
            } else {
                chrome.dock_bg
            })
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .child(copy_output_btn)
            .child(
                div()
                    .w(px(1.))
                    .h((btn_h - px(6.)).max(px(8.)))
                    .mx(px(1.))
                    .bg(chrome.divider),
            )
            .child(copy_cmd_btn)
            .child(copy_both_btn)
            .child(ask_ai_btn)
            .child(toggle_btn)
            .into_any_element()
    }

    fn build_sticky_bar(
        &self,
        fold: CommandFold,
        cmd: SharedString,
        chrome: &BlockChrome,
        palette: &AnsiPalette,
        ui_font: &SharedString,
        mono_font: &SharedString,
    ) -> AnyElement {
        let id = fold.id;
        let is_copied = self.copied_block == Some(id);
        let pill_bg = chrome.pill_bg;
        let pill_border = chrome.pill_border;
        let pill_bg_hover = chrome.pill_bg_hover;
        let pill_border_hover = chrome.pill_border_hover;
        let pill_fg_hover = chrome.pill_fg_hover;

        let action_pill =
            |prefix: &'static str, label: SharedString, color: Hsla, action: GridBlockAction| {
                let emulator = self.emulator.clone();
                let handler = self.on_block_action.clone();
                div()
                    .id((prefix, id))
                    .debug_selector(move || format!("{prefix}-{id}"))
                    .flex_none()
                    .h(px(19.))
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(pill_border)
                    .bg(pill_bg)
                    .font_family(ui_font.clone())
                    .text_size(px(10.5))
                    .line_height(px(13.))
                    .text_color(color)
                    .hover(move |this| {
                        this.bg(pill_bg_hover)
                            .border_color(pill_border_hover)
                            .text_color(pill_fg_hover)
                    })
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        Self::dispatch_block_action(&emulator, &handler, action, window, cx);
                    })
                    .child(label)
            };

        div()
            .id(("terminal-fold-sticky", id))
            .debug_selector(move || format!("terminal-fold-sticky-{id}"))
            .occlude()
            .w_full()
            .h(STICKY_BAR_HEIGHT)
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(chrome.dock_border)
            .bg(chrome.sticky_bg)
            .shadow_sm()
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .child(
                div()
                    .flex_none()
                    .h(px(18.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(3.))
                    .rounded(px(4.))
                    .bg(chrome.pill_bg)
                    .font_family(ui_font.clone())
                    .text_size(px(10.))
                    .line_height(px(12.))
                    .text_color(chrome.accent)
                    .child(Icon::new(IconName::ChevronUp).with_size(px(10.)))
                    .child(SharedString::from(t!("command_blocks.sticky_badge"))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono_font.clone())
                    .text_size(px(11.5))
                    .line_height(px(15.))
                    .text_color(palette.foreground())
                    .child(SharedString::from(format!("$ {cmd}"))),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(mono_font.clone())
                    .text_size(px(10.5))
                    .line_height(px(13.))
                    .text_color(chrome.pill_fg)
                    .child(SharedString::from(t!(
                        "command_blocks.lines_count",
                        count => fold.lines
                    ))),
            )
            .child(action_pill(
                "terminal-fold-sticky-jump",
                SharedString::from(t!("command_blocks.jump_to_top")),
                palette.foreground().opacity(0.88),
                GridBlockAction::ScrollToBlock(id),
            ))
            .child(action_pill(
                "terminal-fold-sticky-copy",
                SharedString::from(if is_copied {
                    t!("command_blocks.copied")
                } else {
                    t!("command_blocks.copy_output")
                }),
                if is_copied {
                    chrome.copied
                } else {
                    palette.foreground().opacity(0.88)
                },
                GridBlockAction::CopyOutput(id),
            ))
            .child(action_pill(
                "terminal-fold-sticky-fold",
                SharedString::from(t!("command_blocks.fold_short")),
                palette.foreground().opacity(0.88),
                GridBlockAction::ToggleFold(id),
            ))
            .into_any_element()
    }

    /// 为当前投影中的已完成命令块与运行中命令计算轻量表面层（全部是原生 `PaintQuad`）。
    fn prepaint_block_highlights(
        content: &Content,
        bounds: &TerminalBounds,
        row_layout: &RowLayout,
        outer_bounds: Bounds<Pixels>,
        palette: &AnsiPalette,
        hovered_block: Option<u64>,
    ) -> Vec<BlockHighlight> {
        let total = content.folds.len() + usize::from(content.running_fold.is_some());
        if total == 0 {
            return Vec::new();
        }

        let block_left = block_outer_left(bounds);
        let block_right = block_outer_right(bounds, outer_bounds);
        let block_width = (block_right - block_left).max(px(0.));
        let max_row = content.screen_lines;
        let mut highlights = Vec::with_capacity(total);

        for fold in &content.folds {
            let start = fold.start_row.min(max_row);
            let end = fold.end_row.min(max_row);
            if start >= end {
                continue;
            }
            let header_end = fold.header_end_row.clamp(start, end);
            let hovered = hovered_block == Some(fold.id);
            let chrome = BlockChrome::for_block(palette, fold.id);
            highlights.push(build_block_highlight(
                BlockGeom {
                    start,
                    header_end,
                    end,
                    clipped_top: fold.clipped_top,
                    clipped_bottom: fold.clipped_bottom,
                    collapsed: fold.collapsed,
                    running: false,
                    hovered,
                },
                bounds,
                row_layout,
                block_left,
                block_width,
                &chrome,
            ));
        }

        if let Some(running) = content.running_fold {
            let start = running.start_row.min(max_row);
            let end = running.end_row.min(max_row);
            if start < end {
                let header_end = running.header_end_row.clamp(start, end);
                let chrome = BlockChrome::for_running(palette);
                highlights.push(build_block_highlight(
                    BlockGeom {
                        start,
                        header_end,
                        end,
                        clipped_top: running.clipped_top,
                        clipped_bottom: running.clipped_bottom,
                        collapsed: false,
                        running: true,
                        hovered: false,
                    },
                    bounds,
                    row_layout,
                    block_left,
                    block_width,
                    &chrome,
                ));
            }
        }

        highlights
    }

    /// 底部实时编辑提示符行的左侧活动标：不套框、不扰乱输入，仅在 gutter 内锚定视线。
    fn prepaint_live_beacon(
        content: &Content,
        bounds: &TerminalBounds,
        row_layout: &RowLayout,
        folds_enabled: bool,
    ) -> Option<PaintQuad> {
        if !folds_enabled || content.running_fold.is_some() {
            return None;
        }
        let cursor = content.cursor?;
        let line = cursor.point.line + content.display_offset as i32;
        if line < 0 || line >= content.screen_lines as i32 {
            return None;
        }
        let row = line as usize;
        if content
            .folds
            .iter()
            .any(|fold| (fold.start_row..fold.end_row).contains(&row))
        {
            return None;
        }
        let w = px(2.5);
        let h = (bounds.line_height - px(8.)).clamp(px(8.), px(12.));
        let x = gutter_center_x(bounds) - w * 0.5;
        let y = row_layout.cell_top(line) + (bounds.line_height - h) * 0.5;
        Some(fill(Bounds::new(point(x, y), size(w, h)), palette::teal()).corner_radii(w * 0.5))
    }

    /// 把快照里的格子切成"底色块"、"自绘格"与"文字段"三串。
    ///
    /// 三串分开是因为它们的绘制单位不一样：底色是矩形，能横跨若干格合成一块；
    /// 自绘格是按格子算出来的几笔，一格一份；文字要交给排版系统，一段里的
    /// 字形必须一致。
    ///
    /// `scale` 是 `window.scale_factor()`，只有自绘那一路用得着 —— 笔画要对齐
    /// 到物理像素，否则同一条竖线会一列 1px 一列 2px。
    fn layout_cells(
        content: &Content,
        palette: &AnsiPalette,
        bounds: &TerminalBounds,
        row_layout: &RowLayout,
        scale: f32,
        matches: &MatchMap,
        block_cursor: Option<GridPoint>,
    ) -> (Vec<Region>, Vec<Native>, Vec<Run>) {
        let mut regions: Vec<Region> = Vec::new();
        let mut natives: Vec<Native> = Vec::new();
        let mut runs: Vec<Run> = Vec::new();
        // 攒在手里还没收尾的那一段。
        let mut open: Option<Run> = None;
        // 上一格挂了零宽字符（重音符、emoji 变体选择符）。alacritty 会在
        // 这种格子后面补一个空格占位，那个空格不能当成真的空格画出来。
        let mut trailing_zero_width = false;

        for cell in &content.cells {
            // 模拟器快照里已经跳过了折叠行。格子、光标、选区共用连续的显示行号。
            let selected = content
                .selection
                .is_some_and(|selection| selection.contains(cell.point));
            let at = GridPoint {
                line: cell.point.line + content.display_offset as i32,
                column: cell.point.column,
            };
            let (mut foreground, mut background) =
                cell_colors(cell, palette, selected, matches.at(at));

            // A focused block cursor is an opaque reverse-video cell. Paint its
            // background before glyphs and redraw the glyph in a contrasting
            // colour so the cursor never hides the character underneath it.
            let is_block_cursor = block_cursor.is_some_and(|cursor| {
                under_block_cursor(cell.point, cell.is_wide_char_spacer(), cursor)
            });
            if is_block_cursor {
                foreground = cursor_ink(palette.cursor(), palette.background(), foreground);
                background = Some(palette.cursor());
            }

            if let Some(background) = background {
                // 能接上就把上一块拉长，接不上另起一块 —— 块数越少画得越少。
                match regions.last_mut() {
                    Some(last)
                        if last.color == background
                            && last.at.line == at.line
                            && last.at.column + last.cells == at.column =>
                    {
                        last.cells += 1;
                    }
                    _ => regions.push(Region {
                        at,
                        cells: 1,
                        color: background,
                    }),
                }
            }

            // 宽字符的后半格只是占位，没有字符要画。
            if cell.is_wide_char_spacer() {
                continue;
            }

            let zero_width = cell.zero_width().filter(|chars| !chars.is_empty());
            let filler = trailing_zero_width && cell.character() == ' ';
            trailing_zero_width = zero_width.is_some();
            if filler || cell.is_blank() {
                continue;
            }

            // 制表符、块元素、powerline 分隔符自己画，不走字体 —— 字体的字形
            // 按 em 盒设计，格子按"字号 × 行距"算，交给字体画就会在格与格之间
            // 露出缝。跳过之后这一段也就断在这里了：下一格的列号不再紧接着
            // `run.at.column + run.cells`，[`Run::accepts`] 自然不认。
            let mut character = cell.character();
            let mut rect = cell_rect(at, bounds);
            rect.origin.y = row_layout.cell_top(at.line);
            if let Some(ink) = boxdraw::ink(character, rect, scale, foreground.a) {
                natives.push(Native {
                    ink,
                    color: foreground,
                });
                // 自绘只画字符本身。下划线、波浪线、删除线是 gpui 的 `TextRun`
                // 装饰，得有个字形挂着才画得出来，所以带这些标志的格子补一个
                // 空格进排版段；其余的到此为止。
                if !(cell.has_underline() || cell.has_strikeout()) {
                    continue;
                }
                character = ' ';
            }

            let key = cell_style(cell, foreground);
            // 带零宽字符的格子也自成一段：组合符多半要回退字体来画。
            let ascii = character.is_ascii() && zero_width.is_none();
            match &mut open {
                Some(run) if run.accepts(at, &key, ascii) => run.push(character, true),
                _ => {
                    runs.extend(open.take());
                    open = Some(Run::new(at, character, key, ascii));
                }
            }

            // 零宽字符跟着上一个字符一起排版，自己不占格子。
            if let (Some(run), Some(chars)) = (open.as_mut(), zero_width) {
                for character in chars {
                    run.push(*character, false);
                }
            }
        }

        runs.extend(open);
        (regions, natives, runs)
    }
}

impl Element for TerminalGridElement {
    type RequestLayoutState = ();
    type PrepaintState = GridLayout;

    fn id(&self) -> Option<ElementId> {
        None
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
        // 铺满给它的那一块。有多少行多少列由 prepaint 量出来的尺寸决定，
        // 而不是反过来由内容撑开 —— 终端是"给我一块地方，我按格子铺"。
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
        cx: &mut App,
    ) -> Self::PrepaintState {
        let text_style = window.text_style();
        let rem_size = window.rem_size();
        let font_size = text_style.font_size.to_pixels(rem_size);
        let line_height = text_style.line_height_in_pixels(rem_size);
        let font = Font {
            // 关掉连字。终端里 `!=`、`->`、`>>=` 是两三个格子里的两三个字符，
            // 连成一个字形之后既占错了格子，选中和光标也就对不上位置了。
            features: FontFeatures::disable_ligatures(),
            ..text_style.font()
        };

        // 格子宽度取 `m` 的步进：等宽字体里每个字符都一样宽，量哪个都行，
        // 而 `m` 是排版里量宽度的老规矩。
        let font_id = cx.text_system().resolve_font(&font);
        let cell_width = cx
            .text_system()
            .advance(font_id, font_size, 'm')
            .map(|advance| advance.width)
            // 量不出来只可能是字体加载失败。退回按字号估一个（等宽字体的
            // 字宽大约是字号的六成），总比这一帧画不出来好。
            .unwrap_or(font_size * 0.6);

        // 格子取字体给的自然尺寸，不拉伸去凑满容器。
        //
        // 以前这里把格子拉到 `available / cols`，为的是让网格严丝合缝贴住上下
        // 两条栏。代价是格宽不再等于字体的步进：`shape_line` 的 `force_width`
        // 只挪字形不缩字形，而且差值 ≤1px 时干脆不挪，于是每一格的字都带一点
        // 说不准的偏移。上下那条空隙其实不必这么治 —— 余量落在容器里，而容器
        // 的底色和终端的默认底色本来就是同一个（见 `TerminalPanel::render_terminal`
        // 的 `.bg(cx.theme().background)`），看不出来。
        //
        // 行高取整像素：整数行距让自绘的横线在每一行上厚度一致，也让上下相邻
        // 两格的竖线正好接上。这一条和 tty7 的 `TerminalElement::prepaint` 一致。
        let line_height = px(f32::from(line_height).round()).max(px(1.));
        let (block_mode, timestamps_enabled, in_alt_screen) = {
            let em = self.emulator.read(cx);
            (em.block_mode(), em.command_timestamps(), em.in_alt_screen())
        };
        let show_timestamp_gutter = timestamps_enabled && !block_mode && !in_alt_screen;
        let ts_font_size = timestamp_font_size(font_size);
        let timestamp_gutter = if show_timestamp_gutter {
            let ts_digit_w = cx
                .text_system()
                .advance(font_id, ts_font_size, '0')
                .map(|advance| advance.width)
                .unwrap_or(ts_font_size * 0.6);
            timestamp_gutter_width(ts_digit_w)
        } else {
            px(0.)
        };
        let left = left_inset(block_mode, show_timestamp_gutter, timestamp_gutter);
        let available_width = (bounds.size.width - left - PADDING_X).max(cell_width);
        let available_height = (bounds.size.height - PADDING_TOP - PADDING_BOTTOM).max(line_height);
        let cols = (available_width / cell_width).floor().max(1.) as usize;
        let rows = (available_height / line_height).floor().max(1.) as usize;
        let grid_origin = point(bounds.origin.x + left, bounds.origin.y + PADDING_TOP);
        let grid_bounds = TerminalBounds::new(
            line_height,
            cell_width,
            Bounds {
                origin: grid_origin,
                // 网格真正占的那一块，不是可用区域：余量不算进去，
                // `num_columns()` / `num_lines()` 才和这里的 `cols` / `rows` 完全一致。
                size: size(cell_width * cols as f32, line_height * rows as f32),
            },
        );

        // 先按量出来的尺寸把网格调好，再取快照 —— 顺序反了的话这一帧画的
        // 是上一个尺寸的内容，拖动窗口时会看到字被裁掉一截。
        //
        // 快照以前挂在事件泵的 `refresh` 里，每来一批字节就深拷整屏一次；现在
        // 挪到这儿，一帧只取一次。`resize` 也刻意不发 `cx.notify()`，不然它和
        // prepaint 会互相触发，成了一个停不下来的循环。
        self.emulator.update(cx, |emulator, _| {
            emulator.resize(grid_bounds);
            emulator.snapshot();
        });

        let palette = AnsiPalette::for_host(&self.host_scheme, cx);
        let scale = window.scale_factor();
        // 指针样式挂在这块地方上。用元素的整块 `bounds` 而不是 `grid_bounds`：
        // 左右内边距也是终端的一部分，光标划过去不该跳一下。
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        // 读的是这一帧刚取的快照，不是上一帧的 —— 对端刚打开鼠标模式的那一帧
        // 指针就得变过来。挂在外层 `div` 上做不到这件事：`render` 跑在 prepaint
        // 之前，那时候看到的还是上一帧的模式。
        let mouse_reporting = self.emulator.read(cx).mouse_mode();
        // 借着读，不复制。一屏是几千个格子，每帧克隆一份纯属白费 ——
        // 排版只往前扫一遍，扫完就不再需要它了。
        let emulator = self.emulator.read(cx);
        let content = emulator.content();
        // 按行带铺排命令块：表头行撑高上下呼吸、块间与输出首尾留缝，
        // 文字、底色、光标与指针命中都从这份纵向布局取坐标。
        let row_layout = RowLayout::compute(content, &grid_bounds);
        // 搜索命中摊平成按屏幕坐标查的一张表。没开搜索时它是空的，不分配。
        let matches = MatchMap::new(emulator.search(), content);
        let cursor = if self.focused && !self.cursor_visible {
            None
        } else {
            cursor(content, &grid_bounds, &row_layout, &palette, self.focused)
        };
        let block_cursor = if cursor
            .as_ref()
            .is_some_and(|cursor| cursor.shape == CursorShape::Block)
        {
            content.cursor.map(|cursor| GridPoint {
                line: cursor.point.line,
                column: cursor.point.column,
            })
        } else {
            None
        };
        let (regions, natives, runs) = Self::layout_cells(
            content,
            &palette,
            &grid_bounds,
            &row_layout,
            scale,
            &matches,
            block_cursor,
        );
        let caret = caret_cell_with(content, &grid_bounds, &row_layout);
        // 组字串不按格子对齐（不传 `force_width`）：拼音是半角、汉字是全角，
        // 按单格宽硬排的话汉字会叠在一起。它只是临时浮在光标上的一层，
        // 不需要和下面的格子对得上。
        let preedit = (!self.preedit.is_empty() && caret.is_some()).then(|| {
            let key = StyleKey {
                underline: true,
                ..cell_key(palette.foreground())
            };
            let mut style = build_text_run(&key, &font);
            style.len = self.preedit.len();
            window.text_system().shape_line(
                self.preedit.clone(),
                font_size,
                std::slice::from_ref(&style),
                None,
            )
        });
        // 主字体的行度量。靠回退字体画的那些段（中文、emoji）行度量不一样，
        // gpui 按各段自己的度量摆基线，不对齐的话中文会比旁边的英文低一截。
        // 全是 ASCII 时用不着，不量。
        let main_metrics = (preedit.is_some() || runs.iter().any(|run| !run.ascii)).then(|| {
            let mut style = build_text_run(&cell_key(palette.foreground()), &font);
            style.len = 1;
            let line = window.text_system().shape_line(
                SharedString::new_static("m"),
                font_size,
                std::slice::from_ref(&style),
                None,
            );
            (line.ascent, line.descent)
        });
        let shift = |line: &ShapedLine| {
            main_metrics.map_or(px(0.), |main| {
                baseline_shift(line_height, main, (line.ascent, line.descent))
            })
        };
        let preedit = preedit.map(|line| (shift(&line), line));
        let lines = runs
            .into_iter()
            .map(|run| {
                let len = run.text.len();
                let mut style = build_text_run(&run.key, &font);
                // `TextRun.len` 是这段的字节数，排版靠它切字符串。
                style.len = len;
                let line = window.text_system().shape_line(
                    run.text.into(),
                    font_size,
                    std::slice::from_ref(&style),
                    // 逼着排版按格子对齐。格宽就是字体的自然步进，所以这一步
                    // 通常什么都不用挪 —— 它兜住的是字体里那些宽度不老实的字符。
                    Some(cell_width),
                );
                let mut origin = cell_origin(run.at, &grid_bounds);
                origin.y = row_layout.cell_top(run.at.line);
                if !run.ascii {
                    origin.y += shift(&line);
                }
                (origin, line)
            })
            .collect();

        // 把悬停 URL 的缓冲坐标换算成像素矩形。跨行的链接按行切成多段，
        // 每段一行——画下划线是一行一行画的。
        let hover_link = self.hover_link.as_ref().map(|hl| {
            let runs = link_runs(&hl.match_, &grid_bounds, &row_layout, content);
            (runs, hl.armed)
        });
        let folds_enabled = emulator.folds_enabled();
        let block_highlights = Self::prepaint_block_highlights(
            content,
            &grid_bounds,
            &row_layout,
            bounds,
            &palette,
            self.hovered_block,
        );
        let live_beacon =
            Self::prepaint_live_beacon(content, &grid_bounds, &row_layout, folds_enabled);
        let fold_controls = if block_mode {
            self.prepaint_folds(&grid_bounds, &row_layout, bounds, &palette, window, cx)
        } else {
            Vec::new()
        };
        let (timestamp_quads, timestamp_lines, timestamp_controls) = if show_timestamp_gutter {
            let (quads, ts_lines, visible_ts) = {
                let emulator = self.emulator.read(cx);
                let content = emulator.content();
                prepaint_timestamp_gutter_visuals(
                    content,
                    &grid_bounds,
                    &row_layout,
                    bounds,
                    timestamp_gutter,
                    &font,
                    ts_font_size,
                    &palette,
                    window,
                )
            };
            let ts_colors = TimestampColors::from_palette(&palette);
            let controls = prepaint_timestamp_hit_targets(
                &visible_ts,
                &grid_bounds,
                &row_layout,
                bounds,
                timestamp_gutter,
                &ts_colors,
                self.on_timestamp_copy.clone(),
                window,
                cx,
            );
            (quads, ts_lines, controls)
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };
        GridLayout {
            bounds: grid_bounds,
            row_layout,
            regions,
            natives,
            lines,
            cursor,
            caret,
            preedit,
            preedit_background: palette.background(),
            hitbox,
            mouse_reporting,
            hover_link,
            link_color: palette.foreground(),
            block_highlights,
            live_beacon,
            fold_controls,
            timestamp_quads,
            timestamp_lines,
            timestamp_controls,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        layout: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let bounds = &layout.bounds;

        // 方案 A 极简时间槽底色、1px 竖线、状态微点与实时输入标：原生四边形，零 flex 成本。
        for quad in &layout.timestamp_quads {
            window.paint_quad(quad.clone());
        }
        for (origin, line) in &layout.timestamp_lines {
            let _ = line.paint(
                *origin,
                bounds.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }

        // 先铺命令块的圆角微浮表面与表头底色，再铺 ANSI 单元底色。这样原终端颜色、
        // diff 底色和选区仍然优先，只在默认终端底色上呈现清晰的块级层次。
        for highlight in &layout.block_highlights {
            window.paint_quad(highlight.body.clone());
            if let Some(header) = &highlight.header {
                window.paint_quad(header.clone());
            }
            if let Some(divider) = &highlight.divider {
                window.paint_quad(divider.clone());
            }
        }

        for region in &layout.regions {
            let mut origin = cell_origin(region.at, bounds);
            origin.y = layout.row_layout.cell_top(region.at.line);
            // 宽度向上取整：格子宽度基本都是小数，不取整的话相邻两块底色
            // 之间会漏出一条一像素的缝。
            let extent = size(
                (bounds.cell_width * region.cells as f32).ceil(),
                bounds.line_height,
            );
            window.paint_quad(fill(Bounds::new(origin, extent), region.color));
        }

        // 自绘的字形：制表符、块元素、powerline。坐标在 prepaint 里就按格子
        // 算好了，这里只管照着涂。
        for native in &layout.natives {
            for ink in &native.ink {
                match ink {
                    boxdraw::Ink::Rect(rect) => window.paint_quad(fill(*rect, native.color)),
                    // `░▒▓` 是同一个前景色按比例打薄，不是另一种颜色。
                    boxdraw::Ink::Shade(rect, alpha) => {
                        let mut color = native.color;
                        color.a *= alpha;
                        window.paint_quad(fill(*rect, color));
                    }
                    boxdraw::Ink::Path { path, .. } => {
                        window.paint_path(path.clone(), native.color)
                    }
                }
            }
        }

        // 同轴竖向导轨、运行中节点与底部实时输入标画在单元底色之后：
        // 它们都位于左侧 gutter 内，既不遮住首列字符，也不被整行 ANSI 背景吞没。
        for highlight in &layout.block_highlights {
            if let Some(rail) = &highlight.rail {
                window.paint_quad(rail.clone());
            }
            if let Some(dot) = &highlight.gutter_dot {
                window.paint_quad(dot.clone());
            }
        }
        if let Some(beacon) = &layout.live_beacon {
            window.paint_quad(beacon.clone());
        }

        // 空心框画在字下面：它是个框，盖不住字，先画后画都一样，
        // 但放在这里就不必和实心块分两次判断。
        if let Some(cursor) = &layout.cursor
            && cursor.shape == CursorShape::HollowBlock
        {
            window.paint_quad(outline(
                cursor.bounds,
                cursor.color,
                gpui_kit::BorderStyle::Solid,
            ));
        }

        for (origin, line) in &layout.lines {
            // 排版失败（字体缺字形）就跳过这一段，别把整帧连坐。
            let _ = line.paint(
                *origin,
                bounds.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }

        if let Some(cursor) = &layout.cursor
            && cursor.shape != CursorShape::HollowBlock
            && cursor.shape != CursorShape::Block
        {
            window.paint_quad(fill(cursor.bounds, cursor.color));
        }

        // 组字串最后画，连光标一起盖住：组字的时候光标该在组字串里，
        // 而不是在它底下露出半截。
        if let (Some((shift, line)), Some(caret)) = (&layout.preedit, layout.caret) {
            let extent = size(line.width.ceil().max(bounds.cell_width), bounds.line_height);
            window.paint_quad(fill(
                Bounds::new(caret.origin, extent),
                layout.preedit_background,
            ));
            let _ = line.paint(
                point(caret.origin.x, caret.origin.y + *shift),
                bounds.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            );
        }

        if let Some(register) = self.on_input.take() {
            register(layout.caret, window, cx);
        }

        // 悬停 URL 的下划线：armed 时画一条实线，让用户知道点下去会打开。
        // 没按修饰键时不画——只设手型光标就够了，画线会让人觉得随时能点。
        if let Some((runs, armed)) = &layout.hover_link
            && *armed
        {
            for rect in runs {
                let underline = Bounds::new(
                    point(rect.origin.x, rect.bottom() - UNDERLINE_THICKNESS),
                    size(rect.size.width, UNDERLINE_THICKNESS),
                );
                window.paint_quad(fill(underline, layout.link_color));
            }
        }

        // 指针样式：悬停在 URL 上且 armed 时是手型；能划词的时候是 I 形，
        // 对端自己收鼠标的时候**什么都不设**。
        //
        // 不设是关键 —— `set_cursor_style` 是每帧往这一帧的样式表里登记一条，
        // 不登记就没有人认领这块区域，`Window::reset_cursor_style` 那句
        // `unwrap_or(CursorStyle::Arrow)` 就把指针落回平台默认的箭头。这比
        // "设成 Arrow"更对：真正在做决定的是那些开了鼠标模式的程序（btop、
        // vim、lazygit），它们自己画选区，I 形指针会误导用户以为还能划词。
        //
        // 这里刻意不看 Shift，尽管按住 Shift 确实能抢回划词（见
        // `TerminalPanel::reports_mouse`）：指针跟着一个随时会松开的修饰键
        // 闪来闪去比不变更糟，各家终端也都是这么处理的。
        //
        // URL 链接的手型优先于 I 形：只要鼠标在链接上且按了修饰键，就是手型；
        // 没按修饰键时不抢——对端开了鼠标模式的程序自己画选区，手型会
        // 误导用户以为点下去能打开链接。
        let hover_armed = layout.hover_link.as_ref().is_some_and(|(_, armed)| *armed);
        if hover_armed {
            window.set_cursor_style(CursorStyle::PointingHand, &layout.hitbox);
        } else if !layout.mouse_reporting {
            window.set_cursor_style(CursorStyle::IBeam, &layout.hitbox);
        }
        for control in &mut layout.fold_controls {
            control.paint(window, cx);
        }
        for control in &mut layout.timestamp_controls {
            control.paint(window, cx);
        }
    }
}

struct BlockGeom {
    start: usize,
    header_end: usize,
    end: usize,
    clipped_top: bool,
    clipped_bottom: bool,
    collapsed: bool,
    running: bool,
    hovered: bool,
}

fn build_block_highlight(
    geom: BlockGeom,
    bounds: &TerminalBounds,
    row_layout: &RowLayout,
    block_left: Pixels,
    block_width: Pixels,
    chrome: &BlockChrome,
) -> BlockHighlight {
    let raw_top = row_layout.band_top(geom.start);
    let raw_bottom = row_layout.band_bottom(geom.end.saturating_sub(1));

    let top_inset = if geom.clipped_top {
        px(0.)
    } else {
        BLOCK_INSET_Y
    };
    let bottom_inset = if geom.clipped_bottom {
        px(0.)
    } else {
        BLOCK_INSET_Y
    };
    let body_top = raw_top + top_inset;
    let body_bottom = (raw_bottom - bottom_inset).max(body_top);

    let top_r = if geom.clipped_top {
        px(0.)
    } else {
        BLOCK_RADIUS
    };
    let bot_r = if geom.clipped_bottom {
        px(0.)
    } else {
        BLOCK_RADIUS
    };
    let top_bw = if geom.clipped_top { px(0.) } else { px(1.) };
    let bot_bw = if geom.clipped_bottom { px(0.) } else { px(1.) };

    let body_color = if geom.hovered {
        chrome.body_hover
    } else {
        chrome.body
    };
    let border_color = if geom.running {
        chrome.running_border
    } else if geom.hovered {
        chrome.border_hover
    } else {
        chrome.border
    };

    let body = quad(
        Bounds::new(
            point(block_left, body_top),
            size(block_width, body_bottom - body_top),
        ),
        Corners {
            top_left: top_r,
            top_right: top_r,
            bottom_right: bot_r,
            bottom_left: bot_r,
        },
        body_color,
        Edges {
            top: top_bw,
            right: px(1.),
            bottom: bot_bw,
            left: px(1.),
        },
        border_color,
        BorderStyle::Solid,
    );

    let has_header = geom.header_end > geom.start;
    let has_visible_output = !geom.collapsed && geom.end > geom.header_end;
    let inner_left = block_left + px(1.);
    let inner_width = (block_width - px(2.)).max(px(0.));

    let (header, divider) = if has_header {
        let header_top = body_top + top_bw;
        let inner_top_r = if geom.clipped_top {
            px(0.)
        } else {
            BLOCK_INNER_RADIUS
        };
        let header_color = if geom.hovered {
            chrome.header_hover
        } else {
            chrome.header
        };
        if has_visible_output {
            let header_bottom = row_layout
                .band_bottom(geom.header_end.saturating_sub(1))
                .min(body_bottom - bot_bw);
            let h_quad = (header_bottom > header_top).then(|| {
                quad(
                    Bounds::new(
                        point(inner_left, header_top),
                        size(inner_width, header_bottom - header_top),
                    ),
                    Corners {
                        top_left: inner_top_r,
                        top_right: inner_top_r,
                        bottom_right: px(0.),
                        bottom_left: px(0.),
                    },
                    header_color,
                    Edges::default(),
                    transparent_black(),
                    BorderStyle::Solid,
                )
            });
            let d_quad = (header_bottom > header_top + px(1.)).then(|| {
                fill(
                    Bounds::new(
                        point(inner_left, header_bottom - px(1.)),
                        size(inner_width, px(1.)),
                    ),
                    chrome.divider,
                )
            });
            (h_quad, d_quad)
        } else {
            let header_bottom = body_bottom - bot_bw;
            let inner_bot_r = if geom.clipped_bottom {
                px(0.)
            } else {
                BLOCK_INNER_RADIUS
            };
            let h_quad = (header_bottom > header_top).then(|| {
                quad(
                    Bounds::new(
                        point(inner_left, header_top),
                        size(inner_width, header_bottom - header_top),
                    ),
                    Corners {
                        top_left: inner_top_r,
                        top_right: inner_top_r,
                        bottom_right: inner_bot_r,
                        bottom_left: inner_bot_r,
                    },
                    header_color,
                    Edges::default(),
                    transparent_black(),
                    BorderStyle::Solid,
                )
            });
            (h_quad, None)
        }
    } else {
        (None, None)
    };

    let rail = if has_visible_output {
        let rail_w = if geom.hovered {
            BLOCK_RAIL_HOVER_WIDTH
        } else {
            BLOCK_RAIL_WIDTH
        };
        let rail_x = gutter_center_x(bounds) - rail_w * 0.5;
        let rail_top = if has_header {
            row_layout.band_bottom(geom.header_end.saturating_sub(1)) + px(3.)
        } else {
            body_top + px(2.)
        };
        let rail_bottom = body_bottom - if geom.clipped_bottom { px(2.) } else { px(5.) };
        let rail_color = if geom.running {
            chrome.running_rail
        } else if geom.hovered {
            chrome.rail_hover
        } else {
            chrome.rail
        };
        (rail_bottom > rail_top).then(|| {
            fill(
                Bounds::new(
                    point(rail_x, rail_top),
                    size(rail_w, rail_bottom - rail_top),
                ),
                rail_color,
            )
            .corner_radii(rail_w * 0.5)
        })
    } else {
        None
    };

    // 执行中命令的表头左侧画一枚青绿色圆点，呼应下方实时输出导轨。
    let gutter_dot = (geom.running && !geom.clipped_top && has_header).then(|| {
        let d = px(6.);
        let x = gutter_center_x(bounds) - d * 0.5;
        let y = row_layout.cell_top(geom.start as i32) + (bounds.line_height - d) * 0.5;
        fill(Bounds::new(point(x, y), size(d, d)), chrome.running_rail).corner_radii(d * 0.5)
    });

    BlockHighlight {
        body,
        header,
        divider,
        rail,
        gutter_dot,
    }
}

fn is_light_background(color: Hsla) -> bool {
    let rgba: Rgba = color.into();
    rgba.r * 0.299 + rgba.g * 0.587 + rgba.b * 0.114 > 0.5
}

fn block_outer_left(bounds: &TerminalBounds) -> Pixels {
    bounds.bounds.origin.x - FOLD_GUTTER + BLOCK_MARGIN_X
}

fn block_outer_right(bounds: &TerminalBounds, outer_bounds: Bounds<Pixels>) -> Pixels {
    (outer_bounds.right() - BLOCK_MARGIN_X).max(bounds.bounds.right() + px(2.))
}

fn gutter_center_x(bounds: &TerminalBounds) -> Pixels {
    block_outer_left(bounds) + BLOCK_GUTTER_WIDTH * 0.5
}

/// 扫描单个屏幕行，返回最后一个非空白字符占据的结束列（宽字符计两格）。
/// 折叠胶囊据此紧跟在命令行文字末尾，不必迫使视线跨屏扫描。
fn last_content_column(content: &Content, screen_row: usize) -> Option<usize> {
    if content.columns == 0 {
        return None;
    }
    let start = screen_row.checked_mul(content.columns)?;
    let slice = content
        .cells
        .get(start..start.checked_add(content.columns)?)?;
    for (col, cell) in slice.iter().enumerate().rev() {
        if cell.is_wide_char_spacer() || cell.is_blank() {
            continue;
        }
        return Some(col + if cell.is_wide_char() { 2 } else { 1 });
    }
    None
}

/// 计算命令块表头某一行**内框**的垂直安全区间 `(inner_top, inner_height)`。
/// 扣除上下 `BLOCK_INSET_Y` 与 1px 边线/分隔线后，右侧操作胶囊、折叠胶囊与箭头
/// 都严格落在表头内框之内，任何字号下都不会顶出命令块上边线。
fn header_control_band(
    row_layout: &RowLayout,
    fold: CommandFold,
    row: usize,
) -> (Pixels, Pixels) {
    let row_top = row_layout.band_top(row);
    let row_bottom = row_layout.band_bottom(row);
    let top_margin = if row == fold.start_row && !fold.clipped_top {
        BLOCK_INSET_Y + px(1.)
    } else {
        px(0.)
    };
    let bottom_margin = if row + 1 == fold.end_row && !fold.clipped_bottom {
        BLOCK_INSET_Y + px(1.)
    } else if !fold.collapsed && row + 1 == fold.header_end_row && fold.end_row > fold.header_end_row
    {
        px(1.)
    } else {
        px(0.)
    };
    let inner_top = row_top + top_margin;
    let inner_h = (row_bottom - bottom_margin - inner_top).max(px(10.));
    (inner_top, inner_h)
}

/// 箭头在左侧导轨槽内与下方竖向导轨同轴居中，与首列字符留足呼吸间距。
#[cfg(test)]
fn fold_arrow_origin(bounds: &TerminalBounds, row: usize, side: Pixels) -> Point<Pixels> {
    point(
        gutter_center_x(bounds) - side * 0.5,
        bounds.bounds.origin.y
            + bounds.line_height * row as f32
            + (bounds.line_height - side) * 0.5,
    )
}

/// 一个格子左上角的像素位置。横向取整，理由同上面那条缝。
fn cell_origin(at: GridPoint, bounds: &TerminalBounds) -> Point<Pixels> {
    point(
        (bounds.bounds.origin.x + bounds.cell_width * at.column as f32).floor(),
        bounds.bounds.origin.y + bounds.line_height * at.line as f32,
    )
}

/// 一个格子的矩形，**横向不取整**。自绘那一路专用。
///
/// [`cell_origin`] 会把 x 抹到整数逻辑像素，那对底色和文字都没关系（底色的
/// 宽度是向上取整的，本来就多盖一点），但自绘不行：格宽是小数时，
/// `floor(x₀ + n·w) + w` 和 `floor(x₀ + (n+1)·w)` 不是同一个数，横线在格与格
/// 之间会差出一像素 —— 正是自绘要消掉的那种缝。这里把没抹过的边界交给
/// [`boxdraw`]，由它统一 `snap` 到物理像素，第 n 格的右边界与第 n+1 格的
/// 左边界于是算的是同一个表达式，结果必然相等。
fn cell_rect(at: GridPoint, bounds: &TerminalBounds) -> Bounds<Pixels> {
    Bounds::new(
        point(
            bounds.bounds.origin.x + bounds.cell_width * at.column as f32,
            bounds.bounds.origin.y + bounds.line_height * at.line as f32,
        ),
        size(bounds.cell_width, bounds.line_height),
    )
}

/// 一个格子最终画成什么颜色：(前景, 底色)。底色是 `None` 表示"就是终端的
/// 底色"，不必单独画一块。
///
/// 底色的优先级：**当前命中 > 其余命中 > 选中 > 程序自己设的底色**。
/// 搜索压过选中，是因为搜索栏开着的时候用户看的就是那些黄块；而当前那一个
/// 又必须压过其余的，不然"我现在在第几个上"就没有着落了。选中与命中一样
/// 是半透明的洗色：叠在格子原有的底色上，而不是顶替它。
fn cell_colors(
    cell: &GridCell,
    palette: &AnsiPalette,
    selected: bool,
    match_flag: u8,
) -> (Hsla, Option<Hsla>) {
    let mut foreground = cell.foreground();
    let mut background = cell.background();
    // 反显（SGR 7）就是把两个颜色换过来。
    if cell.is_inverse() {
        std::mem::swap(&mut foreground, &mut background);
    }

    let mut foreground = palette.color(foreground);
    if cell.is_dim() {
        foreground.a *= DIM_ALPHA;
    }

    let background = (!is_default_background(background)).then(|| palette.color(background));

    let tint = match match_flag {
        MatchMap::CURRENT => Some(palette.match_current()),
        MatchMap::HIT => Some(palette.match_hit()),
        _ => None,
    };
    if let Some(tint) = tint {
        // 高亮是半透明的，得**合成**到这一格原本的底色上再交出去，不能直接
        // 顶替。直接顶替的话，程序自己画的底色（`ls` 的目录、diff 的红绿、
        // 反显的提示符）会被换成"琥珀色压在终端默认底色上"，命中落在什么
        // 东西上就看不出来了。底色画的是一块不透明四边形，所以合成在这儿做，
        // 而不是叠两层四边形。
        return (
            foreground,
            Some(over(tint, background.unwrap_or(palette.background()))),
        );
    }

    if selected {
        // 选中是半透明的一层"洗色"，叠在格子原本的底色上 —— 和上面搜索命中
        // 同一条规矩：`ls` 的目录、diff 的红绿、反显的提示符在选中时还得看
        // 得出来，顶替成一块实底就把这些信息全洗掉了。往哪个方向洗、洗多重，
        // 由 [`AnsiPalette::selection_over`] 按这一格的底色定。
        return (
            foreground,
            Some(palette.selection_over(background.unwrap_or(palette.background()))),
        );
    }

    (foreground, background)
}

/// Pick the glyph colour for an opaque block cursor. The terminal background
/// is the conventional choice; fall back to the normal foreground when the
/// caret is closer to the background than to the text colour.
fn cursor_ink(caret: Hsla, background: Hsla, foreground: Hsla) -> Hsla {
    fn luminance(color: Hsla) -> f32 {
        let rgba: Rgba = color.into();
        let linear = |channel: f32| {
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(rgba.r) + 0.7152 * linear(rgba.g) + 0.0722 * linear(rgba.b)
    }

    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        let (lighter, darker) = if a >= b { (a, b) } else { (b, a) };
        (lighter + 0.05) / (darker + 0.05)
    }

    if contrast(caret, background) >= contrast(caret, foreground) {
        background
    } else {
        foreground
    }
}

/// 一个格子的字形开关：粗、斜、下划线、删除线。每格算一次，只读几个 bit，
/// 不碰字体、不建 `TextRun`。
fn cell_style(cell: &GridCell, foreground: Hsla) -> StyleKey {
    StyleKey {
        color: foreground,
        bold: cell.is_bold(),
        italic: cell.is_italic(),
        underline: cell.has_underline(),
        undercurl: cell.has_undercurl(),
        strike: cell.has_strikeout(),
    }
}

/// 把一段的 `StyleKey` 落成排版要的 `TextRun`。一帧里每段各造一次，
/// 而不是每格一次 —— 这里是那个昂贵的 `font.clone()` 唯一发生的地方。
fn build_text_run(key: &StyleKey, font: &Font) -> TextRun {
    TextRun {
        len: 0,
        color: key.color,
        // 底色不走排版：一行里连续同色的格子已经合成一块矩形画掉了。
        background_color: None,
        font: Font {
            weight: match key.bold {
                true => FontWeight::BOLD,
                false => font.weight,
            },
            style: match key.italic {
                true => FontStyle::Italic,
                false => FontStyle::Normal,
            },
            ..font.clone()
        },
        underline: key.underline.then(|| UnderlineStyle {
            color: Some(key.color),
            thickness: UNDERLINE_THICKNESS,
            wavy: key.undercurl,
        }),
        strikethrough: key.strike.then_some(StrikethroughStyle {
            color: Some(key.color),
            thickness: UNDERLINE_THICKNESS,
        }),
    }
}

/// 光标那一块。滚上去看历史时不画 —— 它标的是"下一个字符落在哪儿"，
/// 而那个位置此刻不在屏幕上。
fn cursor(
    content: &Content,
    bounds: &TerminalBounds,
    row_layout: &RowLayout,
    palette: &AnsiPalette,
    focused: bool,
) -> Option<Cursor> {
    let cursor = content.cursor?;
    let cell = caret_cell_with(content, bounds, row_layout)?;
    let origin = cell.origin;

    let shape = match focused {
        true => cursor.shape,
        false => CursorShape::HollowBlock,
    };
    let extent = match shape {
        CursorShape::Beam => size(BAR_WIDTH, bounds.line_height),
        CursorShape::Underline => size(cell.size.width, UNDERLINE_THICKNESS * 2.),
        _ => cell.size,
    };
    // 下划线光标贴着格子底边，其余几种从左上角起。
    let origin = match shape {
        CursorShape::Underline => point(origin.x, origin.y + bounds.line_height - extent.height),
        _ => origin,
    };

    Some(Cursor {
        bounds: Bounds::new(origin, extent),
        color: palette.cursor(),
        shape,
    })
}

/// 一段文字要往下挪多少，基线才和主字体那一段落在同一条线上。
///
/// gpui 画一段文字时把它的行度量（`ascent + descent`）在行高里上下居中，
/// 基线落在 `(行高 - ascent - descent) / 2 + ascent`。回退字体（雅黑之类）的
/// 度量比等宽字体高得多，单独成段时基线就和旁边的英文差出一截，这里补回来。
fn baseline_shift(line_height: Pixels, main: (Pixels, Pixels), run: (Pixels, Pixels)) -> Pixels {
    let baseline =
        |(ascent, descent): (Pixels, Pixels)| (line_height - ascent - descent) / 2. + ascent;
    baseline(main) - baseline(run)
}

/// 光标所在那一格的矩形，不看光标的形状与闪烁。
///
/// 快照里的光标行号是相对可见区域的，滚动之后要跟着挪；挪出屏幕就是 `None`。
/// 光标压在宽字符（CJK、emoji）上时是两格宽 —— alacritty 已经把落在后半格
/// 占位符上的光标挪回了前半格，这里只需要把它撑到整个字。
#[cfg(test)]
fn caret_cell(content: &Content, bounds: &TerminalBounds) -> Option<Bounds<Pixels>> {
    let row_layout = RowLayout::compute(content, bounds);
    caret_cell_with(content, bounds, &row_layout)
}

fn caret_cell_with(
    content: &Content,
    bounds: &TerminalBounds,
    row_layout: &RowLayout,
) -> Option<Bounds<Pixels>> {
    let cursor = content.cursor?;
    let line = cursor.point.line + content.display_offset as i32;
    if line < 0 || line >= content.screen_lines as i32 {
        return None;
    }
    let at = GridPoint {
        line,
        column: cursor.point.column,
    };
    let wide = content
        .cells
        .get(line as usize * content.columns + at.column)
        .is_some_and(GridCell::is_wide_char);
    let cells = if wide { 2. } else { 1. };
    let mut origin = cell_origin(at, bounds);
    origin.y = row_layout.cell_top(at.line);
    Some(Bounds::new(
        origin,
        size(bounds.cell_width * cells, bounds.line_height),
    ))
}

/// 这一格是否落在实心块光标底下：光标那一格本身，或者光标压着的宽字符的
/// 后半格占位符（就在光标右边一格）。
///
/// `point` 与 `cursor` 都是缓冲坐标。
fn under_block_cursor(point: GridPoint, wide_char_spacer: bool, cursor: GridPoint) -> bool {
    point == cursor
        || (wide_char_spacer && point.line == cursor.line && point.column == cursor.column + 1)
}

/// 指针位置落在屏幕的第几行第几列，(列, 行)，都是 0 起。
///
/// 这是"看得见的那一屏"的坐标：往回滚之后第一行仍然是 0。鼠标上报要的就是
/// 这一套 —— 对端根本不知道我们留了回卷区。
pub fn cell_at(
    position: Point<Pixels>,
    bounds: &TerminalBounds,
    content: &Content,
) -> (usize, usize) {
    let origin = bounds.bounds.origin;
    let column = (position.x - origin.x) / bounds.cell_width;
    let row_layout = RowLayout::compute(content, bounds);
    let row = row_layout.row_at_y(position.y, content.screen_lines);
    (
        (column.floor().max(0.) as usize).min(content.columns.saturating_sub(1)),
        row.min(content.screen_lines.saturating_sub(1)),
    )
}

/// 指针位置落在哪个格子上、以及在那格的哪半边，供拖选用。半边说的是指针
/// 离这格的左沿近还是右沿近：alacritty 的选区锚点带一个"边"
/// （`Direction::Left` / `Right`），右半边意味着"锚在这格**之后**"——
/// 没有它，选区的两端永远差半格，松手时最后那个字总是差一点没选进来
/// （tty7 的 `pos_to_cell` 同款判定）。
///
/// 行号按快照的坐标系给（可见区域第一行是 0，回卷区是负数），所以调用方
/// 拿到的和 [`Content::cells`] 里的 `point` 是同一套坐标。和 [`cell_at`] 的
/// 区别就在这儿：那个是屏幕坐标，这个是缓冲坐标。
pub fn point_at(
    position: Point<Pixels>,
    bounds: &TerminalBounds,
    content: &Content,
) -> (GridPoint, Direction) {
    let origin = bounds.bounds.origin;
    // 不夹半格判定用的那个分数：指针在网格外面（左半边是负数、右半边超过 1）
    // 时，夹回边界的那一列该取哪半边，正好由原分数的符号与大小说出来。
    let column_f = (position.x - origin.x) / bounds.cell_width;
    let side = if column_f - column_f.floor() <= 0.5 {
        Direction::Left
    } else {
        Direction::Right
    };
    let (column, row) = cell_at(position, bounds, content);
    (
        GridPoint {
            line: row as i32 - content.display_offset as i32,
            column,
        },
        side,
    )
}

/// 把一条链接（URL 或文件路径）的缓冲坐标起止换算成像素矩形，跨行的按行切成多段。
fn link_runs(
    m: &LinkMatch,
    bounds: &TerminalBounds,
    row_layout: &RowLayout,
    content: &Content,
) -> Vec<Bounds<Pixels>> {
    let start_line = m.start.line + content.display_offset as i32;
    let end_line = m.end.line + content.display_offset as i32;
    let visible_rows = content.screen_lines;
    if end_line < 0 || start_line >= visible_rows as i32 {
        return Vec::new();
    }

    // 同一行：一段。
    if start_line == end_line {
        if start_line < 0 || start_line as usize >= visible_rows {
            return Vec::new();
        }
        let mut origin = cell_origin(
            GridPoint {
                line: start_line,
                column: m.start.column,
            },
            bounds,
        );
        origin.y = row_layout.cell_top(start_line);
        let width = bounds.cell_width * (m.end.column - m.start.column + 1) as f32;
        return vec![Bounds::new(origin, size(width.ceil(), bounds.line_height))];
    }

    // 跨行：每行一段。第一行从 start.column 到行末，中间行整行，
    // 最后一行从行首到 end.column。
    let mut runs = Vec::new();
    for line in start_line..=end_line {
        if line < 0 || line as usize >= visible_rows {
            continue;
        }
        let (col_start, col_end) = match line {
            l if l == start_line => (m.start.column, content.columns.saturating_sub(1)),
            l if l == end_line => (0, m.end.column),
            _ => (0, content.columns.saturating_sub(1)),
        };
        let mut origin = cell_origin(
            GridPoint {
                line,
                column: col_start,
            },
            bounds,
        );
        origin.y = row_layout.cell_top(line);
        let width = bounds.cell_width * (col_end - col_start + 1) as f32;
        runs.push(Bounds::new(origin, size(width.ceil(), bounds.line_height)));
    }
    runs
}

/// 方案 A 极简时间槽字号：随终端字号温和缩放，限定在 10–13px 保证紧凑可读。
fn timestamp_font_size(terminal_font_size: Pixels) -> Pixels {
    px((f32::from(terminal_font_size) * 0.85).clamp(10., 13.))
}

/// 方案 A 极简时间槽宽度：装得下 `4px` 状态微点 + `4px` 间距 + `HH:MM:SS`（8 格）+ 左右留白。
fn timestamp_gutter_width(ts_digit_width: Pixels) -> Pixels {
    px((f32::from(ts_digit_width) * 8. + 22.).ceil()).max(TIMESTAMP_GUTTER_MIN_WIDTH)
}

/// 计算终端网格第 0 列距容器左沿的像素偏移。
///
/// - 命令块模式：`FOLD_GUTTER`（32px，时间融合进命令块表头，不叠双左槽）；
/// - 普通模式且开启执行时间（非备用屏）：`timestamp_gutter + PADDING_X`；
/// - 其它（关闭执行时间或进入 `btop`/`vim` 备用屏）：`PADDING_X`（8px）。
fn left_inset(block_mode: bool, show_timestamp_gutter: bool, timestamp_gutter: Pixels) -> Pixels {
    if block_mode {
        FOLD_GUTTER
    } else if show_timestamp_gutter {
        timestamp_gutter + PADDING_X
    } else {
        PADDING_X
    }
}

/// 方案 A 左侧时间槽的静态与文字层：底色、1px 竖线、状态点、当前编辑行标与 `HH:MM:SS`。
#[allow(clippy::too_many_arguments)]
fn prepaint_timestamp_gutter_visuals(
    content: &Content,
    bounds: &TerminalBounds,
    row_layout: &RowLayout,
    outer_bounds: Bounds<Pixels>,
    gutter_width: Pixels,
    font: &Font,
    ts_font_size: Pixels,
    palette: &AnsiPalette,
    window: &mut Window,
) -> (
    Vec<PaintQuad>,
    Vec<(Point<Pixels>, ShapedLine)>,
    Vec<VisibleTimestamp>,
) {
    let colors = TimestampColors::from_palette(palette);
    let mut quads = Vec::with_capacity(content.timestamps.len() + 3);
    let mut lines = Vec::with_capacity(content.timestamps.len());

    // 1. 连续的微暗时间槽底色与右侧 1px 极细分隔竖线。
    quads.push(fill(
        Bounds::new(
            outer_bounds.origin,
            size(gutter_width, outer_bounds.size.height),
        ),
        colors.gutter_bg,
    ));
    quads.push(fill(
        Bounds::new(
            point(outer_bounds.origin.x + gutter_width - px(1.), outer_bounds.origin.y),
            size(px(1.), outer_bounds.size.height),
        ),
        colors.divider,
    ));

    // 2. 每条可见命令行的 `HH:MM:SS` 及失败 / 运行中状态微点。
    let right_edge = outer_bounds.origin.x + gutter_width - TIMESTAMP_PAD_RIGHT;
    for ts in &content.timestamps {
        if ts.row >= content.screen_lines {
            continue;
        }
        let text_color = if ts.running {
            colors.running
        } else {
            colors.text
        };
        let label = SharedString::from(timestamps::format_hms(ts.started_at_ms));
        let mut run = build_text_run(&cell_key(text_color), font);
        run.len = label.len();
        let shaped = window.text_system().shape_line(
            label,
            ts_font_size,
            std::slice::from_ref(&run),
            None,
        );
        let text_x = (right_edge - shaped.width)
            .floor()
            .max(outer_bounds.origin.x + px(4.));
        let row_y = row_layout.cell_top(ts.row as i32);
        lines.push((point(text_x, row_y), shaped));

        let dot_color = if ts.running {
            Some(colors.running)
        } else if ts.failed() {
            Some(colors.failed)
        } else {
            None
        };
        if let Some(color) = dot_color {
            let dot_x = (text_x - TIMESTAMP_DOT_GAP - TIMESTAMP_DOT_SIZE)
                .floor()
                .max(outer_bounds.origin.x + px(3.));
            let dot_y = row_y + (bounds.line_height - TIMESTAMP_DOT_SIZE) * 0.5;
            quads.push(
                fill(
                    Bounds::new(
                        point(dot_x, dot_y),
                        size(TIMESTAMP_DOT_SIZE, TIMESTAMP_DOT_SIZE),
                    ),
                    color,
                )
                .corner_radii(TIMESTAMP_DOT_SIZE * 0.5),
            );
        }
    }

    // 3. 当前实时编辑行（尚未提交命令的光标行）左侧落一枚克制的青碧色竖标。
    if let Some(cursor) = content.cursor {
        let line = cursor.point.line + content.display_offset as i32;
        if line >= 0 && (line as usize) < content.screen_lines {
            let row = line as usize;
            let has_ts = content.timestamps.iter().any(|ts| ts.row == row);
            if !has_ts {
                let w = px(2.5);
                let h = (bounds.line_height - px(8.)).clamp(px(8.), px(11.));
                let x = right_edge - w;
                let y = row_layout.cell_top(line) + (bounds.line_height - h) * 0.5;
                quads.push(
                    fill(Bounds::new(point(x, y), size(w, h)), colors.beacon).corner_radii(w * 0.5),
                );
            }
        }
    }

    (quads, lines, content.timestamps.clone())
}

/// 方案 A 左侧时间槽的轻量交互热区：悬停弹出完整详情卡片，单击复制时间戳且不触发终端选区。
#[allow(clippy::too_many_arguments)]
fn prepaint_timestamp_hit_targets(
    visible_timestamps: &[VisibleTimestamp],
    bounds: &TerminalBounds,
    row_layout: &RowLayout,
    outer_bounds: Bounds<Pixels>,
    gutter_width: Pixels,
    colors: &TimestampColors,
    on_copy: Option<TimestampCopyHandler>,
    window: &mut Window,
    cx: &mut App,
) -> Vec<AnyElement> {
    if visible_timestamps.is_empty() {
        return Vec::new();
    }
    let hit_w = (gutter_width - px(1.)).max(px(1.));
    let hover_bg = colors.hover_bg;
    let mut controls = Vec::with_capacity(visible_timestamps.len());
    for ts in visible_timestamps {
        let id = ts.id;
        let tip_data = ts.clone();
        let copy_text = SharedString::from(timestamps::format_date_time(ts.started_at_ms));
        let on_copy = on_copy.clone();
        let mut hit = div()
            .id(("terminal-ts-gutter", id))
            .debug_selector(move || format!("terminal-ts-gutter-{id}"))
            .w(hit_w)
            .h(bounds.line_height)
            .cursor_pointer()
            .hover(move |this| this.bg(hover_bg))
            .tooltip(move |window, cx| build_timestamp_tooltip(&tip_data, window, cx))
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                cx.write_to_clipboard(ClipboardItem::new_string(copy_text.to_string()));
                if let Some(handler) = &on_copy {
                    handler(copy_text.clone(), window, cx);
                }
            })
            .into_any_element();
        let row_y = row_layout.cell_top(ts.row as i32);
        hit.prepaint_as_root(
            point(outer_bounds.origin.x, row_y),
            size(
                AvailableSpace::Definite(hit_w),
                AvailableSpace::Definite(bounds.line_height),
            ),
            window,
            cx,
        );
        controls.push(hit);
    }
    controls
}

/// 命令块模式下的融合时间胶囊：摆在块表头快捷操作栏左侧，不额外占左侧宽度。
fn build_block_timestamp_chip(
    ts: &VisibleTimestamp,
    chrome: &BlockChrome,
    colors: &TimestampColors,
    chip_h: Pixels,
    mono_font: &SharedString,
    on_copy: Option<TimestampCopyHandler>,
) -> AnyElement {
    let id = ts.id;
    let tip_data = ts.clone();
    let copy_text = SharedString::from(timestamps::format_date_time(ts.started_at_ms));
    let label = SharedString::from(timestamps::format_hms(ts.started_at_ms));
    let fg = if ts.running {
        colors.running
    } else if ts.failed() {
        colors.failed
    } else {
        chrome.pill_fg
    };
    let pill_bg = chrome.pill_bg;
    let pill_bg_hover = chrome.pill_bg_hover;
    let pill_border = chrome.pill_border;
    let pill_border_hover = chrome.pill_border_hover;

    let mut chip = div()
        .id(("terminal-block-ts", id))
        .debug_selector(move || format!("terminal-block-ts-{id}"))
        .occlude()
        .h(chip_h)
        .px(px(6.))
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded(px(4.))
        .border_1()
        .border_color(pill_border)
        .bg(pill_bg)
        .font_family(mono_font.clone())
        .text_size(px(10.5))
        .line_height(px(13.))
        .text_color(fg)
        .hover(move |this| this.bg(pill_bg_hover).border_color(pill_border_hover))
        .cursor_pointer()
        .tooltip(move |window, cx| build_timestamp_tooltip(&tip_data, window, cx))
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.to_string()));
            if let Some(handler) = &on_copy {
                handler(copy_text.clone(), window, cx);
            }
        });
    if ts.failed() {
        chip = chip.child(
            div()
                .size(TIMESTAMP_DOT_SIZE)
                .rounded_full()
                .bg(colors.failed),
        );
    } else if ts.running {
        chip = chip.child(
            div()
                .size(TIMESTAMP_DOT_SIZE)
                .rounded_full()
                .bg(colors.running),
        );
    }
    chip.child(Icon::new(AppIcon::Clock).with_size(px(10.)).text_color(fg))
        .child(label)
        .into_any_element()
}

/// 悬停时间戳时弹出的详情卡片：命令摘要、完整开始/结束时刻、执行耗时与退出码。
fn build_timestamp_tooltip(
    ts: &VisibleTimestamp,
    window: &mut Window,
    cx: &mut App,
) -> gpui_kit::AnyView {
    let command = ts.command.clone();
    let started = SharedString::from(timestamps::format_date_time(ts.started_at_ms));
    let ended = ts
        .ended_at_ms
        .map(|ms| SharedString::from(timestamps::format_date_time(ms)));
    let duration = SharedString::from(timestamps::format_duration(ts.duration_ms));
    let duration_ms = ts.duration_ms;
    let running = ts.running;
    let exit_code = ts.exit_code;

    Tooltip::element(move |_, cx| {
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let mono = cx.theme().mono_font_family.clone();

        let mut card = div().py_1().px_0p5().text_xs().min_w(px(196.));
        if !command.is_empty() {
            card = card.child(
                div()
                    .pb_1()
                    .mb_1()
                    .border_b_1()
                    .border_color(border)
                    .font_family(mono.clone())
                    .text_color(fg)
                    .max_w(px(280.))
                    .truncate()
                    .child(SharedString::from(format!("$ {command}"))),
            );
        }

        let started_line = SharedString::from(t!("command_timestamps.started", time => started));
        card = card.child(div().font_family(mono.clone()).text_color(fg).child(started_line));

        if let Some(ended) = &ended {
            let ended_line = SharedString::from(t!("command_timestamps.ended", time => ended));
            card = card.child(
                div()
                    .font_family(mono.clone())
                    .text_color(muted)
                    .child(ended_line),
            );
        } else if running {
            card = card.child(
                div()
                    .text_color(palette::teal())
                    .child(SharedString::from(t!("command_timestamps.running"))),
            );
        }

        let dur_color = if running {
            palette::teal()
        } else if duration_ms >= 3_000 {
            palette::amber()
        } else {
            fg
        };
        let dur_line = SharedString::from(t!("command_timestamps.duration", duration => duration));
        card = card.child(
            div()
                .font_family(mono.clone())
                .text_color(dur_color)
                .child(dur_line),
        );

        if let Some(code) = exit_code {
            let (label, color) = if code == 0 {
                (
                    SharedString::from(t!("command_timestamps.exit_code_ok")),
                    palette::green(),
                )
            } else {
                (
                    SharedString::from(t!("command_timestamps.exit_code_fail", code => code)),
                    cx.theme().danger,
                )
            };
            card = card.child(div().text_color(color).child(label));
        }

        card.child(
            div()
                .pt_1()
                .mt_1()
                .border_t_1()
                .border_color(border)
                .text_size(px(10.5))
                .text_color(muted)
                .child(SharedString::from(t!("command_timestamps.click_to_copy"))),
        )
    })
    .build(window, cx)
}

#[cfg(test)]
#[path = "../../tests/ui/elements/terminal_grid.rs"]
mod tests;
