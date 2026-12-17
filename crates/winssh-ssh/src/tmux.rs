//! tmux 持久化会话的命令构造与发现。
//!
//! WinSSH Pro 不在服务器上安装或管理常驻服务。持久化终端只使用服务器已有的
//! `tmux`。每台主机可以同时有多个命名会话；界面通过 [`list_sessions`] 读取名称、
//! 是否有人附着和创建时间，用户再选一条接管，或用 [`attach_command`] 新建 / 接管。
//! 命令构造与输出解析都保持为纯函数，便于在没有 tmux 的构建机上验证。

use std::{sync::Arc, time::Duration};

use anyhow::{Result, anyhow, ensure};
use russh::client::Handle;

use super::{SshHandler, exec::exec_script};

/// 一次会话发现最多等多久。它只开一条 exec 通道，不应阻塞在菜单里。
const LIST_TIMEOUT: Duration = Duration::from_secs(8);

const NO_TMUX_MARKER: &str = "__WINSSH_PRO_NO_TMUX__";
const NO_SESSIONS_MARKER: &str = "__WINSSH_PRO_NO_SESSIONS__";
const LIST_FORMAT: &str = "#{session_attached}|#{session_created}|#{session_name}";

/// 菜单里展示的一条服务器端 tmux 会话。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersistentSession {
    pub name: String,
    /// 当前附着到这条会话的客户端数。大于零时界面画绿点，零时画灰点并写“已分离”。
    pub attached: u32,
    /// 会话已经运行了多少秒。
    pub age_secs: u64,
}

/// 读取会话列表的结果。
///
/// “未安装 tmux”和“连接失败”不是同一件事：前者可以直接告诉用户缺少什么，
/// 后者只应显示读取失败，不能把配置或网络问题误报成没装 tmux。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionList {
    Ready(Vec<PersistentSession>),
    MissingTmux,
}

/// 用户输入为什么不能作为 tmux 会话名。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionNameError {
    Empty,
    ReservedCharacter,
}

/// 构造一条在登录 shell 中创建或接管 tmux 会话的命令。
///
/// 网络断开时 tmux 客户端退出，tmux 服务端仍在运行，下次连接执行同一条命令
/// 就会回到原来的窗口和工作目录。命令不依赖登录 shell 的语法扩展，bash、zsh、
/// fish 等交互式 shell 都能执行。没有安装 tmux 时远端 shell 会照常保留，终端会显示
/// 服务器返回的命令未找到提示。
pub fn attach_command(session: &str) -> String {
    format!("tmux new-session -A -s {}", shell_quote(session))
}

/// 校验并去掉首尾空白，返回实际交给 tmux 的会话名。
///
/// `:` 与 `.` 是 tmux target 的保留分隔符；控制字符会破坏终端输入。其余字符
/// 由 [`shell_quote`] 安全地作为一个参数传入，所以中文、空格都不需要改写成
/// 难以辨认的内部名称。
pub fn validate_session_name(input: &str) -> std::result::Result<&str, SessionNameError> {
    let name = input.trim();
    if name.is_empty() {
        return Err(SessionNameError::Empty);
    }
    if name
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, ':' | '.'))
    {
        return Err(SessionNameError::ReservedCharacter);
    }
    Ok(name)
}

/// 在一条已认证的 SSH 连接上读取服务器上的全部 tmux 会话。
///
/// 脚本通过一次 exec 通道完成“有没有 tmux”和“有没有会话”的区分，并把结果
/// 输出成普通文本。这样菜单只需要一次往返，也不会把 tmux 自身的“没有服务”
/// 退出码误当成整个 SSH 操作失败。
pub async fn list_sessions(handle: &Arc<Handle<SshHandler>>) -> Result<SessionList> {
    let output = exec_script(handle, &list_script(), LIST_TIMEOUT).await?;
    if !output.success() {
        return Err(anyhow!(output.failure_reason()));
    }

    match output.stdout.trim() {
        NO_TMUX_MARKER => Ok(SessionList::MissingTmux),
        "" | NO_SESSIONS_MARKER => Ok(SessionList::Ready(Vec::new())),
        _ => {
            let sessions = parse_sessions(&output.stdout, unix_now());
            // 对端有输出却一行也读不出来时，菜单应提示读取失败，不能误报没有会话。
            ensure!(!sessions.is_empty(), "unexpected tmux list-sessions output");
            Ok(SessionList::Ready(sessions))
        }
    }
}

fn list_script() -> String {
    // LC_ALL=C 让下面的错误匹配不受语言影响，但 tmux 在非 UTF-8 客户端会把
    // 制表符和中文都替换为下划线。用 -u 保留原名，列之间只用可打印字符。
    format!(
        r#"export LC_ALL=C
if ! command -v tmux >/dev/null 2>&1; then
  printf '%s\n' '{NO_TMUX_MARKER}'
  exit 0
fi
output=$(tmux -u list-sessions -F '{LIST_FORMAT}' 2>&1)
status=$?
if [ "$status" -eq 0 ]; then
  printf '%s\n' "$output"
  exit 0
fi
case "$output" in
  "no server running"*|"no sessions"*|"error connecting to "*" (No such file or directory)")
    printf '%s\n' '{NO_SESSIONS_MARKER}'
    exit 0
    ;;
esac
printf '%s\n' "$output" >&2
exit "$status"
"#
    )
}

/// 解析 `tmux list-sessions -F` 输出的三列文本。
///
/// 附着数决定状态点；创建时间换算成运行时长。附着中的会话排在前面，同类里
/// 新会话优先，让菜单打开时最值得接管的内容先出现。格式不符的行直接跳过，
/// 不让服务器上某个异常名字把整张列表变成读取失败。
pub fn parse_sessions(output: &str, now_unix: i64) -> Vec<PersistentSession> {
    let mut parsed: Vec<(i64, PersistentSession)> = output
        .lines()
        .filter_map(|line| {
            // 只拆前两列，名称本身允许包含竖线。
            let mut columns = line.splitn(3, '|');
            let attached = columns.next()?.trim().parse::<u32>().ok()?;
            let created = columns.next()?.trim().parse::<i64>().ok()?;
            let name = columns.next()?;
            if name.trim().is_empty() {
                return None;
            }
            let age_secs = now_unix.saturating_sub(created).max(0) as u64;
            Some((
                created,
                PersistentSession {
                    name: name.to_owned(),
                    attached,
                    age_secs,
                },
            ))
        })
        .collect();

    parsed.sort_by(|(created_a, a), (created_b, b)| {
        b.attached
            .cmp(&a.attached)
            .then_with(|| created_b.cmp(created_a))
            .then_with(|| a.name.cmp(&b.name))
    });
    parsed.into_iter().map(|(_, session)| session).collect()
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

/// 用 POSIX 单引号包住一段字面量。会话名来自用户输入，必须保留完整转义，
/// 避免引号、分号或命令替换被远端 shell 解释。
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

#[cfg(test)]
#[path = "tests/tmux.rs"]
mod tests;
