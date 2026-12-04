use serde::{Deserialize, Serialize};
use serde_json::{from_str, to_string};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, read, write},
    io,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

use crate::protocol::chat::{
    Attachments, ChatPermissions, ClientChatMember, ServerChat, ServerChatMember, ServerMessage,
    ServerUser, SizedContent, SizedNickname, TextFormatting, UuidPair,
};
use crate::protocol::packets::CreateChatFailedReason;
use crate::protocol::{
    CHAT_AVATAR_SHA256_HEX_LEN, MAX_CHATDESCRIPTION_SIZE, MAX_CHATMESSAGE_SIZE, MAX_CHATNAME_SIZE,
    MAX_MESSAGE_ATTACHMENTS, MAX_NICKNAME_SIZE,
};

pub const DEFAULT_CONFIG_PATH: &str = "./remuco-server.config";
pub const DEFAULT_DATA_PATH: &str = "./remuco-server.data";

/// How many random UUIDs are tried before giving up on a chat id collision.
const CHAT_UUID_ATTEMPTS: usize = 8;

/// How many recent `(author, client_msg_id)` pairs are remembered for
/// deduplicating retried sends. Old entries are evicted first.
pub const MAX_DEDUP_ENTRIES: usize = 4096;

/// File storage directory that belongs to a data file: a `files` sibling of
/// the data file, or `./files` when the data file has no parent.
fn files_dir_for(data_path: &std::path::Path) -> PathBuf {
    match data_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("files"),
        _ => PathBuf::from("./files"),
    }
}

#[derive(Serialize, Deserialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,

    #[serde(skip)]
    pub path: Option<PathBuf>,
}

impl ServerConfig {
    pub fn load(path: Option<PathBuf>) -> ServerConfig {
        let actual_path: PathBuf = match path {
            Some(v) => v,
            None => PathBuf::from(DEFAULT_CONFIG_PATH),
        };
        let result = read(<PathBuf as AsRef<std::path::Path>>::as_ref(&actual_path));
        match result {
            Ok(raw_config) => {
                let mut decoded: ServerConfig =
                    from_str(&str::from_utf8(&raw_config).expect("is config saved with utf-8?"))
                        .expect("bad config format");
                decoded.path = Some(actual_path);
                decoded
            }
            Err(_) => {
                panic!("failed to read config file");
            }
        }
    }

    /// Loads the config or creates a default one on first start.
    pub fn load_or_default() -> ServerConfig {
        let path = PathBuf::from(DEFAULT_CONFIG_PATH);
        if path.exists() {
            return ServerConfig::load(Some(path));
        }

        let mut config = ServerConfig {
            host: String::from("0.0.0.0"),
            port: 8080,
            path: Some(path.clone()),
        };
        config.save(Some(path));
        config
    }

    pub fn save(&mut self, path: Option<PathBuf>) {
        let actual_path: PathBuf = match path {
            Some(v) => v,
            None => match self.path.clone() {
                Some(p) => p,
                None => PathBuf::from(DEFAULT_CONFIG_PATH),
            },
        };
        let encoded = to_string(&self);
        match encoded {
            Ok(data) => {
                if let Err(err) = write(
                    <PathBuf as AsRef<std::path::Path>>::as_ref(&actual_path),
                    data,
                ) {
                    panic!("failed to write config file: {err}");
                }
            }
            Err(_) => panic!("failed to write config file"),
        };
        self.path = Some(actual_path);
    }
}

/// In-memory server state. Persistent keys live in `server::keys`, live
/// sockets live inside connection tasks and are only referenced by the router.
pub struct ServerVars {
    pub chats: HashMap<Uuid, ServerChat>,
    pub users: HashMap<Uuid, ServerUser>,
    /// Canonical messages per chat, ordered by `sent_at`.
    pub messages: HashMap<Uuid, Vec<ServerMessage>>,
    /// Last server timestamp assigned per chat; keeps `sent_at` strictly
    /// increasing even for messages accepted in the same millisecond.
    pub last_sent_at: HashMap<Uuid, u64>,
    /// Retry deduplication: the same client id must not create a second
    /// message if the client never saw the first echo.
    pub dedup: HashMap<(Uuid, Uuid), ServerMessage>,
    dedup_order: VecDeque<(Uuid, Uuid)>,
    /// `None` disables persistence (used by unit tests).
    data_path: Option<PathBuf>,
    /// Content-addressed file storage next to the data file.
    pub files_dir: PathBuf,
}

/// Result of accepting a client message: the canonical message plus whether it
/// was already stored earlier (a retry whose echo was lost).
pub struct AcceptedMessage {
    pub message: ServerMessage,
    pub duplicate: bool,
}

/// One recipient of a nickname update. `uuid` is already per-viewer: the
/// updated user's real UUID for itself, its virtual UUID for everyone else.
pub struct MemberUpdate {
    pub recipient: Uuid,
    pub chat: Uuid,
    pub uuid: Uuid,
    pub nickname: String,
}

/// One recipient of a username update. `uuid` follows the same per-viewer rule
/// as [`MemberUpdate`].
pub struct UsernameUpdate {
    pub recipient: Uuid,
    pub chat: Uuid,
    pub uuid: Uuid,
    pub username: Option<String>,
}

/// One recipient of a user avatar update. `uuid` follows the same per-viewer
/// rule as [`MemberUpdate`].
pub struct AvatarUpdate {
    pub recipient: Uuid,
    pub chat: Uuid,
    pub uuid: Uuid,
    pub avatar_sha256: Option<String>,
}

/// On-disk representation of one chat and its messages.
#[derive(Serialize, Deserialize)]
struct PersistedChat {
    chat: ServerChat,
    messages: Vec<ServerMessage>,
}

/// `ServerUser` without `SystemTime`, which postcard stores more portably as
/// milliseconds since the Unix epoch.
#[derive(Serialize, Deserialize)]
struct PersistedUser {
    uuids: UuidPair,
    pubkey: Vec<u8>,
    secret_hash: String,
    username: Option<String>,
    nickname: Option<String>,
    last_username_change_ms: Option<u64>,
    avatar_sha256: Option<String>,
}

/// Whole persistent server state. Retry deduplication is deliberately not
/// stored: it is a short-lived reconnect cache, not canonical history.
#[derive(Serialize, Deserialize)]
struct ServerData {
    chats: Vec<PersistedChat>,
    users: Vec<PersistedUser>,
}

/// Data written before usernames and nicknames became separate: the old
/// `username` field was the display name. Kept for exact re-encode checks.
#[derive(Serialize, Deserialize)]
struct AvatarServerData {
    chats: Vec<AvatarPersistedChat>,
    users: Vec<AvatarPersistedUser>,
}

#[derive(Serialize, Deserialize)]
struct AvatarPersistedChat {
    chat: AvatarServerChat,
    messages: Vec<ServerMessage>,
}

#[derive(Serialize, Deserialize)]
struct AvatarServerChat {
    uuid: Uuid,
    name: String,
    unique_name: Option<String>,
    description: Option<String>,
    avatar_sha256: Option<String>,
    members: Box<[AvatarServerChatMember]>,
}

#[derive(Serialize, Deserialize)]
struct AvatarServerChatMember {
    uuids: UuidPair,
    permissions: std::collections::HashSet<ChatPermissions>,
    username: Option<String>,
    avatar_sha256: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct AvatarPersistedUser {
    uuids: UuidPair,
    pubkey: Vec<u8>,
    secret_hash: String,
    username: Option<String>,
    last_username_change_ms: Option<u64>,
    avatar_sha256: Option<String>,
}

/// Old on-disk shapes from before user avatars were persisted. Postcard is not
/// self-describing, so a file written by an older build has to be decoded with
/// these exact field layouts and then upgraded in memory.
#[derive(Serialize, Deserialize)]
struct LegacyServerData {
    chats: Vec<LegacyPersistedChat>,
    users: Vec<LegacyPersistedUser>,
}

#[derive(Serialize, Deserialize)]
struct LegacyPersistedChat {
    chat: LegacyServerChat,
    messages: Vec<ServerMessage>,
}

#[derive(Serialize, Deserialize)]
struct LegacyServerChat {
    uuid: Uuid,
    name: String,
    unique_name: Option<String>,
    description: Option<String>,
    avatar_sha256: Option<String>,
    members: Box<[LegacyServerChatMember]>,
}

#[derive(Serialize, Deserialize)]
struct LegacyServerChatMember {
    uuids: UuidPair,
    permissions: std::collections::HashSet<ChatPermissions>,
    username: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct LegacyPersistedUser {
    uuids: UuidPair,
    pubkey: Vec<u8>,
    secret_hash: String,
    username: Option<String>,
    last_username_change_ms: Option<u64>,
}

impl From<AvatarServerData> for ServerData {
    fn from(legacy: AvatarServerData) -> Self {
        Self {
            chats: legacy
                .chats
                .into_iter()
                .map(|persisted| PersistedChat {
                    chat: ServerChat {
                        uuid: persisted.chat.uuid,
                        name: persisted.chat.name,
                        unique_name: persisted.chat.unique_name,
                        description: persisted.chat.description,
                        avatar_sha256: persisted.chat.avatar_sha256,
                        members: persisted
                            .chat
                            .members
                            .into_vec()
                            .into_iter()
                            .map(|member| ServerChatMember {
                                uuids: member.uuids,
                                permissions: member.permissions,
                                // The old field was the display name.
                                username: None,
                                nickname: member.username,
                                avatar_sha256: member.avatar_sha256,
                            })
                            .collect::<Vec<_>>()
                            .into_boxed_slice(),
                    },
                    messages: persisted.messages,
                })
                .collect(),
            users: legacy
                .users
                .into_iter()
                .map(|user| PersistedUser {
                    uuids: user.uuids,
                    pubkey: user.pubkey,
                    secret_hash: user.secret_hash,
                    username: None,
                    nickname: user.username,
                    last_username_change_ms: user.last_username_change_ms,
                    avatar_sha256: user.avatar_sha256,
                })
                .collect(),
        }
    }
}

impl From<LegacyServerData> for ServerData {
    fn from(legacy: LegacyServerData) -> Self {
        Self {
            chats: legacy
                .chats
                .into_iter()
                .map(|persisted| PersistedChat {
                    chat: ServerChat {
                        uuid: persisted.chat.uuid,
                        name: persisted.chat.name,
                        unique_name: persisted.chat.unique_name,
                        description: persisted.chat.description,
                        avatar_sha256: persisted.chat.avatar_sha256,
                        members: persisted
                            .chat
                            .members
                            .into_vec()
                            .into_iter()
                            .map(|member| ServerChatMember {
                                uuids: member.uuids,
                                permissions: member.permissions,
                                username: None,
                                nickname: member.username,
                                avatar_sha256: None,
                            })
                            .collect::<Vec<_>>()
                            .into_boxed_slice(),
                    },
                    messages: persisted.messages,
                })
                .collect(),
            users: legacy
                .users
                .into_iter()
                .map(|user| PersistedUser {
                    uuids: user.uuids,
                    pubkey: user.pubkey,
                    secret_hash: user.secret_hash,
                    username: None,
                    nickname: user.username,
                    last_username_change_ms: user.last_username_change_ms,
                    avatar_sha256: None,
                })
                .collect(),
        }
    }
}

impl PersistedUser {
    fn from_user(user: &ServerUser) -> Self {
        Self {
            uuids: user.uuids,
            pubkey: user.pubkey.to_vec(),
            secret_hash: user.secret_hash.clone(),
            username: user.username.clone(),
            nickname: user.nickname.clone(),
            last_username_change_ms: user.last_username_change.and_then(|time| {
                time.duration_since(UNIX_EPOCH)
                    .ok()
                    .map(|duration| duration.as_millis() as u64)
            }),
            avatar_sha256: user.avatar_sha256.clone(),
        }
    }

    fn into_user(self) -> ServerUser {
        ServerUser {
            uuids: self.uuids,
            pubkey: self.pubkey.into_boxed_slice(),
            secret_hash: self.secret_hash,
            username: self.username,
            nickname: self.nickname,
            avatar_sha256: self.avatar_sha256,
            last_username_change: self
                .last_username_change_ms
                .map(|millis| UNIX_EPOCH + Duration::from_millis(millis)),
        }
    }
}

impl ServerVars {
    pub fn new() -> Self {
        Self {
            chats: HashMap::new(),
            users: HashMap::new(),
            messages: HashMap::new(),
            last_sent_at: HashMap::new(),
            dedup: HashMap::new(),
            dedup_order: VecDeque::new(),
            data_path: None,
            files_dir: PathBuf::from("./files"),
        }
    }

    /// Loads chats, messages and users from a postcard file. A missing file
    /// starts an empty state; a corrupt file is an error so the caller does
    /// not silently overwrite it.
    pub fn load_or_create(path: Option<PathBuf>) -> io::Result<Self> {
        let path = path.unwrap_or_else(|| PathBuf::from(DEFAULT_DATA_PATH));
        let files_dir = files_dir_for(&path);
        let raw = match fs::read(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    data_path: Some(path),
                    files_dir,
                    ..Self::new()
                });
            }
            Err(err) => return Err(err),
        };

        let data = decode_server_data(&raw).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("failed to decode server data '{}': {err}", path.display()),
            )
        })?;

        let mut vars = Self {
            data_path: Some(path),
            files_dir,
            ..Self::new()
        };

        for persisted in data.chats {
            let chat_uuid = persisted.chat.uuid;
            let last_sent_at = persisted
                .messages
                .iter()
                .map(|message| message.sent_at)
                .max()
                .unwrap_or(0);

            vars.chats.insert(chat_uuid, persisted.chat);
            if !persisted.messages.is_empty() {
                vars.messages.insert(chat_uuid, persisted.messages);
            }
            if last_sent_at > 0 {
                vars.last_sent_at.insert(chat_uuid, last_sent_at);
            }
        }

        for user in data.users {
            vars.users.insert(user.uuids.real_uuid, user.into_user());
        }

        Ok(vars)
    }

    /// Writes the canonical state to the configured postcard file. No-op when
    /// persistence is disabled.
    pub fn save(&self) -> io::Result<()> {
        let Some(path) = &self.data_path else {
            return Ok(());
        };

        let mut chats = self
            .chats
            .values()
            .map(|chat| PersistedChat {
                chat: chat.clone(),
                messages: self.messages.get(&chat.uuid).cloned().unwrap_or_default(),
            })
            .collect::<Vec<_>>();
        chats.sort_by_key(|persisted| persisted.chat.uuid);

        let mut users = self
            .users
            .values()
            .map(PersistedUser::from_user)
            .collect::<Vec<_>>();
        users.sort_by_key(|user| user.uuids.real_uuid);

        let data = ServerData { chats, users };
        let encoded = postcard::to_extend(&data, Vec::<u8>::new()).map_err(io::Error::other)?;

        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| String::from("remuco-server.data"));
        let temp_path = path.with_file_name(format!("{file_name}.tmp"));

        fs::write(&temp_path, encoded)?;
        if let Err(err) = fs::rename(&temp_path, path) {
            let _ = fs::remove_file(&temp_path);
            return Err(err);
        }

        Ok(())
    }

    /// Best-effort persistence after a mutation. A failed write must not make
    /// the server reject an otherwise valid packet; the next mutation retries.
    fn persist(&self) {
        if let Err(err) = self.save() {
            eprintln!("tamuco: failed to save server data: {err}");
        }
    }

    /// Creates a chat from a client request.
    ///
    /// Client-supplied permissions and usernames are intentionally ignored:
    /// the server resolves every member against `users`, makes the creator an
    /// admin and fills usernames from the user database.
    pub fn create_chat(
        &mut self,
        creator: Uuid,
        name: String,
        unique_name: Option<String>,
        description: Option<String>,
        avatar_sha256: Option<String>,
        requested_members: &[ClientChatMember],
    ) -> Result<ServerChat, CreateChatFailedReason> {
        let creator_user = self
            .users
            .get(&creator)
            .ok_or_else(|| invalid_chat("unknown creator"))?;

        let name = name.trim().to_string();
        if name.is_empty() {
            return Err(invalid_chat("chat name is empty"));
        }
        if name.len() > MAX_CHATNAME_SIZE {
            return Err(invalid_chat(format!(
                "chat name is longer than {MAX_CHATNAME_SIZE} bytes"
            )));
        }

        let unique_name = match unique_name {
            Some(raw) => {
                let unique = raw.trim();
                if unique.is_empty() {
                    return Err(invalid_chat("unique name is empty"));
                }
                if unique.len() > MAX_CHATNAME_SIZE {
                    return Err(invalid_chat(format!(
                        "unique name is longer than {MAX_CHATNAME_SIZE} bytes"
                    )));
                }
                Some(unique.to_string())
            }
            None => None,
        };

        if let Some(unique) = &unique_name {
            let taken = self.chats.values().any(|chat| {
                chat.unique_name
                    .as_deref()
                    .is_some_and(|existing| existing.eq_ignore_ascii_case(unique))
            });
            if taken {
                return Err(CreateChatFailedReason::UniqueNameAlreadyExist);
            }
        }

        let description = description
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty());
        if let Some(text) = &description {
            if text.len() > MAX_CHATDESCRIPTION_SIZE {
                return Err(invalid_chat(format!(
                    "description is longer than {MAX_CHATDESCRIPTION_SIZE} bytes"
                )));
            }
        }

        let avatar_sha256 = avatar_sha256
            .map(|hash| hash.trim().to_ascii_lowercase())
            .filter(|hash| !hash.is_empty());
        if let Some(hash) = &avatar_sha256 {
            if hash.len() != CHAT_AVATAR_SHA256_HEX_LEN
                || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(invalid_chat(format!(
                    "avatar_sha256 must be {CHAT_AVATAR_SHA256_HEX_LEN} hex characters"
                )));
            }
            if !crate::server::files::has_file(&self.files_dir, hash) {
                return Err(invalid_chat(
                    "avatar file was not uploaded to this server".to_string(),
                ));
            }
        }

        let mut members = Vec::with_capacity(requested_members.len() + 1);
        members.push(ServerChatMember::new_admin(
            creator_user.uuids,
            creator_user.username.clone(),
            creator_user.nickname.clone(),
            creator_user.avatar_sha256.clone(),
        ));

        for requested in requested_members {
            // Members may be addressed by UUID or by username; the latter is
            // sent with a nil UUID and resolved here so the client never has
            // to look the UUID up itself.
            let user = self
                .users
                .values()
                .find(|user| {
                    !requested.uuid.is_nil()
                        && (user.uuids.real_uuid == requested.uuid
                            || user.uuids.virtual_uuid == requested.uuid)
                })
                .or_else(|| {
                    requested.username.as_deref().and_then(|name| {
                        self.users.values().find(|user| {
                            user.username
                                .as_deref()
                                .is_some_and(|existing| existing.eq_ignore_ascii_case(name))
                        })
                    })
                })
                .ok_or_else(|| {
                    let label = requested
                        .username
                        .clone()
                        .unwrap_or_else(|| requested.uuid.to_string());
                    invalid_chat(format!("unknown member '{label}'"))
                })?;

            if members
                .iter()
                .any(|member| member.uuids.real_uuid == user.uuids.real_uuid)
            {
                continue;
            }

            members.push(ServerChatMember::new_member(
                user.uuids,
                user.username.clone(),
                user.nickname.clone(),
                user.avatar_sha256.clone(),
            ));
        }

        let chat_uuid = (0..CHAT_UUID_ATTEMPTS)
            .find_map(|_| {
                let candidate = Uuid::new_v4();
                (!self.chats.contains_key(&candidate)).then_some(candidate)
            })
            .ok_or(CreateChatFailedReason::UuidMatchTryAgain)?;

        let chat = ServerChat {
            uuid: chat_uuid,
            name,
            unique_name,
            description,
            avatar_sha256,
            members: members.into_boxed_slice(),
        };
        self.chats.insert(chat_uuid, chat.clone());
        self.persist();
        Ok(chat)
    }

    /// Validates and stores a message. Duplicate `(author, client_msg_id)`
    /// returns the cached canonical message instead of creating a new one.
    pub fn accept_message(
        &mut self,
        author: Uuid,
        chat_uuid: Uuid,
        client_msg_id: Uuid,
        content: SizedContent,
        formatting: Vec<TextFormatting>,
        attachments: Vec<Attachments>,
    ) -> Result<AcceptedMessage, String> {
        let (uuids, author_name) = {
            let user = self
                .users
                .get(&author)
                .ok_or_else(|| "unknown user".to_string())?;
            // Empty means "no name set". The client falls back to the last
            // eight characters of the per-viewer UUID, which keeps the real
            // UUID private for everyone except its owner.
            let name = user
                .nickname
                .clone()
                .or_else(|| user.username.clone())
                .unwrap_or_default();
            (user.uuids, name)
        };

        {
            let chat = self
                .chats
                .get(&chat_uuid)
                .ok_or_else(|| "unknown chat".to_string())?;
            if !chat.contains_user(author) {
                return Err("not a chat member".to_string());
            }
        }

        if attachments.len() > MAX_MESSAGE_ATTACHMENTS {
            return Err(format!(
                "too many attachments: {} (maximum {MAX_MESSAGE_ATTACHMENTS})",
                attachments.len()
            ));
        }
        if content.text.is_empty() && attachments.is_empty() {
            return Err("message is empty".to_string());
        }
        if content.text.len() >= MAX_CHATMESSAGE_SIZE {
            return Err("message is too long".to_string());
        }

        let key = (author, client_msg_id);
        if let Some(message) = self.dedup.get(&key) {
            return Ok(AcceptedMessage {
                message: message.clone(),
                duplicate: true,
            });
        }

        // Never store metadata that points at bytes this server does not
        // have: recipients could not download them and would only see a
        // failed attachment forever.
        for attachment in &attachments {
            let Some(hash) = attachment.file_sha256() else {
                continue;
            };
            if !crate::server::files::has_file(&self.files_dir, hash) {
                return Err(format!(
                    "attachment file {hash} is not stored on this server"
                ));
            }
            if let Some(declared) = attachment.size() {
                let stored = fs::metadata(self.files_dir.join(hash))
                    .map(|metadata| metadata.len())
                    .unwrap_or(0);
                if stored != declared {
                    return Err(format!(
                        "attachment file {hash} has size {stored}, sender declared {declared}"
                    ));
                }
            }
        }

        let now = now_ms();
        let last = self.last_sent_at.get(&chat_uuid).copied().unwrap_or(0);
        let sent_at = now.max(last.saturating_add(1));
        self.last_sent_at.insert(chat_uuid, sent_at);

        let message = ServerMessage {
            sent_at,
            uuids,
            chat_uuid,
            author: Arc::new(SizedNickname { text: author_name }),
            content: Arc::new(content),
            formatting: formatting.into(),
            attachments: attachments.into(),
        };

        self.messages
            .entry(chat_uuid)
            .or_default()
            .push(message.clone());

        self.dedup.insert(key, message.clone());
        self.dedup_order.push_back(key);
        while self.dedup_order.len() > MAX_DEDUP_ENTRIES {
            if let Some(oldest) = self.dedup_order.pop_front() {
                self.dedup.remove(&oldest);
            }
        }

        self.persist();

        Ok(AcceptedMessage {
            message,
            duplicate: false,
        })
    }

    /// Applies a nickname from `ClientInfo` to the user and every chat member
    /// snapshot, then returns one update per chat recipient. An empty, too long
    /// or unchanged nickname produces no updates.
    pub fn update_nickname(&mut self, real_uuid: Uuid, raw: &str) -> Vec<MemberUpdate> {
        let nickname = raw.trim();
        if nickname.is_empty() || nickname.len() >= MAX_NICKNAME_SIZE {
            return Vec::new();
        }

        let Some(user) = self.users.get_mut(&real_uuid) else {
            return Vec::new();
        };
        if user.nickname.as_deref() == Some(nickname) {
            return Vec::new();
        }

        let nickname = nickname.to_string();
        let virtual_uuid = user.uuids.virtual_uuid;
        user.nickname = Some(nickname.clone());

        let mut updates = Vec::new();
        for chat in self.chats.values_mut() {
            let Some(member) = chat
                .members
                .iter_mut()
                .find(|member| member.uuids.real_uuid == real_uuid)
            else {
                continue;
            };
            member.nickname = Some(nickname.clone());

            for recipient in &chat.members {
                let recipient_uuid = recipient.uuids.real_uuid;
                updates.push(MemberUpdate {
                    recipient: recipient_uuid,
                    chat: chat.uuid,
                    uuid: if recipient_uuid == real_uuid {
                        real_uuid
                    } else {
                        virtual_uuid
                    },
                    nickname: nickname.clone(),
                });
            }
        }

        self.persist();
        updates
    }

    /// Applies a validated, unique username. Mirrors [`Self::update_nickname`]
    /// and returns one update per chat recipient.
    pub fn update_username(
        &mut self,
        real_uuid: Uuid,
        username: Option<String>,
    ) -> Vec<UsernameUpdate> {
        let Some(user) = self.users.get_mut(&real_uuid) else {
            return Vec::new();
        };
        if user.username == username {
            return Vec::new();
        }

        let virtual_uuid = user.uuids.virtual_uuid;
        user.username = username.clone();
        user.last_username_change = Some(SystemTime::now());

        let mut updates = Vec::new();
        for chat in self.chats.values_mut() {
            let Some(member) = chat
                .members
                .iter_mut()
                .find(|member| member.uuids.real_uuid == real_uuid)
            else {
                continue;
            };
            member.username = username.clone();

            for recipient in &chat.members {
                let recipient_uuid = recipient.uuids.real_uuid;
                updates.push(UsernameUpdate {
                    recipient: recipient_uuid,
                    chat: chat.uuid,
                    uuid: if recipient_uuid == real_uuid {
                        real_uuid
                    } else {
                        virtual_uuid
                    },
                    username: username.clone(),
                });
            }
        }

        self.persist();
        updates
    }

    /// True when another user already owns `username` (case-insensitive).
    pub fn username_taken(&self, real_uuid: Uuid, username: &str) -> bool {
        self.users.values().any(|user| {
            user.uuids.real_uuid != real_uuid
                && user
                    .username
                    .as_deref()
                    .is_some_and(|existing| existing.eq_ignore_ascii_case(username))
        })
    }

    /// Applies an already validated avatar digest to the user and every chat
    /// member snapshot, then returns one update per chat recipient. The caller
    /// is responsible for checking that the file exists on this server.
    pub fn update_avatar(
        &mut self,
        real_uuid: Uuid,
        avatar_sha256: Option<String>,
    ) -> Vec<AvatarUpdate> {
        let Some(user) = self.users.get_mut(&real_uuid) else {
            return Vec::new();
        };
        if user.avatar_sha256 == avatar_sha256 {
            return Vec::new();
        }

        let virtual_uuid = user.uuids.virtual_uuid;
        user.avatar_sha256 = avatar_sha256.clone();

        let mut updates = Vec::new();
        for chat in self.chats.values_mut() {
            let Some(member) = chat
                .members
                .iter_mut()
                .find(|member| member.uuids.real_uuid == real_uuid)
            else {
                continue;
            };
            member.avatar_sha256 = avatar_sha256.clone();

            for recipient in &chat.members {
                let recipient_uuid = recipient.uuids.real_uuid;
                updates.push(AvatarUpdate {
                    recipient: recipient_uuid,
                    chat: chat.uuid,
                    uuid: if recipient_uuid == real_uuid {
                        real_uuid
                    } else {
                        virtual_uuid
                    },
                    avatar_sha256: avatar_sha256.clone(),
                });
            }
        }

        self.persist();
        updates
    }

    /// Real UUIDs of every chat member except `exclude`.
    pub fn chat_recipient_uuids(&self, chat_uuid: Uuid, exclude: Uuid) -> Vec<Uuid> {
        let Some(chat) = self.chats.get(&chat_uuid) else {
            return Vec::new();
        };

        let mut recipients = Vec::new();
        for member in &chat.members {
            let real_uuid = member.uuids.real_uuid;
            if real_uuid != exclude && !recipients.contains(&real_uuid) {
                recipients.push(real_uuid);
            }
        }
        recipients
    }
}

/// Decodes the current data layout, falling back to the pre-username layout
/// and then to the pre-avatar layout.
///
/// These layouts usually decode without an error because postcard only checks
/// that enough bytes exist, so the decoder also verifies that re-encoding the
/// result reproduces the input byte-for-byte.
fn decode_server_data(raw: &[u8]) -> Result<ServerData, postcard::Error> {
    let current = postcard::from_bytes::<ServerData>(raw);
    let avatar = postcard::from_bytes::<AvatarServerData>(raw);
    let legacy = postcard::from_bytes::<LegacyServerData>(raw);

    let exact = |value: &ServerData| {
        postcard::to_extend(value, Vec::<u8>::new()).is_ok_and(|encoded| encoded == raw)
    };
    let avatar_exact = |value: &AvatarServerData| {
        postcard::to_extend(value, Vec::<u8>::new()).is_ok_and(|encoded| encoded == raw)
    };
    let legacy_exact = |value: &LegacyServerData| {
        postcard::to_extend(value, Vec::<u8>::new()).is_ok_and(|encoded| encoded == raw)
    };

    match (current, avatar, legacy) {
        (Ok(data), Ok(avatar_data), Ok(legacy_data)) => {
            if exact(&data) {
                Ok(data)
            } else if avatar_exact(&avatar_data) {
                Ok(avatar_data.into())
            } else if legacy_exact(&legacy_data) {
                Ok(legacy_data.into())
            } else {
                Ok(data)
            }
        }
        (Ok(data), Ok(avatar_data), Err(_)) => {
            if exact(&data) {
                Ok(data)
            } else if avatar_exact(&avatar_data) {
                Ok(avatar_data.into())
            } else {
                Ok(data)
            }
        }
        (Ok(data), Err(_), Ok(legacy_data)) => {
            if exact(&data) {
                Ok(data)
            } else if legacy_exact(&legacy_data) {
                Ok(legacy_data.into())
            } else {
                Ok(data)
            }
        }
        (Ok(data), Err(_), Err(_)) => Ok(data),
        (Err(_), Ok(avatar_data), _) => Ok(avatar_data.into()),
        (Err(_), Err(_), Ok(legacy_data)) => Ok(legacy_data.into()),
        (Err(err), Err(_), Err(_)) => Err(err),
    }
}

fn invalid_chat(reason: impl Into<String>) -> CreateChatFailedReason {
    CreateChatFailedReason::InvalidRequest {
        reason: reason.into(),
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

impl Default for ServerVars {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::chat::{ChatPermissions, ClientChatMember, UuidPair};

    fn test_user(real_uuid: Uuid, virtual_uuid: Uuid, username: &str) -> ServerUser {
        ServerUser {
            uuids: UuidPair {
                real_uuid,
                virtual_uuid,
            },
            pubkey: Box::new([]),
            secret_hash: String::new(),
            username: Some(username.to_string()),
            nickname: Some(username.to_string()),
            avatar_sha256: None,
            last_username_change: None,
        }
    }

    fn vars_with_chat() -> (ServerVars, Uuid, Uuid) {
        let chat_uuid = Uuid::new_v4();
        let real_uuid = Uuid::new_v4();
        let virtual_uuid = Uuid::new_v4();

        let mut vars = ServerVars::new();
        vars.users
            .insert(real_uuid, test_user(real_uuid, virtual_uuid, "tester"));
        vars.chats.insert(
            chat_uuid,
            ServerChat {
                uuid: chat_uuid,
                name: "chat".to_string(),
                unique_name: Some("chat".to_string()),
                description: None,
                avatar_sha256: None,
                members: Box::new([ServerChatMember::new_admin(
                    UuidPair {
                        real_uuid,
                        virtual_uuid,
                    },
                    Some("tester".to_string()),
                    Some("tester".to_string()),
                    None,
                )]),
            },
        );

        (vars, chat_uuid, real_uuid)
    }

    fn content(text: &str) -> SizedContent {
        SizedContent {
            text: text.to_string(),
        }
    }

    fn send(
        vars: &mut ServerVars,
        author: Uuid,
        chat: Uuid,
        client_msg_id: Uuid,
        text: &str,
    ) -> AcceptedMessage {
        vars.accept_message(
            author,
            chat,
            client_msg_id,
            content(text),
            Vec::new(),
            Vec::new(),
        )
        .expect("message should be accepted")
    }

    #[test]
    fn sent_at_is_strictly_increasing_per_chat() {
        let (mut vars, chat, author) = vars_with_chat();

        let first = send(&mut vars, author, chat, Uuid::new_v4(), "first");
        let second = send(&mut vars, author, chat, Uuid::new_v4(), "second");

        assert!(second.message.sent_at > first.message.sent_at);
        assert_eq!(vars.messages.get(&chat).unwrap().len(), 2);
    }

    #[test]
    fn unnamed_author_is_left_empty_for_the_client_uuid_fallback() {
        let (mut vars, chat, author) = vars_with_chat();
        let user = vars.users.get_mut(&author).unwrap();
        user.nickname = None;
        user.username = None;

        let message = send(&mut vars, author, chat, Uuid::new_v4(), "hello");

        assert!(message.message.author.text.is_empty());
    }

    #[test]
    fn attachment_only_message_is_accepted() {
        let (mut vars, chat, author) = vars_with_chat();
        let files_dir = std::env::temp_dir().join(format!("tamuco-files-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&files_dir).unwrap();
        vars.files_dir = files_dir.clone();
        let sha256 = "a".repeat(64);
        std::fs::write(files_dir.join(&sha256), b"hello world!").unwrap();

        let accepted = vars
            .accept_message(
                author,
                chat,
                Uuid::new_v4(),
                content(""),
                Vec::new(),
                vec![Attachments::File {
                    file_sha256: sha256,
                    name: "notes.txt".to_string(),
                    size: 12,
                }],
            )
            .expect("a message may contain only attachments");

        assert!(accepted.message.content.text.is_empty());
        assert_eq!(accepted.message.attachments.len(), 1);

        let _ = std::fs::remove_dir_all(files_dir);
    }

    #[test]
    fn attachment_message_is_rejected_when_its_file_is_missing() {
        let (mut vars, chat, author) = vars_with_chat();
        let files_dir = std::env::temp_dir().join(format!("tamuco-files-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&files_dir).unwrap();
        vars.files_dir = files_dir.clone();

        let result = vars.accept_message(
            author,
            chat,
            Uuid::new_v4(),
            content(""),
            Vec::new(),
            vec![Attachments::File {
                file_sha256: "b".repeat(64),
                name: "missing.bin".to_string(),
                size: 4,
            }],
        );

        assert!(result.is_err());
        assert!(vars.messages.get(&chat).is_none());

        let _ = std::fs::remove_dir_all(files_dir);
    }

    #[test]
    fn attachment_message_is_rejected_when_its_declared_size_is_wrong() {
        let (mut vars, chat, author) = vars_with_chat();
        let files_dir = std::env::temp_dir().join(format!("tamuco-files-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&files_dir).unwrap();
        vars.files_dir = files_dir.clone();
        let sha256 = "c".repeat(64);
        std::fs::write(files_dir.join(&sha256), b"hello world!").unwrap();

        let result = vars.accept_message(
            author,
            chat,
            Uuid::new_v4(),
            content(""),
            Vec::new(),
            vec![Attachments::File {
                file_sha256: sha256,
                name: "notes.txt".to_string(),
                size: 99,
            }],
        );

        assert!(result.is_err());
        assert!(vars.messages.get(&chat).is_none());

        let _ = std::fs::remove_dir_all(files_dir);
    }

    #[test]
    fn message_with_too_many_attachments_is_rejected() {
        let (mut vars, chat, author) = vars_with_chat();
        let attachments = (0..=MAX_MESSAGE_ATTACHMENTS)
            .map(|_| Attachments::PhotoUrl {
                url: String::new(),
                preview: [0; 4096],
                preview_width: 0,
                preview_height: 0,
            })
            .collect::<Vec<_>>();

        let result = vars.accept_message(
            author,
            chat,
            Uuid::new_v4(),
            content(""),
            Vec::new(),
            attachments,
        );

        assert!(result.is_err());
        assert!(vars.messages.get(&chat).is_none());
    }

    #[test]
    fn empty_message_without_attachments_is_rejected() {
        let (mut vars, chat, author) = vars_with_chat();

        let result = vars.accept_message(
            author,
            chat,
            Uuid::new_v4(),
            content(""),
            Vec::new(),
            Vec::new(),
        );

        assert!(result.is_err());
    }

    #[test]
    fn duplicate_client_msg_id_is_not_stored_twice() {
        let (mut vars, chat, author) = vars_with_chat();
        let client_msg_id = Uuid::new_v4();

        let first = send(&mut vars, author, chat, client_msg_id, "hello");
        let retry = send(&mut vars, author, chat, client_msg_id, "hello");

        assert!(!first.duplicate);
        assert!(retry.duplicate);
        assert_eq!(first.message.sent_at, retry.message.sent_at);
        assert_eq!(vars.messages.get(&chat).unwrap().len(), 1);
    }

    #[test]
    fn nickname_update_reaches_every_chat_member_with_per_viewer_uuid() {
        let (mut vars, chat, real_uuid) = vars_with_chat();
        let virtual_uuid = vars.users[&real_uuid].uuids.virtual_uuid;

        let other_real = Uuid::new_v4();
        let other_virtual = Uuid::new_v4();
        vars.users
            .insert(other_real, test_user(other_real, other_virtual, "other"));

        let chat_ref = vars.chats.get_mut(&chat).unwrap();
        let mut members = chat_ref.members.to_vec();
        members.push(ServerChatMember::new_member(
            UuidPair {
                real_uuid: other_real,
                virtual_uuid: other_virtual,
            },
            Some("other".to_string()),
            Some("other".to_string()),
            None,
        ));
        chat_ref.members = members.into_boxed_slice();

        let updates = vars.update_nickname(real_uuid, "  new name  ");
        assert_eq!(updates.len(), 2);

        let own = updates
            .iter()
            .find(|update| update.recipient == real_uuid)
            .unwrap();
        assert_eq!(own.chat, chat);
        assert_eq!(own.uuid, real_uuid);
        assert_eq!(own.nickname, "new name");

        let other = updates
            .iter()
            .find(|update| update.recipient == other_real)
            .unwrap();
        assert_eq!(other.chat, chat);
        assert_eq!(other.uuid, virtual_uuid);
        assert_eq!(other.nickname, "new name");

        assert_eq!(vars.users[&real_uuid].nickname.as_deref(), Some("new name"));
        let member = vars.chats[&chat]
            .members
            .iter()
            .find(|member| member.uuids.real_uuid == real_uuid)
            .unwrap();
        assert_eq!(member.nickname.as_deref(), Some("new name"));

        // The same nickname is a no-op, so clients are not spammed.
        assert!(vars.update_nickname(real_uuid, "new name").is_empty());
    }

    #[test]
    fn rejects_message_from_non_member() {
        let (mut vars, chat, _author) = vars_with_chat();

        let result = vars.accept_message(
            Uuid::new_v4(),
            chat,
            Uuid::new_v4(),
            content("hello"),
            Vec::new(),
            Vec::new(),
        );

        assert!(result.is_err());
        assert!(vars.messages.get(&chat).is_none());
    }

    #[test]
    fn create_chat_makes_creator_admin_and_ignores_client_fields() {
        let (mut vars, _chat, creator) = vars_with_chat();
        let other_real = Uuid::new_v4();
        let other_virtual = Uuid::new_v4();
        vars.users
            .insert(other_real, test_user(other_real, other_virtual, "other"));

        let requested = ClientChatMember {
            uuid: other_virtual,
            permissions: [ChatPermissions::ChangeUserPermissions]
                .into_iter()
                .collect(),
            username: Some("forged".to_string()),
            nickname: Some("forged".to_string()),
            avatar_sha256: None,
        };

        let chat = vars
            .create_chat(
                creator,
                "  New chat  ".to_string(),
                Some("new-chat".to_string()),
                Some("  description  ".to_string()),
                None,
                &[requested],
            )
            .expect("chat should be created");

        assert_eq!(chat.name, "New chat");
        assert_eq!(chat.description.as_deref(), Some("description"));
        assert_eq!(chat.members.len(), 2);

        let creator_member = &chat.members[0];
        assert_eq!(creator_member.uuids.real_uuid, creator);
        assert!(
            creator_member
                .permissions
                .contains(&ChatPermissions::ChangeUserPermissions)
        );

        let other_member = &chat.members[1];
        assert_eq!(other_member.uuids.real_uuid, other_real);
        assert_eq!(other_member.username.as_deref(), Some("other"));
        assert!(
            !other_member
                .permissions
                .contains(&ChatPermissions::ChangeUserPermissions)
        );

        let view = chat.to_client(creator).expect("creator is a member");
        assert_eq!(view.members[0].uuid, creator);
        assert_eq!(view.members[1].uuid, other_virtual);
    }

    #[test]
    fn create_chat_rejects_duplicate_unique_name_case_insensitively() {
        let (mut vars, _chat, creator) = vars_with_chat();

        let result = vars.create_chat(
            creator,
            "Another chat".to_string(),
            Some("CHAT".to_string()),
            None,
            None,
            &[],
        );

        assert_eq!(
            result.unwrap_err(),
            CreateChatFailedReason::UniqueNameAlreadyExist
        );
        assert_eq!(vars.chats.len(), 1);
    }

    #[test]
    fn create_chat_rejects_unknown_member() {
        let (mut vars, _chat, creator) = vars_with_chat();
        let requested = ClientChatMember {
            uuid: Uuid::new_v4(),
            permissions: Default::default(),
            username: None,
            nickname: None,
            avatar_sha256: None,
        };

        let result = vars.create_chat(
            creator,
            "Another chat".to_string(),
            None,
            None,
            None,
            &[requested],
        );

        assert!(matches!(
            result,
            Err(CreateChatFailedReason::InvalidRequest { .. })
        ));
        assert_eq!(vars.chats.len(), 1);
    }

    #[test]
    fn avatar_update_reaches_every_chat_member_with_per_viewer_uuid() {
        let (mut vars, chat, real_uuid) = vars_with_chat();
        let virtual_uuid = vars.users[&real_uuid].uuids.virtual_uuid;
        let other_real = Uuid::new_v4();
        let other_virtual = Uuid::new_v4();
        vars.users
            .insert(other_real, test_user(other_real, other_virtual, "other"));

        let chat_ref = vars.chats.get_mut(&chat).unwrap();
        let mut members = chat_ref.members.to_vec();
        members.push(ServerChatMember::new_member(
            UuidPair {
                real_uuid: other_real,
                virtual_uuid: other_virtual,
            },
            Some("other".to_string()),
            Some("other".to_string()),
            None,
        ));
        chat_ref.members = members.into_boxed_slice();

        let avatar = "a".repeat(64);
        let updates = vars.update_avatar(real_uuid, Some(avatar.clone()));
        assert_eq!(updates.len(), 2);

        let own = updates
            .iter()
            .find(|update| update.recipient == real_uuid)
            .unwrap();
        assert_eq!(own.chat, chat);
        assert_eq!(own.uuid, real_uuid);
        assert_eq!(own.avatar_sha256.as_deref(), Some(avatar.as_str()));

        let other = updates
            .iter()
            .find(|update| update.recipient == other_real)
            .unwrap();
        assert_eq!(other.chat, chat);
        assert_eq!(other.uuid, virtual_uuid);
        assert_eq!(other.avatar_sha256.as_deref(), Some(avatar.as_str()));

        assert_eq!(
            vars.users[&real_uuid].avatar_sha256.as_deref(),
            Some(avatar.as_str())
        );
        let member = vars.chats[&chat]
            .members
            .iter()
            .find(|member| member.uuids.real_uuid == real_uuid)
            .unwrap();
        assert_eq!(member.avatar_sha256.as_deref(), Some(avatar.as_str()));

        // The same digest is a no-op, so clients are not spammed.
        assert!(vars.update_avatar(real_uuid, Some(avatar)).is_empty());

        // Clearing the avatar reaches the members as `None`.
        let updates = vars.update_avatar(real_uuid, None);
        assert_eq!(updates.len(), 2);
        assert!(updates.iter().all(|update| update.avatar_sha256.is_none()));
    }

    #[test]
    fn username_update_is_separate_from_nickname_and_reaches_members() {
        let (mut vars, chat, real_uuid) = vars_with_chat();
        let virtual_uuid = vars.users[&real_uuid].uuids.virtual_uuid;
        let other_real = Uuid::new_v4();
        let other_virtual = Uuid::new_v4();
        vars.users
            .insert(other_real, test_user(other_real, other_virtual, "other"));

        let chat_ref = vars.chats.get_mut(&chat).unwrap();
        let mut members = chat_ref.members.to_vec();
        members.push(ServerChatMember::new_member(
            UuidPair {
                real_uuid: other_real,
                virtual_uuid: other_virtual,
            },
            Some("other".to_string()),
            Some("other".to_string()),
            None,
        ));
        chat_ref.members = members.into_boxed_slice();

        let updates = vars.update_username(real_uuid, Some("New.Handle".to_string()));
        assert_eq!(updates.len(), 2);

        let own = updates
            .iter()
            .find(|update| update.recipient == real_uuid)
            .unwrap();
        assert_eq!(own.chat, chat);
        assert_eq!(own.uuid, real_uuid);
        assert_eq!(own.username.as_deref(), Some("New.Handle"));

        let other = updates
            .iter()
            .find(|update| update.recipient == other_real)
            .unwrap();
        assert_eq!(other.chat, chat);
        assert_eq!(other.uuid, virtual_uuid);
        assert_eq!(other.username.as_deref(), Some("New.Handle"));

        // The display nickname is untouched by a handle change.
        assert_eq!(vars.users[&real_uuid].nickname.as_deref(), Some("tester"));
        assert_eq!(
            vars.users[&real_uuid].username.as_deref(),
            Some("New.Handle")
        );
        let member = vars.chats[&chat]
            .members
            .iter()
            .find(|member| member.uuids.real_uuid == real_uuid)
            .unwrap();
        assert_eq!(member.username.as_deref(), Some("New.Handle"));
        assert_eq!(member.nickname.as_deref(), Some("tester"));

        // Uniqueness is case-insensitive and ignores the owner itself.
        assert!(vars.username_taken(other_real, "new.handle"));
        assert!(!vars.username_taken(real_uuid, "NEW.HANDLE"));

        // Clearing the handle produces `None` updates and keeps the nickname.
        let updates = vars.update_username(real_uuid, None);
        assert_eq!(updates.len(), 2);
        assert!(updates.iter().all(|update| update.username.is_none()));
        assert_eq!(vars.users[&real_uuid].username, None);
        assert_eq!(vars.users[&real_uuid].nickname.as_deref(), Some("tester"));
    }

    #[test]
    fn create_chat_requires_stored_avatar_file_and_copies_member_avatars() {
        let (mut vars, _chat, creator) = vars_with_chat();
        let files_dir = std::env::temp_dir().join(format!("tamuco-files-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&files_dir).unwrap();
        vars.files_dir = files_dir.clone();
        let member_avatar = "e".repeat(64);
        vars.users.get_mut(&creator).unwrap().avatar_sha256 = Some(member_avatar.clone());

        let avatar = "b".repeat(64);
        let missing = vars
            .create_chat(
                creator,
                "Avatar chat".to_string(),
                None,
                None,
                Some(avatar.clone()),
                &[],
            )
            .unwrap_err();
        assert!(matches!(
            missing,
            CreateChatFailedReason::InvalidRequest { .. }
        ));

        std::fs::write(files_dir.join(&avatar), b"avatar").unwrap();
        let chat = vars
            .create_chat(
                creator,
                "Avatar chat".to_string(),
                None,
                None,
                Some(avatar.clone()),
                &[],
            )
            .expect("stored avatar should be accepted");

        assert_eq!(chat.avatar_sha256.as_deref(), Some(avatar.as_str()));
        assert_eq!(
            chat.members[0].avatar_sha256.as_deref(),
            Some(member_avatar.as_str())
        );

        let _ = std::fs::remove_file(files_dir.join(&avatar));
        let _ = std::fs::remove_dir_all(files_dir);
    }

    #[test]
    fn legacy_data_without_avatars_still_loads() {
        let path = std::env::temp_dir().join(format!("tamuco-legacy-{}.bin", Uuid::new_v4()));
        let real_uuid = Uuid::new_v4();
        let chat_uuid = Uuid::new_v4();

        let legacy = LegacyServerData {
            chats: vec![LegacyPersistedChat {
                chat: LegacyServerChat {
                    uuid: chat_uuid,
                    name: "old chat".to_string(),
                    unique_name: None,
                    description: None,
                    avatar_sha256: None,
                    members: vec![LegacyServerChatMember {
                        uuids: UuidPair {
                            real_uuid,
                            virtual_uuid: real_uuid,
                        },
                        permissions: Default::default(),
                        username: Some("old".to_string()),
                    }]
                    .into_boxed_slice(),
                },
                messages: Vec::new(),
            }],
            users: vec![LegacyPersistedUser {
                uuids: UuidPair {
                    real_uuid,
                    virtual_uuid: real_uuid,
                },
                pubkey: Vec::new(),
                secret_hash: String::new(),
                username: Some("old".to_string()),
                last_username_change_ms: None,
            }],
        };
        let raw = postcard::to_extend(&legacy, Vec::<u8>::new()).unwrap();
        std::fs::write(&path, raw).unwrap();

        let loaded = ServerVars::load_or_create(Some(path.clone())).unwrap();
        assert_eq!(loaded.chats.len(), 1);
        assert_eq!(loaded.users.len(), 1);
        assert_eq!(loaded.users[&real_uuid].avatar_sha256, None);
        assert_eq!(loaded.users[&real_uuid].nickname.as_deref(), Some("old"));
        assert!(loaded.users[&real_uuid].username.is_none());
        assert_eq!(loaded.chats[&chat_uuid].members[0].avatar_sha256, None);
        assert_eq!(
            loaded.chats[&chat_uuid].members[0].nickname.as_deref(),
            Some("old")
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn avatar_layout_data_loads_usernames_as_nicknames() {
        let path = std::env::temp_dir().join(format!("tamuco-avatars-{}.bin", Uuid::new_v4()));
        let real_uuid = Uuid::new_v4();
        let chat_uuid = Uuid::new_v4();
        let avatar = "d".repeat(64);

        let avatar_data = AvatarServerData {
            chats: vec![AvatarPersistedChat {
                chat: AvatarServerChat {
                    uuid: chat_uuid,
                    name: "old chat".to_string(),
                    unique_name: None,
                    description: None,
                    avatar_sha256: None,
                    members: vec![AvatarServerChatMember {
                        uuids: UuidPair {
                            real_uuid,
                            virtual_uuid: real_uuid,
                        },
                        permissions: Default::default(),
                        username: Some("old display name".to_string()),
                        avatar_sha256: Some(avatar.clone()),
                    }]
                    .into_boxed_slice(),
                },
                messages: Vec::new(),
            }],
            users: vec![AvatarPersistedUser {
                uuids: UuidPair {
                    real_uuid,
                    virtual_uuid: real_uuid,
                },
                pubkey: Vec::new(),
                secret_hash: String::new(),
                username: Some("old display name".to_string()),
                last_username_change_ms: None,
                avatar_sha256: Some(avatar.clone()),
            }],
        };
        let raw = postcard::to_extend(&avatar_data, Vec::<u8>::new()).unwrap();
        std::fs::write(&path, raw).unwrap();

        let loaded = ServerVars::load_or_create(Some(path.clone())).unwrap();
        let user = &loaded.users[&real_uuid];
        assert_eq!(user.nickname.as_deref(), Some("old display name"));
        assert!(user.username.is_none());
        assert_eq!(user.avatar_sha256.as_deref(), Some(avatar.as_str()));

        let member = &loaded.chats[&chat_uuid].members[0];
        assert_eq!(member.nickname.as_deref(), Some("old display name"));
        assert!(member.username.is_none());
        assert_eq!(member.avatar_sha256.as_deref(), Some(avatar.as_str()));

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn state_roundtrips_through_postcard_file() {
        let path = std::env::temp_dir().join(format!("tamuco-data-{}.bin", Uuid::new_v4()));
        let mut vars = ServerVars::load_or_create(Some(path.clone())).unwrap();

        let real_uuid = Uuid::new_v4();
        let virtual_uuid = Uuid::new_v4();
        vars.users
            .insert(real_uuid, test_user(real_uuid, virtual_uuid, "tester"));
        let avatar = "c".repeat(64);
        vars.users.get_mut(&real_uuid).unwrap().avatar_sha256 = Some(avatar.clone());

        let chat = vars
            .create_chat(
                real_uuid,
                "Persisted chat".to_string(),
                Some("persisted-chat".to_string()),
                None,
                None,
                &[],
            )
            .expect("chat should be created");

        vars.accept_message(
            real_uuid,
            chat.uuid,
            Uuid::new_v4(),
            content("hello"),
            Vec::new(),
            Vec::new(),
        )
        .expect("message should be accepted");
        vars.update_avatar(real_uuid, Some(avatar.clone()));
        vars.save().unwrap();

        let loaded = ServerVars::load_or_create(Some(path.clone())).unwrap();
        assert_eq!(loaded.chats.len(), 1);
        assert_eq!(loaded.users.len(), 1);
        assert_eq!(
            loaded.users.get(&real_uuid).unwrap().username.as_deref(),
            Some("tester")
        );
        assert_eq!(
            loaded.users.get(&real_uuid).unwrap().nickname.as_deref(),
            Some("tester")
        );
        assert_eq!(
            loaded.users[&real_uuid].avatar_sha256.as_deref(),
            Some(avatar.as_str())
        );
        assert_eq!(
            loaded.chats[&chat.uuid].members[0].avatar_sha256.as_deref(),
            Some(avatar.as_str())
        );
        assert_eq!(loaded.messages.get(&chat.uuid).unwrap().len(), 1);
        assert_eq!(
            loaded.last_sent_at.get(&chat.uuid).copied(),
            Some(loaded.messages[&chat.uuid][0].sent_at)
        );

        let _ = std::fs::remove_file(path);
    }
}
