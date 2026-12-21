//! 菜单（`*Menu`）：点开之后浮在内容之上的一列动作。
//!
//! 菜单和卡片一样不持有状态：有哪些项写在菜单里，选了哪一项以回调发回去，
//! 真正干活的是收到回调的那一层。弹层本身（定位、键盘选择、点外面关掉）
//! 全部交给 [`gpui_kit::component::menu`]。

mod desktop_session_menu;
mod docker_container_menu;
mod editor_encoding_menu;
mod execution_mode_menu;
mod host_menu;
mod local_entry_menu;
mod model_menu;
mod probe_node_menu;
mod session_group_menu;
mod settings_menu;
mod sftp_entry_menu;
mod terminal_menu;
mod thinking_effort_menu;

pub use desktop_session_menu::{DesktopSessionAction, DesktopSessionKind, DesktopSessionMenu};
pub use docker_container_menu::{
    DockerContainerAction, DockerContainerActionHandler, DockerContainerMenu,
};
pub use editor_encoding_menu::{EditorEncodingMenu, TextEncoding};
pub use execution_mode_menu::{ExecutionMode, ExecutionModeMenu};
pub use host_menu::{HostAction, HostActionHandler, HostMenu};
pub use local_entry_menu::{
    LocalCompareMenuContext, LocalEntryAction, LocalEntryActionHandler, LocalEntryMenu,
};
pub use model_menu::{ModelGroup, ModelMenu};
pub use probe_node_menu::{ProbeNodeAction, ProbeNodeActionHandler, ProbeNodeMenu};
pub use session_group_menu::{SessionGroupAction, SessionGroupMenu};
#[allow(unused_imports)]
pub use settings_menu::SettingsMenuActionHandler;
pub use settings_menu::{SettingsMenu, SettingsMenuAction};
pub use sftp_entry_menu::{
    SftpCompareMenuContext, SftpEntryAction, SftpEntryActionHandler, SftpEntryMenu,
};
pub use terminal_menu::{
    TerminalAction, TerminalActionHandler, TerminalMenu, allowed as terminal_menu_allowed,
};
pub use thinking_effort_menu::ThinkingEffortMenu;
