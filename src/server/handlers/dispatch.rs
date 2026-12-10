//! Dispatch of plaintext application packets arriving on an authenticated
//! connection.

use uuid::Uuid;

use crate::logging::logger::Logger;
use crate::protocol::chat::ChatPreview;
use crate::protocol::packets::ConnectionAccess;
use crate::protocol::packets::packets::{Client, Server};
use crate::protocol::{MAX_CHAT_HISTORY_BYTES, MAX_CHAT_HISTORY_MESSAGES, validate_username};
use crate::server::data::ServerVars;
use crate::server::files;
use crate::server::plugins::{HookOutcome, NewMessage, PluginHost};
use crate::server::router::RouterHandle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketOutcome {
    Continue,
    Close,
}

/// Handles the plaintext application packets of a fully authenticated
/// connection.
///
/// `Client::PluginHello` and `Client::Plugin` are intercepted by the session
/// loop and never reach this dispatcher. Everything else lands here;
/// `KeyRecovery` is a no-op when access is already `FULL`.
pub fn handle_packet(
    state: &mut ServerVars,
    router: &RouterHandle,
    plugins: &mut PluginHost,
    uuid: Uuid,
    packet: Client,
    log: &Logger,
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
            mut content,
            formatting,
            mut attachments,
        } => {
            // Plugins may rewrite or reject before the core validates.
            let mut message = NewMessage {
                chat,
                author: uuid,
                text: content.text.clone(),
                attachments: attachments.clone(),
            };
            let hook = plugins.before_accept(
                uuid,
                ConnectionAccess::FULL,
                state,
                router,
                log,
                &mut message,
            );
            if let HookOutcome::Reject { reason } = hook {
                let _ = router.send_to(
                    uuid,
                    Server::SendMessageRejected {
                        client_msg_id,
                        chat,
                        reason,
                    },
                );
                return PacketOutcome::Continue;
            }
            content.text = message.text;
            attachments = message.attachments;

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

                        plugins.after_accept(
                            uuid,
                            ConnectionAccess::FULL,
                            state,
                            router,
                            log,
                            &accepted.message,
                        );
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

                    plugins.chat_created(uuid, ConnectionAccess::FULL, state, router, log, &chat);
                }
                Err(reason) => {
                    let _ = router.send_to(uuid, Server::ChatCreationFailed(reason));
                }
            }

            PacketOutcome::Continue
        }

        Client::UpdateChat {
            chat,
            name,
            description,
            avatar_sha256,
        } => {
            match state.update_chat(uuid, chat, name, description, avatar_sha256) {
                Ok(updated) => broadcast_chat_updated(router, &updated),
                Err(reason) => {
                    let _ = router.send_to(uuid, Server::ChatUpdateFailed { chat, reason });
                }
            }
            PacketOutcome::Continue
        }

        Client::AddChatMember { chat, member } => {
            match state.add_chat_member(uuid, chat, &member) {
                Ok(updated) => broadcast_chat_updated(router, &updated),
                Err(reason) => {
                    let _ = router.send_to(uuid, Server::ChatUpdateFailed { chat, reason });
                }
            }
            PacketOutcome::Continue
        }

        Client::RemoveChatMember { chat, member } => {
            match state.remove_chat_member(uuid, chat, member) {
                Ok((updated, removed)) => {
                    // The removed user loses the chat entirely, everyone else
                    // receives the new member list.
                    let _ = router.send_to(removed, Server::ChatRemoved { chat });
                    broadcast_chat_updated(router, &updated);
                }
                Err(reason) => {
                    let _ = router.send_to(uuid, Server::ChatUpdateFailed { chat, reason });
                }
            }
            PacketOutcome::Continue
        }

        Client::SetChatMemberPermissions {
            chat,
            member,
            permissions,
        } => {
            match state.set_chat_member_permissions(uuid, chat, member, &permissions) {
                Ok(updated) => broadcast_chat_updated(router, &updated),
                Err(reason) => {
                    let _ = router.send_to(uuid, Server::ChatUpdateFailed { chat, reason });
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

        // Plugin packets are intercepted by the session loop; reaching this
        // dispatcher means the connection is out of sync.
        Client::PluginHello { .. } | Client::Plugin { .. } => {
            log.warn(&format!(
                "{uuid}: plugin packet reached the core dispatcher"
            ));
            PacketOutcome::Close
        }

        // File packets are handled before the state lock in `full_session`,
        // because disk IO must not stall other connections.
        Client::UploadFile { .. } | Client::RequestFile { .. } => PacketOutcome::Continue,
    }
}

/// Sends every member the chat as it looks for them, after an edit.
fn broadcast_chat_updated(router: &RouterHandle, chat: &crate::protocol::chat::ServerChat) {
    for member in &chat.members {
        if let Some(client_chat) = chat.to_client(member.uuids.real_uuid) {
            let _ = router.send_to(member.uuids.real_uuid, Server::ChatUpdated(client_chat));
        }
    }
}
