#[cfg(feature = "client")]
pub mod api;
pub mod packets;
pub mod challenge;
pub mod chat;

// Protocol consts
pub const PROTOVER: u8 = 0;

/// Noise pattern used by both sides of the protocol.
pub const NOISE_PATTERN: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";

/// Every framed payload is limited to one Noise message (65535 bytes).
pub const MAX_FRAME_LEN: usize = u16::MAX as usize;

pub const MAX_CHATNAME_SIZE: usize = 64;
pub const MAX_CHATDESCRIPTION_SIZE: usize = 1024;
pub const MAX_CHATAVATAR_WIDTH: usize = 8192;
pub const MAX_CHATAVATAR_HEIGHT: usize = 8192;
pub const MAX_CHATMESSAGE_SIZE: usize = 8192;

pub const MAX_NICKNAME_SIZE: usize = 64;