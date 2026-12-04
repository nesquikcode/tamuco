use sha2::{Digest, Sha256};
use std::path::Path;
use uuid::Uuid;

use crate::protocol::chat::{ChatPreview, ServerUser};
use crate::protocol::packets::packets::{Client, Server};
use crate::protocol::{MAX_CHAT_HISTORY_BYTES, MAX_CHAT_HISTORY_MESSAGES, validate_username};
use crate::server::files::{self, UploadManager, UploadOutcome};
use crate::server::router::RouterHandle;
use crate::server::structs::ServerVars;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketOutcome {
    Continue,
    Close,
}

/// Handles the plaintext application packets of a fully authenticated
/// connection.
///
/// The protocol currently defines no post-handshake client packets except
/// `KeyRecovery`, which is a no-op when access is already `FULL`. New packet
/// variants land here.
pub fn handle_packet(
    state: &mut ServerVars,
    router: &RouterHandle,
    uuid: Uuid,
    packet: Client,
) -> PacketOutcome {
    match packet {
        // The comment on the packet itself says: in full access this changes
        // nothing.
        Client::KeyRecovery { .. } => PacketOutcome::Continue,

        // Handshake packets are only valid before `ConnectionAccess`.
        Client::ConnectionRequest {} | Client::ChallengeResponse(_) => PacketOutcome::Close,

        // Registration is handled by the dedicated REGISTERING session.
        Client::SetRecovery { .. } => PacketOutcome::Close,

        // Nickname updates refresh the user and all chat member snapshots.
        Client::ClientInfo { nickname, .. } => {
            for update in state.update_nickname(uuid, &nickname) {
                let _ = router.send_to(
                    update.recipient,
                    Server::ChatMemberInfoUpdated {
                        chat: update.chat,
                        uuid: update.uuid,
                        nickname: update.nickname,
                    },
                );
            }

            PacketOutcome::Continue
        }

        // A unique handle is used to find users by name instead of UUID.
        Client::SetUsername { username } => {
            let requested = match username {
                None => None,
                Some(raw) => match validate_username(&raw) {
                    Ok(username) => {
                        if state.username_taken(uuid, &username) {
                            let _ = router.send_to(
                                uuid,
                                Server::UsernameRejected {
                                    reason: format!("username '{username}' is already taken"),
                                },
                            );
                            return PacketOutcome::Continue;
                        }
                        Some(username)
                    }
                    Err(reason) => {
                        let _ = router.send_to(uuid, Server::UsernameRejected { reason });
                        return PacketOutcome::Continue;
                    }
                },
            };

            let stored = requested.clone();
            for update in state.update_username(uuid, requested) {
                let _ = router.send_to(
                    update.recipient,
                    Server::ChatMemberUsernameUpdated {
                        chat: update.chat,
                        uuid: update.uuid,
                        username: update.username,
                    },
                );
            }

            let _ = router.send_to(uuid, Server::UsernameUpdated { username: stored });
            PacketOutcome::Continue
        }

        // The avatar bytes are uploaded separately; this packet only binds the
        // digest to the user after the server confirms the file is stored.
        Client::SetUserAvatar { avatar_sha256 } => {
            let requested = avatar_sha256
                .map(|hash| hash.trim().to_ascii_lowercase())
                .filter(|hash| !hash.is_empty());
            let current = state
                .users
                .get(&uuid)
                .and_then(|user| user.avatar_sha256.clone())
                .filter(|hash| files::has_file(&state.files_dir, hash));
            let applied = match requested {
                Some(hash) if files::has_file(&state.files_dir, &hash) => Some(hash),
                Some(hash) => {
                    eprintln!("tamuco: rejecting avatar {hash} for {uuid}: file is not stored");
                    current
                }
                None => None,
            };

            for update in state.update_avatar(uuid, applied.clone()) {
                let _ = router.send_to(
                    update.recipient,
                    Server::ChatMemberAvatarUpdated {
                        chat: update.chat,
                        uuid: update.uuid,
                        avatar_sha256: update.avatar_sha256,
                    },
                );
            }
            let _ = router.send_to(
                uuid,
                Server::UserAvatarUpdated {
                    avatar_sha256: applied,
                },
            );

            PacketOutcome::Continue
        }

        Client::SendMessage {
            client_msg_id,
            chat,
            content,
            formatting,
            attachments,
        } => {
            match state.accept_message(uuid, chat, client_msg_id, content, formatting, attachments)
            {
                Ok(accepted) => {
                    // Echo to the author first: `client_msg_id` confirms this
                    // exact send and lets the outbox drop the pending entry.
                    let _ = router.send_to(
                        uuid,
                        Server::NewMessage {
                            message: accepted.message.to_client(true),
                            client_msg_id: Some(client_msg_id),
                        },
                    );

                    // A retry whose echo was lost must not be broadcast twice.
                    if !accepted.duplicate {
                        for recipient in state.chat_recipient_uuids(chat, uuid) {
                            let _ = router.send_to(
                                recipient,
                                Server::NewMessage {
                                    message: accepted.message.to_client(false),
                                    client_msg_id: None,
                                },
                            );
                        }
                    }
                }
                Err(reason) => {
                    let _ = router.send_to(
                        uuid,
                        Server::SendMessageRejected {
                            client_msg_id,
                            chat,
                            reason,
                        },
                    );
                }
            }

            PacketOutcome::Continue
        }
        Client::CreateChat {
            name,
            unique_name,
            description,
            avatar_sha256,
            members,
        } => {
            match state.create_chat(
                uuid,
                name,
                unique_name,
                description,
                avatar_sha256,
                &members,
            ) {
                Ok(chat) => {
                    // Every online member receives the chat as it looks for
                    // them: own real UUID, other members' virtual UUIDs.
                    for member in &chat.members {
                        if let Some(client_chat) = chat.to_client(member.uuids.real_uuid) {
                            let _ = router
                                .send_to(member.uuids.real_uuid, Server::NewChat(client_chat));
                        }
                    }
                }
                Err(reason) => {
                    let _ = router.send_to(uuid, Server::ChatCreationFailed(reason));
                }
            }

            PacketOutcome::Continue
        }

        // Returns every chat the user belongs to, with the viewer-relative
        // member representation (own real UUID, others' virtual UUIDs).
        Client::GetChats { .. } => {
            let chats = state
                .chats
                .values()
                .filter(|chat| chat.contains_user(uuid))
                .filter_map(|chat| chat.to_client(uuid))
                .collect();
            let _ = router.send_to(uuid, Server::ChatList { chats });
            PacketOutcome::Continue
        }

        // Latest message per chat for the chat list. Only chats the requesting
        // user belongs to are returned.
        Client::GetChatPreviews { chats } => {
            let previews = chats
                .into_iter()
                .filter_map(|chat_uuid| {
                    let chat = state.chats.get(&chat_uuid)?;
                    if !chat.contains_user(uuid) {
                        return None;
                    }
                    let message = state
                        .messages
                        .get(&chat_uuid)
                        .and_then(|messages| messages.last())
                        .map(|message| message.to_client(message.uuids.real_uuid == uuid));
                    Some(ChatPreview {
                        chat: chat_uuid,
                        message,
                    })
                })
                .collect();
            let _ = router.send_to(uuid, Server::ChatPreviews { previews });
            PacketOutcome::Continue
        }

        // One page of history, newest first when `before` is `None`. Pages
        // are bounded both by message count and by encoded bytes, so a photo-
        // heavy chat cannot overflow one encrypted frame.
        Client::GetChatHistory {
            chat,
            before,
            limit,
        } => {
            let empty = || Server::ChatHistory {
                chat,
                history: Vec::new(),
                has_more: false,
            };

            let Some(server_chat) = state.chats.get(&chat) else {
                let _ = router.send_to(uuid, empty());
                return PacketOutcome::Continue;
            };
            if !server_chat.contains_user(uuid) {
                let _ = router.send_to(uuid, empty());
                return PacketOutcome::Continue;
            }

            let messages = state.messages.get(&chat).map(Vec::as_slice).unwrap_or(&[]);
            let end = messages
                .partition_point(|message| before.is_none_or(|before| message.sent_at < before));
            let max_messages = (limit as usize).clamp(1, MAX_CHAT_HISTORY_MESSAGES as usize);

            let mut start = end;
            let mut bytes = 0usize;
            while start > 0 && end - start < max_messages {
                let candidate =
                    messages[start - 1].to_client(messages[start - 1].uuids.real_uuid == uuid);
                let encoded_len = postcard::to_extend(&candidate, Vec::<u8>::new())
                    .map(|encoded| encoded.len())
                    .unwrap_or(MAX_CHAT_HISTORY_BYTES + 1);
                // Always return at least the newest message of the page; a
                // single message that is too large was already rejected by
                // `accept_message`.
                if bytes + encoded_len > MAX_CHAT_HISTORY_BYTES && start < end {
                    break;
                }
                bytes += encoded_len;
                start -= 1;
            }

            let history = messages[start..end]
                .iter()
                .map(|message| message.to_client(message.uuids.real_uuid == uuid))
                .collect();
            let _ = router.send_to(
                uuid,
                Server::ChatHistory {
                    chat,
                    history,
                    has_more: start > 0,
                },
            );
            PacketOutcome::Continue
        }

        // User lookup packets are still placeholders in `packets.rs`; accept
        // them without a response instead of closing the connection.
        Client::GetUsers { .. }
        | Client::GetUserByUsername { .. }
        | Client::GetUserByUUID { .. } => PacketOutcome::Continue,

        // File packets are handled before the state lock in `full_session`,
        // because disk IO must not stall other connections.
        Client::UploadFile { .. } | Client::RequestFile { .. } => PacketOutcome::Continue,
    }
}

/// Handles one file packet without holding the shared state lock.
///
/// The connection task runs this on the blocking executor, so disk IO and
/// hashing a large finished upload do not block the async reactor. The
/// connection owns `uploads`, which keeps staging files open across chunks.
pub fn handle_file_packet(
    files_dir: &Path,
    uploads: &mut UploadManager,
    router: &RouterHandle,
    uuid: Uuid,
    connection_id: u64,
    packet: Client,
) -> PacketOutcome {
    match packet {
        Client::UploadFile {
            sha256,
            offset,
            total_size,
            data,
        } => {
            let reply =
                match uploads.handle_chunk(files_dir, uuid, &sha256, offset, total_size, &data) {
                    UploadOutcome::Ongoing | UploadOutcome::Stored { .. } => Server::FileUploaded {
                        sha256: sha256.clone(),
                        total_size,
                    },
                    UploadOutcome::Rejected(reason) => Server::FileError { sha256, reason },
                };
            let _ = router.send_to_connection(connection_id, reply);
            PacketOutcome::Continue
        }

        Client::RequestFile { sha256, offset } => {
            let reply = match files::read_chunk(files_dir, &sha256, offset) {
                Some((more, data)) => Server::FileChunk {
                    sha256,
                    offset,
                    more,
                    data,
                },
                None => Server::FileNotFound { sha256 },
            };
            let _ = router.send_to_connection(connection_id, reply);
            PacketOutcome::Continue
        }

        _ => PacketOutcome::Continue,
    }
}

/// Verifies the "last chance" password and, on success, binds the key from
/// this Noise handshake to the uuid.
pub fn try_recover_key(
    state: &mut ServerVars,
    uuid: Uuid,
    secret: &str,
    remote_static: &[u8],
) -> bool {
    let Some(user) = state.users.get_mut(&uuid) else {
        return false;
    };

    // An empty hash means that recovery was never configured for this user.
    if user.secret_hash.is_empty() || !verify_secret(secret, &user.secret_hash) {
        return false;
    }

    user.pubkey = remote_static.to_vec().into_boxed_slice();
    true
}

/// Placeholder password hash format: hex(SHA-256(utf8(secret))).
///
/// Replace with a password KDF (argon2/scrypt) when the recovery flow is
/// finalized; this function is the single place that defines the format.
pub fn hash_recovery_secret(secret: &str) -> String {
    let digest = Sha256::digest(secret.as_bytes());
    let mut encoded = String::with_capacity(digest.len() * 2);

    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut encoded, "{byte:02x}");
    }

    encoded
}

fn verify_secret(secret: &str, stored: &str) -> bool {
    constant_time_eq(hash_recovery_secret(secret).as_bytes(), stored.as_bytes())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }

    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Convenience for provisioning a user later. Not used by the handshake yet.
pub fn new_user(uuid: Uuid, recovery_secret: &str) -> ServerUser {
    ServerUser {
        uuids: crate::protocol::chat::UuidPair {
            real_uuid: uuid,
            virtual_uuid: Uuid::new_v4(),
        },
        pubkey: Box::new([]),
        secret_hash: hash_recovery_secret(recovery_secret),
        username: None,
        nickname: None,
        avatar_sha256: None,
        last_username_change: None,
    }
}
