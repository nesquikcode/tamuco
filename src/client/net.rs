//! Per-server network workers.
//!
//! `Api` is synchronous and blocking, so every configured server gets its own
//! worker thread. Workers write statuses and message state into the shared
//! [`NetState`]; the UI just reads them on each frame.
//!
//! This module owns the shared constants, the data types and the
//! [`NetState`] struct itself. State accessors, server work, chat bookkeeping
//! and file transfers live in the submodules.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::Global;
use uuid::Uuid;

use crate::client::config::{ProfileConfig, ServerConfig};
use crate::client::state::ServerStatus;
use crate::protocol::MAX_CHAT_HISTORY_MESSAGES;
use crate::protocol::chat::{
    Attachments, ChatPermissions, ClientChat, ClientChatMember, ClientMessage, SizedContent,
    TextFormatting,
};
use crate::protocol::packets::ServerMetadata;
use crate::protocol::plugin::{PluginAdvert, PluginId};

mod cache;
mod chats;
mod files;
mod servers;
mod state;
pub(crate) mod stream;
mod transport;

pub use cache::{CacheAnalysis, CacheGroup, CacheKind, CachedBlob, DeletedCache};
pub use stream::StreamSession;
#[cfg(test)]
pub(crate) mod tests;

/// How often a retry pass over disconnected servers starts. Retries are
/// sequential: one connection attempt at a time, in config order.
const RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// How long a sent message waits for its server echo before being retried.
const MESSAGE_RETRY_INTERVAL: Duration = Duration::from_secs(5);

/// How often a connected worker checks the outbox for due messages.
const OUTBOX_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Number of upload chunks sent before waiting for acknowledgements. A window
/// keeps the connection busy instead of paying one round trip per chunk.
const UPLOAD_WINDOW_CHUNKS: usize = 64;

/// How many queued files share one upload window. Files are scheduled
/// least-progressed-first, so a burst of attachments still moves fairly.
const UPLOAD_BATCH_FILES: usize = 8;

/// Downloads run on their own connections so several chunks can be in flight
/// at once. Each worker owns a separate file-transfer socket; chunks of one
/// file are striped across them and written at their final offsets.
const DOWNLOAD_WORKERS: usize = 4;

/// How often an idle download worker looks for a chunk to fetch.
const DOWNLOAD_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Back-off after a file-transfer connection could not be established.
const DOWNLOAD_RETRY_INTERVAL: Duration = Duration::from_secs(1);

/// How often a REGISTERING worker checks for a password submitted by the UI.
const REGISTRATION_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Newest messages kept in a chat's local cache file. Older pages stay on the
/// server and are fetched again when the user scrolls up.
const CHAT_CACHE_MESSAGES_LIMIT: usize = 300;

/// History pages kept in memory per chat, newest first. Older pages stay on
/// the server; once the cap is reached no further older page is requested, so
/// a long scroll-up session cannot grow memory without bound.
const HISTORY_RETAINED_PAGES: usize = 64;

/// Messages kept in memory per chat: [`HISTORY_RETAINED_PAGES`] pages of at
/// most `MAX_CHAT_HISTORY_MESSAGES` (2048 at the current protocol page size).
const HISTORY_RETAINED_MESSAGES: usize =
    HISTORY_RETAINED_PAGES * MAX_CHAT_HISTORY_MESSAGES as usize;

/// Plugin pushes waiting for the UI. Beyond this the oldest push is dropped so
/// a plugin that never gets drained cannot grow the queue without bound.
const PLUGIN_PUSH_LIMIT: usize = 256;

#[derive(Debug, Clone)]
pub struct ServerRuntime {
    pub config_index: usize,
    pub name: String,
    pub address: String,
    pub status: ServerStatus,
    pub detail: Option<String>,
    /// Bumped whenever the config entry is edited. Workers capture the value
    /// they started with and exit quietly once it changes.
    pub generation: u64,
    /// Metadata from the last successful `ConnectionAccept`.
    pub metadata: Option<ServerMetadata>,
}

/// One message waiting for a server echo. It survives connection loss, so the
/// same `client_msg_id` is sent again after reconnect.
#[derive(Clone)]
pub struct PendingMessage {
    pub server_index: usize,
    pub client_msg_id: Uuid,
    pub chat: Uuid,
    pub content: SizedContent,
    pub formatting: Vec<TextFormatting>,
    pub attachments: Vec<Attachments>,
    pub attempts: u32,
    pub next_attempt: Instant,
}

#[derive(Debug, Clone)]
pub struct RejectedMessage {
    pub server_index: usize,
    pub client_msg_id: Uuid,
    pub chat: Uuid,
    pub reason: String,
}

/// A connected server that waits for a recovery password from the UI.
#[derive(Debug, Clone)]
pub struct RegistrationRequest {
    pub server_index: usize,
    pub name: String,
    pub address: String,
    /// `false` for a first connection (`REGISTERING`, set a fresh password) and
    /// `true` for key recovery (`RECOVERY`, present the existing password).
    pub recovery: bool,
    pub error: Option<String>,
}

/// A chat creation waiting for the server's `NewChat` or `ChatCreationFailed`.
#[derive(Debug, Clone)]
pub struct ChatCreateRequest {
    pub name: String,
    pub unique_name: Option<String>,
    pub description: Option<String>,
    pub avatar_sha256: Option<String>,
    pub members: Vec<ClientChatMember>,
}

/// One edit of an existing chat, waiting for the server's acknowledgement.
///
/// Only one update per chat is kept in flight: the UI disables the action while
/// [`NetState::pending_chat_update`] is set, so a second request would only
/// race with the first.
#[derive(Debug, Clone)]
pub enum ChatUpdateRequest {
    /// Edits name, description and avatar in one packet; `None` clears the
    /// description or the avatar.
    Profile {
        name: String,
        description: Option<String>,
        avatar_sha256: Option<String>,
    },
    AddMember(ClientChatMember),
    /// Removes a member; the user's own UUID leaves the chat.
    RemoveMember(Uuid),
    SetPermissions {
        member: Uuid,
        permissions: Vec<ChatPermissions>,
    },
}

/// One file waiting to be uploaded to a server. `offset` only advances after
/// the server acknowledges the chunk, so a reconnect re-sends it safely.
#[derive(Debug, Clone)]
struct UploadJob {
    server_index: usize,
    sha256: String,
    total_size: u64,
    path: PathBuf,
    offset: u64,
}

/// One chunk of an upload, read from disk just before it is sent.
struct UploadChunk {
    sha256: String,
    offset: u64,
    total_size: u64,
    data: Vec<u8>,
}

/// One file being downloaded into `cache/`. The staging file is renamed into
/// place only after every byte arrived. Known-size files are split into
/// fixed-size chunks that several download workers can fetch at once;
/// unknown-size files (avatars) fall back to one ordered stream.
#[derive(Debug, Clone)]
struct DownloadJob {
    server_index: usize,
    sha256: String,
    total_size: Option<u64>,
    staging: PathBuf,
    /// Chunk offsets that a worker is currently fetching.
    in_flight: HashSet<u64>,
    /// Chunk offsets already written to staging.
    received: HashSet<u64>,
    /// Offsets still waiting for a worker, for known-size files.
    pending: VecDeque<u64>,
    /// Number of bytes written so far.
    received_bytes: u64,
    /// Next offset for the ordered unknown-size fallback.
    next_offset: u64,
}

/// One chunk reserved by a download worker.
#[derive(Debug, Clone)]
struct DownloadClaim {
    sha256: String,
    offset: u64,
}

/// One history page request waiting for the session worker.
#[derive(Debug, Clone)]
struct HistoryRequest {
    server_index: usize,
    chat: Uuid,
    before: Option<u64>,
}

/// Per-chat history loading state, read by the chat view.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatHistoryStatus {
    pub loaded: bool,
    pub loading: bool,
    /// Older pages exist on the server and can still be requested. Cleared
    /// once the local retention cap is reached, so the view does not offer a
    /// load-more control that would only drop the fetched page again.
    pub has_more: bool,
    pub error: Option<String>,
    /// The retained history hit [`HISTORY_RETAINED_MESSAGES`], either because
    /// an older page was trimmed or because the next page would not fit. The
    /// view can show that only the newest part of the history is loaded
    /// instead of "beginning of history".
    pub capped: bool,
}

/// One plugin payload pushed by a server, waiting for the UI to drain it.
#[derive(Debug, Clone)]
pub struct PluginPush {
    pub server_index: usize,
    pub plugin_id: PluginId,
    pub payload: Vec<u8>,
}

/// The plugin advertisement a server sent during the handshake.
#[derive(Debug, Clone)]
pub struct PluginAdvertsState {
    pub api: u16,
    pub plugins: Vec<PluginAdvert>,
    pub required: Vec<PluginId>,
}

impl Global for NetGlobal {}

/// Handle stored as a GPUI global so workers and the UI share one instance.
pub struct NetGlobal {
    pub net: Arc<NetState>,
}

/// Shared runtime state of all configured servers. Workers update it from
/// their own threads; the UI reads it without blocking.
pub struct NetState {
    runtimes: Mutex<Vec<ServerRuntime>>,
    /// Config snapshot kept in sync with `runtimes` so the retry loop can
    /// reconnect without touching GPUI globals from a worker thread.
    configs: Mutex<Vec<ServerConfig>>,
    keys_dir: PathBuf,
    /// Shared profile used for servers without an override.
    profile: Mutex<ProfileConfig>,
    /// SHA-256 of each local avatar path, computed once on first use.
    avatar_hashes: Mutex<HashMap<PathBuf, String>>,
    /// Latest message per `(server index, chat uuid)` for the chat list.
    chat_previews: Mutex<HashMap<(usize, Uuid), ClientMessage>>,
    /// Latest `SetUsername` rejection per server.
    username_errors: Mutex<HashMap<usize, String>>,
    /// Local send history that has not been confirmed by the server yet.
    outbox: Mutex<Vec<PendingMessage>>,
    /// Confirmed messages per `(server index, chat uuid)`, sorted by `sent_at`.
    /// `Arc` lets the chat view read a page without copying the whole history
    /// on every frame.
    chat_messages: Mutex<HashMap<(usize, Uuid), Arc<Vec<ClientMessage>>>>,
    /// Loaded-history bookkeeping per `(server index, chat uuid)`.
    history_states: Mutex<HashMap<(usize, Uuid), ChatHistoryStatus>>,
    /// History pages queued for the session worker, newest request first.
    history_requests: Mutex<Vec<HistoryRequest>>,
    /// Chats known for each server, in server order.
    chats: Mutex<HashMap<usize, Arc<Vec<ClientChat>>>>,
    /// One pending chat creation per server. A second request is rejected
    /// while one is still outstanding.
    chat_creates: Mutex<HashMap<usize, ChatCreateRequest>>,
    chat_create_attempts: Mutex<HashMap<usize, Instant>>,
    chat_create_errors: Mutex<HashMap<usize, String>>,
    /// One pending edit per `(server, chat)`.
    chat_updates: Mutex<HashMap<(usize, Uuid), ChatUpdateRequest>>,
    chat_update_attempts: Mutex<HashMap<(usize, Uuid), Instant>>,
    chat_update_errors: Mutex<HashMap<(usize, Uuid), String>>,
    /// Messages the server explicitly rejected.
    rejected: Mutex<Vec<RejectedMessage>>,
    /// Servers waiting for a first-connection recovery password. Shared as an
    /// `Arc` snapshot because the UI reads it every frame.
    registration: Mutex<Arc<Vec<RegistrationRequest>>>,
    /// Password typed in the UI, consumed by the server worker.
    recovery_submissions: Mutex<HashMap<usize, String>>,
    /// Downloaded files live in `cache/AA/BB/<sha256>` next to the config.
    cache_dir: PathBuf,
    /// Memoized `Server -> kind -> file` tree of the cache, built in the
    /// background at startup and pruned as files are deleted.
    cache_analysis: Mutex<Option<Arc<CacheAnalysis>>>,
    /// Cached chat lists and messages live in `cache/chats/<server>/`.
    chat_cache_dir: PathBuf,
    /// Uploads queued for the session loop, one chunk at a time.
    uploads: Mutex<Vec<UploadJob>>,
    /// Digests already stored on a server, so the same file is not uploaded
    /// twice.
    uploaded: Mutex<HashSet<(usize, String)>>,
    /// Local source paths of uploaded files. A sender already has the bytes,
    /// so its own attachment is shown as available without a download.
    local_files: Mutex<HashMap<String, PathBuf>>,
    /// Download requests waiting for a download worker.
    downloads: Mutex<Vec<DownloadJob>>,
    /// Last upload/download failure per server and digest.
    file_errors: Mutex<HashMap<(usize, String), String>>,
    /// Plugin packets pushed by servers, drained by the UI.
    plugin_pushes: Mutex<Vec<PluginPush>>,
    /// Plugin ids this client loaded, sent in `PluginHello`.
    installed_plugins: Mutex<Vec<PluginId>>,
    /// Plugin adverts received from each server.
    plugin_adverts: Mutex<HashMap<usize, PluginAdvertsState>>,
    /// Required plugins a server reported as missing after `PluginHello`.
    plugin_required: Mutex<HashMap<usize, Vec<PluginId>>>,
    /// Files up to this size download without a click; `0` disables that.
    auto_download_limit: AtomicU64,
    /// Monotonic revision bumped by every mutator that changes what the UI
    /// paints, so an idle poll can skip rendering when nothing changed
    /// (`MainView::refresh_statuses`).
    revision: AtomicU64,
    /// Cached status snapshot keyed by `status_revision`, so repeated
    /// `statuses()` reads within a frame share one allocation.
    statuses_cache: Mutex<Option<(u64, Arc<[ServerStatus]>)>>,
    /// Bumped whenever a server status changes.
    status_revision: AtomicU64,
    /// Bumped whenever server metadata (or the server list) changes, so the
    /// UI can skip `adopt_server_metadata` while nothing moved.
    metadata_revision: AtomicU64,
}
