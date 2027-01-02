use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChallengeResponse {
    pub client_nonce: [u8; 16],
    pub server_nonce: [u8; 16],
    pub ts: u64,
    pub seed: [u8; 32],
    pub difficulty: u8,
    pub mac: [u8; 32],
    pub counter: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerChallenge {
    pub client_nonce: [u8; 16],
    pub server_nonce: [u8; 16],
    pub ts: u64,
    pub seed: [u8; 32],
    pub difficulty: u8,
    pub mac: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerMetadata {
    pub protover: u8,
    pub strver: String,
    pub server_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionAccess {
    RECOVERY,    // client key not match
    REGISTERING, // first ever client login on server (client must send SetRecovery)
    FULL,        // all good
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CreateChatFailedReason {
    UniqueNameAlreadyExist,
    UuidMatchTryAgain,
    /// The request itself is invalid: empty/oversized fields, unknown member,
    /// malformed avatar hash, etc.
    InvalidRequest {
        reason: String,
    },
}

pub mod packets {
    use serde::{Deserialize, Serialize};
    use uuid::Uuid;

    use crate::protocol::chat::{
        Attachments, ChatPermissions, ChatPreview, ClientChat, ClientChatMember, ClientMessage,
        SizedContent, TextFormatting,
    };
    use crate::protocol::packets::{
        ChallengeResponse, ConnectionAccess, CreateChatFailedReason, ServerChallenge,
        ServerMetadata,
    };
    use crate::protocol::plugin::{PluginAdvert, PluginId};

    // Client chunk, e.g. "requests"
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub enum Client {
        ConnectionRequest {},
        ChallengeResponse(ChallengeResponse),

        // Noise handshake initiator
        // Client UUID - client sending own uuid in 3rd noise handshake packet
        KeyRecovery {
            secret: String,
        }, // in recovery mode, in full access doesnt change anything
        SetRecovery {
            // client must set own recovery
            secret: String,
        },

        // normal connection
        ClientInfo {
            nickname: String,
            version: String,
        },

        GetChats {
            chats: Vec<ClientChat>,
        },

        GetUsers {
            chat: Uuid,
        },

        GetUserByUsername {
            username: String,
        },
        GetUserByUUID {
            uuid: Uuid,
        },

        /// Loads one page of chat history, newest page when `before` is
        /// `None`. The server returns messages with `sent_at < before`, in
        /// ascending order, capped by `limit` and an internal byte budget.
        GetChatHistory {
            chat: Uuid,
            before: Option<u64>,
            limit: u16,
        },

        SendMessage {
            client_msg_id: Uuid,
            chat: Uuid,
            content: SizedContent,
            formatting: Vec<TextFormatting>,
            attachments: Vec<Attachments>,
        },

        CreateChat {
            name: String,
            unique_name: Option<String>,
            description: Option<String>,
            avatar_sha256: Option<String>,
            members: Box<[ClientChatMember]>,
        },

        // File transfer. `sha256` is the content address; `offset` is the
        // byte offset of this chunk within the file. The final chunk carries
        // `total_size` so the server can close and verify the upload.
        UploadFile {
            sha256: String,
            offset: u64,
            total_size: u64,
            #[serde(with = "serde_bytes")]
            data: Vec<u8>,
        },

        RequestFile {
            sha256: String,
            offset: u64,
        },

        /// Announces the avatar file digest already uploaded through the file
        /// transfer packets. `None` clears the avatar.
        SetUserAvatar {
            avatar_sha256: Option<String>,
        },

        /// Sets the unique handle used to find this user by name on this
        /// server. `None` clears it.
        SetUsername {
            username: Option<String>,
        },

        /// Returns the latest message for each requested chat the user belongs
        /// to, so the chat list can show previews.
        GetChatPreviews {
            chats: Vec<Uuid>,
        },

        /// Sent once after `FULL` access: which plugin ids this client loaded.
        /// The server uses it to enforce `required` `both` plugins.
        PluginHello {
            api: u16,
            plugins: Vec<PluginId>,
        },

        /// Opaque payload addressed to one server plugin. Only sent when the
        /// server advertised plugin support.
        Plugin {
            plugin_id: PluginId,
            #[serde(with = "serde_bytes")]
            payload: Vec<u8>,
        },

        /// Edits the chat's profile. `None` clears the description or the
        /// avatar. Every changed field requires the matching permission.
        UpdateChat {
            chat: Uuid,
            name: String,
            description: Option<String>,
            avatar_sha256: Option<String>,
        },
        /// Adds one user, resolved by UUID or username, to the chat.
        AddChatMember {
            chat: Uuid,
            member: ClientChatMember,
        },
        /// Removes a member. A member may pass their own UUID to leave; every
        /// other removal requires `KickChatMember`.
        RemoveChatMember {
            chat: Uuid,
            member: Uuid,
        },
        /// Replaces one member's permission set.
        SetChatMemberPermissions {
            chat: Uuid,
            member: Uuid,
            permissions: Box<[ChatPermissions]>,
        },
    }

    // Server chunks, e.g. "responses"
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub enum Server {
        ChallengeRequest(ServerChallenge),
        ConnectionAccept(ServerMetadata),
        ConnectionReject {
            reason: String,
        },

        // Noise handshake accepter
        ConnectionAccess(ConnectionAccess), // if client key recognized => full access, otherwise => recovery mode / access

        // normal connection
        Chat(ClientChat),
        ChatList {
            chats: Vec<ClientChat>,
        },

        UserList {
            users: Vec<ClientChatMember>,
        },
        User(ClientChatMember),

        ChatHistory {
            chat: Uuid,
            history: Vec<ClientMessage>,
            /// True when messages older than the first returned one exist.
            has_more: bool,
        },

        NewMessage {
            // to SendMessage
            message: ClientMessage,
            /// `Some` only for the author's connection: the echo confirming
            /// this exact client-side send.
            client_msg_id: Option<Uuid>,
        },

        SendMessageRejected {
            client_msg_id: Uuid,
            chat: Uuid,
            reason: String,
        },

        NewChat(ClientChat), // to CreateChat
        ChatCreationFailed(CreateChatFailedReason),

        ChatMemberInfoUpdated {
            chat: Uuid,
            uuid: Uuid,
            nickname: String,
        },

        // File transfer responses.
        FileUploaded {
            sha256: String,
            total_size: u64,
        },
        FileChunk {
            sha256: String,
            offset: u64,
            more: bool,
            #[serde(with = "serde_bytes")]
            data: Vec<u8>,
        },
        FileNotFound {
            sha256: String,
        },
        FileError {
            sha256: String,
            reason: String,
        },

        UserAvatarUpdated {
            avatar_sha256: Option<String>,
        },
        ChatMemberAvatarUpdated {
            chat: Uuid,
            uuid: Uuid,
            avatar_sha256: Option<String>,
        },

        /// Acknowledgement of `SetUsername`. The contained value is the
        /// handle now stored by the server.
        UsernameUpdated {
            username: Option<String>,
        },
        UsernameRejected {
            reason: String,
        },
        ChatPreviews {
            previews: Vec<ChatPreview>,
        },
        ChatMemberUsernameUpdated {
            chat: Uuid,
            uuid: Uuid,
            username: Option<String>,
        },

        /// Sent right after `ConnectionAccept`: the server's plugin list. An
        /// empty list (or `api == 0`) means the server has no plugin support.
        PluginAdverts {
            api: u16,
            plugins: Vec<PluginAdvert>,
            required: Vec<PluginId>,
        },

        /// The client's `PluginHello` lacked a `required` plugin. The session
        /// closes after this packet; the reason is shown to the user.
        PluginRequired {
            missing: Vec<PluginId>,
        },

        /// Opaque payload from one server plugin to its client counterpart.
        Plugin {
            plugin_id: PluginId,
            #[serde(with = "serde_bytes")]
            payload: Vec<u8>,
        },

        /// A plugin could not handle its packet. The session stays open.
        PluginError {
            plugin_id: PluginId,
            reason: String,
        },

        /// Authoritative per-viewer chat snapshot after an edit, member change
        /// or permission change. The client replaces its stored chat with it.
        ChatUpdated(ClientChat),
        /// An edit or member change was rejected; `reason` is shown to the
        /// user. The chat is identified so stale results can be ignored.
        ChatUpdateFailed {
            chat: Uuid,
            reason: String,
        },
        /// The viewer is no longer a member of the chat.
        ChatRemoved {
            chat: Uuid,
        },
    }
}
