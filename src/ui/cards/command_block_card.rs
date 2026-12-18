//! 命令块卡片（`CommandBlockCard`）及其虚拟列表行模型。
//!
//! 命令块模式下，每条已执行完毕的命令及其输出都会被组织成一个独立区块，
//! 包含：折叠/展开开关、退出码徽标、命令行正文、可选工作目录、执行时刻、
//! 耗时标签，以及「复制输出」「重新执行」快捷按钮与右键菜单。
//!
//! # 为什么拆成扁平的 [`BlockRow`]
//!
//! 一条命令的输出可能多达数千行；如果把整张卡片作为单个 flex 容器放进列表，
//! 每次滚动或刷屏都会重排整棵子树，轻则掉帧、重则吃光 8.3ms（120fps）帧预算。
//! 因此这里把所有命令块按固定高度摊平为 [`BlockRow`] 序列（标题行 / 输出行 /
//! 说明行 / 底部收口行），交给 `v_virtual_list` 按视口裁剪渲染 —— 无论累积了
//! 多少条历史命令块、每条多长，每帧只排版当前屏幕上可见的那几十行。

use std::{
    collections::{BTreeSet, HashSet},
    ops::Range,
    rc::Rc,
    time::Duration,
};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
    spinner::Spinner,
    tooltip::Tooltip,
};
use gpui_kit::{
    AnyElement, App, FontStyle, FontWeight, HighlightStyle, Hsla, InteractiveElement as _,
    InteractiveText, IntoElement, ParentElement as _, Pixels, Rgba, SharedString, Size,
    StatefulInteractiveElement as _, StrikethroughStyle, Styled as _, StyledText, UnderlineStyle,
    Window, div, prelude::FluentBuilder as _, px, rgb, size,
};
use rust_i18n::t;

use crate::{
    terminal::{ActiveBlock, CapturedLine, CommandBlock, LinkTarget, format_duration, links},
    ui::theme::{
        AppIcon,
        ansi::{AnsiPalette, over},
        palette,
    },
};

/// 卡片标题栏固定高度。
pub const BLOCK_HEADER_HEIGHT: Pixels = px(32.);
/// 展开后第一行输出上方的留白，与标题栏分隔线拉开一点呼吸感。
pub const BLOCK_BODY_TOP_PAD: Pixels = px(4.);
/// 补充说明行（备用屏忽略 / 输出截断）的固定高度。
pub const BLOCK_NOTE_HEIGHT: Pixels = px(22.);
/// 卡片底部圆角收口高度。
pub const BLOCK_FOOTER_CAP: Pixels = px(6.);
/// 相邻命令块之间的垂直间距。
pub const BLOCK_GAP: Pixels = px(8.);
/// 运行中命令标题栏的固定高度。
pub const ACTIVE_BLOCK_HEADER_HEIGHT: Pixels = px(30.);

/// 慢命令高亮阈值：超过此耗时时，耗时标签以琥珀色提示。
const SLOW_COMMAND_THRESHOLD: Duration = Duration::from_secs(5);
/// 命令块卡片左右外边距。
///
/// 与 [`crate::ui::elements::terminal_grid`] 的 8px 水平留白配合：外边距 4px 再减
/// 正文内边距 4px，得到与终端网格完全相同的可用文本宽度。命令输出是按终端列宽折行
/// 的，卡片再窄的话每行尾部会被 `overflow_hidden` 裁掉几个字符。
const CARD_MARGIN_X: Pixels = px(4.);
/// 输出行文字到卡片左右边框的距离。
const CARD_PADDING_X: Pixels = px(4.);
/// 左侧状态色条宽度。
const ACCENT_BAR_WIDTH: Pixels = px(3.);
/// 标题栏小图标尺寸。
const HEADER_ICON_SIZE: Pixels = px(12.);
/// 暗色 SGR 2 前景透明度系数，与 `TerminalGridElement` 一致。
const DIM_ALPHA: f32 = 0.7;

/// 命令块卡片上的所有交互动作，经单一回调交回宿主窗格处理。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandBlockAction {
    ToggleCollapse(u64),
    CopyOutput(u64),
    CopyCommand(u64),
    CopyBoth(u64),
    Rerun(u64),
    CollapseAll,
    ExpandAll,
}

/// 命令块动作回调类型。
pub type CommandBlockActionHandler = Rc<dyn Fn(CommandBlockAction, &mut Window, &mut App)>;

/// 命令块输出行里点中链接后的回调。第二个参数是命令执行时的工作目录，
/// 相对路径要用它解析，不能漂去用户后来 `cd` 到的目录。
pub type CommandBlockLinkHandler =
    Rc<dyn Fn(LinkTarget, Option<SharedString>, &mut Window, &mut App)>;

/// 供 `v_virtual_list` 渲染的扁平行模型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockRow {
    /// 命令块标题栏。
    Header {
        block_idx: usize,
        collapsed: bool,
        has_body: bool,
    },
    /// 命令输出中的单行。
    OutputLine { block_idx: usize, line_idx: usize },
    /// 截断或备用屏说明行。
    Note { block_idx: usize },
    /// 卡片底部圆角收口（若有正文）以及块间垂直间距。
    Footer { block_idx: usize, has_body: bool },
}

/// 与当前终端配色方案协调的命令块表面色板。
///
/// 命令块画在终端配色底色上，而非界面中性底色上（例如 Dracula、Solarized Light），
/// 因此基于 `AnsiPalette::background()` 的明暗自动合成卡片底色、标题栏底色与边框色。
#[derive(Clone, Copy, Debug)]
pub struct BlockPalette {
    pub card_bg: Hsla,
    pub header_bg: Hsla,
    pub header_hover_bg: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub pill_bg: Hsla,
}

impl BlockPalette {
    pub fn from_ansi(ansi: &AnsiPalette) -> Self {
        let bg = ansi.background();
        let rgba = Rgba::from(bg);
        let luma = rgba.r * 0.299 + rgba.g * 0.587 + rgba.b * 0.114;
        let dark = luma < 0.5;
        let tint = |alpha: f32| -> Hsla {
            if dark {
                rgb(0xffffff).opacity(alpha).into()
            } else {
                rgb(0x000000).opacity(alpha).into()
            }
        };
        Self {
            card_bg: over(tint(if dark { 0.035 } else { 0.025 }), bg),
            header_bg: over(tint(if dark { 0.068 } else { 0.055 }), bg),
            header_hover_bg: over(tint(if dark { 0.105 } else { 0.088 }), bg),
            border: over(tint(if dark { 0.12 } else { 0.13 }), bg),
            text: ansi.foreground(),
            muted: ansi.foreground().opacity(0.58),
            pill_bg: over(tint(if dark { 0.08 } else { 0.065 }), bg),
        }
    }
}

/// 按命令块的退出码返回语义强调色（成功绿 / 失败红 / 未知灰）。
pub fn block_accent_color(block: &CommandBlock, cx: &App) -> Hsla {
    match block.exit_code {
        Some(0) => palette::green(),
        Some(_) => cx.theme().danger,
        None => palette::idle(cx),
    }
}

/// 命令块是否需要展示一条补充说明（备用屏忽略、输出达上限被截断）。
pub fn block_note_text(block: &CommandBlock) -> Option<SharedString> {
    if block.used_alt_screen && block.lines.is_empty() {
        Some(SharedString::from(t!("command_blocks.alt_screen_note")))
    } else if block.truncated {
        Some(SharedString::from(t!(
            "command_blocks.truncated_note",
            count => block.lines.len()
        )))
    } else {
        None
    }
}

/// 命令块是否包含可展开/折叠的内容（输出行或说明行）。
pub fn block_is_collapsible(block: &CommandBlock) -> bool {
    !block.lines.is_empty() || block_note_text(block).is_some()
}

/// 找出一行命令输出里的全部链接，返回按出现顺序排列的字节区间与目标。
///
/// 终端网格按格悬停，一次只关心鼠标下那一个链接；命令块是静态文本，
/// 需要一次标出整行。这里复用同一套 [`links::text_link_at`] 识别规则，
/// 命中后跳过整个链接，避免在 URL 或路径中间重复匹配。
pub fn line_links(text: &str, detect_files: bool) -> Vec<(Range<usize>, LinkTarget)> {
    if text.is_empty() {
        return Vec::new();
    }

    let mut found = Vec::new();
    let mut cursor = 0usize;
    while cursor < text.len() {
        let Some(ch) = text[cursor..].chars().next() else {
            break;
        };
        // `text_link_at` 会扫描所在词段；逐字符调用在长日志行上会退化成平方复杂度。
        // 候选只在词段起点、显式路径引导符或 URL scheme 起点进入识别器。
        let previous_breaks_token = text[..cursor]
            .chars()
            .next_back()
            .is_none_or(|prev| prev.is_whitespace() || (!prev.is_alphanumeric() && prev != '_'));
        let remainder = &text[cursor..];
        let scheme_start = ["https://", "http://", "file://", "ftp://", "www."]
            .iter()
            .any(|prefix| remainder.starts_with(prefix));
        let candidate =
            previous_breaks_token || matches!(ch, '/' | '\\' | '~') || scheme_start;
        if candidate
            && let Some((range, target)) = links::text_link_at(text, cursor, detect_files)
            && range.start <= cursor
            && cursor < range.end
        {
            let end = range.end.max(cursor + ch.len_utf8());
            found.push((range, target));
            cursor = end.min(text.len());
        } else {
            cursor += ch.len_utf8();
        }
    }
    found
}

/// 取某条物理输出行上的链接，并沿 `CapturedLine::wrapped` 先把同一逻辑行拼回去。
///
/// 终端按列宽软换行时，一条长路径或 URL 会被拆进多个 `CapturedLine`。如果逐行识别，
/// 前半段可能被当成完整路径打开，后半段又会变成错误的相对路径。这里先还原完整的逻辑
/// 文本做识别，再把命中的字节区间各自裁回当前物理行；每一段仍携带完整目标，所以点击
/// 折行的任意一段都会打开同一条完整路径。
pub fn block_line_links(
    lines: &[CapturedLine],
    line_idx: usize,
    detect_files: bool,
) -> Vec<(Range<usize>, LinkTarget)> {
    let Some(line) = lines.get(line_idx) else {
        return Vec::new();
    };
    let mut start = line_idx;
    while start > 0 && lines[start - 1].wrapped {
        start -= 1;
    }
    let mut end = line_idx + 1;
    while end < lines.len() && lines[end - 1].wrapped {
        end += 1;
    }
    if end - start == 1 {
        return line_links(&line.text, detect_files);
    }

    let mut logical = String::new();
    let mut ranges = Vec::with_capacity(end - start);
    for part in &lines[start..end] {
        let part_start = logical.len();
        logical.push_str(&part.text);
        ranges.push(part_start..logical.len());
    }
    let current = ranges[line_idx - start].clone();
    line_links(&logical, detect_files)
        .into_iter()
        .filter_map(|(range, target)| {
            let overlap_start = range.start.max(current.start);
            let overlap_end = range.end.min(current.end);
            (overlap_start < overlap_end).then(|| {
                (
                    overlap_start - current.start..overlap_end - current.start,
                    target,
                )
            })
        })
        .collect()
}

/// 把命令块列表与折叠集合摊平为虚拟列表行表与等长行高表。
pub fn flatten_blocks(
    blocks: &[CommandBlock],
    collapsed: &HashSet<u64>,
    line_height: Pixels,
) -> (Vec<BlockRow>, Vec<Size<Pixels>>) {
    let mut rows = Vec::with_capacity(blocks.len() * 3);
    let mut sizes = Vec::with_capacity(blocks.len() * 3);
    let line_height = line_height.max(px(1.));

    for (block_idx, block) in blocks.iter().enumerate() {
        let is_collapsed = collapsed.contains(&block.id);
        let has_note = block_note_text(block).is_some();
        let has_body = !is_collapsed && (!block.lines.is_empty() || has_note);

        rows.push(BlockRow::Header {
            block_idx,
            collapsed: is_collapsed,
            has_body,
        });
        sizes.push(size(px(0.), BLOCK_HEADER_HEIGHT));

        if has_body {
            for line_idx in 0..block.lines.len() {
                rows.push(BlockRow::OutputLine {
                    block_idx,
                    line_idx,
                });
                let row_h = if line_idx == 0 {
                    line_height + BLOCK_BODY_TOP_PAD
                } else {
                    line_height
                };
                sizes.push(size(px(0.), row_h));
            }
            if has_note {
                rows.push(BlockRow::Note { block_idx });
                sizes.push(size(px(0.), BLOCK_NOTE_HEIGHT));
            }
            rows.push(BlockRow::Footer {
                block_idx,
                has_body: true,
            });
            sizes.push(size(px(0.), BLOCK_FOOTER_CAP + BLOCK_GAP));
        } else {
            rows.push(BlockRow::Footer {
                block_idx,
                has_body: false,
            });
            sizes.push(size(px(0.), BLOCK_GAP));
        }
    }

    (rows, sizes)
}

/// 把捕获行的语义 ANSI 样式段与可选的搜索命中区间合并为 GPUI [`StyledText`] 高亮列表。
///
/// 保持输出区间严格有序、互不重叠且全部落在 `0..line.text.len()` 内。
pub fn build_line_highlights(
    line: &CapturedLine,
    ansi: &AnsiPalette,
    card_bg: Hsla,
    search_hits: &[(Range<usize>, bool)],
    links: &[(Range<usize>, LinkTarget)],
) -> Vec<(Range<usize>, HighlightStyle)> {
    let len = line.text.len();
    if len == 0 || (line.spans.is_empty() && search_hits.is_empty() && links.is_empty()) {
        return Vec::new();
    }

    let mut base: Vec<(Range<usize>, HighlightStyle)> = Vec::with_capacity(line.spans.len());
    for span in &line.spans {
        let start = span.range.start.min(len);
        let end = span.range.end.min(len);
        if start >= end {
            continue;
        }
        let mut fg = ansi.color(span.fg);
        if span.dim {
            fg.a *= DIM_ALPHA;
        }
        let color = Some(fg);
        let background_color = span.bg.map(|bg| ansi.color(bg));
        let style = HighlightStyle {
            color,
            background_color,
            font_weight: span.bold.then_some(FontWeight::BOLD),
            font_style: span.italic.then_some(FontStyle::Italic),
            underline: span.underline.then(|| UnderlineStyle {
                color,
                thickness: px(1.),
                wavy: span.undercurl,
            }),
            strikethrough: span.strikeout.then(|| StrikethroughStyle {
                color,
                thickness: px(1.),
            }),
            fade_out: None,
        };
        base.push((start..end, style));
    }

    let mut layers = base;
    for (range, is_current) in search_hits {
        let start = range.start.min(len);
        let end = range.end.min(len);
        if start >= end {
            continue;
        }
        let tint = if *is_current {
            ansi.match_current()
        } else {
            ansi.match_hit()
        };
        layers.push((
            start..end,
            HighlightStyle {
                background_color: Some(tint),
                ..Default::default()
            },
        ));
    }

    let link_color = palette::sky();
    for (range, _) in links {
        let start = range.start.min(len);
        let end = range.end.min(len);
        if start >= end {
            continue;
        }
        layers.push((
            start..end,
            HighlightStyle {
                color: Some(link_color),
                underline: Some(UnderlineStyle {
                    color: Some(link_color),
                    thickness: px(1.),
                    wavy: false,
                }),
                ..Default::default()
            },
        ));
    }

    if layers.is_empty() {
        return Vec::new();
    }
    merge_highlight_layers(len, &layers, card_bg)
}

/// 扫描线合并多层高亮：后加入的搜索命中层半透明合成到底层底色上，
/// 同时完整保留原 ANSI 前景色、粗斜体与下划线。
fn merge_highlight_layers(
    len: usize,
    layers: &[(Range<usize>, HighlightStyle)],
    card_bg: Hsla,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut events: Vec<(usize, usize, bool)> = Vec::with_capacity(layers.len() * 2);
    for (ix, (range, _)) in layers.iter().enumerate() {
        let start = range.start.min(len);
        let end = range.end.min(len);
        if start < end {
            events.push((start, ix, true));
            events.push((end, ix, false));
        }
    }
    events.sort_unstable();

    let mut active: BTreeSet<usize> = BTreeSet::new();
    let mut out: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut pos = 0usize;
    let mut event_ix = 0usize;

    while pos < len {
        while event_ix < events.len() && events[event_ix].0 == pos {
            let (_, ix, entering) = events[event_ix];
            if entering {
                active.insert(ix);
            } else {
                active.remove(&ix);
            }
            event_ix += 1;
        }
        let next = events.get(event_ix).map_or(len, |e| e.0);
        if !active.is_empty() && next > pos {
            let mut combined = HighlightStyle::default();
            for &ix in &active {
                let s = &layers[ix].1;
                if s.color.is_some() {
                    combined.color = s.color;
                }
                if let Some(bg) = s.background_color {
                    combined.background_color = Some(if bg.a < 0.999 {
                        over(bg, combined.background_color.unwrap_or(card_bg))
                    } else {
                        bg
                    });
                }
                if s.font_weight.is_some() {
                    combined.font_weight = s.font_weight;
                }
                if s.font_style.is_some() {
                    combined.font_style = s.font_style;
                }
                if s.underline.is_some() {
                    combined.underline = s.underline;
                }
                if s.strikethrough.is_some() {
                    combined.strikethrough = s.strikethrough;
                }
            }
            out.push((pos..next, combined));
        }
        pos = next;
    }

    out
}

/// 命令块右键菜单。
fn build_block_context_menu(
    menu: PopupMenu,
    block_id: u64,
    has_output: bool,
    collapsible: bool,
    collapsed: bool,
    connected: bool,
    on_action: &CommandBlockActionHandler,
) -> PopupMenu {
    let fire = |action: CommandBlockAction| {
        let on_action = on_action.clone();
        move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
            on_action(action, window, cx);
        }
    };
    let toggle_label = if collapsed {
        t!("command_blocks.expand")
    } else {
        t!("command_blocks.collapse")
    };
    let mut menu = menu
        .min_w(px(180.))
        .item(
            PopupMenuItem::new(t!("command_blocks.copy_output"))
                .icon(IconName::Copy)
                .disabled(!has_output)
                .on_click(fire(CommandBlockAction::CopyOutput(block_id))),
        )
        .item(
            PopupMenuItem::new(t!("command_blocks.copy_command"))
                .icon(IconName::Copy)
                .on_click(fire(CommandBlockAction::CopyCommand(block_id))),
        )
        .item(
            PopupMenuItem::new(t!("command_blocks.copy_both"))
                .icon(IconName::Copy)
                .on_click(fire(CommandBlockAction::CopyBoth(block_id))),
        )
        .separator()
        .item(
            PopupMenuItem::new(t!("command_blocks.rerun"))
                .icon(IconName::Play)
                .disabled(!connected)
                .on_click(fire(CommandBlockAction::Rerun(block_id))),
        )
        .separator();
    if collapsible {
        menu = menu.item(
            PopupMenuItem::new(toggle_label)
                .icon(if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .on_click(fire(CommandBlockAction::ToggleCollapse(block_id))),
        );
    }
    menu.item(
        PopupMenuItem::new(t!("command_blocks.collapse_all"))
            .icon(IconName::ChevronsUpDown)
            .on_click(fire(CommandBlockAction::CollapseAll)),
    )
    .item(
        PopupMenuItem::new(t!("command_blocks.expand_all"))
            .icon(IconName::ChevronsUpDown)
            .on_click(fire(CommandBlockAction::ExpandAll)),
    )
}

/// 命令块卡片视图参数与静态渲染入口。
pub struct CommandBlockCard;

impl CommandBlockCard {
    /// 渲染单个命令块标题行（虚拟列表中的 `BlockRow::Header`）。
    #[allow(clippy::too_many_arguments)]
    pub fn render_header(
        block: &CommandBlock,
        collapsed: bool,
        has_body: bool,
        just_copied: bool,
        connected: bool,
        bp: &BlockPalette,
        mono_font: SharedString,
        on_action: CommandBlockActionHandler,
        cx: &App,
    ) -> AnyElement {
        let block_id = block.id;
        let accent = block_accent_color(block, cx);
        let collapsible = block_is_collapsible(block);
        let has_output = block.has_output();
        let slow = block.duration >= SLOW_COMMAND_THRESHOLD;
        let duration_text = format_duration(block.duration);

        let (status_icon, status_text, status_bg) = match block.exit_code {
            Some(0) => (
                Some(IconName::CircleCheck),
                SharedString::from("0"),
                palette::green().opacity(0.14),
            ),
            Some(code) => (
                Some(IconName::CircleX),
                SharedString::from(code.to_string()),
                cx.theme().danger.opacity(0.16),
            ),
            None => (None, SharedString::from("—"), bp.pill_bg),
        };

        let command_tooltip = block.command.clone();
        let cwd_short = block.cwd.as_deref().map(shorten_cwd);
        let collapsed_count = (collapsed && block.line_count() > 0).then(|| {
            SharedString::from(t!("command_blocks.lines_count", count => block.line_count()))
        });

        let toggle_action = on_action.clone();
        let copy_action = on_action.clone();
        let rerun_action = on_action.clone();
        let menu_action = on_action.clone();

        let header = h_flex()
            .id(("command-block-header", block_id))
            .debug_selector(move || format!("command-block-header-{block_id}"))
            .relative()
            .overflow_hidden()
            .h(BLOCK_HEADER_HEIGHT)
            .w_full()
            .pl(px(10.))
            .pr(px(6.))
            .gap_1p5()
            .items_center()
            .bg(bp.header_bg)
            .border_t_1()
            .border_l_1()
            .border_r_1()
            .when(has_body, |this| {
                this.rounded_t_md().border_b_1().border_color(bp.border)
            })
            .when(!has_body, |this| {
                this.rounded_md().border_b_1().border_color(bp.border)
            })
            .when(collapsible, |this| {
                this.cursor_pointer()
                    .hover(|s| s.bg(bp.header_hover_bg))
                    .on_click(move |_, window, cx| {
                        toggle_action(CommandBlockAction::ToggleCollapse(block_id), window, cx);
                    })
            })
            // 左侧状态强调条（绝对定位，不引入额外 flex 排版）。
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(ACCENT_BAR_WIDTH)
                    .bg(accent),
            )
            // 折叠指示箭头。
            .child(
                Icon::new(if !collapsible || collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .with_size(HEADER_ICON_SIZE)
                .text_color(if collapsible {
                    bp.muted
                } else {
                    bp.muted.opacity(0.35)
                }),
            )
            // 退出码药丸。
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_1()
                    .px_1p5()
                    .h(px(18.))
                    .rounded_sm()
                    .bg(status_bg)
                    .text_size(px(10.5))
                    .font_family(mono_font.clone())
                    .text_color(accent)
                    .when_some(status_icon, |pill, icon| {
                        pill.child(Icon::new(icon).with_size(px(10.5)).text_color(accent))
                    })
                    .child(status_text),
            )
            // 命令正文（等宽、溢出截断、悬停提示完整命令）。
            .child(
                div()
                    .id(("command-block-cmd", block_id))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono_font.clone())
                    .text_size(px(12.))
                    .font_medium()
                    .text_color(bp.text)
                    .tooltip(move |window, cx| {
                        Tooltip::new(command_tooltip.clone()).build(window, cx)
                    })
                    .child(format!("$ {}", block.command)),
            )
            // 可选工作目录。
            .children(cwd_short.map(|cwd| {
                div()
                    .flex_shrink_0()
                    .max_w(px(120.))
                    .truncate()
                    .font_family(mono_font.clone())
                    .text_size(px(10.5))
                    .text_color(bp.muted)
                    .child(cwd)
            }))
            // 折叠时的行数提示。
            .children(collapsed_count.map(|label| {
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py(px(1.))
                    .rounded_sm()
                    .bg(bp.pill_bg)
                    .text_size(px(10.5))
                    .text_color(bp.muted)
                    .child(label)
            }))
            // 开始时刻。
            .child(
                div()
                    .flex_shrink_0()
                    .font_family(mono_font.clone())
                    .text_size(px(10.5))
                    .text_color(bp.muted)
                    .child(block.started_wall.clone()),
            )
            // 耗时徽标（慢命令琥珀色提示）。
            .child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py(px(1.))
                    .rounded_sm()
                    .bg(if slow {
                        palette::amber().opacity(0.16)
                    } else {
                        bp.pill_bg
                    })
                    .font_family(mono_font)
                    .text_size(px(10.5))
                    .text_color(if slow { palette::amber() } else { bp.muted })
                    .child(duration_text),
            )
            // 复制输出按钮。
            .child(
                Button::new(("command-block-copy", block_id))
                    .debug_selector(move || format!("command-block-copy-{block_id}"))
                    .ghost()
                    .xsmall()
                    .disabled(!has_output)
                    .icon(
                        Icon::new(if just_copied {
                            IconName::Check
                        } else {
                            IconName::Copy
                        })
                        .with_size(HEADER_ICON_SIZE)
                        .text_color(if just_copied {
                            palette::green()
                        } else {
                            bp.muted
                        }),
                    )
                    .tooltip(if just_copied {
                        t!("command_blocks.copied")
                    } else if has_output {
                        t!("command_blocks.copy_output")
                    } else {
                        t!("command_blocks.no_output")
                    })
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        copy_action(CommandBlockAction::CopyOutput(block_id), window, cx);
                    }),
            )
            // 重新执行按钮。
            .child(
                Button::new(("command-block-rerun", block_id))
                    .debug_selector(move || format!("command-block-rerun-{block_id}"))
                    .ghost()
                    .xsmall()
                    .disabled(!connected)
                    .icon(
                        Icon::new(IconName::Play)
                            .with_size(HEADER_ICON_SIZE)
                            .text_color(if connected { palette::sky() } else { bp.muted }),
                    )
                    .tooltip(t!("command_blocks.rerun"))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        rerun_action(CommandBlockAction::Rerun(block_id), window, cx);
                    }),
            )
            .context_menu(move |menu, _, _| {
                build_block_context_menu(
                    menu,
                    block_id,
                    has_output,
                    collapsible,
                    collapsed,
                    connected,
                    &menu_action,
                )
            });

        div()
            .w_full()
            .px(CARD_MARGIN_X)
            .child(header)
            .into_any_element()
    }

    /// 渲染命令输出中的单行（虚拟列表中的 `BlockRow::OutputLine`）。
    ///
    /// 纯 block `div` 包裹单段 [`StyledText`]，无嵌套 flex，单行渲染成本极低。
    #[allow(clippy::too_many_arguments)]
    pub fn render_output_line(
        block: &CommandBlock,
        line_idx: usize,
        ansi: &AnsiPalette,
        bp: &BlockPalette,
        mono_font: SharedString,
        font_size: Pixels,
        line_height: Pixels,
        search_hits: &[(Range<usize>, bool)],
        detect_files: bool,
        can_rerun: bool,
        link_handler: &CommandBlockLinkHandler,
        on_action: CommandBlockActionHandler,
        cx: &App,
    ) -> AnyElement {
        let Some(line) = block.lines.get(line_idx) else {
            return div().h(line_height).w_full().into_any_element();
        };
        let accent = block_accent_color(block, cx);
        let block_id = block.id;
        let has_output = block.has_output();
        let collapsible = block_is_collapsible(block);
        let menu_action = on_action;
        let top_pad = if line_idx == 0 {
            BLOCK_BODY_TOP_PAD
        } else {
            px(0.)
        };
        let total_height = line_height + top_pad;
        let links = block_line_links(&block.lines, line_idx, detect_files);
        let highlights = build_line_highlights(line, ansi, bp.card_bg, search_hits, &links);
        let text_el = if line.text.is_empty() {
            div().h(line_height).into_any_element()
        } else if links.is_empty() {
            if highlights.is_empty() {
                div()
                    .h(line_height)
                    .whitespace_nowrap()
                    .child(line.text.clone())
                    .into_any_element()
            } else {
                div()
                    .h(line_height)
                    .whitespace_nowrap()
                    .child(StyledText::new(line.text.clone()).with_highlights(highlights))
                    .into_any_element()
            }
        } else {
            let ranges = links.iter().map(|(range, _)| range.clone()).collect();
            let targets: Vec<LinkTarget> = links.into_iter().map(|(_, target)| target).collect();
            let cwd = block.cwd.clone();
            let on_link = link_handler.clone();
            let styled = StyledText::new(line.text.clone()).with_highlights(highlights);
            div()
                .h(line_height)
                .whitespace_nowrap()
                .child(
                    InteractiveText::new(
                        format!("command-block-output-{}-{line_idx}", block.id),
                        styled,
                    )
                    .on_click(ranges, move |range_ix, window, cx| {
                        if !window.modifiers().secondary(cx) {
                            return;
                        }
                        if let Some(target) = targets.get(range_ix) {
                            on_link(target.clone(), cwd.clone(), window, cx);
                        }
                    }),
                )
                .into_any_element()
        };

        div()
            .w_full()
            .h(total_height)
            .px(CARD_MARGIN_X)
            .child(
                div()
                    .relative()
                    .overflow_hidden()
                    .w_full()
                    .h(total_height)
                    .pt(top_pad)
                    .pl(CARD_PADDING_X)
                    .pr(CARD_PADDING_X)
                    .bg(bp.card_bg)
                    .border_l_1()
                    .border_r_1()
                    .border_color(bp.border)
                    .font_family(mono_font)
                    .text_size(font_size)
                    .line_height(line_height)
                    .text_color(bp.text)
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(ACCENT_BAR_WIDTH)
                            .bg(accent.opacity(0.65)),
                    )
                    .child(text_el),
            )
            .context_menu(move |menu, _, _| {
                build_block_context_menu(
                    menu,
                    block_id,
                    has_output,
                    collapsible,
                    false,
                    can_rerun,
                    &menu_action,
                )
            })
            .into_any_element()
    }

    /// 渲染命令块补充说明行（备用屏忽略 / 输出被截断）。
    pub fn render_note(block: &CommandBlock, bp: &BlockPalette, cx: &App) -> AnyElement {
        let Some(text) = block_note_text(block) else {
            return div().h(BLOCK_NOTE_HEIGHT).w_full().into_any_element();
        };
        let accent = block_accent_color(block, cx);
        let icon = if block.truncated {
            IconName::TriangleAlert
        } else {
            IconName::Info
        };
        let icon_color = if block.truncated {
            palette::amber()
        } else {
            bp.muted
        };

        div()
            .w_full()
            .h(BLOCK_NOTE_HEIGHT)
            .px(CARD_MARGIN_X)
            .child(
                h_flex()
                    .relative()
                    .overflow_hidden()
                    .w_full()
                    .h(BLOCK_NOTE_HEIGHT)
                    .pl(px(12.))
                    .pr(px(10.))
                    .gap_1p5()
                    .items_center()
                    .bg(bp.card_bg)
                    .border_l_1()
                    .border_r_1()
                    .border_color(bp.border)
                    .text_size(px(11.))
                    .text_color(bp.muted)
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(ACCENT_BAR_WIDTH)
                            .bg(accent.opacity(0.65)),
                    )
                    .child(Icon::new(icon).with_size(px(11.)).text_color(icon_color))
                    .child(div().min_w_0().truncate().child(text)),
            )
            .into_any_element()
    }

    /// 渲染卡片底部圆角收口及块间垂直间距。
    pub fn render_footer(
        block: &CommandBlock,
        has_body: bool,
        bp: &BlockPalette,
        cx: &App,
    ) -> AnyElement {
        if !has_body {
            return div().w_full().h(BLOCK_GAP).into_any_element();
        }
        let accent = block_accent_color(block, cx);
        div()
            .w_full()
            .h(BLOCK_FOOTER_CAP + BLOCK_GAP)
            .px(CARD_MARGIN_X)
            .pb(BLOCK_GAP)
            .child(
                div()
                    .relative()
                    .overflow_hidden()
                    .w_full()
                    .h(BLOCK_FOOTER_CAP)
                    .rounded_b_md()
                    .bg(bp.card_bg)
                    .border_l_1()
                    .border_r_1()
                    .border_b_1()
                    .border_color(bp.border)
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .w(ACCENT_BAR_WIDTH)
                            .bg(accent.opacity(0.65)),
                    ),
            )
            .into_any_element()
    }

    /// 渲染正在执行中的命令标题条（固定在底部实时终端上方）。
    pub fn render_active_header(
        active: &ActiveBlock,
        bp: &BlockPalette,
        mono_font: SharedString,
        on_interrupt: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> AnyElement {
        let sky = palette::sky();
        let elapsed = format_duration(active.started_at.elapsed());
        let cwd_short = active.cwd.as_deref().map(shorten_cwd);
        let active_id = active.id;

        h_flex()
            .id(("command-block-active", active_id))
            .debug_selector(|| "command-block-active-header".to_owned())
            .relative()
            .overflow_hidden()
            .flex_shrink_0()
            .h(ACTIVE_BLOCK_HEADER_HEIGHT)
            .w_full()
            .pl(px(12.))
            .pr(px(8.))
            .gap_1p5()
            .items_center()
            .bg(bp.header_bg)
            .border_t_1()
            .border_b_1()
            .border_color(bp.border)
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(ACCENT_BAR_WIDTH)
                    .bg(sky),
            )
            .child(Spinner::new().xsmall().color(sky))
            .child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py(px(1.))
                    .rounded_sm()
                    .bg(sky.opacity(0.16))
                    .text_size(px(10.5))
                    .font_medium()
                    .text_color(sky)
                    .child(SharedString::from(t!("command_blocks.running"))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono_font.clone())
                    .text_size(px(12.))
                    .font_medium()
                    .text_color(bp.text)
                    .child(format!("$ {}", active.command)),
            )
            .children(cwd_short.map(|cwd| {
                div()
                    .flex_shrink_0()
                    .max_w(px(120.))
                    .truncate()
                    .font_family(mono_font.clone())
                    .text_size(px(10.5))
                    .text_color(bp.muted)
                    .child(cwd)
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .px_1p5()
                    .py(px(1.))
                    .rounded_sm()
                    .bg(sky.opacity(0.14))
                    .font_family(mono_font)
                    .text_size(px(10.5))
                    .text_color(sky)
                    .child(elapsed),
            )
            .child(
                Button::new("command-block-interrupt")
                    .ghost()
                    .xsmall()
                    .icon(
                        Icon::new(AppIcon::Squircle)
                            .with_size(px(11.))
                            .text_color(cx.theme().danger),
                    )
                    .tooltip(t!("command_blocks.interrupt"))
                    .on_click(move |ev, window, cx| {
                        cx.stop_propagation();
                        on_interrupt(ev, window, cx);
                    }),
            )
            .into_any_element()
    }
}

/// 把很长的路径缩成尾段（保留至多最后两级），避免在标题栏挤掉命令文本。
pub(crate) fn shorten_cwd(cwd: &str) -> SharedString {
    let trimmed = cwd.trim();
    if trimmed.len() <= 24 {
        return SharedString::from(trimmed.to_owned());
    }
    let parts: Vec<&str> = trimmed.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() <= 2 {
        return SharedString::from(trimmed.to_owned());
    }
    let tail = format!("…/{}/{}", parts[parts.len() - 2], parts[parts.len() - 1]);
    SharedString::from(tail)
}

#[cfg(test)]
#[path = "../../tests/ui/cards/command_block_card.rs"]
mod tests;
