//! Server data: config, in-memory state and on-disk persistence.
//!
//! Split out of the former single-file `server::structs` module. Shared
//! constants live here; the public surface is re-exported so callers keep
//! using `crate::server::data::{ServerConfig, ServerVars, ...}`.

mod config;
mod persisted;
mod state;

#[cfg(test)]
mod tests;

pub use config::ServerConfig;
pub use state::{AcceptedMessage, AvatarUpdate, MemberUpdate, ServerVars, UsernameUpdate};

use std::path::PathBuf;

pub const DEFAULT_CONFIG_PATH: &str = "./remuco-server.config";
pub const DEFAULT_DATA_PATH: &str = "./remuco-server.data";

/// How many random UUIDs are tried before giving up on a chat id collision.
const CHAT_UUID_ATTEMPTS: usize = 8;

/// How many recent `(author, client_msg_id)` pairs are remembered for
/// deduplicating retried sends. Old entries are evicted first.
pub const MAX_DEDUP_ENTRIES: usize = 4096;

/// File storage directory that belongs to a data file: a `files` sibling of
/// the data file, or `./files` when the data file has no parent.
pub(crate) fn files_dir_for(data_path: &std::path::Path) -> PathBuf {
    match data_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("files"),
        _ => PathBuf::from("./files"),
    }
}
