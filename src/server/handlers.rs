//! Application packet handlers for a fully authenticated connection.
//!
//! Split out of the former single-file `server::handlers` module. The public
//! surface is re-exported so callers keep using
//! `crate::server::handlers::{handle_packet, handle_file_packet, ...}`.

mod account;
mod dispatch;
mod files;

pub use account::{hash_recovery_secret, new_user, try_recover_key};
pub use dispatch::{PacketOutcome, handle_packet};
pub use files::handle_file_packet;
