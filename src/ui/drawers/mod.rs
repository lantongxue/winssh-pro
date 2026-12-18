//! 抽屉类组件：从窗口（或面板）边缘拉出来的一层。

mod process_detail;
mod transfer_queue;

pub use process_detail::{ProcessDetailActions, ProcessDetailDrawer};
pub use transfer_queue::{TransferQueueDrawer, TransferQueueEvent};
