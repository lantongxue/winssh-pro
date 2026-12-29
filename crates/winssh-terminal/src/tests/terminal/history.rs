use super::*;
use crate::{Emulator, EmulatorEvent, TerminalBounds};
use gpui_kit::{Entity, TestAppContext, px};
use std::{cell::Cell, rc::Rc};

fn terminal(cx: &mut TestAppContext) -> Entity<Emulator> {
    cx.update(gpui_kit::init);
    cx.update(Emulator::new_empty)
}

#[test]
fn extract_submitted_lines_filters_escape_and_control_sequences() {
    assert_eq!(extract_submitted_lines(b"\r"), Vec::<&str>::new());
    assert_eq!(extract_submitted_lines(b"  \r\n "), Vec::<&str>::new());
    assert_eq!(extract_submitted_lines(b"df -h\n"), vec!["df -h"]);
    assert_eq!(
        extract_submitted_lines(b"cd /srv/app\r\ndocker compose up -d\r\n"),
        vec!["cd /srv/app", "docker compose up -d"]
    );
    assert_eq!(
        extract_submitted_lines(b"\x1b[200~ls -la\x1b[201~"),
        Vec::<&str>::new()
    );
    assert_eq!(extract_submitted_lines(b"ls\x03\n"), Vec::<&str>::new());
}

/// 裸连无 OSC 标记的 shell：常规输入 + 回车在回显换行后立刻记入历史并触发事件。
#[gpui_kit::test]
fn plain_shell_records_command_without_osc_marks(cx: &mut TestAppContext) {
    let em = terminal(cx);
    let events = Rc::new(Cell::new(0usize));
    let seen = events.clone();
    let _sub = cx.update(|cx| {
        cx.subscribe(&em, move |_, event: &EmulatorEvent, _| {
            if matches!(event, EmulatorEvent::CommandRecorded) {
                seen.set(seen.get() + 1);
            }
        })
    });

    em.update(cx, |em, cx| {
        em.write_output(
            b"\x1b[32mroot@web-01\x1b[0m:\x1b[34m~\x1b[0m# systemctl status nginx",
            cx,
        );
        em.input(b"\r".as_slice(), cx);
        // 还没回显换行时先等一等（防高延迟丢尾字）。
        assert!(em.take_commands().is_empty());

        em.write_output(b"\r\nactive (running)\r\nroot@web-01:~# ", cx);
        let runs = em.take_commands();
        assert_eq!(
            runs,
            vec![CommandRun {
                command: "systemctl status nginx".into(),
            }]
        );
    });
    assert_eq!(events.get(), 1);
}

fn offline_screen() -> (Screen, alacritty_terminal::vte::ansi::Processor) {
    use alacritty_terminal::term::{Config, Term};
    use futures::channel::mpsc;

    let (tx, _rx) = mpsc::unbounded();
    let bounds = TerminalBounds::default();
    let term = Term::new(Config::default(), &bounds, crate::emulator::EventProxy(tx));
    (term, alacritty_terminal::vte::ansi::Processor::new())
}

/// 高延迟 SSH（无本地回显）：按下回车时最后几个字符尚未回显，等远端回显补齐并换行后
/// 再读屏可拿到完整命令。
#[test]
fn high_latency_echo_records_complete_command_after_newline() {
    let (mut term, mut parser) = offline_screen();
    let mut tracker = CommandHistoryTracker::default();
    let mut recorded = Vec::new();

    parser.advance(&mut term, b"ubuntu@srv:~$ cat fi");
    // 真实 SSH 下按回车只记录待定锚点，不在本地提前把光标移回列 0。
    assert!(!tracker.on_input(&term, b"\r", &mut recorded));
    assert!(recorded.is_empty());

    // 远端补齐剩余字符后再回显换行。
    parser.advance(&mut term, b"le.log\r\nline1\r\nubuntu@srv:~$ ");
    tracker.sync(&term, false, &mut recorded);
    assert_eq!(
        recorded,
        vec![CommandRun {
            command: "cat file.log".into(),
        }]
    );
}

/// 盲打极快时按回车那一刻屏幕只到空提示符，回显到达后仍能完整记录；真正的空回车则丢弃。
#[gpui_kit::test]
fn fast_typing_on_empty_prompt_records_after_echo_while_bare_enter_is_dropped(
    cx: &mut TestAppContext,
) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"$ ", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"$ uptime\r\n 10:00 up 1 day\r\n$ ", cx);
        assert_eq!(
            em.take_commands(),
            vec![CommandRun {
                command: "uptime".into(),
            }]
        );

        // 真正的空回车不记。
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\n$ ", cx);
        assert!(em.take_commands().is_empty());
    });
}

/// 长命令跨软换行、以及把光标移回第一行中间按回车，都能完整拼回整条命令。
#[gpui_kit::test]
fn wrapped_long_command_comes_back_whole(cx: &mut TestAppContext) {
    let long = "echo ".to_owned() + &"x".repeat(100);
    terminal(cx).update(cx, |em, cx| {
        em.write_output(format!("$ {long}").as_bytes(), cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\nok\r\n$ ", cx);
        assert_eq!(em.take_commands(), vec![CommandRun { command: long }]);
    });
}

/// 命令输出里的伪提示符、Ctrl+C 取消行、密码提示、REPL 与备用屏内回车绝不进入历史。
#[gpui_kit::test]
fn ignores_output_prompts_ctrl_c_passwords_repl_and_alt_screen(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        // 1. 纯输出里的 `$ example` 不记。
        em.write_output(b"$ ls\r\n$ fake\r\n", cx);
        assert!(em.take_commands().is_empty());

        // 2. Ctrl+C 取消的编辑行不记。
        em.write_output(b"root@box:~# rm -rf /tmp/oops", cx);
        em.input(b"\x03".as_slice(), cx);
        em.write_output(b"^C\r\n", cx);
        assert!(em.take_commands().is_empty());

        // 3. 密码提示与 REPL 不记。
        em.write_output(b"[sudo] password for alice: ", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\nmysql> select 1", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\n>>> print(1)", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\n> continuation", cx);
        em.input(b"\r".as_slice(), cx);
        assert!(em.take_commands().is_empty());

        // 4. 备用屏（vim / btop）里的回车不记。
        em.write_output(b"\x1b[?1049h$ inside-vim", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\nnext\x1b[?1049l", cx);
        assert!(em.take_commands().is_empty());
    });
}

/// 括号粘贴本身不触发记录；用户再按回车时才记下来。
#[gpui_kit::test]
fn bracketed_paste_waits_for_enter(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"\x1b[?2004hroot@box:~# ", cx);
        em.snapshot();
        // `Transport::None` 会直接把括号粘贴正文回显到屏幕，但因为以 `ESC [ 201 ~`
        // 结尾而非回车，不应提前记入历史。
        em.paste("docker ps -a", cx);
        assert!(em.take_commands().is_empty());

        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\nCONTAINER ID\r\nroot@box:~# ", cx);
        assert_eq!(
            em.take_commands(),
            vec![CommandRun {
                command: "docker ps -a".into(),
            }]
        );
    });
}

/// 启动全屏程序（vim/btop 立即进入备用屏）、执行清屏（clear）、以及 exit 立即断链都能记下来。
#[gpui_kit::test]
fn records_fullscreen_clear_and_exit_commands(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        // 1. 进入备用屏（同包切屏）。
        em.write_output(b"root@box:~# btop -lc", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\n\x1b[?1049hCPU 5%", cx);
        assert_eq!(
            em.take_commands(),
            vec![CommandRun {
                command: "btop -lc".into(),
            }]
        );

        // 2. 退回主屏后执行 clear（CSI 2 J 清全屏，即便本来就在第 0 行也能结算）。
        em.write_output(b"\x1b[?1049l\x1b[H\x1b[2Jroot@box:~# clear", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(b"\r\n\x1b[H\x1b[2Jroot@box:~# ", cx);
        assert_eq!(
            em.take_commands(),
            vec![CommandRun {
                command: "clear".into(),
            }]
        );

        // 3. exit 导致会话直接结束，未等到新提示符也在 mark_exited 时结算。
        em.write_output(b"exit", cx);
        em.input(b"\r".as_slice(), cx);
        em.mark_exited(cx);
        em.mark_exited(cx);
        assert_eq!(
            em.take_commands(),
            vec![CommandRun {
                command: "exit".into(),
            }]
        );
    });
}

/// 点击历史或命令片段（整行发送）能记录单行与多行命令，且支持已敲前缀拼合。
#[gpui_kit::test]
fn inline_send_line_records_single_and_multi_line_commands(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        // 单行内联发送（如点击历史或命令片段）。
        em.write_output(b"root@box:~# ", cx);
        em.input(b"df -h /\n".as_slice(), cx);
        em.write_output(b"Filesystem\r\nroot@box:~# ", cx);
        assert_eq!(
            em.take_commands(),
            vec![CommandRun {
                command: "df -h /".into(),
            }]
        );

        // 多行命令片段顺序落账。
        em.input(b"cd /opt/app\ndocker compose pull\n".as_slice(), cx);
        assert_eq!(
            em.take_commands(),
            vec![
                CommandRun {
                    command: "cd /opt/app".into(),
                },
                CommandRun {
                    command: "docker compose pull".into(),
                },
            ]
        );
    });
}

/// `zsh-autosuggestions`（无本地回显）：按回车后对端用 `CSI K` 擦除光标后的灰色建议
/// 再换行，只记录真正执行的命令。
#[test]
fn autosuggestion_erased_on_enter_is_not_recorded() {
    let (mut term, mut parser) = offline_screen();
    let mut tracker = CommandHistoryTracker::default();
    let mut recorded = Vec::new();

    // 屏幕上是 `➜  ~ git status --short`，光标停在 `git` 后（左移 14 列）。
    parser.advance(&mut term, b"\xe2\x9e\x9c  ~ git status --short\x1b[14D");
    assert!(!tracker.on_input(&term, b"\r", &mut recorded));

    // 远端 zsh 在回车时擦除光标后的灰字建议并换行执行 `git`。
    parser.advance(&mut term, b"\x1b[K\r\nusage: git ...\r\n\xe2\x9e\x9c  ~ ");
    tracker.sync(&term, false, &mut recorded);
    assert_eq!(
        recorded,
        vec![CommandRun {
            command: "git".into(),
        }]
    );
}

/// 对端本身带着原生 OSC 133 标记时，命令历史仍走纯本地采集、只记一次不重复。
#[gpui_kit::test]
fn native_osc133_stream_records_once_via_local_tracker(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"\x1b]133;A\x07$ \x1b]133;B\x07ls -al", cx);
        em.input(b"\r".as_slice(), cx);
        em.write_output(
            b"\r\n\x1b]133;C\x07total 0\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07",
            cx,
        );
        assert_eq!(
            em.take_commands(),
            vec![CommandRun {
                command: "ls -al".into(),
            }]
        );
    });
}

/// 巨量输出一瞬间挤爆回卷区或在等待回显期间改宽窗口，命令都不会丢失。
#[gpui_kit::test]
fn huge_output_and_resize_preserve_pending_command(cx: &mut TestAppContext) {
    terminal(cx).update(cx, |em, cx| {
        em.write_output(b"$ seq 1 20000", cx);
        em.input(b"\r".as_slice(), cx);
        let mut bounds = TerminalBounds::default();
        bounds.bounds.size.width = px(320.);
        em.resize(bounds);
        let flood = format!("\r\n{}$ ", "line\r\n".repeat(12_000));
        em.write_output(flood.as_bytes(), cx);
        assert_eq!(
            em.take_commands(),
            vec![CommandRun {
                command: "seq 1 20000".into(),
            }]
        );
    });
}
