//! Chat permission flags and the default permission sets for members and
//! admins.

use serde::{Deserialize, Serialize};
use strum::VariantArray;

pub(super) const DEFAULT_USER_PERMISSIONS: &[ChatPermissions] = &[
    ChatPermissions::WatchHistory,
    ChatPermissions::SendText,
    ChatPermissions::FormatText,
];

pub(super) const DEFAULT_ADMIN_PERMISSIONS: &[ChatPermissions] = ChatPermissions::VARIANTS;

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
