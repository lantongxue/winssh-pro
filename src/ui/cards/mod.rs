//! 卡片（`*Card`）：列表或网格里代表一条数据的那一块。
//!
//! 卡片自己不持有状态，也不知道自己在哪个列表里：数据和状态由调用方传进来，
//! 点击、菜单这些都以回调发回去。所以同一张卡片可以出现在侧边栏的列表里，
//! 将来也可以出现在别的地方。

mod clash_node_card;
mod command_block_card;
mod credential_card;
mod host_card;
mod probe_node_card;
mod snippet_card;

pub use clash_node_card::{CLASH_NODE_CARD_HEIGHT, ClashNodeCard};
pub use command_block_card::{
    BlockPalette, BlockRow, CommandBlockAction, CommandBlockActionHandler, CommandBlockCard,
    CommandBlockLinkHandler, flatten_blocks,
};
pub use credential_card::{
    CredentialAction, CredentialCard, CredentialField, kind_icon, kind_tone,
};
pub(crate) use host_card::protocol_icon;
pub use host_card::{HOST_CARD_HEIGHT, HostCard};
pub use probe_node_card::{
    ProbeNodeCard, format_boot_bytes, link_badge_tone, probe_rtt_color, status_dot_color,
};
pub use snippet_card::{SnippetAction, SnippetCard};
