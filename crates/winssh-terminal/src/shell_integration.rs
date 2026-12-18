//! OSC 133 的**另一半**：往对端 shell 里装那几个标记。
//!
//! `super::semantic` 解决的是"标记来了怎么认"，这里解决的是"标记从哪儿来"。
//! 两件事必须分开说，因为它们的性质不同：认标记是我们自己的事，而打标记是
//! **对端 shell** 的事 —— 没装集成的 shell 一个标记都不会发，命令历史于是
//! 一条也记不到（见 [`winssh_domain::command_history`] 的模块文档）。
//!
//! 多数发行版的出厂 shell 都没装。iTerm2、VS Code、WezTerm 的做法都是同一条：
//! 往对端送一段脚本，让 shell 自己在提示符前后把 `A`/`B`/`C`/`D` 打出来。
//! 这里送的就是 [`SCRIPT`]。
//!
//! # 送进去的是一行，而且用户看得见
//!
//! [`SCRIPT`] 是**一整行**，不是一段多行脚本。三个理由：
//!
//! - 它是当成"用户敲的一条命令"送进交互式 shell 的，多行会画出好几个提示符，
//!   中间任何一行出错后面还照跑；一行就是一条命令，要么成要么不成。
//! - 一行才好原样摆给用户看。开关打开之前要弹一个框把这一行整段显示出来 ——
//!   我们是在往用户的服务器上打字，这件事不能瞒着做，也不能只给个摘要。
//! - 对端的回显会把这一行原样打在屏幕上。那不是噪音，是证据。
//!
//! 源码里用 `concat!` 拼，是为了在这边分行读得下去；拼出来的常量和送出去的
//! 字节逐字相同，界面上显示的也是同一个常量 —— 展示的和发出去的不会走岔。
//!
//! # 只认 bash 与 zsh
//!
//! fish 的语法和 POSIX shell 完全不同，同一行文本在 fish 里连语法都过不了，
//! 没有"一行兼容三家"这回事；要支持就得先知道对端是哪个 shell，而在打字进去
//! 之前我们并不知道。所以这一行只分 bash / zsh 两档，别的 shell 走 `else`
//! 那一档打印一句话说明 —— 打开了开关却什么都没发生，比报一句错更让人困惑。
//!
//! 已经装过集成的 shell（fish、powerlevel10k、bash-preexec、iTerm2/VS Code
//! 的那几份）本来就在发标记，用户不必打开这个开关；真打开了也不会坏事 ——
//! `B` 那一段进 `PS1` 之前先看有没有，不会叠第二遍。
//!
//! # 这一行里那几个讲究
//!
//! - **`A` 从 `PROMPT_COMMAND` / `precmd` 里打，不进 `PS1`。** starship、
//!   powerlevel10k 这类框架每出一次提示符就把 `PS1` 整个重建一遍，写进 `PS1`
//!   的东西下一次就没了。只有 `B`（"提示符到此结束"）非在 `PS1` 里不可 ——
//!   它标的是列位置 —— 所以每次出提示符都回头看一眼，掉了就再接上。
//! - **`D` 要抢在用户自己的钩子前面。** 退出码是 `$?`，而用户的钩子（git
//!   状态、conda、时间戳）跑完之后 `$?` 就是那些钩子的了。bash 走
//!   `PROMPT_COMMAND` 拼接时排在最前，zsh 则把 `D` 单拎一个函数插到
//!   `precmd_functions` 的头上。
//! - **bash 的 `C` 走 `PS0`。** `PS0` 是"读完命令、开跑之前"展开的那一段
//!   （bash 4.4 起），正好是 `C` 的位置。老 bash 上只能没有 `C`，那就记不到
//!   命令 —— 用 `trap DEBUG` 顶上的话，管道里每一段都会触发一次，宁可不记。
//! - **`WINSSH_OSC133` 是门闩**，装过一次就不再装第二遍。不 `export`：
//!   子 shell 继承了这个变量却继承不到那几个钩子，反倒挡住了以后在子 shell
//!   里重装的可能。

/// 门闩那个变量的名字。
///
/// 它同时是这一行的**指纹**：[`winssh_domain::command_history::should_record`] 靠它
/// 认出"这条命令是我们自己敲进去的"，不把它记进用户的命令历史 —— 对端已经
/// 装过集成的时候，注入的那一行自己也会被标记圈出来，而它不是用户敲的。
///
/// 和 [`SCRIPT`] 里那个字面量必须一致，由 `the_guard_name_matches_the_script`
/// 那条用例钉住（`concat!` 不吃常量，只能两处各写一遍）。
pub const GUARD: &str = "WINSSH_OSC133";

/// 往对端 shell 里装 OSC 133 标记的那一行。
///
/// 原样送进交互式 shell（末尾的回车由调用方补），也原样摆给用户看。
/// 里头每一段在做什么见模块文档。
pub const SCRIPT: &str = concat!(
    // 门闩：装过就什么都不做。
    r#"if [ -n "$WINSSH_OSC133" ]; then :; "#,
    // ── bash ────────────────────────────────────────────────────────────
    r#"elif [ -n "$BASH_VERSION" ]; then "#,
    // D 抢在用户钩子之前：先保存上一条命令的退出码，再把它原样交给后续钩子。
    r#"__winssh_end() { __WINSSH_OSC133_STATUS=$?; printf '\033]133;D;%s\007' "$__WINSSH_OSC133_STATUS"; return "$__WINSSH_OSC133_STATUS"; }; "#,
    // 用户钩子（p10k / starship 等）可能重建 PS1。因此 A 与 B 的补写放到它们之后再跑，
    // 且最后仍返回最初那条命令的退出码，免得 PS1 里的 `$?` 被钩子冲成 0。
    r#"__winssh_begin() { printf '\033]133;A\007'; case "$PS1" in *'133;B'*) ;; *) PS1="$PS1"'\[\033]133;B\007\]';; esac; return "$__WINSSH_OSC133_STATUS"; }; "#,
    r#"PS0='\033]133;C\007'"$PS0"; "#,
    // Bash 5.1 起 PROMPT_COMMAND 可以是数组；直接赋字符串会把用户的钩子整组覆盖掉。
    // 字符串形式用换行拼接，兼容用户已经以分号结尾的脚本，避免拼出 `;;` 语法错误。
    r#"if [[ $(declare -p PROMPT_COMMAND 2>/dev/null) == declare\ -a* ]]; then PROMPT_COMMAND=(__winssh_end "${PROMPT_COMMAND[@]}" __winssh_begin); else PROMPT_COMMAND=$'__winssh_end\n'"${PROMPT_COMMAND-}"$'\n__winssh_begin'; fi; "#,
    r#"WINSSH_OSC133=1; "#,
    // ── zsh ─────────────────────────────────────────────────────────────
    r#"elif [ -n "$ZSH_VERSION" ]; then "#,
    // 和 bash 一样把最初命令的状态存下来：用户 precmd 钩子自己也可能改 `$?`。
    r#"__winssh_end() { __WINSSH_OSC133_STATUS=$?; printf '\033]133;D;%s\007' "$__WINSSH_OSC133_STATUS"; return "$__WINSSH_OSC133_STATUS"; }; "#,
    r#"__winssh_prompt() { printf '\033]133;A\007'; "#,
    // `%{...%}` 告诉 zsh 这一段不占宽度，不然提示符的列数会算错。
    r#"[[ $PS1 = *'133;B'* ]] || PS1="$PS1"$'%{\033]133;B\007%}'; return "${__WINSSH_OSC133_STATUS:-0}"; }; "#,
    r#"__winssh_exec() { printf '\033]133;C\007'; }; "#,
    r#"autoload -Uz add-zsh-hook; "#,
    r#"add-zsh-hook precmd __winssh_prompt; add-zsh-hook preexec __winssh_exec; "#,
    // D 插到队首，`$?` 才还是用户那条命令的。
    r#"precmd_functions=(__winssh_end $precmd_functions); "#,
    r#"WINSSH_OSC133=1; "#,
    // ── 别的 shell ──────────────────────────────────────────────────────
    r#"else echo 'winssh-pro: shell integration needs bash or zsh'; fi"#,
);

/// 这一条命令该不该记进历史。
///
/// 挡两样：**空命令**（用户在提示符上按个回车，shell 照样会打标记），以及
/// **我们自己敲进去的那一行** —— 开了 shell 集成后每次连上都会送 [`SCRIPT`]，对端
/// 本来就装着集成时那一行会被它自己的标记圈出来送回来，可它不是用户敲的，记进
/// 历史只会在列表最上面压一条八百字的噪音。认的是 [`GUARD`] 那个门闩变量名，
/// 那几个字不会出现在别的命令里。
///
/// 这里是唯一的闸口：以后要加"敏感命令不落库"之类的规则都加在这一处，而不是散
/// 到界面或者服务层去。 [`winssh_domain::command_history`] 只留数据，这条判定与 GUARD 同在
/// 终端这一层，免得 command_history 反向依赖终端。
pub fn should_record(command: &str) -> bool {
    !command.trim().is_empty() && !command.contains(GUARD)
}

#[cfg(test)]
#[path = "tests/terminal/shell_integration.rs"]
mod tests;
