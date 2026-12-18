use std::{cell::RefCell, collections::HashSet, rc::Rc, sync::Arc, time::Duration};

use alacritty_terminal::vte::ansi::{Color as AnsiColor, NamedColor, Rgb};
use gpui_kit::{FontStyle, FontWeight, Modifiers, SharedString, px, rgb};

use super::*;
use crate::terminal::{CapturedLine, CommandBlock, FileLink, StyledSpan};

fn make_block(id: u64, lines: &[&str], exit_code: Option<i32>) -> CommandBlock {
    let captured: Vec<CapturedLine> = lines
        .iter()
        .map(|text| CapturedLine {
            text: SharedString::from((*text).to_owned()),
            spans: Vec::new(),
            wrapped: false,
        })
        .collect();
    let plain = lines.join("\n");
    CommandBlock {
        id,
        command: SharedString::from(format!("cmd-{id}")),
        cwd: Some(SharedString::from("/var/log")),
        started_wall: SharedString::from("12:00:00"),
        duration: Duration::from_millis(42),
        exit_code,
        lines: Arc::from(captured),
        plain_output: SharedString::from(plain),
        truncated: false,
        used_alt_screen: false,
    }
}

fn make_wrapped_block(id: u64, lines: &[(&str, bool)], exit_code: Option<i32>) -> CommandBlock {
    let captured: Vec<CapturedLine> = lines
        .iter()
        .map(|(text, wrapped)| CapturedLine {
            text: SharedString::from((*text).to_owned()),
            spans: Vec::new(),
            wrapped: *wrapped,
        })
        .collect();
    let plain = lines
        .iter()
        .map(|(text, _)| *text)
        .collect::<Vec<_>>()
        .join("\n");
    CommandBlock {
        id,
        command: SharedString::from(format!("cmd-{id}")),
        cwd: Some(SharedString::from("/var/log")),
        started_wall: SharedString::from("12:00:00"),
        duration: Duration::from_millis(42),
        exit_code,
        lines: Arc::from(captured),
        plain_output: SharedString::from(plain),
        truncated: false,
        used_alt_screen: false,
    }
}

#[test]
fn flatten_blocks_handles_empty_expanded_collapsed_and_zero_output() {
    let mut b_alt = make_block(3, &[], Some(0));
    b_alt.used_alt_screen = true;
    let mut b_trunc = make_block(4, &["line-a"], Some(0));
    b_trunc.truncated = true;
    let blocks = vec![
        make_block(1, &["alpha", "beta"], Some(0)),
        make_block(2, &[], Some(0)),
        b_alt,
        b_trunc,
    ];
    let mut collapsed = HashSet::new();
    collapsed.insert(1);

    let line_h = px(18.);
    let (rows, sizes) = flatten_blocks(&blocks, &collapsed, line_h);
    assert_eq!(rows.len(), sizes.len());

    // Block 1 (collapsed): Header(has_body=false) + Footer(has_body=false)
    assert_eq!(
        rows[0],
        BlockRow::Header {
            block_idx: 0,
            collapsed: true,
            has_body: false,
        }
    );
    assert_eq!(sizes[0].height, BLOCK_HEADER_HEIGHT);
    assert_eq!(
        rows[1],
        BlockRow::Footer {
            block_idx: 0,
            has_body: false,
        }
    );
    assert_eq!(sizes[1].height, BLOCK_GAP);

    // Block 2 (zero output, no note): Header(has_body=false) + Footer(has_body=false)
    assert_eq!(
        rows[2],
        BlockRow::Header {
            block_idx: 1,
            collapsed: false,
            has_body: false,
        }
    );
    assert_eq!(
        rows[3],
        BlockRow::Footer {
            block_idx: 1,
            has_body: false,
        }
    );

    // Block 3 (alt screen with no primary output): Header + Note + Footer(has_body=true)
    assert_eq!(
        rows[4],
        BlockRow::Header {
            block_idx: 2,
            collapsed: false,
            has_body: true,
        }
    );
    assert_eq!(rows[5], BlockRow::Note { block_idx: 2 });
    assert_eq!(sizes[5].height, BLOCK_NOTE_HEIGHT);
    assert_eq!(
        rows[6],
        BlockRow::Footer {
            block_idx: 2,
            has_body: true,
        }
    );
    assert_eq!(sizes[6].height, BLOCK_FOOTER_CAP + BLOCK_GAP);

    // Block 4 (expanded with 1 line + truncated note): Header + OutputLine(0) + Note + Footer
    assert_eq!(
        rows[7],
        BlockRow::Header {
            block_idx: 3,
            collapsed: false,
            has_body: true,
        }
    );
    assert_eq!(
        rows[8],
        BlockRow::OutputLine {
            block_idx: 3,
            line_idx: 0,
        }
    );
    assert_eq!(sizes[8].height, line_h + BLOCK_BODY_TOP_PAD);
    assert_eq!(rows[9], BlockRow::Note { block_idx: 3 });
    assert_eq!(
        rows[10],
        BlockRow::Footer {
            block_idx: 3,
            has_body: true,
        }
    );
    assert_eq!(rows.len(), 11);
}

#[test]
fn flatten_blocks_gives_only_first_output_line_top_padding() {
    let blocks = vec![make_block(1, &["first", "second", "third"], Some(0))];
    let line_h = px(20.);
    let (rows, sizes) = flatten_blocks(&blocks, &HashSet::new(), line_h);
    assert_eq!(rows.len(), 5); // Header + 3 lines + Footer
    assert_eq!(sizes[1].height, line_h + BLOCK_BODY_TOP_PAD);
    assert_eq!(sizes[2].height, line_h);
    assert_eq!(sizes[3].height, line_h);
}

#[test]
fn output_text_gets_the_same_horizontal_width_as_the_terminal_grid() {
    // `TerminalGridElement::PADDING_X` 是 8px。命令输出已经把这一列宽折成物理行，
    // 卡片正文左右合计也只能缩进 8px，否则长行尾部会被裁掉。
    assert_eq!(CARD_MARGIN_X + CARD_PADDING_X, px(8.));
}

#[test]
fn shorten_cwd_preserves_short_and_elides_deep_paths() {
    assert_eq!(shorten_cwd("~/app").as_ref(), "~/app");
    assert_eq!(shorten_cwd("/var/log/nginx").as_ref(), "/var/log/nginx");
    assert_eq!(
        shorten_cwd("/Users/kali/workspace/winssh-pro/crates/winssh-terminal").as_ref(),
        "…/crates/winssh-terminal"
    );
}

#[test]
fn line_links_finds_multibyte_paths_and_urls_after_unicode() {
    let text = "错误：/tmp/日志.txt:3:5；详情 https://example.com/a.rs";
    let found = line_links(text, true);
    assert_eq!(found.len(), 2);
    assert_eq!(&text[found[0].0.clone()], "/tmp/日志.txt:3:5");
    assert_eq!(
        found[0].1,
        LinkTarget::File(FileLink {
            path: "/tmp/日志.txt".into(),
            line: Some(3),
            column: Some(5),
        })
    );
    assert_eq!(&text[found[1].0.clone()], "https://example.com/a.rs");
    assert_eq!(
        found[1].1,
        LinkTarget::Url("https://example.com/a.rs".into())
    );
}

#[test]
fn line_links_respects_file_detection_and_finds_multiple_paths() {
    assert!(line_links("error in /etc/nginx/nginx.conf:128", false).is_empty());
    let text = "see src/main.rs:42:10, then ./config/app.toml";
    let found = line_links(text, true);
    assert_eq!(found.len(), 2);
    assert_eq!(&text[found[0].0.clone()], "src/main.rs:42:10");
    assert_eq!(&text[found[1].0.clone()], "./config/app.toml");
}

#[test]
fn block_line_links_reassembles_soft_wrapped_paths_and_urls() {
    let lines = [
        CapturedLine {
            text: SharedString::from("/srv/project/src/very"),
            spans: Vec::new(),
            wrapped: true,
        },
        CapturedLine {
            text: SharedString::from("_long_file.rs:42:7"),
            spans: Vec::new(),
            wrapped: false,
        },
    ];
    let expected = LinkTarget::File(FileLink {
        path: "/srv/project/src/very_long_file.rs".into(),
        line: Some(42),
        column: Some(7),
    });

    let first = block_line_links(&lines, 0, true);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].0, 0..lines[0].text.len());
    assert_eq!(first[0].1, expected);
    let second = block_line_links(&lines, 1, true);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].1, expected);
    assert_eq!(&lines[1].text[second[0].0.clone()], "_long_file.rs:42:7");

    let url_lines = [
        CapturedLine {
            text: SharedString::from("see https://example.com/a/"),
            spans: Vec::new(),
            wrapped: true,
        },
        CapturedLine {
            text: SharedString::from("very/long/path"),
            spans: Vec::new(),
            wrapped: false,
        },
    ];
    let expected_url = LinkTarget::Url("https://example.com/a/very/long/path".into());
    let first = block_line_links(&url_lines, 0, true);
    assert_eq!(first.len(), 1);
    assert_eq!(&url_lines[0].text[first[0].0.clone()], "https://example.com/a/");
    assert_eq!(first[0].1, expected_url);
    let second = block_line_links(&url_lines, 1, true);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].1, expected_url);
    assert_eq!(&url_lines[1].text[second[0].0.clone()], "very/long/path");
}

#[gpui_kit::test]
fn output_link_click_requires_secondary_modifier_and_forwards_block_cwd(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::{
        Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
        Window, div, point,
    };

    struct Harness {
        block: CommandBlock,
        on_link: CommandBlockLinkHandler,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let ansi = AnsiPalette::for_host(&SharedString::default(), cx);
            let bp = BlockPalette::from_ansi(&ansi);
            let on_action: CommandBlockActionHandler = Rc::new(|_, _, _| {});
            div()
                .w(px(600.))
                .h(px(80.))
                .debug_selector(|| "command-block-output-link-probe".to_owned())
                .child(CommandBlockCard::render_output_line(
                    &self.block,
                    0,
                    &ansi,
                    &bp,
                    SharedString::from("Menlo"),
                    px(14.),
                    px(20.),
                    &[],
                    true,
                    true,
                    &self.on_link,
                    on_action,
                    cx,
                ))
        }
    }

    cx.update(gpui_kit::init);
    let forwarded = Rc::new(RefCell::new(Vec::new()));
    let sink = forwarded.clone();
    let on_link: CommandBlockLinkHandler = Rc::new(move |target, cwd, _, _| {
        sink.borrow_mut().push((target, cwd));
    });
    let block = make_block(77, &["/tmp/app.rs:42:7"], Some(0));
    let (_view, cx) = cx.add_window_view(move |_, _| Harness { block, on_link });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let bounds = cx
        .debug_bounds("command-block-output-link-probe")
        .expect("命令块输出行应该已经画出来");
    // 卡片左边距 10px、正文左内边距 12px；偏移 36px 落在行首路径的字符范围内。
    let link_point = point(bounds.origin.x + px(36.), bounds.origin.y + px(12.));

    cx.simulate_click(link_point, Modifiers::none());
    assert!(
        forwarded.borrow().is_empty(),
        "没有按 Ctrl/Cmd 时点击链接不应触发打开"
    );

    let secondary = cx.update(|_, cx| Modifiers::secondary_key(cx));
    cx.simulate_modifiers_change(secondary);
    cx.simulate_click(link_point, secondary);
    cx.simulate_modifiers_change(Modifiers::none());

    let forwarded = forwarded.borrow();
    assert_eq!(forwarded.len(), 1, "Ctrl/Cmd 点击应命中整条输出行链接");
    assert_eq!(
        forwarded[0],
        (
            LinkTarget::File(FileLink {
                path: "/tmp/app.rs".into(),
                line: Some(42),
                column: Some(7),
            }),
            Some(SharedString::from("/var/log")),
        )
    );
}

#[gpui_kit::test]
fn clicking_either_half_of_a_soft_wrapped_link_forwards_the_complete_target(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::{
        Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
        Window, div, point,
    };

    struct Harness {
        block: CommandBlock,
        on_link: CommandBlockLinkHandler,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let ansi = AnsiPalette::for_host(&SharedString::default(), cx);
            let bp = BlockPalette::from_ansi(&ansi);
            let on_action: CommandBlockActionHandler = Rc::new(|_, _, _| {});
            div()
                .w(px(600.))
                .h(px(80.))
                .debug_selector(|| "command-block-wrapped-link-probe".to_owned())
                .child(CommandBlockCard::render_output_line(
                    &self.block,
                    1,
                    &ansi,
                    &bp,
                    SharedString::from("Menlo"),
                    px(14.),
                    px(20.),
                    &[],
                    true,
                    true,
                    &self.on_link,
                    on_action,
                    cx,
                ))
        }
    }

    cx.update(gpui_kit::init);
    let forwarded = Rc::new(RefCell::new(Vec::new()));
    let sink = forwarded.clone();
    let on_link: CommandBlockLinkHandler = Rc::new(move |target, cwd, _, _| {
        sink.borrow_mut().push((target, cwd));
    });
    let block = make_wrapped_block(
        88,
        &[("/srv/project/src/very", true), ("_long_file.rs:42:7", false)],
        Some(0),
    );
    let (_view, cx) = cx.add_window_view(move |_, _| Harness { block, on_link });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let bounds = cx
        .debug_bounds("command-block-wrapped-link-probe")
        .expect("折行后的第二段应该已经画出来");
    // 文本从卡片内容区左侧起排在第二物理行；折行后的前半段不是可单独打开的路径。
    let link_point = point(bounds.origin.x + px(24.), bounds.origin.y + px(12.));
    let secondary = cx.update(|_, cx| Modifiers::secondary_key(cx));
    cx.simulate_modifiers_change(secondary);
    cx.simulate_click(link_point, secondary);
    cx.simulate_modifiers_change(Modifiers::none());

    let forwarded = forwarded.borrow();
    assert_eq!(forwarded.len(), 1);
    assert_eq!(
        forwarded[0],
        (
            LinkTarget::File(FileLink {
                path: "/srv/project/src/very_long_file.rs".into(),
                line: Some(42),
                column: Some(7),
            }),
            Some(SharedString::from("/var/log")),
        )
    );
}

#[gpui_kit::test]
fn build_line_highlights_maps_ansi_spans_and_merges_search_hits(cx: &mut gpui_kit::TestAppContext) {
    let ansi = cx.update(|cx| {
        gpui_kit::component::init(cx);
        AnsiPalette::for_host("", cx)
    });
    let card_bg = BlockPalette::from_ansi(&ansi).card_bg;

    let plain_line = CapturedLine {
        text: SharedString::from("plain text"),
        spans: Vec::new(),
        wrapped: false,
    };
    assert!(build_line_highlights(&plain_line, &ansi, card_bg, &[], &[]).is_empty());

    let styled_line = CapturedLine {
        text: SharedString::from("OK warn"),
        spans: vec![
            StyledSpan {
                range: 0..2,
                fg: AnsiColor::Named(NamedColor::Green),
                bg: None,
                bold: true,
                italic: false,
                dim: false,
                underline: false,
                undercurl: false,
                strikeout: false,
            },
            StyledSpan {
                range: 3..7,
                fg: AnsiColor::Spec(Rgb {
                    r: 255,
                    g: 128,
                    b: 0,
                }),
                bg: None,
                bold: false,
                italic: true,
                dim: false,
                underline: true,
                undercurl: false,
                strikeout: false,
            },
        ],
        wrapped: false,
    };

    let without_search = build_line_highlights(&styled_line, &ansi, card_bg, &[], &[]);
    assert_eq!(without_search.len(), 2);
    assert_eq!(without_search[0].0, 0..2);
    assert_eq!(without_search[0].1.font_weight, Some(FontWeight::BOLD));
    assert_eq!(without_search[1].0, 3..7);
    assert_eq!(without_search[1].1.font_style, Some(FontStyle::Italic));
    assert!(without_search[1].1.underline.is_some());
    assert_eq!(without_search[1].1.color, Some(rgb(0xff8000).into()));

    // Overlay a search hit on "ar" (bytes 4..6) inside "warn" (bytes 3..7):
    // it must split into 3..4 (italic+orange), 4..6 (italic+orange+amber bg), 6..7 (italic+orange).
    let with_search =
        build_line_highlights(&styled_line, &ansi, card_bg, &[(4..6, true)], &[]);
    let ranges: Vec<std::ops::Range<usize>> = with_search.iter().map(|(r, _)| r.clone()).collect();
    assert_eq!(ranges, vec![0..2, 3..4, 4..6, 6..7]);
    assert_eq!(with_search[2].1.color, Some(rgb(0xff8000).into()));
    assert_eq!(with_search[2].1.font_style, Some(FontStyle::Italic));
    assert!(with_search[2].1.background_color.is_some());
    assert!(with_search[1].1.background_color.is_none());

    let with_link = build_line_highlights(
        &styled_line,
        &ansi,
        card_bg,
        &[],
        &[(
            3..7,
            LinkTarget::File(FileLink {
                path: "warn".into(),
                line: None,
                column: None,
            }),
        )],
    );
    assert_eq!(with_link.len(), 2);
    assert_eq!(with_link[1].0, 3..7);
    assert_eq!(with_link[1].1.color, Some(palette::sky()));
    assert_eq!(
        with_link[1]
            .1
            .underline
            .as_ref()
            .map(|underline| underline.color),
        Some(Some(palette::sky()))
    );
}
