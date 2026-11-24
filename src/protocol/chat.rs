use uuid::Uuid;
use serde::{Serialize, Deserialize};
use strum::{VariantArray};

use std::sync::Arc;
use std::collections::{HashSet};

use crate::protocol::{MAX_CHATMESSAGE_SIZE, MAX_NICKNAME_SIZE};

const DEFAULT_USER_PERMISSIONS: &[ChatPermissions] = &[
    ChatPermissions::WatchHistory,
    ChatPermissions::SendText,
    ChatPermissions::FormatText
];

const DEFAULT_ADMIN_PERMISSIONS: &[ChatPermissions] = ChatPermissions::VARIANTS;

pub struct TooLongError {
    pub max_allowed: usize,
    pub actual: usize
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SizedContent {
    pub text: String
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SizedNickname {
    pub text: String
}

impl SizedContent {
    pub fn new(text: String) -> Result<SizedContent, TooLongError> {
        if (text.len() < MAX_CHATMESSAGE_SIZE as usize) {
            Ok(SizedContent {
                text
            })
        } else {
            Err(TooLongError {
                max_allowed: MAX_CHATMESSAGE_SIZE,
                actual: text.len()
            })
        }
    }
}

impl SizedNickname {
    pub fn new(text: String) -> Result<SizedNickname, TooLongError> {
        if (text.len() < MAX_NICKNAME_SIZE as usize) {
            Ok(SizedNickname {
                text
            })
        } else {
            Err(TooLongError {
                max_allowed: MAX_NICKNAME_SIZE,
                actual: text.len()
            })
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SizedTo {
    pub value: u32
}

impl SizedTo {
    pub fn new(value: u32) -> Result<SizedTo, TooLongError> {
        if ((value as usize) < MAX_CHATMESSAGE_SIZE) {
            Ok(SizedTo { value })
        } else {
            Err(TooLongError {
                max_allowed: MAX_CHATMESSAGE_SIZE,
                actual: value as usize
            })
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct RGBAColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8
}

#[derive(Clone, Serialize, Deserialize)]
pub enum TextFormatting {
    Size { from: SizedTo, to: SizedTo , text_size: u32 },
    Bold { from: SizedTo, to: SizedTo , bold_level: u32 },
    Italic { from: SizedTo, to: SizedTo },
    Mono { from: SizedTo, to: SizedTo },
    Color { from: SizedTo, to: SizedTo, color: RGBAColor }
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Attachments {
    PhotoUrl {
        url: String,
        
        #[serde(with = "serde_bytes")]
        preview: [u8; 4096],

        preview_width: u16,
        preview_height: u16
    },
    Photo {
        photo_sha256: String,
        width: u16,
        height: u16,

        #[serde(with = "serde_bytes")]
        preview: [u8; 4096],

        preview_width: u16,
        preview_height: u16
    }
}

#[derive(Clone, Copy)]
pub struct UuidPair {
    pub real_uuid: Uuid,
    pub virtual_uuid: Uuid
}

pub struct ServerMessage {
    pub msgid: u64,
    pub uuids: UuidPair,
    pub chat_uuid: Uuid,
    pub author: Arc<SizedNickname>,
    pub content: Arc<SizedContent>,
    pub formatting: Arc<[TextFormatting]>,
    pub attachments: Arc<[Attachments]>
}

#[derive(Serialize, Deserialize)]
pub struct ClientMessage {
    pub msgid: u64,
    pub uuid: Uuid,
    pub chat_uuid: Uuid,
    pub author: Arc<SizedNickname>,
    pub content: Arc<SizedContent>,
    pub formatting: Arc<[TextFormatting]>,
    pub attachments: Arc<[Attachments]>
}

impl ServerMessage {
    pub fn to_client(self, to_author: bool) -> ClientMessage {
        ClientMessage {
            msgid: self.msgid.clone(),
            uuid: match to_author {true => self.uuids.real_uuid.clone(), false => self.uuids.virtual_uuid.clone() },
            chat_uuid: self.chat_uuid.clone(),
            author: Arc::clone(&self.author),
            content: Arc::clone(&self.content),
            formatting: Arc::clone(&self.formatting),
            attachments: Arc::clone(&self.attachments),
        }
    }
}

#[derive(VariantArray, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChatPermissions {
    WatchHistory,

    SendText,
    FormatText,

    SendPhoto,
    SendAnimation,
    SendVideo,
    SendFile,

    ChangeChatName,
    ChangeChatDescription,
    ChangeChatAvatar,

    AddChatMember,
    KickChatMember,
    MuteChatMember,
    UnmuteChatMember,

    ChangeUserPermissions
}

pub struct ServerUser {
    pub uuids: UuidPair,
    pub pubkey: Box<[u8]>,
    pub secret_hash: String
}

pub struct ServerChatMember {
    pub uuids: UuidPair,
    pub permissions: HashSet<ChatPermissions>
}

pub struct ClientChatMember {
    pub uuid: Uuid,
    pub permissions: HashSet<ChatPermissions>
}

impl ServerChatMember {
    pub fn new_member(uuids: UuidPair) -> ServerChatMember {
        ServerChatMember {
            uuids,
            permissions: DEFAULT_USER_PERMISSIONS.iter().copied().collect()
        }
    }
    pub fn new_admin(uuids: UuidPair) -> ServerChatMember {
        ServerChatMember {
            uuids,
            permissions: DEFAULT_ADMIN_PERMISSIONS.iter().copied().collect()
        }
    }

    pub fn as_member(&self) -> ServerChatMember {
        ServerChatMember {
            uuids: (&self.uuids).clone(),
            permissions: DEFAULT_USER_PERMISSIONS.iter().copied().collect()
        }
    }
    pub fn as_admin(&self) -> ServerChatMember {
        ServerChatMember {
            uuids: (&self.uuids).clone(),
            permissions: DEFAULT_ADMIN_PERMISSIONS.iter().copied().collect()
        }
    }

    pub fn grant(&mut self, permissions: &mut [ChatPermissions]) {
        for perm in permissions {
            &self.permissions.insert(*perm);
        }
    }

    pub fn to_client_member(&self, to_author: bool) -> ClientChatMember {
        ClientChatMember {
            uuid: match to_author {true => (&self.uuids.real_uuid).clone(), false => (&self.uuids.virtual_uuid).clone()},
            permissions: (&self.permissions).clone()
        }
    }
}
pub struct ServerChat {
    pub uuid: Uuid,
    pub name: String,
    pub unique_name: String,
    pub description: String,
    pub avatar_sha256: String,
    pub members: Box<[ServerChatMember]>
}
pub struct Chat {
    pub uuid: Uuid,
    pub name: String,
    pub unique_name: String,
    pub description: String,
    pub avatar_sha256: String,
    pub members: Box<[ClientChatMember]>
}