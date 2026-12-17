use super::*;

#[test]
fn attach_command_creates_or_reuses_the_named_session() {
    let command = attach_command("winssh-host-123");
    assert_eq!(command, "tmux new-session -A -s 'winssh-host-123'");
    assert!(!command.contains("; rm"));
}

#[test]
fn shell_quote_escapes_single_quotes() {
    assert_eq!(shell_quote("a'b"), "'a'\"'\"'b'");
}

#[test]
fn parses_attached_and_detached_sessions_with_their_run_time() {
    let now = 1_000_000;
    let output = concat!(
        "1|999180|项目编译\n",
        "0|741400|日常开发\n",
        "2|997000|日志观察\n",
    );

    assert_eq!(
        parse_sessions(output, now),
        vec![
            PersistentSession {
                name: "日志观察".into(),
                attached: 2,
                age_secs: 3_000,
            },
            PersistentSession {
                name: "项目编译".into(),
                attached: 1,
                age_secs: 820,
            },
            PersistentSession {
                name: "日常开发".into(),
                attached: 0,
                age_secs: 258_600,
            },
        ]
    );
}

#[test]
fn malformed_or_future_timestamp_lines_do_not_break_the_list() {
    let sessions = parse_sessions(
        "not-a-number|9|skip\n0|1000005|未来\n1|1000001|较早\n",
        1_000_002,
    );

    assert_eq!(
        sessions,
        vec![
            PersistentSession {
                name: "较早".into(),
                attached: 1,
                age_secs: 1,
            },
            PersistentSession {
                name: "未来".into(),
                attached: 0,
                age_secs: 0,
            },
        ]
    );
}

#[test]
fn session_name_validation_rejects_tmux_target_separators_and_keeps_unicode() {
    assert_eq!(validate_session_name("  项目编译  "), Ok("项目编译"));
    assert_eq!(validate_session_name("   "), Err(SessionNameError::Empty));
    assert_eq!(
        validate_session_name("prod:1"),
        Err(SessionNameError::ReservedCharacter)
    );
    assert_eq!(
        validate_session_name("prod.1"),
        Err(SessionNameError::ReservedCharacter)
    );
}

#[test]
fn list_sessions_distinguishes_a_missing_tmux_binary() {
    winssh_db::runtime().block_on(async {
        let (handle, _) = crate::exec::fake::connect(NO_TMUX_MARKER, "", true).await;
        assert_eq!(
            list_sessions(&handle).await.expect("exec 通道应成功"),
            SessionList::MissingTmux
        );
    });
}

#[test]
fn list_sessions_returns_parsed_rows_from_the_remote_output() {
    winssh_db::runtime().block_on(async {
        let (handle, seen) = crate::exec::fake::connect("0|1|日常开发 | api\n", "", true).await;
        let SessionList::Ready(sessions) = list_sessions(&handle).await.expect("列表应成功")
        else {
            panic!("远端输出了会话，不应报告缺少 tmux");
        };
        // 菜单漏掉刚创建的会话：C locale 下默认的 tmux 把制表符和中文转成了下划线。
        assert!(seen.script().contains(
            "tmux -u list-sessions -F '#{session_attached}|#{session_created}|#{session_name}'"
        ));
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].name, "日常开发 | api");
        assert_eq!(sessions[0].attached, 0);
    });
}

#[test]
fn unreadable_rows_are_not_reported_as_an_empty_server() {
    winssh_db::runtime().block_on(async {
        let (handle, _) = crate::exec::fake::connect("1_1797489758_build\n", "", true).await;
        assert!(list_sessions(&handle).await.is_err());
    });
}

#[test]
fn no_tmux_server_means_an_empty_list() {
    winssh_db::runtime().block_on(async {
        let (handle, _) = crate::exec::fake::connect(NO_SESSIONS_MARKER, "", true).await;
        assert_eq!(
            list_sessions(&handle).await.unwrap(),
            SessionList::Ready(vec![])
        );
    });
}

/// Ubuntu 24.04 / tmux 3.4 上旧脚本会把两条记录都丢掉。假 sshd 不执行脚本，
/// 因此另用一台隔离的本机 tmux 验证实际输出，Windows 上通过 WSL 运行。
#[test]
#[ignore = "需要 tmux，Windows 需用 WSL_TEST_DISTRO 指定发行版"]
fn real_tmux_lists_new_sessions_in_c_locale() {
    use std::process::Command;

    #[cfg(windows)]
    let mut shell = {
        let distro = std::env::var("WSL_TEST_DISTRO").expect("指定安装了 tmux 的 WSL 发行版");
        let mut cmd = Command::new("wsl.exe");
        cmd.args(["-d", &distro, "--exec", "/bin/sh"]);
        cmd
    };
    #[cfg(not(windows))]
    let mut shell = Command::new("/bin/sh");

    let script = format!(
        r#"unset TMUX
TMUX_TMPDIR=$(mktemp -d /tmp/winssh-tmux.XXXXXXXX) || exit 1
export TMUX_TMPDIR
dir="$TMUX_TMPDIR/tmux-$(id -u)"
trap '
  tmux -S "$dir/default" kill-server 2>/dev/null
  for i in 1 2 3 4 5; do
    [ -S "$dir/default" ] || break
    sleep 0.1
  done
  rmdir "$dir" "$TMUX_TMPDIR"
' EXIT
tmux -f /dev/null new-session -d -s '项目编译 | api' 'sleep 15' || exit 1
tmux new-session -d -s 'build one' 'sleep 15' || exit 1
{}"#,
        list_script()
    );
    let output = shell.args(["-c", &script]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let sessions = parse_sessions(&stdout, unix_now());
    assert_eq!(sessions.len(), 2, "tmux 返回了 {stdout:?}");
    assert!(sessions.iter().any(|s| s.name == "项目编译 | api"));
    assert!(sessions.iter().any(|s| s.name == "build one"));
}
