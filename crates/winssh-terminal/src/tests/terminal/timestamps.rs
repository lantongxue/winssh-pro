use super::*;
use crate::{Emulator, TerminalBounds, shell_integration};
use gpui_kit::{Entity, TestAppContext, px};

fn terminal(cx: &mut TestAppContext) -> Entity<Emulator> {
    cx.update(gpui_kit::init);
    let emulator = cx.update(Emulator::new_empty);
    emulator.update(cx, |em, cx| em.set_command_timestamps(true, cx));
    emulator
}

#[test]
fn decode_defaults_to_enabled_and_honors_false() {
    let _guard = exclusive_for_test();
    assert!(global());
    assert!(decode(""));
    assert!(decode("true"));
    assert!(decode("garbage"));
    assert!(!decode("false"));
    assert!(!decode("  false  "));

    set_global(false);
    assert!(!global());
    assert_eq!(encode(false), "false");
    assert_eq!(encode(true), "true");
}

#[test]
fn format_duration_covers_ms_seconds_minutes_and_hours() {
    assert_eq!(format_duration(0), "0ms");
    assert_eq!(format_duration(18), "18ms");
    assert_eq!(format_duration(999), "999ms");
    assert_eq!(format_duration(1_000), "1.00s");
    assert_eq!(format_duration(4_820), "4.82s");
    assert_eq!(format_duration(14_200), "14.2s");
    assert_eq!(format_duration(138_000), "2m 18s");
    assert_eq!(format_duration(3_912_000), "1h 05m 12s");
}

#[test]
fn format_hms_and_date_time_produce_fixed_width_strings() {
    let ts_ms = 1_766_650_092_000_i64;
    let hms = format_hms(ts_ms);
    let full = format_date_time(ts_ms);
    assert_eq!(hms.len(), 8);
    assert_eq!(&hms[2..3], ":");
    assert_eq!(&hms[5..6], ":");
    assert_eq!(full.len(), 19);
    assert!(full.ends_with(&hms));
}

#[test]
fn compact_command_preview_collapses_whitespace_and_truncates_utf8() {
    assert_eq!(
        compact_command_preview("  rsync   -avz\t /src  /dst  ").as_ref(),
        "rsync -avz /src /dst"
    );
    let long = "echo ".to_owned() + &"中文测试".repeat(30);
    let preview = compact_command_preview(&long);
    assert!(preview.ends_with('…'));
    assert!(preview.chars().count() <= PREVIEW_MAX_CHARS + 1);
}

#[test]
fn prompts_compatible_allows_sudo_dollar_hash_transition_and_rejects_bare_comments() {
    assert!(prompts_compatible(('$', false), ('$', false)));
    assert!(prompts_compatible(('$', false), ('#', false)));
    assert!(prompts_compatible(('#', false), ('$', false)));
    // 日志中的裸 `# 注释` 不能提前终结带主机前缀的提示符命令。
    assert!(!prompts_compatible(('#', false), ('#', true)));
    assert!(!prompts_compatible(('$', false), ('$', true)));
    assert!(prompts_compatible(('$', true), ('$', true)));
}

#[test]
fn extract_inline_submitted_command_accepts_plain_line_and_rejects_escape_sequences() {
    assert_eq!(extract_inline_submitted_command(b"df -h\n"), Some("df -h"));
    assert_eq!(
        extract_inline_submitted_command(b"  ls -la \r\n"),
        Some("ls -la")
    );
    assert_eq!(extract_inline_submitted_command(b"\r"), None);
    assert_eq!(extract_inline_submitted_command(b"\x1b[200~ls\x1b[201~"), None);
}

#[gpui_kit::test]
fn local_echo_tracks_command_start_and_finishes_on_next_prompt(cx: &mut TestAppContext) {
    let _guard = exclusive_for_test();
    terminal(cx).update(cx, |em, cx| {
        em.write_output(
            b"Last login: Thu Dec 24 12:05:41 2026 from 106.84.230.39\r\nroot@hosu5pdvj03jgv:~# btop -lc",
            cx,
        );
        em.snapshot();
        // 登录横幅和尚未回车的编辑行都不打时间戳。
        assert!(em.content().timestamps.is_empty());

        // 用户按回车提交 `btop -lc`。
        em.input(b"\r".as_slice(), cx);
        em.snapshot();
        assert_eq!(em.content().timestamps.len(), 1);
        let running = &em.content().timestamps[0];
        assert_eq!(running.row, 1);
        assert!(running.running);
        assert_eq!(running.command.as_ref(), "btop -lc");

        // 进入 `btop` 备用屏：时间槽自动隐藏。
        em.write_output(b"\r\n\x1b[?1049hCPU 12%", cx);
        em.snapshot();
        assert!(em.in_alt_screen());
        assert!(em.content().timestamps.is_empty());

        // 退出 `btop` 回到主屏并出现下一条空提示符：原命令结算完成，新提示符无时间戳。
        em.write_output(b"\x1b[?1049lroot@hosu5pdvj03jgv:~# ", cx);
        em.snapshot();
        assert!(!em.in_alt_screen());
        assert_eq!(em.content().timestamps.len(), 1);
        let done = &em.content().timestamps[0];
        assert_eq!(done.row, 1);
        assert!(!done.running);
        assert!(done.ended_at_ms.is_some());
        assert_eq!(done.exit_code, None);
    });
}

#[gpui_kit::test]
fn empty_enter_and_shell_integration_guard_are_not_timestamped(cx: &mut TestAppContext) {
    let _guard = exclusive_for_test();
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"root@box:~# ", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\nroot@box:~# ", cx);
        // 内部注入脚本含 `WINSSH_OSC133` 门闩，不应记成用户命令。
        let inject = format!("{}\n", shell_integration::SCRIPT);
        em.input(inject.into_bytes(), cx);
        em.snapshot();
        assert!(em.content().timestamps.is_empty());
    });
}

#[gpui_kit::test]
fn osc133_upgrades_submitted_command_with_exact_exit_code_without_duplication(
    cx: &mut TestAppContext,
) {
    let _guard = exclusive_for_test();
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"\x1b]133;A\x07root@box:~# \x1b]133;B\x07systemctl reload nginx", cx);
        // 回车先经 `on_input` 建出运行中记录。
        em.input(b"\r".as_slice(), cx);
        // 对端紧接着发出 OSC 133;C、错误输出和 OSC 133;D;1。
        em.write_output(
            b"\r\n\x1b]133;C\x07nginx.service is not active\r\n\x1b]133;D;1\x07\x1b]133;A\x07root@box:~# \x1b]133;B\x07",
            cx,
        );
        em.snapshot();

        assert_eq!(em.content().timestamps.len(), 1);
        let ts = &em.content().timestamps[0];
        assert_eq!(ts.row, 0);
        assert!(!ts.running);
        assert!(ts.failed());
        assert_eq!(ts.exit_code, Some(1));
        assert_eq!(ts.command.as_ref(), "systemctl reload nginx");
    });
}

#[gpui_kit::test]
fn inline_snippet_submission_records_timestamp_before_remote_echo(cx: &mut TestAppContext) {
    let _guard = exclusive_for_test();
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"root@box:~# ", cx);
        em.input(b"df -h /\n".as_slice(), cx);
        em.snapshot();
        assert_eq!(em.content().timestamps.len(), 1);
        assert_eq!(em.content().timestamps[0].row, 0);
        assert_eq!(em.content().timestamps[0].command.as_ref(), "df -h /");
        assert!(em.content().timestamps[0].running);
    });
}

#[gpui_kit::test]
fn toggling_display_off_still_preserves_history_when_re_enabled(cx: &mut TestAppContext) {
    let _guard = exclusive_for_test();
    terminal(cx).update(cx, |em, cx| {
        em.set_command_timestamps(false, cx);
        em.write_output(b"root@box:~# uptime", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\n 16:10:00 up 5 days\r\nroot@box:~# ", cx);
        em.snapshot();
        assert!(em.content().timestamps.is_empty());

        // 随时重新打开显示，先前跑过的命令时间立刻浮现。
        em.set_command_timestamps(true, cx);
        em.snapshot();
        assert_eq!(em.content().timestamps.len(), 1);
        assert_eq!(em.content().timestamps[0].row, 0);
        assert_eq!(em.content().timestamps[0].command.as_ref(), "uptime");
        assert!(!em.content().timestamps[0].running);
    });
}

#[gpui_kit::test]
fn sudo_prompt_transition_still_finishes_running_command(cx: &mut TestAppContext) {
    let _guard = exclusive_for_test();
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"alice@box:~$ sudo -i", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\nroot@box:~# ", cx);
        em.snapshot();
        assert_eq!(em.content().timestamps.len(), 1);
        assert!(!em.content().timestamps[0].running);
    });
}

#[gpui_kit::test]
fn clear_and_block_collapse_keep_timestamp_rows_aligned(cx: &mut TestAppContext) {
    let _guard = exclusive_for_test();
    terminal(cx).update(cx, |em, cx| {
        em.set_block_mode(true, cx);
        em.write_output(b"root@box:~# seq 1 3", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\n1\r\n2\r\n3\r\nroot@box:~# pwd", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\n/root\r\nroot@box:~# ", cx);
        em.snapshot();
        assert_eq!(em.content().timestamps.len(), 2);
        assert_eq!(em.content().timestamps[0].row, 0);
        assert_eq!(em.content().timestamps[1].row, 4);

        // 折叠第一条命令的 3 行输出：第二条命令时间戳自动跟着上移到第 1 行。
        let first_block_id = em.content().folds[0].id;
        em.toggle_fold(first_block_id, cx);
        em.snapshot();
        assert_eq!(em.content().timestamps[0].row, 0);
        assert_eq!(em.content().timestamps[1].row, 1);

        // 清屏后旧时间戳一并清除。
        em.clear(cx);
        em.snapshot();
        assert!(em.content().timestamps.is_empty());
    });
}

#[gpui_kit::test]
fn alt_screen_resize_round_trip_keeps_anchors_aligned(cx: &mut TestAppContext) {
    let _guard = exclusive_for_test();
    terminal(cx).update(cx, |em, cx| {
        let narrow = TerminalBounds::new(
            px(18.),
            px(8.),
            gpui_kit::Bounds::new(gpui_kit::point(px(0.), px(0.)), gpui_kit::size(px(320.), px(360.))),
        );
        let wide = TerminalBounds::new(
            px(18.),
            px(8.),
            gpui_kit::Bounds::new(gpui_kit::point(px(0.), px(0.)), gpui_kit::size(px(400.), px(360.))),
        );
        em.resize(narrow);
        em.write_output(b"root@box:~# echo a-fairly-long-command-that-wraps-at-40-cols", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\nok\r\nroot@box:~# btop -lc", cx);
        em.input(b"\r".as_slice(), cx);
        em.snapshot();
        let row_before_btop = em.content().timestamps[1].row;

        // 进 btop 备用屏并模拟时间槽收起导致的宽度扩大，再退出恢复窄宽。
        em.write_output(b"\r\n\x1b[?1049hbtop", cx);
        em.resize(wide);
        em.write_output(b"\x1b[?1049lroot@box:~# ", cx);
        em.resize(narrow);
        em.snapshot();

        assert_eq!(em.content().timestamps.len(), 2);
        assert_eq!(em.content().timestamps[1].row, row_before_btop);
        assert!(!em.content().timestamps[1].running);
    });
}
