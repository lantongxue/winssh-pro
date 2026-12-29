//! 命令历史的数据模型已下沉到 `winssh-domain`（见 [`winssh_domain::command_history`]）：
//! `CommandRun`、`CommandRecord` 与过滤闸口 `should_record` 都在那里。这里只做再导出，
//! 保持 `crate::command_history::CommandRecord` 这些旧路径不变 —— 落库归
//! [`crate::service::CommandHistoryService`]，纯本地采集归 [`crate::terminal`]。

pub use winssh_domain::command_history::*;
