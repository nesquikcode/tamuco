//! On-disk persistence shapes plus upgrades from older file layouts.

#[allow(unused_imports)]
use super::*;

use serde::{Deserialize, Serialize};
use std::time::{Duration, UNIX_EPOCH};
use uuid::Uuid;

use crate::protocol::chat::{
    ChatPermissions, ServerChat, ServerChatMember, ServerMessage, ServerUser, UuidPair,
};

/// On-disk representation of one chat and its messages.
#[derive(Serialize, Deserialize)]
pub(super) struct PersistedChat {
    pub(super) chat: ServerChat,
    pub(super) messages: Vec<ServerMessage>,
}

/// `ServerUser` without `SystemTime`, which postcard stores more portably as
/// milliseconds since the Unix epoch.
#[derive(Serialize, Deserialize)]
pub(super) struct PersistedUser {
    pub(super) uuids: UuidPair,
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
pub(super) struct ServerData {
    pub(super) chats: Vec<PersistedChat>,
    pub(super) users: Vec<PersistedUser>,
}

/// Data written before usernames and nicknames became separate: the old
/// `username` field was the display name. Kept for exact re-encode checks.
#[derive(Serialize, Deserialize)]
pub(super) struct AvatarServerData {
    pub(super) chats: Vec<AvatarPersistedChat>,
    pub(super) users: Vec<AvatarPersistedUser>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct AvatarPersistedChat {
    pub(super) chat: AvatarServerChat,
    pub(super) messages: Vec<ServerMessage>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct AvatarServerChat {
    pub(super) uuid: Uuid,
    pub(super) name: String,
    pub(super) unique_name: Option<String>,
    pub(super) description: Option<String>,
    pub(super) avatar_sha256: Option<String>,
    pub(super) members: Box<[AvatarServerChatMember]>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct AvatarServerChatMember {
    pub(super) uuids: UuidPair,
    pub(super) permissions: std::collections::HashSet<ChatPermissions>,
    pub(super) username: Option<String>,
    pub(super) avatar_sha256: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct AvatarPersistedUser {
    pub(super) uuids: UuidPair,
    pub(super) pubkey: Vec<u8>,
    pub(super) secret_hash: String,
    pub(super) username: Option<String>,
    pub(super) last_username_change_ms: Option<u64>,
    pub(super) avatar_sha256: Option<String>,
}

/// Old on-disk shapes from before user avatars were persisted. Postcard is not
/// self-describing, so a file written by an older build has to be decoded with
/// these exact field layouts and then upgraded in memory.
#[derive(Serialize, Deserialize)]
pub(super) struct LegacyServerData {
    pub(super) chats: Vec<LegacyPersistedChat>,
    pub(super) users: Vec<LegacyPersistedUser>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct LegacyPersistedChat {
    pub(super) chat: LegacyServerChat,
    pub(super) messages: Vec<ServerMessage>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct LegacyServerChat {
    pub(super) uuid: Uuid,
    pub(super) name: String,
    pub(super) unique_name: Option<String>,
    pub(super) description: Option<String>,
    pub(super) avatar_sha256: Option<String>,
    pub(super) members: Box<[LegacyServerChatMember]>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct LegacyServerChatMember {
    pub(super) uuids: UuidPair,
    pub(super) permissions: std::collections::HashSet<ChatPermissions>,
    pub(super) username: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct LegacyPersistedUser {
    pub(super) uuids: UuidPair,
    pub(super) pubkey: Vec<u8>,
    pub(super) secret_hash: String,
    pub(super) username: Option<String>,
    pub(super) last_username_change_ms: Option<u64>,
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
    pub(super) fn from_user(user: &ServerUser) -> Self {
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

    pub(super) fn into_user(self) -> ServerUser {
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

/// Decodes the current data layout, falling back to the pre-username layout
/// and then to the pre-avatar layout.
///
/// These layouts usually decode without an error because postcard only checks
/// that enough bytes exist, so the decoder also verifies that re-encoding the
/// result reproduces the input byte-for-byte.
pub(super) fn decode_server_data(raw: &[u8]) -> Result<ServerData, postcard::Error> {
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
