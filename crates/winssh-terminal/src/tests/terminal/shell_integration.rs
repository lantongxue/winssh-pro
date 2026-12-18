    use super::*;
    use std::process::Command;

    /// 送进去的必须是**一行**：调用方在末尾补一个回车就当成一条命令跑。
    /// 里头混进换行的话，对端会把它拆成几条，而中间那几条多半不成句。
    #[test]
    fn the_script_is_a_single_line() {
        assert!(!SCRIPT.contains('\n'));
        assert!(!SCRIPT.contains('\r'));
    }

    /// 四个标记一个都不能少 —— 少 `B` 就不知道提示符停在哪一列，少 `C`
    /// 就不知道命令什么时候开跑，两者缺一条命令都刮不出来。
    #[test]
    fn all_four_marks_are_armed() {
        for mark in ["133;A", "133;B", "133;C", "133;D"] {
            assert!(SCRIPT.contains(mark), "{mark} 没装");
        }
    }

    /// 两档 shell 都要认，而且要有门闩。
    #[test]
    fn both_shells_are_covered_and_guarded() {
        assert!(SCRIPT.contains("BASH_VERSION"));
        assert!(SCRIPT.contains("ZSH_VERSION"));
    }

    /// [`GUARD`] 是另写的一份字面量（`concat!` 不吃常量），两处对不上的话
    /// 门闩失灵不说，命令历史还会把注入那一行当成用户敲的记下来。
    #[test]
    fn the_guard_name_matches_the_script() {
        assert!(SCRIPT.contains(GUARD));
    }

    /// 本机上有哪个 shell 就拿哪个做语法检查（`-n` 只解析不执行）。
    ///
    /// 装不到就跳过：这一行是送去**远端**跑的，本机有没有 bash 不影响功能，
    /// 为它把整条测试判红只会让 Windows 上的 CI 常年是红的。
    fn syntax_check(shell: &str) {
        let Ok(output) = Command::new(shell).arg("-n").arg("-c").arg(SCRIPT).output() else {
            eprintln!("本机没有 {shell}，跳过这一档语法检查");
            return;
        };
        assert!(
            output.status.success(),
            "{shell} 认为这一行不成句：{}",
            String::from_utf8_lossy(&output.stderr),
        );
    }

    fn run_behavior_check(shell: &str, code: String) -> Option<String> {
        let Ok(output) = Command::new(shell).arg("-c").arg(code).output() else {
            eprintln!("本机没有 {shell}，跳过这一档行为检查");
            return None;
        };
        assert!(
            output.status.success(),
            "{shell} 行为检查失败：{}",
            String::from_utf8_lossy(&output.stderr),
        );
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// **两家都要能解析整行**，不只是自己那一档 —— `if/elif` 的每一支在进门
    /// 时都要先过语法，bash 读不懂 zsh 那一段的话，这一行在 bash 上一句都跑
    /// 不了。这正是"一行兼容两家"最容易栽的地方。
    #[test]
    fn bash_parses_the_whole_line() {
        syntax_check("bash");
    }

    #[test]
    fn zsh_parses_the_whole_line() {
        syntax_check("zsh");
    }

    /// p10k / starship 等钩子会在 __winssh_end 之后重建 PS1；安装后的 PROMPT_COMMAND
    /// 必须把 B 的补写放到用户钩子之后，同时让该钩子和最终提示符都看到原命令退出码。
    #[test]
    fn bash_repairs_b_after_user_hooks_and_preserves_exit_status() {
        let code = format!(
            "unset WINSSH_OSC133; \
             reset_prompt() {{ seen=$?; PS1='$ '; }}; \
             PROMPT_COMMAND=reset_prompt; \
             {SCRIPT}; \
             pc=$PROMPT_COMMAND; \
             (exit 7); \
             eval \"$pc\" >/dev/null; \
             status=$?; \
             printf 'status=%s hook=%s ps1=%s\\n' \"$status\" \"$seen\" \"$PS1\""
        );
        let Some(stdout) = run_behavior_check("bash", code) else {
            return;
        };
        assert!(stdout.contains("status=7"), "提示符应保留原退出码：{stdout}");
        assert!(stdout.contains("hook=7"), "用户钩子应收到原退出码：{stdout}");
        assert!(stdout.contains("133;B"), "用户钩子重建 PS1 后必须补回 B：{stdout}");
    }

    #[test]
    fn bash_keeps_an_existing_prompt_command_array() {
        let code = format!(
            "unset WINSSH_OSC133; \
             PROMPT_COMMAND=('first hook' 'second hook'); \
             {SCRIPT}; \
             printf 'n=%s first=%s second=%s begin=%s\\n' \
                 \"${{#PROMPT_COMMAND[@]}}\" \
                 \"${{PROMPT_COMMAND[1]}}\" \
                 \"${{PROMPT_COMMAND[2]}}\" \
                 \"${{PROMPT_COMMAND[3]}}\""
        );
        let Some(stdout) = run_behavior_check("bash", code) else {
            return;
        };
        assert!(
            stdout.contains("n=4 first=first hook second=second hook begin=__winssh_begin"),
            "数组形式的 PROMPT_COMMAND 应保留原钩子并前后接上 end/begin：{stdout}"
        );
    }

    #[test]
    fn bash_accepts_a_string_prompt_command_ending_in_a_semicolon() {
        let code = format!(
            "unset WINSSH_OSC133; \
             PROMPT_COMMAND='marker=ran;'; \
             {SCRIPT}; \
             pc=$PROMPT_COMMAND; \
             marker=no; \
             (exit 7); \
             eval \"$pc\" >/dev/null; \
             status=$?; \
             printf 'status=%s marker=%s ps1=%s\\n' \"$status\" \"$marker\" \"$PS1\""
        );
        let Some(stdout) = run_behavior_check("bash", code) else {
            return;
        };
        assert!(stdout.contains("status=7"), "应保留原退出码：{stdout}");
        assert!(stdout.contains("marker=ran"), "应执行用户原钩子：{stdout}");
        assert!(stdout.contains("133;B"), "应正常补回 B 标记：{stdout}");
    }

    /// zsh 同一组 precmd_functions 里，后面的用户钩子会把 `$?` 改成 0；
    /// __winssh_prompt 要保存并返回 __winssh_end 记下的原状态。
    #[test]
    fn zsh_precmd_chain_preserves_exit_status() {
        let code = format!(
            "unset WINSSH_OSC133; \
             {SCRIPT}; \
             user_hook() {{ seen=$?; true; }}; \
             precmd_functions=(__winssh_end user_hook __winssh_prompt); \
             (exit 7); \
             for hook in $precmd_functions; do $hook >/dev/null; done; \
             code=$?; \
             print -r -- \"code=$code hook=$seen\""
        );
        let Some(stdout) = run_behavior_check("zsh", code) else {
            return;
        };
        assert!(stdout.contains("code=7"), "提示符应保留原退出码：{stdout}");
        assert!(stdout.contains("hook=7"), "中间用户钩子应收到原退出码：{stdout}");
    }

    // ── [`should_record`]：命令历史的唯一闸口（与 GUARD 同在终端这一层）──

    #[test]
    fn an_empty_line_is_not_worth_recording() {
        assert!(!should_record(""));
        assert!(!should_record("   \t "));
        assert!(should_record("ls -al"));
    }

    /// 我们替用户敲进去的那一行不是他的命令，不进历史。
    #[test]
    fn our_own_injection_never_lands_in_the_history() {
        assert!(!should_record(SCRIPT));
    }
