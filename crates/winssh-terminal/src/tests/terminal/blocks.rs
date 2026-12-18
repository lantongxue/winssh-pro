use super::*;
use alacritty_terminal::{
    term::Config,
    vte::ansi::{Processor, Rgb},
};

use super::super::emulator::TerminalBounds;

fn capture_from_bytes(bytes: &[u8], cols: usize, rows: usize, strip_leading: bool) -> (Arc<[CapturedLine]>, SharedString, bool) {
    let bounds = TerminalBounds::new(
        gpui_kit::px(16.),
        gpui_kit::px(8.),
        gpui_kit::Bounds::new(
            gpui_kit::Point::default(),
            gpui_kit::size(gpui_kit::px(8. * cols as f32), gpui_kit::px(16. * rows as f32)),
        ),
    );
    let config = Config {
        scrolling_history: MAX_BLOCK_OUTPUT_LINES,
        ..Config::default()
    };
    let mut term = Term::new(config, &bounds, VoidListener);
    let mut parser: Processor = Processor::new();
    parser.advance(&mut term, bytes);
    extract_captured_output(&term, strip_leading)
}

#[test]
fn format_duration_covers_all_units() {
    assert_eq!(format_duration(Duration::ZERO).as_ref(), "0ms");
    assert_eq!(format_duration(Duration::from_micros(450)).as_ref(), "<1ms");
    assert_eq!(format_duration(Duration::from_millis(18)).as_ref(), "18ms");
    assert_eq!(format_duration(Duration::from_millis(999)).as_ref(), "999ms");
    assert_eq!(format_duration(Duration::from_millis(1_240)).as_ref(), "1.24s");
    assert_eq!(format_duration(Duration::from_millis(14_340)).as_ref(), "14.3s");
    assert_eq!(format_duration(Duration::from_secs(65)).as_ref(), "1m 05s");
    assert_eq!(format_duration(Duration::from_secs(3_725)).as_ref(), "1h 02m");
}

#[test]
fn parse_cwd_from_title_extracts_directory_portion() {
    assert_eq!(
        parse_cwd_from_title(Some("root@web-01: /var/log/nginx")).as_deref(),
        Some("/var/log/nginx")
    );
    assert_eq!(parse_cwd_from_title(Some("~/projects")).as_deref(), Some("~/projects"));
    assert_eq!(parse_cwd_from_title(Some("   ")), None);
    assert_eq!(parse_cwd_from_title(None), None);
}

#[test]
fn extracts_ansi_colored_and_styled_spans_cleanly() {
    let (lines, plain, truncated) = capture_from_bytes(
        b"\x1b[1;32mOK\x1b[0m plain \x1b[38;2;255;128;0;4mwarn\x1b[0m\r\nsecond line\r\n",
        80,
        24,
        false,
    );
    assert!(!truncated);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].text.as_ref(), "OK plain warn");
    assert_eq!(lines[1].text.as_ref(), "second line");
    assert!(lines[1].spans.is_empty(), "纯文本行不该产生额外样式区间");
    assert_eq!(plain.as_ref(), "OK plain warn\nsecond line");

    assert_eq!(lines[0].spans.len(), 2);
    let ok = &lines[0].spans[0];
    assert_eq!(&lines[0].text[ok.range.clone()], "OK");
    assert!(ok.bold);
    assert_eq!(ok.fg, AnsiColor::Named(NamedColor::Green));

    let warn = &lines[0].spans[1];
    assert_eq!(&lines[0].text[warn.range.clone()], "warn");
    assert!(warn.underline);
    assert_eq!(warn.fg, AnsiColor::Spec(Rgb { r: 255, g: 128, b: 0 }));
}

#[test]
fn carriage_return_progress_bar_resolves_to_clean_final_line() {
    let (lines, plain, _) = capture_from_bytes(
        b"Downloading 10%\rDownloading 50%\rDownloading 100%\r\nDone!\r\n",
        80,
        24,
        false,
    );
    assert_eq!(lines.len(), 2);
    assert_eq!(plain.as_ref(), "Downloading 100%\nDone!");
}

#[test]
fn soft_wrapped_lines_rejoin_without_newline_in_plain_output() {
    let long = "a".repeat(25);
    let (lines, plain, _) = capture_from_bytes(long.as_bytes(), 10, 10, false);
    assert_eq!(lines.len(), 3);
    assert!(lines[0].wrapped);
    assert!(lines[1].wrapped);
    assert!(!lines[2].wrapped);
    assert_eq!(plain.as_ref(), long);
}

#[test]
fn empty_output_yields_zero_lines() {
    let (lines, plain, truncated) = capture_from_bytes(b"", 80, 24, false);
    assert!(!truncated);
    assert!(lines.is_empty());
    assert!(plain.is_empty());
}

#[test]
fn output_without_trailing_newline_is_preserved_verbatim() {
    let (lines, plain, _) = capture_from_bytes(b"hello world", 80, 24, false);
    assert_eq!(lines.len(), 1);
    assert_eq!(plain.as_ref(), "hello world");
}

#[test]
fn inverse_video_swaps_fg_and_bg() {
    let (lines, _, _) = capture_from_bytes(b"\x1b[7mREV\x1b[0m", 80, 24, false);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].spans.len(), 1);
    let span = &lines[0].spans[0];
    assert_eq!(span.fg, AnsiColor::Named(NamedColor::Background));
    assert_eq!(span.bg, Some(AnsiColor::Named(NamedColor::Foreground)));
}

#[test]
fn cjk_wide_characters_do_not_duplicate_spacers() {
    let (lines, plain, _) = capture_from_bytes("中文输出 ok\r\n".as_bytes(), 80, 24, false);
    assert_eq!(lines.len(), 1);
    assert_eq!(plain.as_ref(), "中文输出 ok");
}

#[test]
fn live_slice_starts_at_current_prompt_even_on_bottom_row() {
    let mut term = Term::new(Config::default(), &TerminalBounds::default(), VoidListener);
    let mut parser: Processor = Processor::new();
    for line in 0..24 {
        parser.advance(&mut term, b"$ ");
        assert_eq!(compute_live_slice(term.grid(), line, 8), LiveSlice {
            first_line: line,
            rows: 1,
            has_more_above: false,
        });
        parser.advance(&mut term, b"echo old\r\n");
    }
}

#[test]
fn live_slice_tails_long_output_and_clamps_on_ctrl_l() {
    let mut term = Term::new(Config::default(), &TerminalBounds::default(), VoidListener);
    let mut parser: Processor = Processor::new();
    parser.advance(&mut term, &b"line\r\n".repeat(23));
    let slice = compute_live_slice(term.grid(), 2, 10);
    assert_eq!(slice.first_line, 14);
    assert_eq!(slice.rows, 10);
    assert!(slice.has_more_above);

    parser.advance(&mut term, b"\x1b[H\x1b[2J$ ");
    let slice = compute_live_slice(term.grid(), 12, 8);
    assert_eq!(slice.first_line, 0);
    assert_eq!(slice.rows, 1);
}

#[test]
fn live_slice_includes_lines_below_editing_cursor() {
    let mut term = Term::new(Config::default(), &TerminalBounds::default(), VoidListener);
    let mut parser: Processor = Processor::new();
    parser.advance(&mut term, b"old\r\n$ first\r\nsecond\x1b[A");
    assert_eq!(compute_live_slice(term.grid(), 1, 5).rows, 2);
}

#[test]
fn block_truncation_includes_rows_still_on_screen() {
    let bytes = b"row\r\n".repeat(MAX_BLOCK_OUTPUT_LINES + 1);
    let (lines, _, truncated) = capture_from_bytes(&bytes, 10, 24, false);
    assert_eq!(lines.len(), MAX_BLOCK_OUTPUT_LINES);
    assert!(truncated);
}

#[test]
fn combining_characters_preserve_the_following_space() {
    let text = "e\u{301} word";
    let (_, plain, _) = capture_from_bytes(text.as_bytes(), 10, 4, false);
    assert_eq!(plain.as_ref(), text);
}

#[test]
fn soft_wrap_before_a_wide_character_does_not_insert_a_space() {
    let text = "123456789中";
    let (_, plain, _) = capture_from_bytes(text.as_bytes(), 10, 4, false);
    assert_eq!(plain.as_ref(), text);
}
