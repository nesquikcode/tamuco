use serde::{Deserialize, Serialize};
use strum::VariantArray;
use uuid::Uuid;

use std::collections::HashSet;
use std::sync::Arc;

use crate::protocol::{MAX_CHATMESSAGE_SIZE, MAX_NICKNAME_SIZE};

const DEFAULT_USER_PERMISSIONS: &[ChatPermissions] = &[
    ChatPermissions::WatchHistory,
    ChatPermissions::SendText,
    ChatPermissions::FormatText,
];

const DEFAULT_ADMIN_PERMISSIONS: &[ChatPermissions] = ChatPermissions::VARIANTS;

pub struct TooLongError {
    pub max_allowed: usize,
    pub actual: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SizedContent {
    pub text: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SizedNickname {
    pub text: String,
}

impl SizedContent {
    pub fn new(text: String) -> Result<SizedContent, TooLongError> {
        if text.len() < MAX_CHATMESSAGE_SIZE as usize {
            Ok(SizedContent { text })
        } else {
            Err(TooLongError {
                max_allowed: MAX_CHATMESSAGE_SIZE,
                actual: text.len(),
            })
        }
    }
}

impl SizedNickname {
    pub fn new(text: String) -> Result<SizedNickname, TooLongError> {
        if text.len() < MAX_NICKNAME_SIZE as usize {
            Ok(SizedNickname { text })
        } else {
            Err(TooLongError {
                max_allowed: MAX_NICKNAME_SIZE,
                actual: text.len(),
            })
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SizedTo {
    pub value: u32,
}

impl SizedTo {
    pub fn new(value: u32) -> Result<SizedTo, TooLongError> {
        if (value as usize) < MAX_CHATMESSAGE_SIZE {
            Ok(SizedTo { value })
        } else {
            Err(TooLongError {
                max_allowed: MAX_CHATMESSAGE_SIZE,
                actual: value as usize,
            })
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RGBAColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum TextFormatting {
    Size {
        from: SizedTo,
        to: SizedTo,
        text_size: u32,
    },
    Bold {
        from: SizedTo,
        to: SizedTo,
        bold_level: u32,
    },
    Italic {
        from: SizedTo,
        to: SizedTo,
    },
    Mono {
        from: SizedTo,
        to: SizedTo,
    },
    Color {
        from: SizedTo,
        to: SizedTo,
        color: RGBAColor,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Attachments {
    PhotoUrl {
        url: String,

        #[serde(with = "serde_bytes")]
        preview: [u8; 4096],

        preview_width: u16,
        preview_height: u16,
    },
    Photo {
        photo_sha256: String,
        width: u16,
        height: u16,

        #[serde(with = "serde_bytes")]
        preview: [u8; 4096],

        preview_width: u16,
        preview_height: u16,
    },
    /// Any uploaded file that is not displayed inline as a photo. The bytes
    /// are stored under `file_sha256` like every other attachment. Appended
    /// after the photo variants so existing postcard values keep their index.
    File {
        file_sha256: String,
        name: String,
        size: u64,
    },
    /// A photo with its original name and size. `preview` is a JPEG thumbnail
    /// of at most [`crate::protocol::MAX_ATTACHMENT_PREVIEW_SIZE`] pixels on
    /// its longer side. Appended after [`Attachments::File`] so postcard data
    /// written by older builds still decodes with the same variant indices.
    PhotoFile {
        file_sha256: String,
        name: String,
        size: u64,
        width: u16,
        height: u16,
        #[serde(with = "serde_bytes")]
        preview: Vec<u8>,
        preview_width: u16,
        preview_height: u16,
    },
    /// A video attachment. The chat currently shows the first-frame preview;
    /// the full file is downloaded on demand and is ready for a future inline
    /// player. `duration_ms` is zero when the sender could not determine it.
    Video {
        file_sha256: String,
        name: String,
        size: u64,
        width: u16,
        height: u16,
        duration_ms: u64,
        #[serde(with = "serde_bytes")]
        preview: Vec<u8>,
        preview_width: u16,
        preview_height: u16,
    },
    /// An audio attachment with a compact inline player.
    Audio {
        file_sha256: String,
        name: String,
        size: u64,
        duration_ms: u64,
    },
}

impl Attachments {
    /// Content address of the stored bytes, when the attachment references a
    /// file on the server.
    pub fn file_sha256(&self) -> Option<&str> {
        match self {
            Attachments::PhotoUrl { .. } => None,
            Attachments::Photo { photo_sha256, .. } => Some(photo_sha256),
            Attachments::File { file_sha256, .. }
            | Attachments::PhotoFile { file_sha256, .. }
            | Attachments::Video { file_sha256, .. }
            | Attachments::Audio { file_sha256, .. } => Some(file_sha256),
        }
    }

    /// Stored size in bytes. Legacy photos did not carry their size.
    pub fn size(&self) -> Option<u64> {
        match self {
            Attachments::PhotoUrl { .. } | Attachments::Photo { .. } => None,
            Attachments::File { size, .. }
            | Attachments::PhotoFile { size, .. }
            | Attachments::Video { size, .. }
            | Attachments::Audio { size, .. } => Some(*size),
        }
    }

    /// Original file name, when known.
    pub fn name(&self) -> Option<&str> {
        match self {
            Attachments::PhotoUrl { .. } | Attachments::Photo { .. } => None,
            Attachments::File { name, .. }
            | Attachments::PhotoFile { name, .. }
            | Attachments::Video { name, .. }
            | Attachments::Audio { name, .. } => Some(name),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct UuidPair {
    pub real_uuid: Uuid,
    pub virtual_uuid: Uuid,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ServerMessage {
    pub sent_at: u64,
    pub uuids: UuidPair,
    pub chat_uuid: Uuid,
    pub author: Arc<SizedNickname>,
    pub content: Arc<SizedContent>,
    pub formatting: Arc<[TextFormatting]>,
    pub attachments: Arc<[Attachments]>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClientMessage {
    pub sent_at: u64,
    pub uuid: Uuid,
    pub chat_uuid: Uuid,
    pub author: Arc<SizedNickname>,
    pub content: Arc<SizedContent>,
    pub formatting: Arc<[TextFormatting]>,
    pub attachments: Arc<[Attachments]>,
}

impl ServerMessage {
    pub fn to_client(&self, to_author: bool) -> ClientMessage {
        ClientMessage {
            sent_at: self.sent_at,
            uuid: match to_author {
                true => self.uuids.real_uuid.clone(),
                false => self.uuids.virtual_uuid.clone(),
            },
            chat_uuid: self.chat_uuid.clone(),
            author: Arc::clone(&self.author),
            content: Arc::clone(&self.content),
            formatting: Arc::clone(&self.formatting),
            attachments: Arc::clone(&self.attachments),
        }
    }
}

#[derive(VariantArray, Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

    ChangeUserPermissions,
}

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

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(attachment: &Attachments) -> Vec<u8> {
        postcard::to_extend(attachment, Vec::new()).expect("attachment should encode")
    }

    fn photo_url() -> Attachments {
        Attachments::PhotoUrl {
            url: "https://example.com/photo.jpg".to_string(),
            preview: [0u8; 4096],
            preview_width: 16,
            preview_height: 8,
        }
    }

    fn photo() -> Attachments {
        Attachments::Photo {
            photo_sha256: "a".repeat(64),
            width: 640,
            height: 480,
            preview: [0u8; 4096],
            preview_width: 16,
            preview_height: 8,
        }
    }

    fn file() -> Attachments {
        Attachments::File {
            file_sha256: "b".repeat(64),
            name: "notes.txt".to_string(),
            size: 12,
        }
    }

    fn photo_file() -> Attachments {
        Attachments::PhotoFile {
            file_sha256: "c".repeat(64),
            name: "photo.jpg".to_string(),
            size: 34,
            width: 640,
            height: 480,
            preview: vec![1, 2, 3],
            preview_width: 16,
            preview_height: 8,
        }
    }

    fn video() -> Attachments {
        Attachments::Video {
            file_sha256: "d".repeat(64),
            name: "clip.mp4".to_string(),
            size: 56,
            width: 640,
            height: 480,
            duration_ms: 7_000,
            preview: vec![4, 5, 6],
            preview_width: 16,
            preview_height: 8,
        }
    }

    fn audio() -> Attachments {
        Attachments::Audio {
            file_sha256: "e".repeat(64),
            name: "track.mp3".to_string(),
            size: 78,
            duration_ms: 12_000,
        }
    }

    // Postcard encodes an enum variant as its index. Appending variants is
    // safe only as long as the earlier indices never move.
    #[test]
    fn attachment_variant_indices_are_stable() {
        let variants = [photo_url(), photo(), file(), photo_file(), video(), audio()];
        for (index, attachment) in variants.iter().enumerate() {
            assert_eq!(
                encode(attachment).first().copied(),
                Some(index as u8),
                "variant {attachment:?} moved"
            );
        }
    }

    #[test]
    fn attachment_roundtrip_keeps_media_metadata() {
        let encoded = encode(&video());
        match postcard::from_bytes::<Attachments>(&encoded).expect("video should decode") {
            Attachments::Video {
                file_sha256,
                name,
                size,
                width,
                height,
                duration_ms,
                preview,
                preview_width,
                preview_height,
            } => {
                assert_eq!(file_sha256, "d".repeat(64));
                assert_eq!(name, "clip.mp4");
                assert_eq!(size, 56);
                assert_eq!((width, height), (640, 480));
                assert_eq!(duration_ms, 7_000);
                assert_eq!(preview, vec![4, 5, 6]);
                assert_eq!((preview_width, preview_height), (16, 8));
            }
            other => panic!("unexpected attachment: {other:?}"),
        }

        let encoded = encode(&audio());
        match postcard::from_bytes::<Attachments>(&encoded).expect("audio should decode") {
            Attachments::Audio {
                file_sha256,
                name,
                size,
                duration_ms,
            } => {
                assert_eq!(file_sha256, "e".repeat(64));
                assert_eq!(name, "track.mp3");
                assert_eq!(size, 78);
                assert_eq!(duration_ms, 12_000);
            }
            other => panic!("unexpected attachment: {other:?}"),
        }
    }

    #[test]
    fn attachment_helpers_expose_only_stored_files() {
        assert_eq!(photo_url().file_sha256(), None);
        assert_eq!(photo_url().size(), None);
        assert_eq!(photo_url().name(), None);

        assert_eq!(photo().file_sha256(), Some("a".repeat(64).as_str()));
        assert_eq!(photo().size(), None);
        assert_eq!(photo().name(), None);

        for attachment in [file(), photo_file(), video(), audio()] {
            assert!(attachment.file_sha256().is_some());
            assert!(attachment.size().is_some());
            assert!(attachment.name().is_some());
        }
    }
}
