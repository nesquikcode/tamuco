//! In-memory server state: chats, users, messages and their mutation logic.

use super::*;

use super::persisted::{PersistedChat, PersistedUser, ServerData, decode_server_data};

use std::{
    collections::{HashMap, VecDeque},
    fs, io,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

use crate::protocol::chat::{
    Attachments, ChatPermissions, ClientChatMember, ServerChat, ServerChatMember, ServerMessage,
    ServerUser, SizedContent, SizedNickname, TextFormatting,
};
use crate::protocol::packets::CreateChatFailedReason;
use crate::protocol::{
    CHAT_AVATAR_SHA256_HEX_LEN, MAX_CHATDESCRIPTION_SIZE, MAX_CHATMESSAGE_SIZE, MAX_CHATNAME_SIZE,
    MAX_MESSAGE_ATTACHMENTS, MAX_NICKNAME_SIZE,
};
use crate::server::crypto::{self, MasterKey};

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
    /// At-rest key used when `data_path` is set. `None` only when persistence
    /// is disabled; a persistent server resolves it once at startup.
    master_key: Option<MasterKey>,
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
            master_key: None,
            files_dir: PathBuf::from("./files"),
        }
    }

    /// Loads chats, messages and users from an encrypted postcard file.
    ///
    /// A missing file starts an empty state; a corrupt or undecryptable file is
    /// an error so the caller does not silently overwrite it. A legacy
    /// plaintext file still loads and is rewritten encrypted right away.
    ///
    /// `path = None` disables persistence entirely and never touches the key.
    pub fn load_or_create(
        path: Option<PathBuf>,
        master_key: Option<MasterKey>,
    ) -> io::Result<Self> {
        let Some(path) = path else {
            return Ok(Self::new());
        };
        let Some(master_key) = master_key else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "persistent server data requires a master key",
            ));
        };

        let files_dir = files_dir_for(&path);
        let raw = match fs::read(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    data_path: Some(path),
                    master_key: Some(master_key),
                    files_dir,
                    ..Self::new()
                });
            }
            Err(err) => return Err(err),
        };

        let encrypted = crypto::is_envelope(&raw);
        let plaintext = if encrypted {
            crypto::open(master_key.as_bytes(), &raw).map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("failed to decrypt server data '{}': {err}", path.display()),
                )
            })?
        } else {
            raw
        };

        let data = decode_server_data(&plaintext).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("failed to decode server data '{}': {err}", path.display()),
            )
        })?;

        let mut vars = Self {
            data_path: Some(path),
            master_key: Some(master_key),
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

        // Old servers wrote a plaintext postcard blob. Upgrade it immediately
        // through the same atomic temp-file + rename path as every later save,
        // and fail loudly instead of running on unencrypted data.
        if !encrypted {
            let display = vars
                .data_path
                .as_ref()
                .map_or_else(|| String::from("?"), |path| path.display().to_string());
            vars.save().map_err(|err| {
                io::Error::new(
                    err.kind(),
                    format!(
                        "failed to rewrite plaintext server data '{display}' as ciphertext: {err}"
                    ),
                )
            })?;
        }

        Ok(vars)
    }

    /// Master key used for at-rest encryption, if persistence is enabled.
    pub fn master_key(&self) -> Option<&MasterKey> {
        self.master_key.as_ref()
    }

    /// Writes the canonical state as an encrypted envelope. No-op when
    /// persistence is disabled.
    pub fn save(&self) -> io::Result<()> {
        let Some(path) = &self.data_path else {
            return Ok(());
        };
        let master_key = self.master_key.as_ref().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot save server data without a master key",
            )
        })?;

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
        let sealed = crypto::seal(master_key.as_bytes(), &encoded);

        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| String::from("remuco-server.data"));
        let temp_path = path.with_file_name(format!("{file_name}.tmp"));

        fs::write(&temp_path, sealed)?;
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
            let user = self.resolve_member_user(requested).ok_or_else(|| {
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

    /// Resolves a client member reference by UUID or username.
    fn resolve_member_user(&self, requested: &ClientChatMember) -> Option<&ServerUser> {
        self.users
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
    }

    /// Edits a chat's profile fields.
    ///
    /// `unique_name` never changes here: the handle identifies the chat on the
    /// server and is part of the create request only. Every field that
    /// actually changes requires its own permission on the requester, so a
    /// member may be allowed to rename a chat without being allowed to kick.
    pub fn update_chat(
        &mut self,
        requester: Uuid,
        chat_uuid: Uuid,
        name: String,
        description: Option<String>,
        avatar_sha256: Option<String>,
    ) -> Result<ServerChat, String> {
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err("chat name is empty".to_string());
        }
        if name.len() > MAX_CHATNAME_SIZE {
            return Err(format!(
                "chat name is longer than {MAX_CHATNAME_SIZE} bytes"
            ));
        }

        let description = description
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty());
        if let Some(text) = &description {
            if text.len() > MAX_CHATDESCRIPTION_SIZE {
                return Err(format!(
                    "description is longer than {MAX_CHATDESCRIPTION_SIZE} bytes"
                ));
            }
        }

        let avatar_sha256 = avatar_sha256
            .map(|hash| hash.trim().to_ascii_lowercase())
            .filter(|hash| !hash.is_empty());
        if let Some(hash) = &avatar_sha256 {
            if hash.len() != CHAT_AVATAR_SHA256_HEX_LEN
                || !hash.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(format!(
                    "avatar_sha256 must be {CHAT_AVATAR_SHA256_HEX_LEN} hex characters"
                ));
            }
            if !crate::server::files::has_file(&self.files_dir, hash) {
                return Err("avatar file was not uploaded to this server".to_string());
            }
        }

        {
            let chat = self
                .chats
                .get(&chat_uuid)
                .ok_or_else(|| "unknown chat".to_string())?;
            let permissions = member_permissions(chat, requester)
                .ok_or_else(|| "not a chat member".to_string())?;
            if chat.name != name && !permissions.contains(&ChatPermissions::ChangeChatName) {
                return Err("missing permission ChangeChatName".to_string());
            }
            if chat.description != description
                && !permissions.contains(&ChatPermissions::ChangeChatDescription)
            {
                return Err("missing permission ChangeChatDescription".to_string());
            }
            if chat.avatar_sha256 != avatar_sha256
                && !permissions.contains(&ChatPermissions::ChangeChatAvatar)
            {
                return Err("missing permission ChangeChatAvatar".to_string());
            }
        }

        let chat = self
            .chats
            .get_mut(&chat_uuid)
            .expect("chat was resolved above");
        chat.name = name;
        chat.description = description;
        chat.avatar_sha256 = avatar_sha256;
        let chat = chat.clone();
        self.persist();
        Ok(chat)
    }

    /// Adds one user to the chat. The requester needs `AddChatMember`.
    pub fn add_chat_member(
        &mut self,
        requester: Uuid,
        chat_uuid: Uuid,
        requested: &ClientChatMember,
    ) -> Result<ServerChat, String> {
        {
            let chat = self
                .chats
                .get(&chat_uuid)
                .ok_or_else(|| "unknown chat".to_string())?;
            let permissions = member_permissions(chat, requester)
                .ok_or_else(|| "not a chat member".to_string())?;
            if !permissions.contains(&ChatPermissions::AddChatMember) {
                return Err("missing permission AddChatMember".to_string());
            }
        }

        let user = self.resolve_member_user(requested).ok_or_else(|| {
            let label = requested
                .username
                .clone()
                .unwrap_or_else(|| requested.uuid.to_string());
            format!("unknown member '{label}'")
        })?;
        let member = ServerChatMember::new_member(
            user.uuids,
            user.username.clone(),
            user.nickname.clone(),
            user.avatar_sha256.clone(),
        );

        let chat = self
            .chats
            .get_mut(&chat_uuid)
            .expect("chat was resolved above");
        if chat
            .members
            .iter()
            .any(|existing| existing.uuids.real_uuid == member.uuids.real_uuid)
        {
            return Err("user is already a chat member".to_string());
        }
        let mut members = chat.members.to_vec();
        members.push(member);
        chat.members = members.into_boxed_slice();
        let chat = chat.clone();
        self.persist();
        Ok(chat)
    }

    /// Removes a member from the chat.
    ///
    /// The requester may always remove themself (leave); removing anyone else
    /// requires `KickChatMember`. A chat that loses its last member is deleted
    /// together with its history so it is not persisted as an empty shell.
    /// Returns the updated chat and the removed member's real UUID.
    pub fn remove_chat_member(
        &mut self,
        requester: Uuid,
        chat_uuid: Uuid,
        member_uuid: Uuid,
    ) -> Result<(ServerChat, Uuid), String> {
        let removed = {
            let chat = self
                .chats
                .get(&chat_uuid)
                .ok_or_else(|| "unknown chat".to_string())?;
            let target = chat
                .members
                .iter()
                .find(|member| member.is_user(member_uuid))
                .ok_or_else(|| "unknown chat member".to_string())?;
            let permissions = member_permissions(chat, requester)
                .ok_or_else(|| "not a chat member".to_string())?;
            if target.uuids.real_uuid != requester
                && !permissions.contains(&ChatPermissions::KickChatMember)
            {
                return Err("missing permission KickChatMember".to_string());
            }
            target.uuids.real_uuid
        };

        let mut chat = self
            .chats
            .get(&chat_uuid)
            .expect("chat was resolved above")
            .clone();
        let mut members = chat.members.to_vec();
        members.retain(|member| member.uuids.real_uuid != removed);
        chat.members = members.into_boxed_slice();

        if chat.members.is_empty() {
            self.chats.remove(&chat_uuid);
            self.messages.remove(&chat_uuid);
            self.last_sent_at.remove(&chat_uuid);
        } else {
            self.chats.insert(chat_uuid, chat.clone());
        }
        self.persist();
        Ok((chat, removed))
    }

    /// Replaces one member's permission set. The requester needs
    /// `ChangeUserPermissions` and may not change their own set, so they can
    /// never lock themself out of the chat.
    pub fn set_chat_member_permissions(
        &mut self,
        requester: Uuid,
        chat_uuid: Uuid,
        member_uuid: Uuid,
        permissions: &[ChatPermissions],
    ) -> Result<ServerChat, String> {
        let target = {
            let chat = self
                .chats
                .get(&chat_uuid)
                .ok_or_else(|| "unknown chat".to_string())?;
            let requester_permissions = member_permissions(chat, requester)
                .ok_or_else(|| "not a chat member".to_string())?;
            if !requester_permissions.contains(&ChatPermissions::ChangeUserPermissions) {
                return Err("missing permission ChangeUserPermissions".to_string());
            }
            let target = chat
                .members
                .iter()
                .find(|member| member.is_user(member_uuid))
                .ok_or_else(|| "unknown chat member".to_string())?;
            if target.uuids.real_uuid == requester {
                return Err("cannot change your own permissions".to_string());
            }
            target.uuids.real_uuid
        };

        let chat = self
            .chats
            .get_mut(&chat_uuid)
            .expect("chat was resolved above");
        for member in chat.members.iter_mut() {
            if member.uuids.real_uuid == target {
                member.permissions = permissions.iter().copied().collect();
            }
        }
        let chat = chat.clone();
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

fn invalid_chat(reason: impl Into<String>) -> CreateChatFailedReason {
    CreateChatFailedReason::InvalidRequest {
        reason: reason.into(),
    }
}

/// Permission set of `requester` inside `chat`, or `None` when the user is not
/// a member (real UUID only: requesters are always resolved server-side).
fn member_permissions<'a>(
    chat: &'a ServerChat,
    requester: Uuid,
) -> Option<&'a std::collections::HashSet<ChatPermissions>> {
    chat.members
        .iter()
        .find(|member| member.uuids.real_uuid == requester)
        .map(|member| &member.permissions)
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
