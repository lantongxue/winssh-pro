use super::*;
use crate::{Emulator, GridPoint, SearchQuery, TerminalBounds};
use alacritty_terminal::{index::Direction, selection::SelectionType};
use gpui_kit::{Entity, TestAppContext, px};

fn terminal(cx: &mut TestAppContext) -> Entity<Emulator> {
    cx.update(gpui_kit::init);
    let emulator = cx.update(Emulator::new_empty);
    emulator.update(cx, |em, cx| em.set_block_mode(true, cx));
    emulator
}

fn row(em: &Emulator, index: usize) -> String {
    let c = em.content();
    c.cells[index * c.columns..(index + 1) * c.columns]
        .iter()
        .map(|cell| cell.character())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[gpui_kit::test]
fn unmarked_echo_folds_in_place_without_touching_history_or_ansi(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output(
            b"user@host:~$ ls\r\n\x1b[31mred\x1b[0m\r\nblue\r\nuser@host:~$ ",
            cx,
        );
        em.snapshot();
        let before = em.text();
        let color = em.content().cells[em.content().columns].foreground();
        let fold = em.content().folds[0];
        assert_eq!(
            (
                fold.row,
                fold.start_row,
                fold.end_row,
                fold.lines,
                fold.collapsed
            ),
            (0, 0, 3, 2, false)
        );
        em.toggle_fold(fold.id, cx);
        em.snapshot();
        assert_eq!(
            (
                em.content().folds[0].start_row,
                em.content().folds[0].end_row
            ),
            (0, 1)
        );
        assert_eq!(row(em, 0), "user@host:~$ ls");
        assert_eq!(row(em, 1), "user@host:~$");
        assert_eq!(em.content().cursor.unwrap().point.line, 1);
        assert_eq!(em.text(), before);
        assert_eq!(
            em.copy_block(fold.id, true, true).as_deref(),
            Some("ls\nred\nblue")
        );
        assert!(em.take_commands().is_empty());
        assert!(em.take_sent_by_test().is_empty());
        em.toggle_fold(fold.id, cx);
        em.snapshot();
        assert_eq!(row(em, 1), "red");
        assert_eq!(em.content().cells[em.content().columns].foreground(), color);
        assert_eq!(em.content().cursor.unwrap().point.line, 3);
    });
}

#[gpui_kit::test]
fn enter_waits_for_remote_echo_and_closing_prompt(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"$ ", cx);
        // SSH 高延迟时 Enter 先于最后几个字符的回显到达。占位终端将 CR 就地回显。
        em.input(b"\r".to_vec(), cx);
        em.write_output(b"$ cat file\r\n# comment\r\n$ example\r\nlast\r\n", cx);
        em.snapshot();
        assert!(em.content().folds.is_empty());
        em.write_output(b"$ ", cx);
        em.snapshot();
        let fold = em.content().folds[0];
        assert_eq!(fold.lines, 3);
        assert_eq!(
            em.copy_block(fold.id, true, false).as_deref(),
            Some("cat file")
        );
    });
}

#[gpui_kit::test]
fn blank_prompts_password_requests_and_no_output_do_not_open_folds(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"Password: ", cx);
        em.input(b"\r".to_vec(), cx);
        em.write_output(b"\r\nwelcome\r\n$ \r\n$ true\r\n$ ", cx);
        em.snapshot();
        assert!(em.content().folds.is_empty());
        assert!(em.take_commands().is_empty());
    });
}

#[gpui_kit::test]
fn enabling_mid_session_indexes_existing_commands_and_preserves_typed_input(
    cx: &mut TestAppContext,
) {
    terminal(cx).update(cx, |em, cx| {
        em.set_block_mode(false, cx);
        em.write_output(
            b"PS C:\\src> dir\r\nfile.txt\r\nPS C:\\src> pwd\r\nC:\\src\r\nPS C:\\src> nex",
            cx,
        );
        let original = em.text();
        em.set_block_mode(true, cx);
        em.fold_all(true, cx);
        em.snapshot();
        assert_eq!(em.content().folds.len(), 2);
        assert_eq!(row(em, 1), "PS C:\\src> pwd");
        assert_eq!(row(em, 2), "PS C:\\src> nex");
        em.set_block_mode(false, cx);
        em.snapshot();
        assert!(em.content().folds.is_empty());
        assert_eq!(row(em, 4), "PS C:\\src> nex");
        assert_eq!(em.text(), original);
    });
}

#[gpui_kit::test]
fn byte_split_chinese_prompts_and_wrapped_commands_survive_reflow(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        let line = format!("echo {}", "abcdefghij".repeat(9));
        let stream = format!("❯ {line}\r\n你好\r\n❯ ");
        for byte in stream.as_bytes() {
            em.write_output(std::slice::from_ref(byte), cx);
        }
        em.snapshot();
        let fold = em.content().folds[0];
        assert_eq!(fold.lines, 1);
        assert_eq!(em.copy_block(fold.id, true, false).as_ref(), Some(&line));
        em.toggle_fold(fold.id, cx);
        let mut bounds = TerminalBounds::default();
        bounds.bounds.size.width = px(320.);
        em.resize(bounds);
        em.snapshot();
        assert!(em.content().folds[0].collapsed);
        assert_eq!(em.copy_block(fold.id, false, true).as_deref(), Some("你好"));
        assert_eq!(em.content().cursor.unwrap().point.line, 3);
    });
}

#[gpui_kit::test]
fn selection_skips_hidden_text_and_maps_drag_end_to_the_real_row(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"$ print\r\nhidden\r\n$ next", cx);
        em.fold_all(true, cx);
        em.start_selection(
            GridPoint::default(),
            Direction::Left,
            SelectionType::Simple,
            cx,
        );
        em.extend_selection(GridPoint { line: 1, column: 5 }, Direction::Right, cx);
        em.snapshot();
        assert_eq!(em.selected_text().as_deref(), Some("$ print\n$ next"));
        assert_eq!(em.content().selection.unwrap().end.line, 1);
        assert!(em.text().contains("hidden"));
    });
}

#[gpui_kit::test]
fn alternate_screen_mouse_reporting_and_search_suspend_folding(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"$ print\r\nhidden\r\n$ ", cx);
        em.fold_all(true, cx);
        em.write_output(b"\x1b[?1049h\x1b[H$ fake\r\noutput\r\n$ ", cx);
        em.snapshot();
        assert!(em.content().folds.is_empty());
        em.write_output(b"\x1b[?1049l\x1b[?1000h", cx);
        em.snapshot();
        assert_eq!(row(em, 1), "hidden");
        em.write_output(b"\x1b[?1000l", cx);
        em.set_search(
            SearchQuery {
                text: "hidden".to_owned(),
                ..Default::default()
            },
            0,
            cx,
        );
        em.snapshot();
        assert_eq!(em.search().unwrap().total(), 1);
        assert_eq!(row(em, 1), "hidden");
        em.close_search(cx);
        em.snapshot();
        assert!(em.content().folds[0].collapsed);
        assert_eq!(row(em, 1), "$");
    });
}

#[gpui_kit::test]
fn folding_long_output_keeps_header_reachable_and_scroll_offsets_consistent(
    cx: &mut TestAppContext,
) {
    terminal(cx).update(cx, |em, cx| {
        let transcript = format!(
            "{}$ long\r\n{}$ \r\n{}",
            "earlier\r\n".repeat(30),
            "data\r\n".repeat(80),
            "later\r\n".repeat(30)
        );
        em.write_output(transcript.as_bytes(), cx);
        // 后面还有 31 行，折叠长输出后仍有足够内容保持原来的滚动位置。
        em.scroll_to(91, cx);
        em.snapshot();
        let fold = em.content().folds[0];
        assert_eq!(fold.row, 2);
        em.toggle_fold(fold.id, cx);
        em.snapshot();
        assert_eq!(em.scrollback().unwrap().history, 39);
        assert_eq!(em.scrollback().unwrap().display_offset, 11);
        assert_eq!(row(em, 2), "$ long");
        assert_eq!(row(em, 3), "$");
        em.toggle_fold(fold.id, cx);
        em.snapshot();
        assert_eq!(row(em, 2), "$ long");
        assert_eq!(row(em, 3), "data");
        assert_eq!(em.scrollback().unwrap().display_offset, 91);
    });
}

#[gpui_kit::test]
fn output_keeps_its_highlight_when_command_prompt_is_scrolled_above_view(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        let transcript = format!(
            "{}$ long\r\n{}$ \r\n{}",
            "earlier\r\n".repeat(30),
            "data\r\n".repeat(80),
            "later\r\n".repeat(30)
        );
        em.write_output(transcript.as_bytes(), cx);
        // 命令提示符已滚出视口，但中段输出仍在屏幕上，背景区域不能随箭头一起消失。
        em.scroll_to(70, cx);
        em.snapshot();
        let fold = em.content().folds[0];
        assert_eq!(fold.arrow_row, None);
        assert_eq!(fold.start_row, 0);
        assert!(fold.end_row > fold.start_row);
    });
}

#[gpui_kit::test]
fn saturated_scrollback_rebases_headers_and_clear_discards_them(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output("\r\n".repeat(10_100).as_bytes(), cx);
        em.write_output(b"$ echo new\r\nnew\r\n$ ", cx);
        em.snapshot();
        let fold = em.content().folds[0];
        em.toggle_fold(fold.id, cx);
        em.write_output(b"echo later\r\nlater\r\n$ ", cx);
        em.snapshot();
        assert_eq!(em.content().folds.len(), 2);
        assert_eq!(
            em.copy_block(fold.id, true, true).as_deref(),
            Some("echo new\nnew")
        );
        assert!(em.content().folds[0].collapsed);
        em.clear(cx);
        em.snapshot();
        assert!(em.content().folds.is_empty());
        assert!(em.copy_block(fold.id, true, true).is_none());
    });
}

#[gpui_kit::test]
fn prompt_like_output_split_across_packets_is_kept_in_the_same_fold(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"$ cat example", cx);
        em.input(b"\r".to_vec(), cx);
        // SSH 分包恰好截在分隔符后，下一包才能看出这是输出中的示例命令。
        em.write_output(b"\nfirst\r\n$ ", cx);
        em.write_output(b"example\r\nlast\r\n$ ", cx);
        em.snapshot();
        assert_eq!(em.content().folds.len(), 1);
        assert_eq!(em.content().folds[0].lines, 3);
    });
}

#[gpui_kit::test]
fn terminal_reset_and_redraw_in_one_packet_invalidates_old_folds(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"$ print\r\nhidden\r\n$ ", cx);
        em.fold_all(true, cx);
        em.write_output(b"\x1bcnew\r\nvisible\r\nnext\r\n", cx);
        em.snapshot();
        assert!(em.content().folds.is_empty());
        assert_eq!(row(em, 1), "visible");
    });
}

#[gpui_kit::test]
fn a_long_session_retains_only_the_newest_fold_anchors(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        let transcript = format!(
            "{}$ ",
            "$ echo example\r\nexample\r\n".repeat(MAX_BLOCKS + 1)
        );
        em.write_output(transcript.as_bytes(), cx);
        em.fold_all(true, cx);
        assert_eq!(
            em.scrollback().unwrap().history,
            MAX_BLOCKS + 3 - em.bounds().num_lines()
        );
        em.scroll_to(usize::MAX, cx);
        em.snapshot();
        assert_eq!(row(em, 1), "example");
        assert_eq!(em.content().folds[0].row, 2);
    });
}

#[gpui_kit::test]
fn wrapped_command_header_spans_all_header_rows_and_tracks_clipping(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        let long_cmd = format!("echo {}", "abcdefghij".repeat(9));
        let transcript = format!(
            "{}$ {long_cmd}\r\n{}$ ",
            "pre\r\n".repeat(4),
            "out\r\n".repeat(30)
        );
        em.write_output(transcript.as_bytes(), cx);
        // 滚到命令提示符可见：命令在 80 列里软换行占两行，header_end_row 覆盖完整两行，底边超出视口。
        em.scroll_to(14, cx);
        em.snapshot();
        let fold = em.content().folds[0];
        assert!(fold.arrow_row.is_some());
        assert_eq!(fold.header_end_row - fold.start_row, 2);
        assert!(!fold.clipped_top);
        assert!(fold.clipped_bottom);
        assert_eq!(
            em.block_command_preview(fold.id).as_deref(),
            Some(long_cmd.as_str())
        );

        // 继续贴底：命令行滚出视口上沿，header_end_row 退回 start_row 且 clipped_top 为真。
        em.scroll_to(0, cx);
        em.snapshot();
        let fold = em.content().folds[0];
        assert_eq!(fold.arrow_row, None);
        assert_eq!(fold.header_end_row, fold.start_row);
        assert!(fold.clipped_top);
        assert!(!fold.clipped_bottom);

        // 点击吸顶条「定位顶部」应把命令提示符带回视口第一行。
        em.scroll_to_block(fold.id, cx);
        em.snapshot();
        let fold = em.content().folds[0];
        assert_eq!(fold.arrow_row, Some(0));
        assert!(!fold.clipped_top);
    });
}

#[gpui_kit::test]
fn running_command_is_reported_until_closing_prompt_arrives(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"$ ", cx);
        em.write_output(b"sleep 5", cx);
        em.input(b"\r".to_vec(), cx);
        em.write_output(b"\r\nworking...\r\n", cx);
        em.snapshot();
        let running = em
            .content()
            .running_fold
            .expect("提交后的命令应标记为运行中");
        assert_eq!(running.start_row, 0);
        assert_eq!(running.header_end_row, 1);
        assert!(running.end_row >= 2);
        assert_eq!(em.block_counts(), (0, 0));

        // 下一条提示符到达后收敛为已完成块，running_fold 清空。
        em.write_output(b"$ ", cx);
        em.snapshot();
        assert!(em.content().running_fold.is_none());
        assert_eq!(em.block_counts(), (1, 0));
        let id = em.content().folds[0].id;
        em.toggle_fold(id, cx);
        assert_eq!(em.block_counts(), (1, 1));
    });
}
