//! 命令历史的数据模型。
//!
//! 一条历史是"在**哪台主机**上跑过哪条命令、什么时候"。它跟着主机走，
//! 不跟着会话走 —— 会话是开一次关一次的，而"我上次在这台机器上是怎么
//! 重启那个服务的"这件事，下一次开会话时还要用。所以库里那一行外键指向 `hosts`，
//! 删掉一台主机，它的历史跟着一起没（`ON DELETE CASCADE`）。
//!
//! 本机 Shell 那一档因此不记：它没有对应的主机记录，也就没有可挂的地方。
//!
//! 数据从哪来见 [`crate::terminal::EmulatorEvent::CommandRecorded`] ——
//! 由终端层直接观察用户在主屏提示符行上的提交与回显，不依赖对端 shell 的
//! OSC 133 标记，也不向对端注入任何脚本。
//!
//! 落库归 [`crate::service::CommandHistoryService`]，纯本地采集归
//! [`crate::terminal`]，把两头接起来的是
//! [`crate::ui::panels::TerminalPanel`] —— 只有它同时知道"这条会话是哪台主机"。

use gpui_kit::SharedString;

/// 单条命令历史允许记录的最大字节数，挡住误粘贴大段正文灌爆数据库。
pub const MAX_COMMAND_BYTES: usize = 8 * 1024;

/// 刚提交并完成回显的一条命令，终端层交出来的那一份。
///
/// 还没有 id 和时间 —— 那两样归服务层在落库时分配，和片段、保险箱一个规矩。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRun {
    pub command: String,
}

/// 库里的一条历史，界面列表拿到的就是这个。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRecord {
    /// 库里那一行的主键。带着它是因为界面上有一件"指着这一条做"的事 ——
    /// 删掉它。不能拿行号代替：列表是过了搜索的一份子集，而删除要落到库里
    /// 那一行上；也不能拿命令原文代替：同一条命令跑过十遍就是十行。
    pub id: SharedString,
    pub command: SharedString,
    /// 跑这条命令的时间，`YYYY-MM-DD HH:MM:SS`。存成文本而不是时间戳，
    /// 理由同片段表：字典序就是时间序，用 sqlite3 打开库文件也还读得懂。
    pub executed_at: SharedString,
}

/// 这一条命令该不该记进历史（唯一闸口）。
///
/// 挡三样：
/// - **空命令 / 全空白**（用户在提示符上直接按回车）；
/// - **含控制字符的脏串**（如 ESC 转义残渣、NUL、换行，制表符 `\t` 放行）；
/// - **超过 [`MAX_COMMAND_BYTES`] 的异常长串**。
pub fn should_record(command: &str) -> bool {
    let trimmed = command.trim();
    !trimmed.is_empty()
        && trimmed.len() <= MAX_COMMAND_BYTES
        && !trimmed.chars().any(|c| c.is_control() && c != '\t')
}

#[cfg(test)]
#[path = "tests/command_history.rs"]
mod tests;
