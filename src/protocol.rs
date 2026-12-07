#[cfg(feature = "client")]
pub mod api;
pub mod challenge;
pub mod chat;
pub mod packets;
pub mod plugin;

// Protocol consts
pub const PROTOVER: u8 = 2;

/// What a TCP connection is used for after the Noise handshake. The role is
/// carried inside Noise message 3, so the server can register a bulk-transfer
/// socket without replacing the user's primary session connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionRole {
    Session,
    FileTransfer,
}

impl ConnectionRole {
    pub fn as_byte(self) -> u8 {
        match self {
            Self::Session => 0,
            Self::FileTransfer => 1,
        }
    }

    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Session),
            1 => Some(Self::FileTransfer),
            _ => None,
        }
    }
}

/// Noise pattern used by both sides of the protocol.
pub const NOISE_PATTERN: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";

/// Every framed payload is limited to one Noise message (65535 bytes).
pub const MAX_FRAME_LEN: usize = u16::MAX as usize;

pub const MAX_CHATNAME_SIZE: usize = 64;
pub const MAX_CHATDESCRIPTION_SIZE: usize = 1024;
pub const CHAT_AVATAR_SHA256_HEX_LEN: usize = 64;
pub const MAX_CHATAVATAR_WIDTH: usize = 8192;
pub const MAX_CHATAVATAR_HEIGHT: usize = 8192;
pub const MAX_CHATMESSAGE_SIZE: usize = 8192;

/// Upper bound that keeps one message comfortably below `MAX_FRAME_LEN` even
/// when every attachment is a photo with a 4 KiB preview.
pub const MAX_MESSAGE_ATTACHMENTS: usize = 8;

/// Size of one uploaded/downloaded file chunk, safely below `MAX_FRAME_LEN`
/// once postcard + Noise overhead are subtracted. A larger chunk reduces the
/// number of round trips needed for a file.
pub const FILE_CHUNK_SIZE: usize = 60 * 1024;

/// Upper bound for a single uploaded file. Chosen so arbitrarily large
/// attachments (video, archives) are possible in principle; the server
/// enforces it while reading chunks.
pub const MAX_FILE_SIZE: u64 = 1 << 30; // 1 GiB

/// Length of a lowercase hex SHA-256 digest (also used for file names).
pub const SHA256_HEX_LEN: usize = 64;

/// Longest side of the JPEG preview embedded in a message attachment. The
/// preview is only a placeholder until the original file is downloaded.
pub const MAX_ATTACHMENT_PREVIEW_SIZE: u32 = 128;

/// Maximum number of messages returned by one `GetChatHistory` request. The
/// server also enforces a byte budget so a photo-heavy page still fits into
/// one encrypted frame.
pub const MAX_CHAT_HISTORY_MESSAGES: u16 = 32;

/// Byte budget for one `ChatHistory` response. Well below [`MAX_FRAME_LEN`]
/// to leave room for postcard and Noise overhead.
pub const MAX_CHAT_HISTORY_BYTES: usize = 48 * 1024;

pub const MAX_NICKNAME_SIZE: usize = 64;
pub const MAX_USERNAME_SIZE: usize = 32;
pub const MIN_USERNAME_SIZE: usize = 2;

/// Validates a unique server handle. Handles are case-insensitive on the
/// server and limited to ASCII letters, digits, `_`, `.` and `-`.
pub fn validate_username(raw: &str) -> Result<String, String> {
    let username = raw.trim();
    let length = username.len();
    if length < MIN_USERNAME_SIZE || length > MAX_USERNAME_SIZE {
        return Err(format!(
            "username must be {MIN_USERNAME_SIZE}..{MAX_USERNAME_SIZE} bytes"
        ));
    }
    if !username
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
    {
        return Err("username may only contain letters, digits, '_', '.' and '-'".to_string());
    }
    Ok(username.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_validation_accepts_handles_and_rejects_bad_input() {
        assert_eq!(validate_username("  alice  ").unwrap(), "alice");
        assert_eq!(validate_username("a.b-c_1").unwrap(), "a.b-c_1");
        assert!(validate_username("a").is_err());
        assert!(validate_username("has space").is_err());
        assert!(validate_username("кириллица").is_err());
        assert!(validate_username(&"a".repeat(MAX_USERNAME_SIZE + 1)).is_err());
    }
}
