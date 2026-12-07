//! Chat data model shared by the client and the server.
//!
//! The module root only wires up the child modules and re-exports their public
//! items, so every existing `crate::protocol::chat::...` path keeps working.

mod message;
mod model;
mod permissions;

#[cfg(test)]
mod tests;

pub use message::{
    Attachments, ClientMessage, RGBAColor, ServerMessage, SizedContent, SizedNickname, SizedTo,
    TextFormatting, TooLongError, UuidPair,
};
pub use model::{
    ChatPreview, ClientChat, ClientChatMember, ServerChat, ServerChatMember, ServerUser,
};
pub use permissions::ChatPermissions;
