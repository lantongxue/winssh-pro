//! 主窗口 Dock 里的各个面板。
//!
//! 每个面板都是一个独立的 `Entity`，同时实现 `BasePanel`（行为）与 `Panel`
//! （呈现），因此可以被拖拽、分屏、缩放，也可以整体保存与恢复布局。
//!
//! 命名约定：进 Dock 的才叫 `*Panel`；侧边栏里那些不进 Dock 的组件叫 `*View`，
//! 放在 [`crate::ui::sidebar`]。

mod assistant;
mod clash;
mod docker_container;
mod docker_node;
mod docker_service;
mod easytier;
#[allow(dead_code)]
mod event_log;
mod file_diff;
mod ftp_host;
mod global_probe;
mod monitor;
mod rdp;
mod s3_host;
mod session_group;
mod sftp;
mod sftp_editor;
mod sftp_host;
mod terminal;
mod vnc;
mod webdav_host;
mod welcome;

pub use assistant::AssistantPanel;
pub use clash::ClashPanel;
pub use docker_container::{ContainerDetailTab, DockerContainerPanel};
pub use docker_node::DockerNodePanel;
pub use docker_service::DockerServicePanel;
pub use easytier::EasyTierPanel;
pub use file_diff::{DiffNextChange, DiffPrevChange, DiffRedo, DiffReload, DiffUndo};
pub use ftp_host::DockedFtpPanel;
pub use global_probe::{GlobalProbePanel, GlobalProbePanelEvent, RegionFilter};
pub use monitor::{MonitorEvent, MonitorPanel};
pub use rdp::RdpPanel;
pub use s3_host::DockedS3Panel;
pub use session_group::{ExitPaneZoom, SessionGroupPanel, ToggleBroadcast};
pub use sftp::{
    DraggedLocalEntries, DraggedRemoteEntries, ExtendSelectionDown, ExtendSelectionUp,
    OpenSelection, SelectAllEntries, SftpPanel, SftpPanelEvent,
};
pub use sftp_host::DockedSftpPanel;
// `SavedHandler` 只在 `panels` 内部用（`sftp.rs` 直接从 `super::sftp_editor` 取）；
// `SaveFile` / `GoToLine` / `CloseGoToLine` 抬出去给 `crate::ui::init` 绑键。
// `SftpEditorPanel` 本体只给测试要（智能助手验"切到编辑标签页时还认不认得出
// 主机"），不在生产代码里露脸。
#[cfg(test)]
pub use sftp_editor::SftpEditorPanel;
pub(crate) use sftp_editor::SavedHandler as SftpSavedHandler;
pub use sftp_editor::{CloseGoToLine, GoToLine, SaveFile};
pub use terminal::{
    ActiveCenterPanel, BackTab, Clear, CloseSearch, CopySelection, Find, InputInterceptor,
    OpenTerminalSession, PaneInput, PaneOrigin, PasteClipboard, SessionEvent, SmartUploadProgress,
    SplitLayout, Tab, TerminalGroupEvent, TerminalPane, TerminalPaneEvent, TerminalPanel,
    ToggleForwards, ToggleHistory, ToggleMonitor, ToggleSftp,
};
pub use vnc::VncPanel;
pub use webdav_host::DockedWebdavPanel;
pub use welcome::{WelcomeEvent, WelcomePanel};
