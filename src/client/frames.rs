pub mod account_dialog;
pub mod account_transfer;
pub mod chat;
pub mod chat_dialog;
pub mod chat_info;
pub mod chatlist;
// Compact is a desktop-only window (Windows hooks may come later); it must
// not ship in the mobile client.
#[cfg(feature = "desktop")]
pub mod compact;
pub mod main;
pub mod media_viewer;
pub mod menu;
pub mod recovery_dialog;
pub mod server_dialog;
pub mod servers;
pub mod settings;
