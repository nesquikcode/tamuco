//! Users, chat members and per-viewer chat representations.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use std::collections::HashSet;

use super::permissions::{DEFAULT_ADMIN_PERMISSIONS, DEFAULT_USER_PERMISSIONS};
use super::*;

pub struct ServerUser {
    pub uuids: UuidPair,
    pub pubkey: Box<[u8]>,
    pub secret_hash: String,
    /// Unique, case-insensitive handle on this server. Used to find users by
    /// name instead of UUID. `None` until the client sets one.
    pub username: Option<String>,
    /// Display name shown in chats. Comes from the client profile.
    pub nickname: Option<String>,
    pub avatar_sha256: Option<String>,
    pub last_username_change: Option<std::time::SystemTime>, // None = never changed
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerChatMember {
    pub uuids: UuidPair,
    pub permissions: HashSet<ChatPermissions>,
    pub username: Option<String>,
    pub nickname: Option<String>,
    pub avatar_sha256: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClientChatMember {
    pub uuid: Uuid,
    pub permissions: HashSet<ChatPermissions>,
    pub username: Option<String>,
    pub nickname: Option<String>,
    pub avatar_sha256: Option<String>,
}

impl ServerChatMember {
    pub fn new_member(
        uuids: UuidPair,
        username: Option<String>,
        nickname: Option<String>,
        avatar_sha256: Option<String>,
    ) -> ServerChatMember {
        ServerChatMember {
            uuids,
            permissions: DEFAULT_USER_PERMISSIONS.iter().copied().collect(),
            username,
            nickname,
            avatar_sha256,
        }
    }
    pub fn new_admin(
        uuids: UuidPair,
        username: Option<String>,
        nickname: Option<String>,
        avatar_sha256: Option<String>,
    ) -> ServerChatMember {
        ServerChatMember {
            uuids,
            permissions: DEFAULT_ADMIN_PERMISSIONS.iter().copied().collect(),
            username,
            nickname,
            avatar_sha256,
        }
    }

    pub fn as_member(&self) -> ServerChatMember {
        ServerChatMember {
            uuids: self.uuids,
            permissions: DEFAULT_USER_PERMISSIONS.iter().copied().collect(),
            username: self.username.clone(),
            nickname: self.nickname.clone(),
            avatar_sha256: self.avatar_sha256.clone(),
        }
    }
    pub fn as_admin(&self) -> ServerChatMember {
        ServerChatMember {
            uuids: self.uuids,
            permissions: DEFAULT_ADMIN_PERMISSIONS.iter().copied().collect(),
            username: self.username.clone(),
            nickname: self.nickname.clone(),
            avatar_sha256: self.avatar_sha256.clone(),
        }
    }

    pub fn grant(&mut self, permissions: &[ChatPermissions]) {
        for perm in permissions {
            self.permissions.insert(*perm);
        }
    }

    /// True when `real_uuid` identifies this member. Chat members are stored
    /// with both UUID forms, while the router only knows real UUIDs.
    pub fn is_user(&self, real_uuid: Uuid) -> bool {
        self.uuids.real_uuid == real_uuid || self.uuids.virtual_uuid == real_uuid
    }

    pub fn to_client_member(&self, to_author: bool) -> ClientChatMember {
        ClientChatMember {
            uuid: match to_author {
                true => self.uuids.real_uuid,
                false => self.uuids.virtual_uuid,
            },
            permissions: self.permissions.clone(),
            username: self.username.clone(),
            nickname: self.nickname.clone(),
            avatar_sha256: self.avatar_sha256.clone(),
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerChat {
    pub uuid: Uuid,
    pub name: String,
    pub unique_name: Option<String>,
    pub description: Option<String>,
    pub avatar_sha256: Option<String>,
    pub members: Box<[ServerChatMember]>,
}

impl ServerChat {
    pub fn contains_user(&self, real_uuid: Uuid) -> bool {
        self.members.iter().any(|member| member.is_user(real_uuid))
    }

    /// Builds the per-viewer representation: the viewer sees its own real
    /// UUID, every other member only sees the virtual UUID.
    pub fn to_client(&self, viewer: Uuid) -> Option<ClientChat> {
        let viewer_real = self
            .members
            .iter()
            .find(|member| member.uuids.real_uuid == viewer)
            .map(|member| member.uuids.real_uuid)?;

        Some(ClientChat {
            uuid: self.uuid,
            name: self.name.clone(),
            unique_name: self.unique_name.clone(),
            description: self.description.clone(),
            avatar_sha256: self.avatar_sha256.clone(),
            members: self
                .members
                .iter()
                .map(|member| member.to_client_member(member.uuids.real_uuid == viewer_real))
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClientChat {
    pub uuid: Uuid,
    pub name: String,
    pub unique_name: Option<String>,
    pub description: Option<String>,
    pub avatar_sha256: Option<String>,
    pub members: Box<[ClientChatMember]>,
}

/// Latest message of one chat, used by the chat list. `message` is `None` for
/// chats that have no messages yet.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatPreview {
    pub chat: Uuid,
    pub message: Option<ClientMessage>,
}
