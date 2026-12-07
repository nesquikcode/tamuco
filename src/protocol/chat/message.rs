//! Message payloads: size-limited text, formatting runs, attachments and the
//! server/client message pair.
//!
//! Variant order matters: postcard encodes enum variants by index, so new
//! variants are only ever appended.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use std::sync::Arc;

use crate::protocol::{MAX_CHATMESSAGE_SIZE, MAX_NICKNAME_SIZE};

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
