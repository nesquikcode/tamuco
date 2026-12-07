//! Per-server network workers.
//!
//! `Api` is synchronous and blocking, so every configured server gets its own
//! worker thread. Workers write statuses and message state into the shared
//! [`NetState`]; the UI just reads them on each frame.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use gpui::Global;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::client::config::{ClientConfig, ProfileConfig, ServerConfig, sanitize_file_stem};
use crate::client::path_cache;
use crate::client::state::ServerStatus;
use crate::protocol::api::Api;
use crate::protocol::chat::{
    Attachments, ChatPreview, ClientChat, ClientChatMember, ClientMessage, SizedContent,
    TextFormatting,
};
use crate::protocol::packets::ConnectionAccess;
use crate::protocol::packets::CreateChatFailedReason;
use crate::protocol::packets::ServerMetadata;
use crate::protocol::packets::packets::{Client, Server};
use crate::protocol::{
    ConnectionRole, FILE_CHUNK_SIZE, MAX_CHAT_HISTORY_MESSAGES, MAX_FILE_SIZE, SHA256_HEX_LEN,
};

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
    pub has_more: bool,
    pub error: Option<String>,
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
    /// Messages the server explicitly rejected.
    rejected: Mutex<Vec<RejectedMessage>>,
    /// Servers waiting for a first-connection recovery password.
    registration: Mutex<Vec<RegistrationRequest>>,
    /// Password typed in the UI, consumed by the server worker.
    recovery_submissions: Mutex<HashMap<usize, String>>,
    /// Downloaded files live in `cache/<sha256>` next to the config.
    cache_dir: PathBuf,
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
    /// Files up to this size download without a click; `0` disables that.
    auto_download_limit: AtomicU64,
}

/// Where per-server keys and the downloaded-file cache live.
///
/// Desktop: next to the config (`<config-dir>/keys`, `<config-dir>/cache`).
/// Android: the private internal app dir — keys and file blobs must stay out
/// of the user-visible external storage where the config and themes live.
fn storage_dirs(_config: &ClientConfig) -> (PathBuf, PathBuf) {
    #[cfg(target_os = "android")]
    {
        let private = crate::client::mobile::private_dir();
        (private.join("keys"), private.join("cache"))
    }
    #[cfg(not(target_os = "android"))]
    {
        let base = _config
            .config_path()
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        (base.join("keys"), base.join("cache"))
    }
}

impl NetState {
    pub fn new(config: &ClientConfig) -> Self {
        let (keys_dir, cache_dir) = storage_dirs(config);

        // `Api::load_or_create` writes a new key file but does not create the
        // directory, so make sure it exists before any worker starts.
        if let Err(err) = std::fs::create_dir_all(&keys_dir) {
            eprintln!(
                "tamuco: failed to create client keys directory '{}': {err}",
                keys_dir.display()
            );
        }
        if let Err(err) = std::fs::create_dir_all(&cache_dir) {
            eprintln!(
                "tamuco: failed to create client cache directory '{}': {err}",
                cache_dir.display()
            );
        }
        let chat_cache_dir = cache_dir.join("chats");
        if let Err(err) = std::fs::create_dir_all(&chat_cache_dir) {
            eprintln!(
                "tamuco: failed to create chat cache directory '{}': {err}",
                chat_cache_dir.display()
            );
        }

        let runtimes = config
            .servers
            .iter()
            .enumerate()
            .map(|(config_index, server)| ServerRuntime {
                config_index,
                name: server.name.clone(),
                address: server.address(),
                status: ServerStatus::Offline,
                detail: None,
                generation: 0,
                metadata: None,
            })
            .collect::<Vec<_>>();

        let net = Self {
            runtimes: Mutex::new(runtimes),
            configs: Mutex::new(config.servers.clone()),
            keys_dir,
            profile: Mutex::new(config.profile.clone()),
            avatar_hashes: Mutex::new(HashMap::new()),
            chat_previews: Mutex::new(HashMap::new()),
            username_errors: Mutex::new(HashMap::new()),
            outbox: Mutex::new(Vec::new()),
            chat_messages: Mutex::new(HashMap::new()),
            history_states: Mutex::new(HashMap::new()),
            history_requests: Mutex::new(Vec::new()),
            chats: Mutex::new(HashMap::new()),
            chat_creates: Mutex::new(HashMap::new()),
            chat_create_attempts: Mutex::new(HashMap::new()),
            chat_create_errors: Mutex::new(HashMap::new()),
            rejected: Mutex::new(Vec::new()),
            registration: Mutex::new(Vec::new()),
            recovery_submissions: Mutex::new(HashMap::new()),
            cache_dir,
            chat_cache_dir,
            uploads: Mutex::new(Vec::new()),
            uploaded: Mutex::new(HashSet::new()),
            local_files: Mutex::new(HashMap::new()),
            downloads: Mutex::new(Vec::new()),
            file_errors: Mutex::new(HashMap::new()),
            auto_download_limit: AtomicU64::new(config.memory.auto_download_limit()),
        };

        net.load_chat_cache(&config.servers);
        net
    }

    pub fn keys_dir(&self) -> &Path {
        &self.keys_dir
    }

    /// Effective profile for one server: server override, then shared profile.
    pub fn profile_for(&self, server_index: usize) -> crate::client::config::EffectiveProfile {
        let global = self.profile.lock().unwrap().clone();
        let server = self.configs.lock().unwrap().get(server_index).cloned();
        let override_profile = server.as_ref().and_then(|server| server.profile.as_ref());
        crate::client::config::EffectiveProfile {
            nickname: override_profile
                .and_then(|profile| profile.nickname.clone())
                .or(global.nickname),
            avatar: override_profile
                .and_then(|profile| profile.avatar.clone())
                .or(global.avatar),
        }
    }

    pub fn username_for(&self, server_index: usize) -> Option<String> {
        self.configs
            .lock()
            .unwrap()
            .get(server_index)
            .and_then(|server| server.username.clone())
    }

    pub fn username_error(&self, server_index: usize) -> Option<String> {
        self.username_errors
            .lock()
            .unwrap()
            .get(&server_index)
            .cloned()
    }

    fn clear_username_error(&self, server_index: usize) {
        self.username_errors.lock().unwrap().remove(&server_index);
    }

    /// Replaces the shared profile and restarts servers whose effective
    /// profile changed.
    pub fn set_global_profile(self: &Arc<Self>, profile: ProfileConfig) {
        let old = {
            let mut current = self.profile.lock().unwrap();
            if *current == profile {
                return;
            }
            std::mem::replace(&mut *current, profile)
        };

        let servers = self.configs.lock().unwrap().clone();
        for (index, server) in servers.into_iter().enumerate() {
            let old_effective = crate::client::config::EffectiveProfile {
                nickname: server
                    .profile
                    .as_ref()
                    .and_then(|profile| profile.nickname.clone())
                    .or_else(|| old.nickname.clone()),
                avatar: server
                    .profile
                    .as_ref()
                    .and_then(|profile| profile.avatar.clone())
                    .or_else(|| old.avatar.clone()),
            };
            if old_effective != self.profile_for(index) {
                self.update_server(index, server);
            }
        }
    }

    /// Local avatar digest, hashing the file on first use. `None` when the
    /// file cannot be read.
    fn avatar_source(&self, path: PathBuf) -> Option<(PathBuf, String)> {
        if let Some(hash) = self.avatar_hashes.lock().unwrap().get(&path) {
            return Some((path, hash.clone()));
        }

        let result = (|| -> std::io::Result<String> {
            let mut file = File::open(&path)?;
            let mut hasher = Sha256::new();
            let mut buffer = [0u8; FILE_CHUNK_SIZE];
            loop {
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
            Ok(hex_digest(&hasher.finalize()))
        })();

        match result {
            Ok(hash) => {
                self.avatar_hashes
                    .lock()
                    .unwrap()
                    .insert(path.clone(), hash.clone());
                Some((path, hash))
            }
            Err(err) => {
                eprintln!("tamuco: failed to read avatar '{}': {err}", path.display());
                None
            }
        }
    }

    pub fn is_uploaded(&self, server_index: usize, sha256: &str) -> bool {
        self.uploaded
            .lock()
            .unwrap()
            .contains(&(server_index, sha256.to_string()))
    }

    fn forget_uploaded(&self, server_index: usize, sha256: &str) {
        self.uploaded
            .lock()
            .unwrap()
            .remove(&(server_index, sha256.to_string()));
    }

    pub fn runtimes(&self) -> Vec<ServerRuntime> {
        self.runtimes.lock().unwrap().clone()
    }

    pub fn statuses(&self) -> Vec<ServerStatus> {
        self.runtimes
            .lock()
            .unwrap()
            .iter()
            .map(|runtime| runtime.status)
            .collect()
    }

    /// Last `ConnectionAccept` metadata for a config index.
    pub fn metadata(&self, index: usize) -> Option<ServerMetadata> {
        self.runtimes
            .lock()
            .unwrap()
            .iter()
            .find(|runtime| runtime.config_index == index)
            .and_then(|runtime| runtime.metadata.clone())
    }

    /// Applies an edited config entry. Bumps the runtime generation so any
    /// worker still connected with the old settings stops updating state.
    pub fn update_server(self: &Arc<Self>, config_index: usize, server: ServerConfig) {
        let (identity_changed, old_address) = {
            let configs = self.configs.lock().unwrap();
            match configs.get(config_index) {
                Some(old) => (
                    old.host != server.host
                        || old.port != server.port
                        || old.client_uuid != server.client_uuid,
                    Some(old.address()),
                ),
                None => (false, None),
            }
        };

        if let Some(slot) = self.configs.lock().unwrap().get_mut(config_index) {
            *slot = server.clone();
        }

        {
            let mut runtimes = self.runtimes.lock().unwrap();
            if let Some(runtime) = runtimes
                .iter_mut()
                .find(|runtime| runtime.config_index == config_index)
            {
                runtime.generation += 1;
                runtime.name = server.name.clone();
                runtime.address = server.address();
                runtime.status = ServerStatus::Offline;
                runtime.detail = None;
                runtime.metadata = None;
            }
        }

        self.registration
            .lock()
            .unwrap()
            .retain(|request| request.server_index != config_index);
        self.recovery_submissions
            .lock()
            .unwrap()
            .remove(&config_index);
        self.username_errors.lock().unwrap().remove(&config_index);

        // A different address or account means queued packets no longer make
        // sense for this server slot. A rename keeps them.
        if identity_changed {
            self.outbox
                .lock()
                .unwrap()
                .retain(|pending| pending.server_index != config_index);
            self.chat_messages
                .lock()
                .unwrap()
                .retain(|(server_index, _), _| *server_index != config_index);
            self.history_states
                .lock()
                .unwrap()
                .retain(|(server_index, _), _| *server_index != config_index);
            self.history_requests
                .lock()
                .unwrap()
                .retain(|request| request.server_index != config_index);
            self.chat_previews
                .lock()
                .unwrap()
                .retain(|(server_index, _), _| *server_index != config_index);
            self.chats.lock().unwrap().remove(&config_index);
            self.chat_creates.lock().unwrap().remove(&config_index);
            self.chat_create_attempts
                .lock()
                .unwrap()
                .remove(&config_index);
            self.chat_create_errors
                .lock()
                .unwrap()
                .remove(&config_index);
            self.rejected
                .lock()
                .unwrap()
                .retain(|rejected| rejected.server_index != config_index);
            self.uploads
                .lock()
                .unwrap()
                .retain(|job| job.server_index != config_index);
            self.uploaded
                .lock()
                .unwrap()
                .retain(|(server_index, _)| *server_index != config_index);
            self.downloads
                .lock()
                .unwrap()
                .retain(|job| job.server_index != config_index);
            self.file_errors
                .lock()
                .unwrap()
                .retain(|(server_index, _), _| *server_index != config_index);

            // The cached chats belong to the old address/account. Drop them
            // too, so a reconnect cannot show another identity's messages.
            if let Some(old_address) = old_address {
                let _ = std::fs::remove_dir_all(
                    self.chat_cache_dir.join(sanitize_file_stem(&old_address)),
                );
            }
        }

        if server.auto_connect {
            self.spawn_worker(config_index, server);
        }
    }

    /// Updates the display name without reconnecting. Used when a server
    /// reports its name through `ConnectionAccept(ServerMetadata)`.
    pub fn rename_server(&self, config_index: usize, name: String) {
        if let Some(slot) = self.configs.lock().unwrap().get_mut(config_index) {
            slot.name = name.clone();
        }
        if let Some(runtime) = self
            .runtimes
            .lock()
            .unwrap()
            .iter_mut()
            .find(|runtime| runtime.config_index == config_index)
        {
            runtime.name = name;
        }
    }

    fn is_current(&self, index: usize, generation: u64) -> bool {
        self.runtimes
            .lock()
            .unwrap()
            .iter()
            .find(|runtime| runtime.config_index == index)
            .is_some_and(|runtime| runtime.generation == generation)
    }

    /// Invalidates older workers and marks a fresh connection attempt.
    fn start_attempt(&self, index: usize) -> Option<u64> {
        let generation = {
            let mut runtimes = self.runtimes.lock().unwrap();
            let runtime = runtimes
                .iter_mut()
                .find(|runtime| runtime.config_index == index)?;
            runtime.generation += 1;
            runtime.status = ServerStatus::Connecting;
            runtime.detail = None;
            runtime.generation
        };

        // Chunk reservations belong to the previous socket generation. Put
        // them back so the new download workers can fetch them.
        self.reset_download_claims(index);
        Some(generation)
    }

    fn set_metadata(&self, index: usize, generation: u64, metadata: ServerMetadata) {
        let mut runtimes = self.runtimes.lock().unwrap();
        if let Some(runtime) = runtimes
            .iter_mut()
            .find(|runtime| runtime.config_index == index)
        {
            if runtime.generation == generation {
                runtime.metadata = Some(metadata);
            }
        }
    }

    /// Queues a message locally. The worker sends it and retries with the same
    /// `client_msg_id` until the server echoes it or rejects it.
    pub fn queue_message(
        &self,
        server_index: usize,
        chat: Uuid,
        content: SizedContent,
        formatting: Vec<TextFormatting>,
        attachments: Vec<Attachments>,
    ) -> Uuid {
        let client_msg_id = Uuid::new_v4();
        self.outbox.lock().unwrap().push(PendingMessage {
            server_index,
            client_msg_id,
            chat,
            content,
            formatting,
            attachments,
            attempts: 0,
            next_attempt: Instant::now(),
        });
        client_msg_id
    }

    pub fn pending_messages(&self, server_index: usize) -> Vec<PendingMessage> {
        self.outbox
            .lock()
            .unwrap()
            .iter()
            .filter(|message| message.server_index == server_index)
            .cloned()
            .collect()
    }

    pub fn rejected_messages(&self) -> Vec<RejectedMessage> {
        self.rejected.lock().unwrap().clone()
    }

    /// Removes and returns the latest send rejection for one chat. Rejections
    /// for other chats stay queued until that chat is opened.
    pub fn take_rejected_message(
        &self,
        server_index: usize,
        chat: Uuid,
    ) -> Option<RejectedMessage> {
        let mut rejected = self.rejected.lock().unwrap();
        let mut latest = None;
        rejected.retain(|rejection| {
            if rejection.server_index == server_index && rejection.chat == chat {
                latest = Some(rejection.clone());
                false
            } else {
                true
            }
        });
        latest
    }

    pub fn registration_requests(&self) -> Vec<RegistrationRequest> {
        self.registration.lock().unwrap().clone()
    }

    /// Called by the recovery dialog. The worker picks the password up on its
    /// next poll and sends `SetRecovery`.
    pub fn submit_recovery(&self, server_index: usize, secret: String) {
        self.recovery_submissions
            .lock()
            .unwrap()
            .insert(server_index, secret);
    }

    fn begin_registration(
        &self,
        server_index: usize,
        config: &ServerConfig,
        generation: u64,
        recovery: bool,
    ) {
        if !self.is_current(server_index, generation) {
            return;
        }

        let mut requests = self.registration.lock().unwrap();
        if let Some(request) = requests
            .iter_mut()
            .find(|request| request.server_index == server_index)
        {
            request.name = config.name.clone();
            request.address = config.address();
            request.recovery = recovery;
            request.error = None;
        } else {
            requests.push(RegistrationRequest {
                server_index,
                name: config.name.clone(),
                address: config.address(),
                recovery,
                error: None,
            });
        }
        drop(requests);

        self.set_runtime(
            server_index,
            generation,
            ServerStatus::Connecting,
            Some("set recovery password".to_string()),
        );
    }

    fn set_registration_error(&self, server_index: usize, generation: u64, error: String) {
        if !self.is_current(server_index, generation) {
            return;
        }
        let mut requests = self.registration.lock().unwrap();
        if let Some(request) = requests
            .iter_mut()
            .find(|request| request.server_index == server_index)
        {
            request.error = Some(error);
        }
    }

    fn clear_registration(&self, server_index: usize) {
        self.registration
            .lock()
            .unwrap()
            .retain(|request| request.server_index != server_index);
        self.recovery_submissions
            .lock()
            .unwrap()
            .remove(&server_index);
    }

    fn take_recovery_submission(&self, server_index: usize) -> Option<String> {
        self.recovery_submissions
            .lock()
            .unwrap()
            .remove(&server_index)
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Directory holding the cached chat list and messages of one server.
    fn server_cache_dir(&self, server_index: usize) -> Option<PathBuf> {
        let address = self.configs.lock().unwrap().get(server_index)?.address();
        Some(self.chat_cache_dir.join(sanitize_file_stem(&address)))
    }

    /// Restores the chat list and the newest cached messages of every
    /// configured server. Decode errors and missing files just leave the chat
    /// empty; `ensure_history` still requests the newest page after connect,
    /// and the `sent_at` dedupe merges the cache with that page.
    fn load_chat_cache(&self, servers: &[ServerConfig]) {
        for (server_index, server) in servers.iter().enumerate() {
            let dir = self
                .chat_cache_dir
                .join(sanitize_file_stem(&server.address()));
            let Some(chats) = std::fs::read(dir.join("chats.bin"))
                .ok()
                .and_then(|bytes| postcard::from_bytes::<Vec<ClientChat>>(&bytes).ok())
                .filter(|chats| !chats.is_empty())
            else {
                continue;
            };

            for chat in &chats {
                let messages = std::fs::read(dir.join(format!("{}.bin", chat.uuid)))
                    .ok()
                    .and_then(|bytes| postcard::from_bytes::<Vec<ClientMessage>>(&bytes).ok());
                let Some(mut messages) = messages else {
                    continue;
                };
                messages.sort_by_key(|message| message.sent_at);
                if let Some(last) = messages.last() {
                    self.store_preview(server_index, last.clone());
                }
                self.chat_messages
                    .lock()
                    .unwrap()
                    .insert((server_index, chat.uuid), Arc::new(messages));
            }

            self.chats
                .lock()
                .unwrap()
                .insert(server_index, Arc::new(chats));
        }
    }

    /// Persists the chat list of one server. Runs on worker threads, so the
    /// lock is only held long enough to clone the shared list.
    fn save_chats(&self, server_index: usize) {
        let chats = self.chats.lock().unwrap().get(&server_index).cloned();
        let (Some(chats), Some(dir)) = (chats, self.server_cache_dir(server_index)) else {
            return;
        };
        let Ok(bytes) = postcard::to_extend(&*chats, Vec::<u8>::new()) else {
            return;
        };
        write_atomic(&dir.join("chats.bin"), &bytes);
    }

    /// Persists the newest messages of one chat. Older pages are refetchable,
    /// so the file stays small.
    fn save_chat_messages(&self, server_index: usize, chat: Uuid) {
        let messages = self
            .chat_messages
            .lock()
            .unwrap()
            .get(&(server_index, chat))
            .cloned();
        let (Some(messages), Some(dir)) = (messages, self.server_cache_dir(server_index)) else {
            return;
        };
        let start = messages.len().saturating_sub(CHAT_CACHE_MESSAGES_LIMIT);
        let Ok(bytes) = postcard::to_extend(&messages[start..], Vec::<u8>::new()) else {
            return;
        };
        write_atomic(&dir.join(format!("{chat}.bin")), &bytes);
    }

    /// Path of a cached file, when the digest is valid and the file exists.
    /// A file uploaded from this client is also available from its original
    /// path, so the sender never sees a download badge for its own file.
    pub fn cached_file(&self, sha256: &str) -> Option<PathBuf> {
        if !is_sha256_hex(sha256) {
            return None;
        }
        let path = self.cache_dir.join(sha256);
        if path_cache::exists(&path) {
            return Some(path);
        }
        self.local_files
            .lock()
            .unwrap()
            .get(sha256)
            .filter(|path| path_cache::exists(path))
            .cloned()
    }

    /// Queues a file upload. Returns `false` for an invalid digest or a file
    /// that cannot be uploaded (missing, empty or over the protocol limit).
    pub fn queue_upload(&self, server_index: usize, path: PathBuf, sha256: String) -> bool {
        if !is_sha256_hex(&sha256) {
            return false;
        }
        let Ok(metadata) = std::fs::metadata(&path) else {
            return false;
        };
        let total_size = metadata.len();
        if total_size == 0 || total_size > MAX_FILE_SIZE {
            return false;
        }

        self.local_files
            .lock()
            .unwrap()
            .insert(sha256.clone(), path.clone());
        path_cache::record(&path, true);

        // Keep the sender's bytes in the shared cache so the attachment is
        // available immediately after a restart. The copy is detached: a slow
        // disk must not delay the send and a failure just falls back to a
        // download from the server.
        {
            let cache_dir = self.cache_dir.clone();
            let source = path.clone();
            let sha256 = sha256.clone();
            let _ = std::thread::Builder::new()
                .name("tamuco-local-copy".to_string())
                .spawn(move || copy_uploaded_file(&cache_dir, &source, &sha256));
        }

        let key = (server_index, sha256.clone());
        if self.uploaded.lock().unwrap().contains(&key) {
            return true;
        }
        let mut uploads = self.uploads.lock().unwrap();
        if uploads
            .iter()
            .any(|job| job.server_index == server_index && job.sha256 == sha256)
        {
            return true;
        }
        uploads.push(UploadJob {
            server_index,
            sha256,
            total_size,
            path,
            offset: 0,
        });
        drop(uploads);

        self.file_errors.lock().unwrap().remove(&key);
        true
    }

    /// True while this server still has file chunks to receive.
    pub fn upload_pending(&self, server_index: usize) -> bool {
        self.uploads
            .lock()
            .unwrap()
            .iter()
            .any(|job| job.server_index == server_index)
    }

    pub fn upload_error(&self, server_index: usize, sha256: &str) -> Option<String> {
        self.file_errors
            .lock()
            .unwrap()
            .get(&(server_index, sha256.to_string()))
            .cloned()
    }

    /// Fraction of a queued upload the server has acknowledged. `None` means
    /// the file is not queued (already stored, failed, or never requested).
    pub fn upload_progress(&self, server_index: usize, sha256: &str) -> Option<f32> {
        let uploads = self.uploads.lock().unwrap();
        let job = uploads
            .iter()
            .find(|job| job.server_index == server_index && job.sha256 == sha256)?;
        if job.total_size == 0 {
            return Some(1.0);
        }
        Some((job.offset as f32 / job.total_size as f32).clamp(0.0, 1.0))
    }

    /// Reads the next window of chunks from several queued files.
    ///
    /// Files are served round-robin inside the window, so all progress bars
    /// move and a small attachment does not wait for a large one. Each file's
    /// chunks remain in order, which is what the server requires. Sending a
    /// window before reading acknowledgements removes the per-chunk round trip
    /// that otherwise limits uploads to one chunk per RTT.
    fn next_upload_batch(&self, server_index: usize) -> Vec<UploadChunk> {
        let mut jobs = {
            let uploads = self.uploads.lock().unwrap();
            uploads
                .iter()
                .filter(|job| job.server_index == server_index && job.offset < job.total_size)
                .cloned()
                .collect::<Vec<_>>()
        };
        if jobs.is_empty() {
            return Vec::new();
        }

        // Least-progressed first. Cross multiplication avoids float rounding
        // for files with different sizes.
        jobs.sort_by(|left, right| {
            let left_progress = left.offset as u128 * right.total_size as u128;
            let right_progress = right.offset as u128 * left.total_size as u128;
            left_progress
                .cmp(&right_progress)
                .then_with(|| left.sha256.cmp(&right.sha256))
        });
        jobs.truncate(UPLOAD_BATCH_FILES);

        struct Reader {
            job: UploadJob,
            file: File,
            next_offset: u64,
        }

        let mut readers = Vec::new();
        for job in jobs {
            let mut file = match File::open(&job.path) {
                Ok(file) => file,
                Err(err) => {
                    self.fail_upload(
                        server_index,
                        &job.sha256,
                        format!("open '{}': {err}", job.path.display()),
                    );
                    continue;
                }
            };
            if let Err(err) = file.seek(SeekFrom::Start(job.offset)) {
                self.fail_upload(
                    server_index,
                    &job.sha256,
                    format!("read '{}': {err}", job.path.display()),
                );
                continue;
            }
            readers.push(Reader {
                next_offset: job.offset,
                job,
                file,
            });
        }

        let mut chunks = Vec::new();
        while chunks.len() < UPLOAD_WINDOW_CHUNKS {
            let mut progressed = false;
            for reader in &mut readers {
                if chunks.len() >= UPLOAD_WINDOW_CHUNKS {
                    break;
                }
                if reader.next_offset >= reader.job.total_size {
                    continue;
                }

                let wanted = (reader.job.total_size - reader.next_offset)
                    .min(FILE_CHUNK_SIZE as u64) as usize;
                let mut data = vec![0u8; wanted];
                if let Err(err) = reader.file.read_exact(&mut data) {
                    self.fail_upload(
                        server_index,
                        &reader.job.sha256,
                        format!("read '{}': {err}", reader.job.path.display()),
                    );
                    reader.next_offset = reader.job.total_size;
                    continue;
                }

                chunks.push(UploadChunk {
                    sha256: reader.job.sha256.clone(),
                    offset: reader.next_offset,
                    total_size: reader.job.total_size,
                    data,
                });
                reader.next_offset += wanted as u64;
                progressed = true;
            }
            if !progressed {
                break;
            }
        }

        chunks
    }

    fn advance_upload(&self, server_index: usize, sha256: &str, sent: u64) {
        let mut uploads = self.uploads.lock().unwrap();
        let Some(position) = uploads
            .iter()
            .position(|job| job.server_index == server_index && job.sha256 == sha256)
        else {
            return;
        };

        let done = {
            let job = &mut uploads[position];
            job.offset = (job.offset + sent).min(job.total_size);
            job.offset >= job.total_size
        };

        if done {
            uploads.remove(position);
            self.uploaded
                .lock()
                .unwrap()
                .insert((server_index, sha256.to_string()));
        }
    }

    fn fail_upload(&self, server_index: usize, sha256: &str, reason: String) {
        self.uploads
            .lock()
            .unwrap()
            .retain(|job| !(job.server_index == server_index && job.sha256 == sha256));
        self.file_errors
            .lock()
            .unwrap()
            .insert((server_index, sha256.to_string()), reason.clone());

        // A chat that references this avatar cannot be created with a hash the
        // server never stored; report the failure through the chat dialog.
        let referenced = self
            .chat_creates
            .lock()
            .unwrap()
            .get(&server_index)
            .and_then(|request| request.avatar_sha256.as_deref())
            == Some(sha256);
        if referenced {
            self.fail_chat_create(server_index, format!("avatar upload failed: {reason}"));
        }
    }

    /// Queues a download whose size is unknown (for example an avatar).
    pub fn queue_download(&self, server_index: usize, sha256: &str) -> bool {
        self.queue_download_sized(server_index, sha256, None)
    }

    /// Queues a download unless the file is already cached. Returns `false`
    /// only for an invalid digest or when staging cannot be created.
    pub fn queue_download_sized(
        &self,
        server_index: usize,
        sha256: &str,
        total_size: Option<u64>,
    ) -> bool {
        if !is_sha256_hex(sha256) {
            return false;
        }
        if self.cached_file(sha256).is_some() {
            return true;
        }
        if total_size.is_some_and(|size| size == 0 || size > MAX_FILE_SIZE) {
            self.file_errors.lock().unwrap().insert(
                (server_index, sha256.to_string()),
                "invalid attachment size".to_string(),
            );
            return false;
        }

        let mut downloads = self.downloads.lock().unwrap();
        if downloads
            .iter()
            .any(|job| job.server_index == server_index && job.sha256 == sha256)
        {
            return true;
        }

        let staging = self
            .cache_dir
            .join(format!(".tmp-{server_index}-{sha256}.part"));
        if let Err(err) = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&staging)
        {
            self.file_errors.lock().unwrap().insert(
                (server_index, sha256.to_string()),
                format!("create staging file: {err}"),
            );
            return false;
        }

        // A known size is split into fixed chunks; workers may fetch any
        // chunk in any order and write it at its final offset. Unknown sizes
        // use one ordered stream.
        let pending = total_size
            .map(|total| {
                let mut offsets = VecDeque::new();
                let mut offset = 0;
                while offset < total {
                    offsets.push_back(offset);
                    offset += FILE_CHUNK_SIZE as u64;
                }
                offsets
            })
            .unwrap_or_default();

        downloads.push(DownloadJob {
            server_index,
            sha256: sha256.to_string(),
            total_size,
            staging,
            in_flight: HashSet::new(),
            received: HashSet::new(),
            pending,
            received_bytes: 0,
            next_offset: 0,
        });
        drop(downloads);

        self.file_errors
            .lock()
            .unwrap()
            .remove(&(server_index, sha256.to_string()));
        true
    }

    /// Updates the automatic download threshold. `0` turns it off.
    pub fn set_auto_download_limit(&self, limit: u64) {
        self.auto_download_limit.store(limit, Ordering::Relaxed);
    }

    /// Queues every attachment that fits the automatic download limit.
    /// Called for stored messages, both history and live traffic.
    fn auto_download_attachments(&self, server_index: usize, attachments: &[Attachments]) {
        let limit = self.auto_download_limit.load(Ordering::Relaxed);
        if limit == 0 {
            return;
        }
        // Check what is already local under a short lock; staging the files
        // below does synchronous I/O and must not block other file lookups.
        let pending: Vec<(String, Option<u64>)> = {
            let local = self.local_files.lock().unwrap();
            attachments
                .iter()
                .filter_map(|attachment| {
                    let sha256 = attachment.file_sha256()?;
                    if local.contains_key(sha256) || !should_auto_download(attachment.size(), limit)
                    {
                        return None;
                    }
                    Some((sha256.to_string(), attachment.size()))
                })
                .collect()
        };
        for (sha256, size) in pending {
            self.queue_download_sized(server_index, &sha256, size);
        }
    }

    pub fn download_pending(&self, server_index: usize) -> bool {
        self.downloads
            .lock()
            .unwrap()
            .iter()
            .any(|job| job.server_index == server_index)
    }

    pub fn download_error(&self, server_index: usize, sha256: &str) -> Option<String> {
        self.file_errors
            .lock()
            .unwrap()
            .get(&(server_index, sha256.to_string()))
            .cloned()
    }

    /// Fraction of an in-flight download. `None` when it is not queued or its
    /// size is unknown.
    pub fn download_progress(&self, server_index: usize, sha256: &str) -> Option<f32> {
        let downloads = self.downloads.lock().unwrap();
        let job = downloads
            .iter()
            .find(|job| job.server_index == server_index && job.sha256 == sha256)?;
        let total = job.total_size?;
        (total > 0).then(|| (job.received_bytes as f32 / total as f32).clamp(0.0, 1.0))
    }

    /// True while the file has a queued or active download, even when the
    /// attachment did not carry its size.
    pub fn is_downloading(&self, server_index: usize, sha256: &str) -> bool {
        self.downloads
            .lock()
            .unwrap()
            .iter()
            .any(|job| job.server_index == server_index && job.sha256 == sha256)
    }

    /// Reserves one chunk for a download worker. Known-size files can have
    /// several chunks in flight; unknown-size files are reserved as a whole.
    /// The least-loaded file wins, so several attachments move together.
    fn claim_download_chunk(&self, server_index: usize) -> Option<DownloadClaim> {
        let mut downloads = self.downloads.lock().unwrap();

        let mut best = None;
        for (index, job) in downloads.iter().enumerate() {
            if job.server_index != server_index {
                continue;
            }
            let available = if job.total_size.is_some() {
                !job.pending.is_empty()
            } else {
                job.in_flight.is_empty()
            };
            if !available {
                continue;
            }
            let load = job.in_flight.len();
            if best.is_none_or(|current: usize| load < downloads[current].in_flight.len()) {
                best = Some(index);
            }
        }

        let index = best?;
        let job = &mut downloads[index];
        if job.total_size.is_some() {
            while let Some(offset) = job.pending.pop_front() {
                if job.received.contains(&offset) || job.in_flight.contains(&offset) {
                    continue;
                }
                job.in_flight.insert(offset);
                return Some(DownloadClaim {
                    sha256: job.sha256.clone(),
                    offset,
                });
            }
            None
        } else {
            let offset = job.next_offset;
            job.in_flight.insert(offset);
            Some(DownloadClaim {
                sha256: job.sha256.clone(),
                offset,
            })
        }
    }

    /// Returns an unfinished chunk to the queue after a connection failure.
    fn release_download_chunk(&self, server_index: usize, sha256: &str, offset: u64) {
        let mut downloads = self.downloads.lock().unwrap();
        let Some(job) = downloads
            .iter_mut()
            .find(|job| job.server_index == server_index && job.sha256 == sha256)
        else {
            return;
        };
        if job.in_flight.remove(&offset) && job.total_size.is_some() {
            job.pending.push_back(offset);
        }
    }

    /// Drops reservations left by the previous session generation.
    fn reset_download_claims(&self, server_index: usize) {
        let mut downloads = self.downloads.lock().unwrap();
        for job in downloads
            .iter_mut()
            .filter(|job| job.server_index == server_index)
        {
            if job.total_size.is_some() {
                for offset in job.in_flight.drain() {
                    job.pending.push_back(offset);
                }
            } else {
                job.in_flight.clear();
            }
        }
    }

    /// Writes one received chunk. Returns `true` when the whole file is now
    /// stored and the job was removed.
    fn receive_download_chunk(
        &self,
        server_index: usize,
        sha256: &str,
        offset: u64,
        more: bool,
        data: &[u8],
    ) -> Result<bool, String> {
        let mut downloads = self.downloads.lock().unwrap();
        let Some(position) = downloads
            .iter()
            .position(|job| job.server_index == server_index && job.sha256 == sha256)
        else {
            return Err("download is not pending".to_string());
        };

        let job = &downloads[position];
        let total = job.total_size;
        if let Some(expected) = total {
            if offset % FILE_CHUNK_SIZE as u64 != 0 || offset >= expected {
                return Err(format!(
                    "invalid chunk offset {offset} for {expected} bytes"
                ));
            }
            let wanted = (expected - offset).min(FILE_CHUNK_SIZE as u64) as usize;
            if data.len() != wanted {
                return Err(format!(
                    "chunk at {offset} has {} bytes, expected {wanted}",
                    data.len()
                ));
            }
        } else if offset != job.next_offset {
            return Err(format!(
                "chunk offset {offset} does not follow {}",
                job.next_offset
            ));
        }

        // A stale worker can arrive after its reservation was reset. The
        // bytes are identical, so ignore the duplicate instead of failing the
        // whole download.
        if job.received.contains(&offset) {
            downloads[position].in_flight.remove(&offset);
            return Ok(false);
        }

        {
            let job = &downloads[position];
            let mut file = OpenOptions::new()
                .write(true)
                .open(&job.staging)
                .map_err(|err| format!("open staging file: {err}"))?;
            file.seek(SeekFrom::Start(offset))
                .map_err(|err| format!("seek staging file: {err}"))?;
            file.write_all(data)
                .map_err(|err| format!("write chunk: {err}"))?;
        }

        let complete = {
            let job = &mut downloads[position];
            job.in_flight.remove(&offset);
            job.received.insert(offset);
            job.received_bytes += data.len() as u64;

            match job.total_size {
                Some(total) => {
                    if job.received_bytes > total {
                        return Err(format!(
                            "downloaded {} bytes, expected {total}",
                            job.received_bytes
                        ));
                    }
                    job.received_bytes == total
                }
                None => !more,
            }
        };

        if !complete {
            let job = &mut downloads[position];
            if job.total_size.is_none() {
                job.next_offset = offset + data.len() as u64;
            }
            return Ok(false);
        }

        let job = &downloads[position];
        if let Some(expected) = job.total_size
            && job.received_bytes != expected
        {
            return Err(format!(
                "downloaded {} bytes, expected {expected}",
                job.received_bytes
            ));
        }

        let staging = job.staging.clone();
        let sha256 = job.sha256.clone();
        let final_path = self.cache_dir.join(&sha256);
        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        if let Err(err) = std::fs::rename(&staging, &final_path) {
            let _ = std::fs::remove_file(&staging);
            downloads.remove(position);
            return Err(format!("store downloaded file: {err}"));
        }
        // The UI asks `cached_file` on every frame; publish the finished file
        // now instead of waiting for a cached negative lookup to expire.
        path_cache::record(&final_path, true);
        downloads.remove(position);
        drop(downloads);
        self.file_errors
            .lock()
            .unwrap()
            .remove(&(server_index, sha256.to_string()));

        Ok(true)
    }

    fn fail_download(&self, server_index: usize, sha256: &str, reason: String) {
        let mut downloads = self.downloads.lock().unwrap();
        if let Some(position) = downloads
            .iter()
            .position(|job| job.server_index == server_index && job.sha256 == sha256)
        {
            let job = downloads.remove(position);
            let _ = std::fs::remove_file(&job.staging);
        }
        drop(downloads);

        self.file_errors
            .lock()
            .unwrap()
            .insert((server_index, sha256.to_string()), reason);
    }

    /// Returns the loaded messages without copying the whole history. The
    /// chat view keeps this snapshot for one frame; new pages replace the
    /// `Arc` contents only when no frame is reading it.
    pub fn messages(&self, server_index: usize, chat: Uuid) -> Arc<Vec<ClientMessage>> {
        self.chat_messages
            .lock()
            .unwrap()
            .get(&(server_index, chat))
            .cloned()
            .unwrap_or_default()
    }

    pub fn history_status(&self, server_index: usize, chat: Uuid) -> ChatHistoryStatus {
        self.history_states
            .lock()
            .unwrap()
            .get(&(server_index, chat))
            .cloned()
            .unwrap_or_default()
    }

    /// Requests the newest history page once per chat. Later renders are
    /// no-ops until the response (or an error) updates the state.
    pub fn ensure_history(&self, server_index: usize, chat: Uuid) {
        let should_request = {
            let states = self.history_states.lock().unwrap();
            match states.get(&(server_index, chat)) {
                None => true,
                Some(state) => !state.loaded && !state.loading && state.error.is_none(),
            }
        };
        if should_request {
            self.enqueue_history(server_index, chat, None);
        }
    }

    /// Asks for the page before the oldest loaded message.
    pub fn request_older_history(&self, server_index: usize, chat: Uuid) -> bool {
        let should_request = {
            let states = self.history_states.lock().unwrap();
            match states.get(&(server_index, chat)) {
                Some(state) if state.loaded && state.has_more && !state.loading => true,
                _ => false,
            }
        };
        if !should_request {
            return false;
        }

        let Some(before) = self
            .messages(server_index, chat)
            .first()
            .map(|message| message.sent_at)
        else {
            return false;
        };
        self.enqueue_history(server_index, chat, Some(before))
    }

    /// Retries the last failed page, or starts from the newest page when
    /// nothing was loaded.
    pub fn retry_history(&self, server_index: usize, chat: Uuid) -> bool {
        {
            let mut states = self.history_states.lock().unwrap();
            let state = states.entry((server_index, chat)).or_default();
            if state.loading {
                return false;
            }
            state.error = None;
            if state.loaded && state.has_more {
                drop(states);
                return self.request_older_history(server_index, chat);
            }
        }

        let has_messages = !self.messages(server_index, chat).is_empty();
        let before = self
            .messages(server_index, chat)
            .first()
            .map(|message| message.sent_at)
            .filter(|_| has_messages);
        self.enqueue_history(server_index, chat, before)
    }

    fn enqueue_history(&self, server_index: usize, chat: Uuid, before: Option<u64>) -> bool {
        {
            let mut states = self.history_states.lock().unwrap();
            let state = states.entry((server_index, chat)).or_default();
            if state.loading {
                return false;
            }
            state.loading = true;
            state.error = None;
        }

        self.history_requests.lock().unwrap().push(HistoryRequest {
            server_index,
            chat,
            before,
        });
        true
    }

    /// Oldest pending page for this server, without removing it: a dropped
    /// connection can retry the same request after reconnect.
    fn next_history_request(&self, server_index: usize) -> Option<HistoryRequest> {
        self.history_requests
            .lock()
            .unwrap()
            .iter()
            .find(|request| request.server_index == server_index)
            .cloned()
    }

    fn store_history(
        &self,
        server_index: usize,
        chat: Uuid,
        history: Vec<ClientMessage>,
        has_more: bool,
    ) {
        let mut auto_download: Vec<(usize, Arc<[Attachments]>)> = Vec::new();
        {
            let mut messages = self.chat_messages.lock().unwrap();
            let list = messages.entry((server_index, chat)).or_default();
            let list = Arc::make_mut(list);
            for message in history {
                auto_download.push((server_index, message.attachments.clone()));
                if !list
                    .iter()
                    .any(|existing| existing.sent_at == message.sent_at)
                {
                    list.push(message);
                }
            }
            list.sort_by_key(|message| message.sent_at);
        }
        // Automatic downloads stage files, so they run after the message
        // store releases its lock.
        for (server_index, attachments) in auto_download {
            self.auto_download_attachments(server_index, &attachments);
        }

        self.history_requests
            .lock()
            .unwrap()
            .retain(|request| !(request.server_index == server_index && request.chat == chat));
        let mut states = self.history_states.lock().unwrap();
        let state = states.entry((server_index, chat)).or_default();
        state.loaded = true;
        state.loading = false;
        state.has_more = has_more;
        state.error = None;
        drop(states);
        self.save_chat_messages(server_index, chat);
    }

    fn fail_history(&self, server_index: usize, chat: Uuid, reason: String) {
        self.history_requests
            .lock()
            .unwrap()
            .retain(|request| !(request.server_index == server_index && request.chat == chat));
        let mut states = self.history_states.lock().unwrap();
        let state = states.entry((server_index, chat)).or_default();
        state.loading = false;
        state.error = Some(reason);
    }

    /// Chats known for a server, in the order the server delivered them.
    ///
    /// Shared rather than copied: the view reads this on every frame, and a
    /// deep clone of every chat (including its member list and permission
    /// sets) is pure overhead when the frame only needs to look at it.
    pub fn chats(&self, server_index: usize) -> Arc<Vec<ClientChat>> {
        self.chats
            .lock()
            .unwrap()
            .get(&server_index)
            .cloned()
            .unwrap_or_default()
    }

    /// Inserts or refreshes one chat, keeping the server's order.
    pub fn store_chat(&self, server_index: usize, chat: ClientChat) {
        let hashes = chat_file_hashes(&chat);
        {
            let mut chats = self.chats.lock().unwrap();
            let list = Arc::make_mut(chats.entry(server_index).or_default());
            if let Some(existing) = list.iter_mut().find(|existing| existing.uuid == chat.uuid) {
                *existing = chat;
            } else {
                list.push(chat);
            }
        }
        for hash in hashes {
            self.queue_download(server_index, &hash);
        }
        self.save_chats(server_index);
    }

    /// Merges a fetched chat list into the local cache.
    pub fn store_chats(&self, server_index: usize, incoming: Vec<ClientChat>) {
        let mut hashes = Vec::new();
        {
            let mut chats = self.chats.lock().unwrap();
            let list = Arc::make_mut(chats.entry(server_index).or_default());
            for chat in incoming {
                hashes.extend(chat_file_hashes(&chat));
                if let Some(existing) = list.iter_mut().find(|existing| existing.uuid == chat.uuid)
                {
                    *existing = chat;
                } else {
                    list.push(chat);
                }
            }
        }
        hashes.sort();
        hashes.dedup();
        for hash in hashes {
            self.queue_download(server_index, &hash);
        }
        self.save_chats(server_index);
    }

    /// Applies a live member avatar update and fetches the new image.
    fn update_member_avatar(
        &self,
        server_index: usize,
        chat_uuid: Uuid,
        member_uuid: Uuid,
        avatar_sha256: Option<String>,
    ) {
        {
            let mut chats = self.chats.lock().unwrap();
            let Some(list) = chats.get_mut(&server_index) else {
                return;
            };
            let Some(chat) = Arc::make_mut(list)
                .iter_mut()
                .find(|chat| chat.uuid == chat_uuid)
            else {
                return;
            };
            let Some(member) = chat
                .members
                .iter_mut()
                .find(|member| member.uuid == member_uuid)
            else {
                return;
            };
            member.avatar_sha256 = avatar_sha256.clone();
        }

        if let Some(hash) = avatar_sha256 {
            self.queue_download(server_index, &hash);
        }
        self.save_chats(server_index);
    }

    /// Applies a live nickname update to the cached chat member.
    fn update_member_nickname(
        &self,
        server_index: usize,
        chat_uuid: Uuid,
        member_uuid: Uuid,
        nickname: String,
    ) {
        {
            let mut chats = self.chats.lock().unwrap();
            let Some(list) = chats.get_mut(&server_index) else {
                return;
            };
            let Some(chat) = Arc::make_mut(list)
                .iter_mut()
                .find(|chat| chat.uuid == chat_uuid)
            else {
                return;
            };
            let Some(member) = chat
                .members
                .iter_mut()
                .find(|member| member.uuid == member_uuid)
            else {
                return;
            };
            member.nickname = Some(nickname);
        }
        self.save_chats(server_index);
    }

    /// Applies a live username update to the cached chat member.
    fn update_member_username(
        &self,
        server_index: usize,
        chat_uuid: Uuid,
        member_uuid: Uuid,
        username: Option<String>,
    ) {
        {
            let mut chats = self.chats.lock().unwrap();
            let Some(list) = chats.get_mut(&server_index) else {
                return;
            };
            let Some(chat) = Arc::make_mut(list)
                .iter_mut()
                .find(|chat| chat.uuid == chat_uuid)
            else {
                return;
            };
            let Some(member) = chat
                .members
                .iter_mut()
                .find(|member| member.uuid == member_uuid)
            else {
                return;
            };
            member.username = username;
        }
        self.save_chats(server_index);
    }

    /// Queues a chat creation. Returns `false` when one is already pending for
    /// this server.
    pub fn queue_chat_create(&self, server_index: usize, request: ChatCreateRequest) -> bool {
        let mut creates = self.chat_creates.lock().unwrap();
        if creates.contains_key(&server_index) {
            return false;
        }
        creates.insert(server_index, request);
        self.chat_create_attempts
            .lock()
            .unwrap()
            .insert(server_index, Instant::now());
        self.chat_create_errors
            .lock()
            .unwrap()
            .remove(&server_index);
        true
    }

    pub fn pending_chat_create(&self, server_index: usize) -> bool {
        self.chat_creates
            .lock()
            .unwrap()
            .contains_key(&server_index)
    }

    pub fn chat_create_error(&self, server_index: usize) -> Option<String> {
        self.chat_create_errors
            .lock()
            .unwrap()
            .get(&server_index)
            .cloned()
    }

    pub fn clear_chat_create_error(&self, server_index: usize) {
        self.chat_create_errors
            .lock()
            .unwrap()
            .remove(&server_index);
    }

    /// Returns the pending creation when its retry timer expired, and pushes
    /// the next attempt into the future so the worker never hammers the server.
    fn chat_create_to_send(&self, server_index: usize, now: Instant) -> Option<ChatCreateRequest> {
        let mut attempts = self.chat_create_attempts.lock().unwrap();
        let due = attempts.get(&server_index).is_some_and(|next| *next <= now);
        if !due {
            return None;
        }
        attempts.insert(server_index, now + MESSAGE_RETRY_INTERVAL);
        self.chat_creates
            .lock()
            .unwrap()
            .get(&server_index)
            .cloned()
    }

    fn finish_chat_create(&self, server_index: usize) {
        self.chat_creates.lock().unwrap().remove(&server_index);
        self.chat_create_attempts
            .lock()
            .unwrap()
            .remove(&server_index);
        self.chat_create_errors
            .lock()
            .unwrap()
            .remove(&server_index);
    }

    fn fail_chat_create(&self, server_index: usize, error: String) {
        self.chat_creates.lock().unwrap().remove(&server_index);
        self.chat_create_attempts
            .lock()
            .unwrap()
            .remove(&server_index);
        self.chat_create_errors
            .lock()
            .unwrap()
            .insert(server_index, error);
    }

    /// Starts one worker thread per auto-connect server, then the sequential
    /// retry loop for servers that stay disconnected.
    pub fn start_all(self: &Arc<Self>, config: &ClientConfig) {
        for (index, server) in config.servers.iter().enumerate() {
            if server.auto_connect {
                self.spawn_worker(index, server.clone());
            }
        }
        self.spawn_retry_loop();
    }

    /// Registers a server appended to the config and connects it immediately.
    pub fn add_server(self: &Arc<Self>, config_index: usize, server: ServerConfig) {
        let runtime = ServerRuntime {
            config_index,
            name: server.name.clone(),
            address: server.address(),
            status: ServerStatus::Offline,
            detail: None,
            generation: 0,
            metadata: None,
        };
        self.runtimes.lock().unwrap().push(runtime);
        self.configs.lock().unwrap().push(server.clone());

        if server.auto_connect {
            self.spawn_worker(config_index, server);
        }
    }

    fn spawn_worker(self: &Arc<Self>, index: usize, config: ServerConfig) {
        // Mark the server before the thread starts so the retry loop cannot
        // start a second attempt in the same tick.
        let Some(generation) = self.start_attempt(index) else {
            return;
        };

        let keys_dir = self.keys_dir.clone();
        let net = self.clone();
        std::thread::Builder::new()
            .name(format!("tamuco-net-{}", config.name))
            .spawn(move || worker_connect(index, config, generation, keys_dir, net))
            .map_err(|err| eprintln!("tamuco: failed to start net worker: {err}"))
            .ok();
    }

    /// Starts the fixed pool of download sockets for one connected session.
    /// Each worker connects lazily, so an idle server keeps only its session
    /// socket open.
    fn spawn_download_workers(
        self: &Arc<Self>,
        index: usize,
        config: &ServerConfig,
        generation: u64,
    ) {
        for worker in 0..DOWNLOAD_WORKERS {
            let net = self.clone();
            let config = config.clone();
            let keys_dir = self.keys_dir.clone();
            std::thread::Builder::new()
                .name(format!("tamuco-download-{index}-{worker}"))
                .spawn(move || download_worker(index, config, generation, keys_dir, net))
                .map_err(|err| eprintln!("tamuco: failed to start download worker: {err}"))
                .ok();
        }
    }

    /// One background thread walks disconnected servers in config order and
    /// retries them one by one. Attempts never overlap, which keeps the
    /// challenge solver from competing with itself.
    fn spawn_retry_loop(self: &Arc<Self>) {
        let net = self.clone();
        std::thread::Builder::new()
            .name("tamuco-net-retry".to_string())
            .spawn(move || {
                loop {
                    std::thread::sleep(RETRY_INTERVAL);

                    let configs = net.configs.lock().unwrap().clone();
                    for (index, config) in configs.into_iter().enumerate() {
                        if !config.auto_connect {
                            continue;
                        }
                        let disconnected = net.status(index).is_some_and(|status| {
                            matches!(status, ServerStatus::Offline | ServerStatus::Error)
                        });
                        if disconnected {
                            let Some(generation) = net.start_attempt(index) else {
                                continue;
                            };
                            worker_connect(
                                index,
                                config,
                                generation,
                                net.keys_dir.clone(),
                                net.clone(),
                            );
                        }
                    }
                }
            })
            .map_err(|err| eprintln!("tamuco: failed to start net retry loop: {err}"))
            .ok();
    }

    fn status(&self, index: usize) -> Option<ServerStatus> {
        self.runtimes
            .lock()
            .unwrap()
            .iter()
            .find(|runtime| runtime.config_index == index)
            .map(|runtime| runtime.status)
    }

    fn set_runtime(
        &self,
        index: usize,
        generation: u64,
        status: ServerStatus,
        detail: Option<String>,
    ) {
        let mut runtimes = self.runtimes.lock().unwrap();
        if let Some(runtime) = runtimes
            .iter_mut()
            .find(|runtime| runtime.config_index == index)
        {
            if runtime.generation == generation {
                runtime.status = status;
                runtime.detail = detail;
            }
        }
    }

    /// Returns messages whose retry timer expired and marks them as attempted.
    fn due_messages(&self, server_index: usize, now: Instant) -> Vec<PendingMessage> {
        let mut outbox = self.outbox.lock().unwrap();
        let mut due = Vec::new();

        for message in outbox.iter_mut() {
            if message.server_index != server_index || message.next_attempt > now {
                continue;
            }
            message.attempts += 1;
            message.next_attempt = now + MESSAGE_RETRY_INTERVAL;
            due.push(message.clone());
        }

        due
    }

    /// Stores the authoritative echo. Duplicate `sent_at` values are ignored,
    /// so a repeated echo or a reconnect backfill cannot double-insert.
    fn store_message(&self, server_index: usize, message: ClientMessage) {
        self.auto_download_attachments(server_index, &message.attachments);
        let chat = message.chat_uuid;
        let preview = message.clone();
        {
            let mut messages = self.chat_messages.lock().unwrap();
            let list = messages.entry((server_index, chat)).or_default();
            let list = Arc::make_mut(list);

            if list
                .iter()
                .any(|existing| existing.sent_at == message.sent_at)
            {
                drop(messages);
                self.store_preview(server_index, preview);
                return;
            }

            list.push(message);
            list.sort_by_key(|message| message.sent_at);
        }
        self.store_preview(server_index, preview);
        self.save_chat_messages(server_index, chat);
    }

    fn store_preview(&self, server_index: usize, message: ClientMessage) {
        let mut previews = self.chat_previews.lock().unwrap();
        let slot = previews
            .entry((server_index, message.chat_uuid))
            .or_insert_with(|| message.clone());
        if message.sent_at >= slot.sent_at {
            *slot = message;
        }
    }

    /// Applies the latest-message response for the chat list.
    fn store_previews(&self, server_index: usize, previews: Vec<ChatPreview>) {
        let mut stored = self.chat_previews.lock().unwrap();
        for preview in previews {
            match preview.message {
                Some(message) => {
                    let slot = stored
                        .entry((server_index, preview.chat))
                        .or_insert_with(|| message.clone());
                    if message.sent_at >= slot.sent_at {
                        *slot = message;
                    }
                }
                None => {
                    stored.remove(&(server_index, preview.chat));
                }
            }
        }
    }

    /// Latest known message for a chat, used by the chat list.
    pub fn last_message(&self, server_index: usize, chat: Uuid) -> Option<ClientMessage> {
        self.chat_previews
            .lock()
            .unwrap()
            .get(&(server_index, chat))
            .cloned()
    }

    fn complete_message(&self, server_index: usize, client_msg_id: Uuid, message: ClientMessage) {
        self.outbox
            .lock()
            .unwrap()
            .retain(|pending| pending.client_msg_id != client_msg_id);
        self.store_message(server_index, message);
    }

    fn reject_message(&self, server_index: usize, client_msg_id: Uuid, chat: Uuid, reason: String) {
        self.outbox
            .lock()
            .unwrap()
            .retain(|pending| pending.client_msg_id != client_msg_id);
        self.rejected.lock().unwrap().push(RejectedMessage {
            server_index,
            client_msg_id,
            chat,
            reason,
        });
    }
}

fn worker_connect(
    index: usize,
    config: ServerConfig,
    generation: u64,
    keys_dir: PathBuf,
    net: Arc<NetState>,
) {
    // One attempt per call. The retry loop invokes this again later if the
    // server stays disconnected; there is no keep-alive packet yet.
    if !net.is_current(index, generation) {
        return;
    }

    let key_path = client_key_path(&keys_dir, &config);

    match connect_api(&config, &key_path) {
        Ok((api, access, metadata)) => {
            if !net.is_current(index, generation) {
                return;
            }
            net.set_metadata(index, generation, metadata);

            match access {
                ConnectionAccess::FULL => {
                    net.clear_registration(index);
                    net.set_runtime(index, generation, ServerStatus::Online, None);
                    session_loop(index, &config, generation, api, &net);
                }
                ConnectionAccess::REGISTERING => {
                    net.begin_registration(index, &config, generation, false);
                    registration_loop(index, &config, generation, api, &net);
                }
                ConnectionAccess::RECOVERY => {
                    net.begin_registration(index, &config, generation, true);
                    recovery_loop(index, &config, generation, api, &net);
                }
            }
        }
        Err(err) => {
            if !net.is_current(index, generation) {
                return;
            }
            eprintln!(
                "tamuco: server '{}' ({}) is unavailable: {err}",
                config.name,
                config.address()
            );
            net.set_runtime(index, generation, ServerStatus::Error, Some(err));
        }
    }
}

/// Stable per-server key file. Older builds named key files after the server
/// display name; move those to the UUID name so renames and metadata adoption
/// cannot lose the client identity.
fn client_key_path(keys_dir: &Path, config: &ServerConfig) -> PathBuf {
    let uuid_path = keys_dir.join(format!("{}.key", config.client_uuid()));
    if uuid_path.exists() {
        return uuid_path;
    }

    let legacy_path = keys_dir.join(format!("{}.key", sanitize_file_stem(&config.name)));
    if legacy_path.exists() {
        if std::fs::rename(&legacy_path, &uuid_path).is_ok() {
            return uuid_path;
        }
        return legacy_path;
    }

    uuid_path
}

/// Waits for the first-connection password from the UI, sends `SetRecovery`,
/// then hands the still-open connection to the normal session loop.
fn registration_loop(
    index: usize,
    config: &ServerConfig,
    generation: u64,
    mut api: Api,
    net: &Arc<NetState>,
) {
    loop {
        std::thread::sleep(REGISTRATION_POLL_INTERVAL);

        if !net.is_current(index, generation) {
            return;
        }

        let Some(secret) = net.take_recovery_submission(index) else {
            continue;
        };

        match api.set_recovery(secret) {
            Ok(ConnectionAccess::FULL) => {
                if !net.is_current(index, generation) {
                    return;
                }
                net.clear_registration(index);
                net.set_runtime(index, generation, ServerStatus::Online, None);
                session_loop(index, config, generation, api, net);
                return;
            }
            Ok(other) => {
                let detail = format!("unexpected access after SetRecovery: {other:?}");
                net.set_registration_error(index, generation, detail.clone());
                net.set_runtime(index, generation, ServerStatus::Error, Some(detail));
                return;
            }
            Err(err) => {
                let detail = err.to_string();
                eprintln!(
                    "tamuco: server '{}' ({}) registration failed: {detail}",
                    config.name,
                    config.address()
                );
                net.set_registration_error(index, generation, detail.clone());
                net.set_runtime(index, generation, ServerStatus::Error, Some(detail));
                return;
            }
        }
    }
}

/// Waits for the recovery password from the UI, sends `KeyRecovery`, then
/// hands the still-open connection to the normal session loop. Used when the
/// server recognised this client's key but requires the recovery password.
fn recovery_loop(
    index: usize,
    config: &ServerConfig,
    generation: u64,
    mut api: Api,
    net: &Arc<NetState>,
) {
    loop {
        std::thread::sleep(REGISTRATION_POLL_INTERVAL);

        if !net.is_current(index, generation) {
            return;
        }

        let Some(secret) = net.take_recovery_submission(index) else {
            continue;
        };

        match api.key_recovery(secret) {
            Ok(ConnectionAccess::FULL) => {
                if !net.is_current(index, generation) {
                    return;
                }
                net.clear_registration(index);
                net.set_runtime(index, generation, ServerStatus::Online, None);
                session_loop(index, config, generation, api, net);
                return;
            }
            Ok(other) => {
                let detail = format!("unexpected access after KeyRecovery: {other:?}");
                net.set_registration_error(index, generation, detail.clone());
                net.set_runtime(index, generation, ServerStatus::Error, Some(detail));
                return;
            }
            Err(err) => {
                let detail = err.to_string();
                eprintln!(
                    "tamuco: server '{}' ({}) recovery failed: {detail}",
                    config.name,
                    config.address()
                );
                net.set_registration_error(index, generation, detail.clone());
                net.set_runtime(index, generation, ServerStatus::Error, Some(detail));
                return;
            }
        }
    }
}

/// Handles a server push that arrives while the session loop waits for a
/// response. Returns the packet unchanged when it is not a known push.
fn dispatch_push(net: &NetState, index: usize, packet: Server) -> Option<Server> {
    match packet {
        Server::NewMessage {
            message,
            client_msg_id,
        } => {
            match client_msg_id {
                Some(client_msg_id) => net.complete_message(index, client_msg_id, message),
                None => net.store_message(index, message),
            }
            None
        }
        Server::NewChat(chat) => {
            net.store_chat(index, chat);
            None
        }
        Server::ChatCreationFailed(reason) => {
            net.fail_chat_create(index, chat_failure_text(reason));
            None
        }
        Server::ChatMemberInfoUpdated {
            chat,
            uuid,
            nickname,
        } => {
            net.update_member_nickname(index, chat, uuid, nickname);
            None
        }
        Server::UserAvatarUpdated { .. } => None,
        Server::UsernameUpdated { .. } => None,
        Server::UsernameRejected { reason } => {
            net.username_errors.lock().unwrap().insert(index, reason);
            None
        }
        Server::ChatMemberUsernameUpdated {
            chat,
            uuid,
            username,
        } => {
            net.update_member_username(index, chat, uuid, username);
            None
        }
        Server::ChatMemberAvatarUpdated {
            chat,
            uuid,
            avatar_sha256,
        } => {
            net.update_member_avatar(index, chat, uuid, avatar_sha256);
            None
        }
        other => Some(other),
    }
}

/// Sends one packet and reads until `expected` matches. Server pushes that
/// arrive in between are applied to [`NetState`] instead of being mistaken
/// for the response.
fn request_until(
    api: &mut Api,
    net: &NetState,
    index: usize,
    packet: Client,
    expected: impl Fn(&Server) -> bool,
) -> Result<Server, String> {
    api.notify(packet).map_err(|err| err.to_string())?;
    loop {
        let response = api.recv().map_err(|err| err.to_string())?;
        if expected(&response) {
            return Ok(response);
        }
        if let Some(other) = dispatch_push(net, index, response) {
            return Err(format!("unexpected packet: {other:?}"));
        }
    }
}

/// Reads one upload acknowledgement while applying server pushes that arrive
/// between the chunks of an upload window.
fn receive_upload_ack(api: &mut Api, net: &NetState, index: usize) -> Result<Server, String> {
    loop {
        let response = api.recv().map_err(|err| err.to_string())?;
        if matches!(
            response,
            Server::FileUploaded { .. } | Server::FileError { .. }
        ) {
            return Ok(response);
        }
        if let Some(other) = dispatch_push(net, index, response) {
            return Err(format!("unexpected packet: {other:?}"));
        }
    }
}

/// Keeps the connection open, drains the outbox and moves file chunks. Returns
/// on any connection error; the retry loop reconnects and all queues survive.
fn session_loop(
    index: usize,
    config: &ServerConfig,
    generation: u64,
    mut api: Api,
    net: &Arc<NetState>,
) {
    if !net.is_current(index, generation) {
        return;
    }

    // File transfers get their own sockets. The session socket stays free for
    // messages, history and uploads while several download chunks run.
    net.spawn_download_workers(index, config, generation);

    // `ClientInfo` has no acknowledgement; the server broadcasts member updates
    // only when the nickname actually changes.
    let profile = net.profile_for(index);
    if let Some(nickname) = profile.nickname.clone() {
        let version = env!("CARGO_PKG_VERSION").to_string();
        if let Err(err) = api.notify(Client::ClientInfo { nickname, version }) {
            eprintln!(
                "tamuco: server '{}' ({}) failed to send ClientInfo: {err}",
                config.name,
                config.address()
            );
            net.set_runtime(
                index,
                generation,
                ServerStatus::Error,
                Some(err.to_string()),
            );
            return;
        }
    }

    // The handle is server-specific and optional; sending `None` clears an
    // old handle when the config field was emptied.
    let username = net.username_for(index);
    match request_until(
        &mut api,
        net,
        index,
        Client::SetUsername {
            username: username.clone(),
        },
        |packet| {
            matches!(
                packet,
                Server::UsernameUpdated { .. } | Server::UsernameRejected { .. }
            )
        },
    ) {
        Ok(Server::UsernameUpdated { .. }) => {
            net.clear_username_error(index);
        }
        Ok(Server::UsernameRejected { reason }) => {
            eprintln!(
                "tamuco: server '{}' ({}) rejected username '{}': {reason}",
                config.name,
                config.address(),
                username.unwrap_or_default()
            );
            net.username_errors.lock().unwrap().insert(index, reason);
        }
        Ok(_) => {}
        Err(err) => {
            eprintln!(
                "tamuco: server '{}' ({}) username update failed: {err}",
                config.name,
                config.address()
            );
            net.set_runtime(index, generation, ServerStatus::Error, Some(err));
            return;
        }
    }

    // Pull the server's chat list. The server fills the viewer-relative
    // representation, so members outside this client are only virtual UUIDs.
    match request_until(
        &mut api,
        net,
        index,
        Client::GetChats { chats: Vec::new() },
        |packet| matches!(packet, Server::ChatList { .. }),
    ) {
        Ok(Server::ChatList { chats }) => {
            if net.is_current(index, generation) {
                let chat_ids = chats.iter().map(|chat| chat.uuid).collect::<Vec<_>>();
                net.store_chats(index, chats);
                if !chat_ids.is_empty() {
                    match request_until(
                        &mut api,
                        net,
                        index,
                        Client::GetChatPreviews { chats: chat_ids },
                        |packet| matches!(packet, Server::ChatPreviews { .. }),
                    ) {
                        Ok(Server::ChatPreviews { previews }) => {
                            if net.is_current(index, generation) {
                                net.store_previews(index, previews);
                            }
                        }
                        Ok(_) => {}
                        Err(err) => {
                            eprintln!(
                                "tamuco: server '{}' ({}) failed to load chat previews: {err}",
                                config.name,
                                config.address()
                            );
                        }
                    }
                }
            }
        }
        Ok(_) => {}
        Err(err) => {
            eprintln!(
                "tamuco: server '{}' ({}) failed to load chats: {err}",
                config.name,
                config.address()
            );
            net.set_runtime(index, generation, ServerStatus::Error, Some(err));
            return;
        }
    }

    // Avatar bytes are uploaded like any other file; the digest is computed
    // once per avatar path and reused for every server.
    let avatar = profile
        .avatar
        .clone()
        .and_then(|path| net.avatar_source(path));
    if let Some((path, sha256)) = &avatar {
        if !net.queue_upload(index, path.clone(), sha256.clone()) {
            eprintln!(
                "tamuco: server '{}' ({}) cannot upload avatar '{}'",
                config.name,
                config.address(),
                path.display()
            );
        }
    }
    let mut avatar_announced = false;

    loop {
        if !net.is_current(index, generation) {
            return;
        }

        // Uploads run before chat creation so an avatar referenced by a new
        // chat is already stored when the server accepts it. A whole window is
        // written before reading acknowledgements: this keeps TCP busy and
        // avoids one round trip per chunk. The window may contain chunks of
        // several files, so acknowledgements are matched by digest.
        let chunks = net.next_upload_batch(index);
        if !chunks.is_empty() {
            let mut pending: HashMap<String, VecDeque<u64>> = HashMap::new();
            for chunk in &chunks {
                pending
                    .entry(chunk.sha256.clone())
                    .or_default()
                    .push_back(chunk.data.len() as u64);
            }
            let ack_count = chunks.len();

            for chunk in chunks {
                let packet = Client::UploadFile {
                    sha256: chunk.sha256,
                    offset: chunk.offset,
                    total_size: chunk.total_size,
                    data: chunk.data,
                };
                if let Err(err) = api.notify(packet) {
                    eprintln!(
                        "tamuco: server '{}' ({}) upload failed: {err}",
                        config.name,
                        config.address()
                    );
                    net.set_runtime(
                        index,
                        generation,
                        ServerStatus::Error,
                        Some(err.to_string()),
                    );
                    return;
                }
            }

            for _ in 0..ack_count {
                match receive_upload_ack(&mut api, net, index) {
                    Ok(Server::FileUploaded { sha256, .. }) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        let Some(sent) =
                            pending.get_mut(&sha256).and_then(|sizes| sizes.pop_front())
                        else {
                            eprintln!(
                                "tamuco: server '{}' ({}) sent an unexpected upload ack for {sha256}",
                                config.name,
                                config.address()
                            );
                            net.set_runtime(
                                index,
                                generation,
                                ServerStatus::Error,
                                Some("unexpected upload acknowledgement".to_string()),
                            );
                            return;
                        };
                        net.advance_upload(index, &sha256, sent);
                    }
                    Ok(Server::FileError { sha256, reason }) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        if pending
                            .get_mut(&sha256)
                            .and_then(|sizes| sizes.pop_front())
                            .is_none()
                        {
                            eprintln!(
                                "tamuco: server '{}' ({}) sent an unexpected upload error for {sha256}",
                                config.name,
                                config.address()
                            );
                            net.set_runtime(
                                index,
                                generation,
                                ServerStatus::Error,
                                Some("unexpected upload error".to_string()),
                            );
                            return;
                        }
                        net.fail_upload(index, &sha256, reason);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        eprintln!(
                            "tamuco: server '{}' ({}) upload failed: {err}",
                            config.name,
                            config.address()
                        );
                        net.set_runtime(index, generation, ServerStatus::Error, Some(err));
                        return;
                    }
                }
            }
        }

        // Once the avatar file is stored, bind it to the user. Sending `None`
        // clears an avatar that was removed from the config.
        if !avatar_announced && !net.upload_pending(index) {
            let announce = if profile.avatar.is_none() {
                Some(None)
            } else {
                match &avatar {
                    Some((_, sha256)) if net.is_uploaded(index, sha256) => {
                        Some(Some(sha256.clone()))
                    }
                    _ => None,
                }
            };

            if let Some(avatar_sha256) = announce {
                let requested = avatar_sha256.clone();
                match request_until(
                    &mut api,
                    net,
                    index,
                    Client::SetUserAvatar { avatar_sha256 },
                    |packet| matches!(packet, Server::UserAvatarUpdated { .. }),
                ) {
                    Ok(Server::UserAvatarUpdated { avatar_sha256 }) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        if avatar_sha256 == requested {
                            avatar_announced = true;
                        } else {
                            // The server no longer has the file (for example
                            // after its storage was wiped); upload it again.
                            eprintln!(
                                "tamuco: server '{}' ({}) rejected avatar update",
                                config.name,
                                config.address()
                            );
                            if let Some((path, sha256)) = &avatar {
                                net.forget_uploaded(index, sha256);
                                net.queue_upload(index, path.clone(), sha256.clone());
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        eprintln!(
                            "tamuco: server '{}' ({}) avatar update failed: {err}",
                            config.name,
                            config.address()
                        );
                        net.set_runtime(index, generation, ServerStatus::Error, Some(err));
                        return;
                    }
                }
            }
        }

        // History pages are loaded lazily when a chat is opened and whenever
        // the user asks for older messages.
        if let Some(request) = net.next_history_request(index) {
            let packet = Client::GetChatHistory {
                chat: request.chat,
                before: request.before,
                limit: MAX_CHAT_HISTORY_MESSAGES,
            };
            match request_until(&mut api, net, index, packet, |packet| {
                matches!(packet, Server::ChatHistory { .. })
            }) {
                Ok(Server::ChatHistory {
                    chat,
                    history,
                    has_more,
                }) => {
                    if !net.is_current(index, generation) {
                        return;
                    }
                    net.store_history(index, chat, history, has_more);
                }
                Ok(_) => {}
                Err(err) => {
                    if !net.is_current(index, generation) {
                        return;
                    }
                    net.fail_history(index, request.chat, err.clone());
                    eprintln!(
                        "tamuco: server '{}' ({}) history load failed: {err}",
                        config.name,
                        config.address()
                    );
                    net.set_runtime(index, generation, ServerStatus::Error, Some(err));
                    return;
                }
            }
        }

        if !net.upload_pending(index) {
            if let Some(request) = net.chat_create_to_send(index, Instant::now()) {
                let packet = Client::CreateChat {
                    name: request.name,
                    unique_name: request.unique_name,
                    description: request.description,
                    avatar_sha256: request.avatar_sha256,
                    members: request.members.into_boxed_slice(),
                };

                match request_until(&mut api, net, index, packet, |packet| {
                    matches!(packet, Server::NewChat(_) | Server::ChatCreationFailed(_))
                }) {
                    Ok(Server::NewChat(chat)) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        net.store_chat(index, chat);
                        net.finish_chat_create(index);
                    }
                    Ok(Server::ChatCreationFailed(reason)) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        net.fail_chat_create(index, chat_failure_text(reason));
                    }
                    Ok(_) => {}
                    Err(err) => {
                        eprintln!(
                            "tamuco: server '{}' ({}) create chat failed: {err}",
                            config.name,
                            config.address()
                        );
                        net.set_runtime(index, generation, ServerStatus::Error, Some(err));
                        return;
                    }
                }
                continue;
            }
        }

        let due = net.due_messages(index, Instant::now());
        if due.is_empty() {
            // The session is idle, but the server can still push packets here:
            // messages from other users and chats we were just added to. Read
            // them before sleeping instead of waiting for the next request.
            match api.try_recv() {
                Ok(Some(packet)) => {
                    if let Some(other) = dispatch_push(net, index, packet) {
                        eprintln!(
                            "tamuco: server '{}' ({}) unexpected idle packet: {other:?}",
                            config.name,
                            config.address()
                        );
                    }
                }
                Ok(None) => std::thread::sleep(OUTBOX_POLL_INTERVAL),
                Err(err) => {
                    eprintln!(
                        "tamuco: server '{}' ({}) idle receive failed: {err}",
                        config.name,
                        config.address()
                    );
                    net.set_runtime(
                        index,
                        generation,
                        ServerStatus::Error,
                        Some(err.to_string()),
                    );
                    return;
                }
            }
            continue;
        }

        for pending in due {
            if !net.is_current(index, generation) {
                return;
            }

            let client_msg_id = pending.client_msg_id;
            let packet = Client::SendMessage {
                client_msg_id,
                chat: pending.chat,
                content: pending.content.clone(),
                formatting: pending.formatting.clone(),
                attachments: pending.attachments.clone(),
            };

            match request_until(&mut api, net, index, packet, |packet| match packet {
                Server::NewMessage {
                    client_msg_id: Some(echo),
                    ..
                } => *echo == client_msg_id,
                Server::SendMessageRejected {
                    client_msg_id: rejected,
                    ..
                } => *rejected == client_msg_id,
                _ => false,
            }) {
                Ok(Server::NewMessage { message, .. }) => {
                    if !net.is_current(index, generation) {
                        return;
                    }
                    net.complete_message(index, client_msg_id, message);
                }
                Ok(Server::SendMessageRejected {
                    client_msg_id,
                    chat,
                    reason,
                }) => {
                    if !net.is_current(index, generation) {
                        return;
                    }
                    net.reject_message(index, client_msg_id, chat, reason);
                }
                Ok(_) => {}
                Err(err) => {
                    eprintln!(
                        "tamuco: server '{}' ({}) send failed: {err}",
                        config.name,
                        config.address()
                    );
                    net.set_runtime(index, generation, ServerStatus::Error, Some(err));
                    return;
                }
            }
        }
    }
}

/// One download socket. It reserves chunks from the shared queue, requests
/// them one at a time, and writes each reply at its proper offset. A lost
/// connection only returns its current chunk to the queue; the file keeps its
/// progress and another worker (or a reconnect) continues from there.
fn download_worker(
    index: usize,
    config: ServerConfig,
    generation: u64,
    keys_dir: PathBuf,
    net: Arc<NetState>,
) {
    let key_path = client_key_path(&keys_dir, &config);
    let mut api: Option<Api> = None;

    loop {
        if !net.is_current(index, generation) {
            return;
        }

        let Some(claim) = net.claim_download_chunk(index) else {
            std::thread::sleep(DOWNLOAD_POLL_INTERVAL);
            continue;
        };

        if api.is_none() {
            match connect_api_role(&config, &key_path, ConnectionRole::FileTransfer) {
                Ok((connection, ConnectionAccess::FULL, _)) => api = Some(connection),
                Ok((_, access, _)) => {
                    eprintln!(
                        "tamuco: server '{}' ({}) download connection has {access:?} access",
                        config.name,
                        config.address()
                    );
                    net.release_download_chunk(index, &claim.sha256, claim.offset);
                    std::thread::sleep(DOWNLOAD_RETRY_INTERVAL);
                    continue;
                }
                Err(err) => {
                    eprintln!(
                        "tamuco: server '{}' ({}) download connection failed: {err}",
                        config.name,
                        config.address()
                    );
                    net.release_download_chunk(index, &claim.sha256, claim.offset);
                    std::thread::sleep(DOWNLOAD_RETRY_INTERVAL);
                    continue;
                }
            }
        }

        if !net.is_current(index, generation) {
            return;
        }

        let packet = Client::RequestFile {
            sha256: claim.sha256.clone(),
            offset: claim.offset,
        };
        let response = {
            let connection = api.as_mut().expect("connected above");
            request_file_reply(connection, packet)
        };

        let response = match response {
            Ok(response) => response,
            Err(err) => {
                // The server or the network went away. Return the chunk so a
                // later connection can retry it; the staging file stays.
                api = None;
                net.release_download_chunk(index, &claim.sha256, claim.offset);
                eprintln!(
                    "tamuco: server '{}' ({}) download connection lost: {err}",
                    config.name,
                    config.address()
                );
                std::thread::sleep(DOWNLOAD_RETRY_INTERVAL);
                continue;
            }
        };

        if !net.is_current(index, generation) {
            return;
        }

        match response {
            Server::FileChunk {
                sha256,
                offset,
                more,
                data,
            } => {
                if let Err(reason) = net.receive_download_chunk(index, &sha256, offset, more, &data)
                {
                    // Another worker may have completed the file while this
                    // stale chunk was in flight; that is not an error.
                    if net.cached_file(&sha256).is_none() {
                        net.fail_download(index, &sha256, reason);
                    }
                }
            }
            Server::FileNotFound { sha256 } => {
                net.fail_download(index, &sha256, "файл не найден на сервере".to_string());
            }
            Server::FileError { sha256, reason } => {
                net.fail_download(index, &sha256, reason);
            }
            other => {
                eprintln!(
                    "tamuco: server '{}' ({}) unexpected download reply: {other:?}",
                    config.name,
                    config.address()
                );
                net.fail_download(
                    index,
                    &claim.sha256,
                    "unexpected reply from server".to_string(),
                );
            }
        }
    }
}

/// File-transfer sockets only carry file replies; there are no pushed chat
/// messages on them. Reading one exact reply also detects a server that mixed
/// up the streams.
fn request_file_reply(api: &mut Api, packet: Client) -> Result<Server, String> {
    api.notify(packet).map_err(|err| err.to_string())?;
    let response = api.recv().map_err(|err| err.to_string())?;
    match response {
        Server::FileChunk { .. } | Server::FileNotFound { .. } | Server::FileError { .. } => {
            Ok(response)
        }
        other => Err(format!("unexpected file-transfer packet: {other:?}")),
    }
}

/// Writes `bytes` to `path` through a temporary file, so a crash or a failed
/// rename never leaves a half-written cache file behind.
fn write_atomic(path: &Path, bytes: &[u8]) {
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(err) = std::fs::create_dir_all(parent) {
        eprintln!(
            "tamuco: failed to create chat cache directory '{}': {err}",
            parent.display()
        );
        return;
    }

    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);

    if let Err(err) = std::fs::write(&tmp, bytes) {
        eprintln!(
            "tamuco: failed to write chat cache file '{}': {err}",
            tmp.display()
        );
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    // `rename` replaces the destination on Unix but not on Windows.
    let _ = std::fs::remove_file(path);
    if let Err(err) = std::fs::rename(&tmp, path) {
        eprintln!(
            "tamuco: failed to store chat cache file '{}': {err}",
            path.display()
        );
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Copies a just-uploaded file into `cache/<sha256>` on a detached thread, so
/// the sender still has its attachment after a restart. Any failure is
/// harmless: the file is downloaded from the server later.
fn copy_uploaded_file(cache_dir: &Path, source: &Path, sha256: &str) {
    let final_path = cache_dir.join(sha256);
    if final_path.exists() {
        path_cache::record(&final_path, true);
        return;
    }

    // Must not look like a digest, so `cached_file` never returns a partial
    // file while the copy is running.
    let staging = cache_dir.join(format!("{sha256}.upload-part"));
    let result = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(cache_dir)?;
        std::fs::copy(source, &staging)?;
        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        std::fs::rename(&staging, &final_path)?;
        Ok(())
    })();
    match result {
        Ok(()) => path_cache::record(&final_path, true),
        Err(_) => {
            let _ = std::fs::remove_file(&staging);
        }
    }
}

/// Whether an attachment of this size may download without a click.
///
/// `limit == 0` disables automatic downloads. Attachments without a size in
/// their metadata (legacy photos) are treated as small enough.
fn should_auto_download(size: Option<u64>, limit: u64) -> bool {
    limit > 0 && size.is_none_or(|size| size > 0 && size <= limit)
}

/// Every stored digest referenced by a chat or one of its members.
fn chat_file_hashes(chat: &ClientChat) -> Vec<String> {
    let mut hashes = Vec::new();
    if let Some(hash) = &chat.avatar_sha256 {
        hashes.push(hash.clone());
    }
    for member in chat.members.iter() {
        if let Some(hash) = &member.avatar_sha256 {
            hashes.push(hash.clone());
        }
    }
    hashes
}

/// Lowercase hex SHA-256 digest, the only form the server stores.
fn is_sha256_hex(value: &str) -> bool {
    value.len() == SHA256_HEX_LEN
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut encoded, "{byte:02x}");
    }
    encoded
}

/// Converts a server creation failure into a message the dialog can show.
fn chat_failure_text(reason: CreateChatFailedReason) -> String {
    match reason {
        CreateChatFailedReason::UniqueNameAlreadyExist => {
            "a chat with this unique name already exists".to_string()
        }
        CreateChatFailedReason::UuidMatchTryAgain => {
            "server could not allocate a chat UUID, please try again".to_string()
        }
        CreateChatFailedReason::InvalidRequest { reason } => reason,
    }
}

fn connect_api(
    config: &ServerConfig,
    key_path: &Path,
) -> Result<(Api, ConnectionAccess, ServerMetadata), String> {
    connect_api_role(config, key_path, ConnectionRole::Session)
}

fn connect_api_role(
    config: &ServerConfig,
    key_path: &Path,
    role: ConnectionRole,
) -> Result<(Api, ConnectionAccess, ServerMetadata), String> {
    let mut api = Api::load_or_create(config.client_uuid(), key_path)
        .map_err(|err| format!("client key: {err}"))?;

    match config.pinned_key() {
        Ok(Some(key)) => api.pin_server_key(key),
        Ok(None) => {}
        Err(err) => return Err(err),
    }

    let access = match role {
        ConnectionRole::Session => api.connect(&config.host, config.port),
        ConnectionRole::FileTransfer => api.connect_file_transfer(&config.host, config.port),
    }
    .map_err(|err| err.to_string())?;
    let metadata = api
        .server_metadata()
        .cloned()
        .ok_or_else(|| "server metadata missing after connect".to_string())?;

    Ok((api, access, metadata))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::chat::SizedNickname;

    fn test_net() -> NetState {
        let cache_dir = std::env::temp_dir().join(format!("tamuco-test-cache-{}", Uuid::new_v4()));
        NetState {
            runtimes: Mutex::new(Vec::new()),
            configs: Mutex::new(Vec::new()),
            keys_dir: PathBuf::from("."),
            profile: Mutex::new(ProfileConfig::default()),
            avatar_hashes: Mutex::new(HashMap::new()),
            chat_previews: Mutex::new(HashMap::new()),
            username_errors: Mutex::new(HashMap::new()),
            outbox: Mutex::new(Vec::new()),
            chat_messages: Mutex::new(HashMap::new()),
            history_states: Mutex::new(HashMap::new()),
            history_requests: Mutex::new(Vec::new()),
            chats: Mutex::new(HashMap::new()),
            chat_creates: Mutex::new(HashMap::new()),
            chat_create_attempts: Mutex::new(HashMap::new()),
            chat_create_errors: Mutex::new(HashMap::new()),
            rejected: Mutex::new(Vec::new()),
            registration: Mutex::new(Vec::new()),
            recovery_submissions: Mutex::new(HashMap::new()),
            chat_cache_dir: cache_dir.join("chats"),
            cache_dir,
            uploads: Mutex::new(Vec::new()),
            uploaded: Mutex::new(HashSet::new()),
            local_files: Mutex::new(HashMap::new()),
            downloads: Mutex::new(Vec::new()),
            file_errors: Mutex::new(HashMap::new()),
            auto_download_limit: AtomicU64::new(10 * 1024 * 1024),
        }
    }

    fn test_net_with_cache(cache_dir: PathBuf) -> NetState {
        NetState {
            chat_cache_dir: cache_dir.join("chats"),
            cache_dir,
            ..test_net()
        }
    }

    fn message(chat: Uuid, sent_at: u64) -> ClientMessage {
        ClientMessage {
            sent_at,
            uuid: Uuid::new_v4(),
            chat_uuid: chat,
            author: Arc::new(SizedNickname {
                text: "tester".to_string(),
            }),
            content: Arc::new(SizedContent {
                text: "hello".to_string(),
            }),
            formatting: Vec::new().into(),
            attachments: Vec::new().into(),
        }
    }

    fn chat_row(chat: Uuid, name: &str) -> ClientChat {
        ClientChat {
            uuid: chat,
            name: name.to_string(),
            unique_name: None,
            description: None,
            avatar_sha256: None,
            members: Vec::new().into(),
        }
    }

    #[test]
    fn outbox_retries_until_confirmed() {
        let net = test_net();
        let chat = Uuid::new_v4();
        let client_msg_id = net.queue_message(
            0,
            chat,
            SizedContent {
                text: "hello".to_string(),
            },
            Vec::new(),
            Vec::new(),
        );

        assert_eq!(net.pending_messages(0).len(), 1);

        let now = Instant::now();
        let due = net.due_messages(0, now);
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].client_msg_id, client_msg_id);

        // The next attempt is scheduled into the future.
        assert!(net.due_messages(0, now).is_empty());

        net.complete_message(0, client_msg_id, message(chat, 100));
        assert!(net.pending_messages(0).is_empty());
        assert_eq!(net.messages(0, chat).len(), 1);
    }

    #[test]
    fn confirmed_messages_deduplicate_by_sent_at() {
        let net = test_net();
        let chat = Uuid::new_v4();
        let echoed = message(chat, 100);

        net.store_message(0, echoed.clone());
        net.store_message(0, echoed);

        assert_eq!(net.messages(0, chat).len(), 1);
    }

    #[test]
    fn chats_store_without_duplicating_same_uuid() {
        let net = test_net();
        let chat = Uuid::new_v4();
        let first = chat_row(chat, "A");
        net.store_chat(0, first);
        let updated = chat_row(chat, "B");
        net.store_chat(0, updated);

        assert_eq!(net.chats(0).len(), 1);
        assert_eq!(net.chats(0)[0].name, "B");
    }

    #[test]
    fn chat_file_hashes_include_chat_and_member_avatars() {
        let chat_avatar = "a".repeat(64);
        let member_avatar = "b".repeat(64);
        let mut chat = chat_row(Uuid::new_v4(), "A");
        chat.avatar_sha256 = Some(chat_avatar.clone());
        chat.members = vec![ClientChatMember {
            uuid: Uuid::new_v4(),
            permissions: Default::default(),
            username: None,
            nickname: None,
            avatar_sha256: Some(member_avatar.clone()),
        }]
        .into_boxed_slice();

        let hashes = chat_file_hashes(&chat);
        assert!(hashes.contains(&chat_avatar));
        assert!(hashes.contains(&member_avatar));
    }

    #[test]
    fn auto_download_respects_the_configured_limit() {
        let limit = 10 * 1024 * 1024;
        assert!(should_auto_download(Some(5 * 1024 * 1024), limit));
        assert!(should_auto_download(Some(limit), limit));
        assert!(!should_auto_download(Some(limit + 1), limit));
        assert!(!should_auto_download(Some(0), limit));
        // Legacy photos have no size in their metadata.
        assert!(should_auto_download(None, limit));
    }

    #[test]
    fn zero_limit_disables_automatic_downloads() {
        assert!(!should_auto_download(Some(1), 0));
        assert!(!should_auto_download(None, 0));
    }

    #[test]
    fn upload_batches_pipeline_chunks_and_track_progress() {
        let path = std::env::temp_dir().join(format!("tamuco-upload-{}", Uuid::new_v4()));
        let size = FILE_CHUNK_SIZE * 2 + 7;
        std::fs::write(&path, vec![9u8; size]).unwrap();
        let sha256 = "a".repeat(SHA256_HEX_LEN);
        let net = test_net();

        assert!(net.queue_upload(0, path.clone(), sha256.clone()));
        let batch = net.next_upload_batch(0);
        assert_eq!(batch.len(), 3);
        assert_eq!(batch[0].offset, 0);
        assert_eq!(batch[1].offset, FILE_CHUNK_SIZE as u64);
        assert_eq!(batch[2].offset, (FILE_CHUNK_SIZE * 2) as u64);
        assert_eq!(batch[2].data.len(), 7);
        assert_eq!(net.upload_progress(0, &sha256), Some(0.0));

        net.advance_upload(0, &sha256, FILE_CHUNK_SIZE as u64);
        let progress = net.upload_progress(0, &sha256).unwrap();
        assert!(progress > 0.0 && progress < 1.0);

        net.advance_upload(0, &sha256, size as u64);
        assert_eq!(net.upload_progress(0, &sha256), None);
        assert!(net.is_uploaded(0, &sha256));

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn upload_batches_share_the_window_between_files() {
        let first_path =
            std::env::temp_dir().join(format!("tamuco-upload-first-{}", Uuid::new_v4()));
        let second_path =
            std::env::temp_dir().join(format!("tamuco-upload-second-{}", Uuid::new_v4()));
        let first_size = FILE_CHUNK_SIZE + 11;
        let second_size = FILE_CHUNK_SIZE * 2 + 3;
        std::fs::write(&first_path, vec![1u8; first_size]).unwrap();
        std::fs::write(&second_path, vec![2u8; second_size]).unwrap();
        let first_sha = "a".repeat(SHA256_HEX_LEN);
        let second_sha = "b".repeat(SHA256_HEX_LEN);
        let net = test_net();

        assert!(net.queue_upload(0, first_path.clone(), first_sha.clone()));
        assert!(net.queue_upload(0, second_path.clone(), second_sha.clone()));

        let batch = net.next_upload_batch(0);
        assert_eq!(batch.len(), 5);
        assert_ne!(batch[0].sha256, batch[1].sha256);

        let first_offsets = batch
            .iter()
            .filter(|chunk| chunk.sha256 == first_sha)
            .map(|chunk| chunk.offset)
            .collect::<Vec<_>>();
        assert_eq!(first_offsets, vec![0, FILE_CHUNK_SIZE as u64]);

        let second_offsets = batch
            .iter()
            .filter(|chunk| chunk.sha256 == second_sha)
            .map(|chunk| chunk.offset)
            .collect::<Vec<_>>();
        assert_eq!(
            second_offsets,
            vec![0, FILE_CHUNK_SIZE as u64, (FILE_CHUNK_SIZE * 2) as u64]
        );

        for chunk in &batch {
            net.advance_upload(0, &chunk.sha256, chunk.data.len() as u64);
        }
        assert!(net.is_uploaded(0, &first_sha));
        assert!(net.is_uploaded(0, &second_sha));

        let _ = std::fs::remove_file(first_path);
        let _ = std::fs::remove_file(second_path);
    }

    #[test]
    fn sender_sees_its_uploaded_file_without_downloading_it_back() {
        let cache = std::env::temp_dir().join(format!("tamuco-sent-cache-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache).unwrap();
        let net = test_net_with_cache(cache.clone());
        let path = std::env::temp_dir().join(format!("tamuco-sent-{}", Uuid::new_v4()));
        let bytes = b"already local";
        std::fs::write(&path, bytes).unwrap();
        let sha256 = "9".repeat(SHA256_HEX_LEN);

        assert!(net.queue_upload(0, path.clone(), sha256.clone()));
        let cached = net
            .cached_file(&sha256)
            .expect("the sender already has the bytes");
        assert_eq!(std::fs::read(&cached).unwrap(), bytes);
        assert!(!net.is_uploaded(0, &sha256));

        net.advance_upload(0, &sha256, bytes.len() as u64);
        assert!(net.is_uploaded(0, &sha256));
        assert!(!net.download_pending(0));
        let cached = net
            .cached_file(&sha256)
            .expect("the sender still has the bytes");
        assert_eq!(std::fs::read(&cached).unwrap(), bytes);

        drop(net);
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn chat_cache_survives_a_restart() {
        let cache = std::env::temp_dir().join(format!("tamuco-chat-cache-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache).unwrap();
        let server = ServerConfig {
            name: "test".to_string(),
            host: "127.0.0.1".to_string(),
            port: 1234,
            ..Default::default()
        };

        let net = test_net_with_cache(cache.clone());
        net.configs.lock().unwrap().push(server.clone());

        let chat = Uuid::new_v4();
        net.store_chats(0, vec![chat_row(chat, "Cached")]);
        net.store_message(0, message(chat, 42));

        drop(net);

        let restored = test_net_with_cache(cache.clone());
        restored.load_chat_cache(std::slice::from_ref(&server));

        assert_eq!(restored.chats(0).len(), 1);
        assert_eq!(restored.chats(0)[0].name, "Cached");
        let messages = restored.messages(0, chat);
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].sent_at, 42);
        assert_eq!(restored.last_message(0, chat).unwrap().sent_at, 42);

        drop(restored);
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn previews_keep_the_latest_message_and_clear_missing_chats() {
        let net = test_net();
        let chat = Uuid::new_v4();
        net.store_previews(
            0,
            vec![ChatPreview {
                chat,
                message: Some(message(chat, 100)),
            }],
        );
        assert_eq!(net.last_message(0, chat).unwrap().sent_at, 100);

        // A live message upgrades the cached preview.
        net.store_message(0, message(chat, 120));
        assert_eq!(net.last_message(0, chat).unwrap().sent_at, 120);

        // An older response must not downgrade it.
        net.store_previews(
            0,
            vec![ChatPreview {
                chat,
                message: Some(message(chat, 90)),
            }],
        );
        assert_eq!(net.last_message(0, chat).unwrap().sent_at, 120);

        // A chat without messages loses its stale preview.
        net.store_previews(
            0,
            vec![ChatPreview {
                chat,
                message: None,
            }],
        );
        assert!(net.last_message(0, chat).is_none());
    }

    #[test]
    fn download_reports_progress_and_stores_completed_file() {
        let cache = std::env::temp_dir().join(format!("tamuco-download-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache).unwrap();
        let net = test_net_with_cache(cache.clone());
        let sha256 = "c".repeat(64);
        let total = FILE_CHUNK_SIZE * 2 + 4;

        assert!(net.queue_download_sized(0, &sha256, Some(total as u64)));
        assert!(net.is_downloading(0, &sha256));
        assert_eq!(net.download_progress(0, &sha256), Some(0.0));

        let first = net.claim_download_chunk(0).expect("first chunk");
        assert_eq!(first.offset, 0);
        let second = net.claim_download_chunk(0).expect("second chunk");
        assert_eq!(second.offset, FILE_CHUNK_SIZE as u64);
        let third = net.claim_download_chunk(0).expect("third chunk");
        assert_eq!(third.offset, (FILE_CHUNK_SIZE * 2) as u64);
        assert_eq!(first.sha256, sha256);
        assert_eq!(second.sha256, sha256);

        // Chunks may arrive out of order; the staging file is written at the
        // offset carried by each reply.
        assert!(
            !net.receive_download_chunk(0, &sha256, third.offset, false, &[7, 8, 9, 10])
                .unwrap()
        );
        let progress = net.download_progress(0, &sha256).unwrap();
        assert!(progress > 0.0 && progress < 1.0);

        let first_data = vec![1u8; FILE_CHUNK_SIZE];
        assert!(
            !net.receive_download_chunk(0, &sha256, first.offset, true, &first_data)
                .unwrap()
        );
        let second_data = vec![2u8; FILE_CHUNK_SIZE];
        assert!(
            net.receive_download_chunk(0, &sha256, second.offset, true, &second_data)
                .unwrap()
        );

        assert!(!net.is_downloading(0, &sha256));
        assert!(net.download_progress(0, &sha256).is_none());
        let path = net.cached_file(&sha256).expect("completed file is cached");
        let bytes = std::fs::read(path).unwrap();
        assert_eq!(bytes.len(), total);
        assert_eq!(&bytes[..FILE_CHUNK_SIZE], &first_data[..]);
        assert_eq!(
            &bytes[FILE_CHUNK_SIZE..FILE_CHUNK_SIZE * 2],
            &second_data[..]
        );
        assert_eq!(&bytes[FILE_CHUNK_SIZE * 2..], &[7, 8, 9, 10]);

        drop(net);
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn unknown_size_downloads_use_an_ordered_stream() {
        let cache = std::env::temp_dir().join(format!("tamuco-download-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache).unwrap();
        let net = test_net_with_cache(cache.clone());
        let sha256 = "e".repeat(64);

        assert!(net.queue_download_sized(0, &sha256, None));
        let first = net.claim_download_chunk(0).expect("first chunk");
        assert_eq!(first.offset, 0);
        assert!(net.claim_download_chunk(0).is_none(), "one ordered stream");
        assert!(
            !net.receive_download_chunk(0, &sha256, 0, true, &[1, 2, 3])
                .unwrap()
        );

        let second = net.claim_download_chunk(0).expect("second chunk");
        assert_eq!(second.offset, 3);
        assert!(
            net.receive_download_chunk(0, &sha256, 3, false, &[4, 5])
                .unwrap()
        );
        assert_eq!(
            std::fs::read(net.cached_file(&sha256).unwrap()).unwrap(),
            [1, 2, 3, 4, 5]
        );

        drop(net);
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn resetting_claims_makes_interrupted_chunks_available_again() {
        let cache = std::env::temp_dir().join(format!("tamuco-download-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache).unwrap();
        let net = test_net_with_cache(cache.clone());
        let sha256 = "f".repeat(64);
        let total = FILE_CHUNK_SIZE + 1;

        assert!(net.queue_download_sized(0, &sha256, Some(total as u64)));
        let first = net.claim_download_chunk(0).expect("first chunk");
        assert_eq!(first.offset, 0);
        assert_eq!(
            net.claim_download_chunk(0).expect("second chunk").offset,
            FILE_CHUNK_SIZE as u64
        );

        net.reset_download_claims(0);
        let claimed = net.claim_download_chunk(0).expect("chunk after reset");
        assert!(claimed.offset == 0 || claimed.offset == FILE_CHUNK_SIZE as u64);

        drop(net);
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn download_size_mismatch_is_rejected_and_staging_is_removed() {
        let cache = std::env::temp_dir().join(format!("tamuco-download-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache).unwrap();
        let net = test_net_with_cache(cache.clone());
        let sha256 = "d".repeat(64);

        net.fail_download(0, &sha256, "previous failure".to_string());
        assert!(net.download_error(0, &sha256).is_some());

        assert!(net.queue_download_sized(0, &sha256, Some(4)));
        assert!(
            net.download_error(0, &sha256).is_none(),
            "starting a retry clears the old error"
        );
        let error = net
            .receive_download_chunk(0, &sha256, 0, false, &[1, 2, 3])
            .expect_err("short download must fail");
        assert!(error.contains("expected 4"));
        net.fail_download(0, &sha256, error.clone());
        assert!(!net.is_downloading(0, &sha256));
        assert!(net.cached_file(&sha256).is_none());
        assert_eq!(
            net.download_error(0, &sha256).as_deref(),
            Some(error.as_str())
        );
        assert!(std::fs::read_dir(&cache).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".tmp-")
        }));

        drop(net);
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn storing_chats_and_avatar_updates_queue_downloads() {
        let cache = std::env::temp_dir().join(format!("tamuco-cache-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&cache).unwrap();
        let net = test_net_with_cache(cache.clone());

        let chat_uuid = Uuid::new_v4();
        let member_uuid = Uuid::new_v4();
        let chat_avatar = "a".repeat(64);
        let member_avatar = "b".repeat(64);

        let mut chat = chat_row(chat_uuid, "A");
        chat.avatar_sha256 = Some(chat_avatar.clone());
        chat.members = vec![ClientChatMember {
            uuid: member_uuid,
            permissions: Default::default(),
            username: None,
            nickname: None,
            avatar_sha256: None,
        }]
        .into_boxed_slice();
        net.store_chats(0, vec![chat]);

        assert!(net.download_pending(0));
        assert_eq!(net.downloads.lock().unwrap().len(), 1);

        net.update_member_avatar(0, chat_uuid, member_uuid, Some(member_avatar.clone()));
        assert_eq!(
            net.chats(0)[0].members[0].avatar_sha256.as_deref(),
            Some(member_avatar.as_str())
        );
        assert_eq!(net.downloads.lock().unwrap().len(), 2);

        net.update_member_username(0, chat_uuid, member_uuid, Some("handle".to_string()));
        net.update_member_nickname(0, chat_uuid, member_uuid, "Display".to_string());
        let member = &net.chats(0)[0].members[0];
        assert_eq!(member.username.as_deref(), Some("handle"));
        assert_eq!(member.nickname.as_deref(), Some("Display"));

        drop(net);
        let _ = std::fs::remove_dir_all(cache);
    }

    #[test]
    fn second_chat_create_queue_is_rejected() {
        let net = test_net();
        let request = ChatCreateRequest {
            name: "chat".into(),
            unique_name: None,
            description: None,
            avatar_sha256: None,
            members: Vec::new(),
        };
        assert!(net.queue_chat_create(0, request.clone()));
        assert!(!net.queue_chat_create(0, request.clone()));
        assert!(net.pending_chat_create(0));
    }

    #[test]
    fn chat_create_retries_until_finish() {
        let net = test_net();
        let request = ChatCreateRequest {
            name: "chat".into(),
            unique_name: None,
            description: None,
            avatar_sha256: None,
            members: Vec::new(),
        };
        net.queue_chat_create(0, request.clone());
        let now = Instant::now();

        // First attempt is due immediately.
        assert!(net.chat_create_to_send(0, now).is_some());
        // The next attempt is pushed into the future.
        assert!(net.chat_create_to_send(0, now).is_none());

        // A success clears the whole queue.
        net.finish_chat_create(0);
        assert!(!net.pending_chat_create(0));
        assert!(net.chat_create_error(0).is_none());
    }
}
