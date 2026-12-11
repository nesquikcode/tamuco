//! Connection workers: session transport, registration/recovery handshakes,
//! push dispatch and the per-file download sockets.

use std::path::Path;

use crate::client::config::sanitize_file_stem;
use crate::protocol::ConnectionRole;
use crate::protocol::MAX_CHAT_HISTORY_MESSAGES;
use crate::protocol::api::Api;
use crate::protocol::packets::ConnectionAccess;
use crate::protocol::packets::CreateChatFailedReason;
use crate::protocol::packets::packets::{Client, Server};
use crate::protocol::plugin::PLUGIN_API_VERSION;

use super::*;

pub(super) fn worker_connect(
    index: usize,
    config: ServerConfig,
    generation: u64,
    keys_dir: PathBuf,
    net: Arc<NetState>,
) {
    // One attempt per call. The retry loop invokes this again later if the
    // server stays disconnected; there is no keep-alive packet yet.
    if !net.is_current(index, generation) {
        return;
    }

    let key_path = client_key_path(&keys_dir, &config);

    match connect_api(&config, &key_path) {
        Ok((api, access, metadata)) => {
            if !net.is_current(index, generation) {
                return;
            }
            net.set_metadata(index, generation, metadata);

            match access {
                ConnectionAccess::FULL => {
                    net.clear_registration(index);
                    net.set_runtime(index, generation, ServerStatus::Online, None);
                    session_loop(index, &config, generation, api, &net);
                }
                ConnectionAccess::REGISTERING => {
                    net.begin_registration(index, &config, generation, false);
                    registration_loop(index, &config, generation, api, &net);
                }
                ConnectionAccess::RECOVERY => {
                    net.begin_registration(index, &config, generation, true);
                    recovery_loop(index, &config, generation, api, &net);
                }
            }
        }
        Err(err) => {
            if !net.is_current(index, generation) {
                return;
            }
            eprintln!(
                "tamuco: server '{}' ({}) is unavailable: {err}",
                config.name,
                config.address()
            );
            net.set_runtime(index, generation, ServerStatus::Error, Some(err));
        }
    }
}

/// Stable per-server key file. Older builds named key files after the server
/// display name; move those to the UUID name so renames and metadata adoption
/// cannot lose the client identity.
pub(super) fn client_key_path(keys_dir: &Path, config: &ServerConfig) -> PathBuf {
    let uuid_path = keys_dir.join(format!("{}.key", config.client_uuid()));
    if uuid_path.exists() {
        return uuid_path;
    }

    let legacy_path = keys_dir.join(format!("{}.key", sanitize_file_stem(&config.name)));
    if legacy_path.exists() {
        if std::fs::rename(&legacy_path, &uuid_path).is_ok() {
            return uuid_path;
        }
        return legacy_path;
    }

    uuid_path
}

/// Waits for the first-connection password from the UI, sends `SetRecovery`,
/// then hands the still-open connection to the normal session loop.
fn registration_loop(
    index: usize,
    config: &ServerConfig,
    generation: u64,
    mut api: Api,
    net: &Arc<NetState>,
) {
    loop {
        std::thread::sleep(REGISTRATION_POLL_INTERVAL);

        if !net.is_current(index, generation) {
            return;
        }

        let Some(secret) = net.take_recovery_submission(index) else {
            continue;
        };

        match api.set_recovery(secret) {
            Ok(ConnectionAccess::FULL) => {
                if !net.is_current(index, generation) {
                    return;
                }
                net.clear_registration(index);
                net.set_runtime(index, generation, ServerStatus::Online, None);
                session_loop(index, config, generation, api, net);
                return;
            }
            Ok(other) => {
                let detail = format!("unexpected access after SetRecovery: {other:?}");
                net.set_registration_error(index, generation, detail.clone());
                net.set_runtime(index, generation, ServerStatus::Error, Some(detail));
                return;
            }
            Err(err) => {
                let detail = err.to_string();
                eprintln!(
                    "tamuco: server '{}' ({}) registration failed: {detail}",
                    config.name,
                    config.address()
                );
                net.set_registration_error(index, generation, detail.clone());
                net.set_runtime(index, generation, ServerStatus::Error, Some(detail));
                return;
            }
        }
    }
}

/// Waits for the recovery password from the UI, sends `KeyRecovery`, then
/// hands the still-open connection to the normal session loop. Used when the
/// server recognised this client's key but requires the recovery password.
fn recovery_loop(
    index: usize,
    config: &ServerConfig,
    generation: u64,
    mut api: Api,
    net: &Arc<NetState>,
) {
    loop {
        std::thread::sleep(REGISTRATION_POLL_INTERVAL);

        if !net.is_current(index, generation) {
            return;
        }

        let Some(secret) = net.take_recovery_submission(index) else {
            continue;
        };

        match api.key_recovery(secret) {
            Ok(ConnectionAccess::FULL) => {
                if !net.is_current(index, generation) {
                    return;
                }
                net.clear_registration(index);
                net.set_runtime(index, generation, ServerStatus::Online, None);
                session_loop(index, config, generation, api, net);
                return;
            }
            Ok(other) => {
                let detail = format!("unexpected access after KeyRecovery: {other:?}");
                net.set_registration_error(index, generation, detail.clone());
                net.set_runtime(index, generation, ServerStatus::Error, Some(detail));
                return;
            }
            Err(err) => {
                let detail = err.to_string();
                eprintln!(
                    "tamuco: server '{}' ({}) recovery failed: {detail}",
                    config.name,
                    config.address()
                );
                net.set_registration_error(index, generation, detail.clone());
                net.set_runtime(index, generation, ServerStatus::Error, Some(detail));
                return;
            }
        }
    }
}

/// Builds the packet for one queued chat edit.
fn chat_update_packet(chat: Uuid, request: ChatUpdateRequest) -> Client {
    match request {
        ChatUpdateRequest::Profile {
            name,
            description,
            avatar_sha256,
        } => Client::UpdateChat {
            chat,
            name,
            description,
            avatar_sha256,
        },
        ChatUpdateRequest::AddMember(member) => Client::AddChatMember { chat, member },
        ChatUpdateRequest::RemoveMember(member) => Client::RemoveChatMember { chat, member },
        ChatUpdateRequest::SetPermissions {
            member,
            permissions,
        } => Client::SetChatMemberPermissions {
            chat,
            member,
            permissions: permissions.into_boxed_slice(),
        },
    }
}

/// Queues an OS notification for a message another user sent. The UI drains the
/// queue on the next frame; this runs on the server worker thread, which must
/// not touch GPUI. `store_message` already bumps the revision, so the idle poll
/// wakes the UI even when nothing else changed.
fn queue_message_notification(net: &NetState, index: usize, message: &ClientMessage) {
    let (server_name, server_address) = net
        .runtimes()
        .iter()
        .find(|runtime| runtime.config_index == index)
        .map(|runtime| (runtime.name.clone(), runtime.address.clone()))
        .unwrap_or_default();
    let chat_name = net
        .chats(index)
        .iter()
        .find(|chat| chat.uuid == message.chat_uuid)
        .map(|chat| chat.name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Чат".to_string());
    let author = crate::client::display::user_name(Some(&message.author.text), message.uuid);

    crate::client::notifications::queue(crate::client::notifications::PendingNotification {
        server_address,
        server_name,
        chat: message.chat_uuid,
        chat_name,
        author,
        preview: crate::client::notifications::message_preview(message),
        link: format!("tamuco://chat/{}", message.chat_uuid),
    });
}

/// Handles a server push that arrives while the session loop waits for a
/// response. Returns the packet unchanged when it is not a known push.
fn dispatch_push(net: &NetState, index: usize, packet: Server) -> Option<Server> {
    match packet {
        Server::NewMessage {
            message,
            client_msg_id,
        } => {
            match client_msg_id {
                Some(client_msg_id) => net.complete_message(index, client_msg_id, message),
                None => {
                    // A message from another user. The author echo carries a
                    // `client_msg_id`; only this branch can be a peer message.
                    queue_message_notification(net, index, &message);
                    net.store_message(index, message)
                }
            }
            None
        }
        Server::NewChat(chat) => {
            net.store_chat(index, chat);
            None
        }
        // Live edits from the chat: replace the stored snapshot without
        // touching the queues of other chats.
        Server::ChatUpdated(chat) => {
            net.store_chat(index, chat);
            None
        }
        Server::ChatUpdateFailed { chat, reason } => {
            net.fail_chat_update(index, chat, reason);
            None
        }
        Server::ChatRemoved { chat } => {
            net.remove_chat(index, chat);
            None
        }
        Server::ChatCreationFailed(reason) => {
            net.fail_chat_create(index, chat_failure_text(reason));
            None
        }
        Server::ChatMemberInfoUpdated {
            chat,
            uuid,
            nickname,
        } => {
            net.update_member_nickname(index, chat, uuid, nickname);
            None
        }
        Server::UserAvatarUpdated { .. } => None,
        Server::UsernameUpdated { .. } => None,
        Server::UsernameRejected { reason } => {
            net.username_errors.lock().unwrap().insert(index, reason);
            None
        }
        Server::ChatMemberUsernameUpdated {
            chat,
            uuid,
            username,
        } => {
            net.update_member_username(index, chat, uuid, username);
            None
        }
        Server::ChatMemberAvatarUpdated {
            chat,
            uuid,
            avatar_sha256,
        } => {
            net.update_member_avatar(index, chat, uuid, avatar_sha256);
            None
        }
        Server::Plugin { plugin_id, payload } => {
            net.store_plugin_push(index, plugin_id, payload);
            None
        }
        Server::PluginError { .. } => None,
        Server::PluginAdverts {
            api,
            plugins,
            required,
        } => {
            net.store_plugin_adverts(index, api, plugins, required);
            None
        }
        Server::PluginRequired { missing } => {
            net.store_plugin_required(index, missing);
            None
        }
        other => Some(other),
    }
}

/// Sends one packet and reads until `expected` matches. Server pushes that
/// arrive in between are applied to [`NetState`] instead of being mistaken
/// for the response.
fn request_until(
    api: &mut Api,
    net: &NetState,
    index: usize,
    packet: Client,
    expected: impl Fn(&Server) -> bool,
) -> Result<Server, String> {
    api.notify(packet).map_err(|err| err.to_string())?;
    loop {
        let response = api.recv().map_err(|err| err.to_string())?;
        if expected(&response) {
            return Ok(response);
        }
        if let Some(other) = dispatch_push(net, index, response) {
            return Err(format!("unexpected packet: {other:?}"));
        }
    }
}

/// Reads one upload acknowledgement while applying server pushes that arrive
/// between the chunks of an upload window.
fn receive_upload_ack(api: &mut Api, net: &NetState, index: usize) -> Result<Server, String> {
    loop {
        let response = api.recv().map_err(|err| err.to_string())?;
        if matches!(
            response,
            Server::FileUploaded { .. } | Server::FileError { .. }
        ) {
            return Ok(response);
        }
        if let Some(other) = dispatch_push(net, index, response) {
            return Err(format!("unexpected packet: {other:?}"));
        }
    }
}

/// Keeps the connection open, drains the outbox and moves file chunks. Returns
/// on any connection error; the retry loop reconnects and all queues survive.
fn session_loop(
    index: usize,
    config: &ServerConfig,
    generation: u64,
    mut api: Api,
    net: &Arc<NetState>,
) {
    if !net.is_current(index, generation) {
        return;
    }

    // File transfers get their own sockets. The session socket stays free for
    // messages, history and uploads while several download chunks run.
    net.spawn_download_workers(index, config, generation);

    // `ClientInfo` has no acknowledgement; the server broadcasts member updates
    // only when the nickname actually changes.
    let profile = net.profile_for(index);
    if let Some(nickname) = profile.nickname.clone() {
        let version = env!("CARGO_PKG_VERSION").to_string();
        if let Err(err) = api.notify(Client::ClientInfo { nickname, version }) {
            eprintln!(
                "tamuco: server '{}' ({}) failed to send ClientInfo: {err}",
                config.name,
                config.address()
            );
            net.set_runtime(
                index,
                generation,
                ServerStatus::Error,
                Some(err.to_string()),
            );
            return;
        }
    }

    // The handle is server-specific and optional; sending `None` clears an
    // old handle when the config field was emptied.
    let username = net.username_for(index);
    match request_until(
        &mut api,
        net,
        index,
        Client::SetUsername {
            username: username.clone(),
        },
        |packet| {
            matches!(
                packet,
                Server::UsernameUpdated { .. } | Server::UsernameRejected { .. }
            )
        },
    ) {
        Ok(Server::UsernameUpdated { .. }) => {
            net.clear_username_error(index);
        }
        Ok(Server::UsernameRejected { reason }) => {
            eprintln!(
                "tamuco: server '{}' ({}) rejected username '{}': {reason}",
                config.name,
                config.address(),
                username.unwrap_or_default()
            );
            net.username_errors.lock().unwrap().insert(index, reason);
        }
        Ok(_) => {}
        Err(err) => {
            eprintln!(
                "tamuco: server '{}' ({}) username update failed: {err}",
                config.name,
                config.address()
            );
            net.set_runtime(index, generation, ServerStatus::Error, Some(err));
            return;
        }
    }

    // Pull the server's chat list. The server fills the viewer-relative
    // representation, so members outside this client are only virtual UUIDs.
    match request_until(
        &mut api,
        net,
        index,
        Client::GetChats { chats: Vec::new() },
        |packet| matches!(packet, Server::ChatList { .. }),
    ) {
        Ok(Server::ChatList { chats }) => {
            if net.is_current(index, generation) {
                let chat_ids = chats.iter().map(|chat| chat.uuid).collect::<Vec<_>>();
                net.store_chats(index, chats);
                if !chat_ids.is_empty() {
                    match request_until(
                        &mut api,
                        net,
                        index,
                        Client::GetChatPreviews { chats: chat_ids },
                        |packet| matches!(packet, Server::ChatPreviews { .. }),
                    ) {
                        Ok(Server::ChatPreviews { previews }) => {
                            if net.is_current(index, generation) {
                                net.store_previews(index, previews);
                            }
                        }
                        Ok(_) => {}
                        Err(err) => {
                            eprintln!(
                                "tamuco: server '{}' ({}) failed to load chat previews: {err}",
                                config.name,
                                config.address()
                            );
                        }
                    }
                }
            }
        }
        Ok(_) => {}
        Err(err) => {
            eprintln!(
                "tamuco: server '{}' ({}) failed to load chats: {err}",
                config.name,
                config.address()
            );
            net.set_runtime(index, generation, ServerStatus::Error, Some(err));
            return;
        }
    }

    // Avatar bytes are uploaded like any other file; the digest is computed
    // once per avatar path and reused for every server.
    let avatar = profile
        .avatar
        .clone()
        .and_then(|path| net.avatar_source(path));
    if let Some((path, sha256)) = &avatar {
        if !net.queue_upload(index, path.clone(), sha256.clone()) {
            eprintln!(
                "tamuco: server '{}' ({}) cannot upload avatar '{}'",
                config.name,
                config.address(),
                path.display()
            );
        }
    }
    let mut avatar_announced = false;

    // A server that advertised plugin support gets told which plugins this
    // client loaded. The `PluginAdverts` push arrived during the handshake
    // requests above; no adverts (or `api == 0`) means no plugin handshake.
    if let Some(adverts) = net.plugin_adverts(index) {
        if adverts.api > 0 {
            let hello = Client::PluginHello {
                api: PLUGIN_API_VERSION,
                plugins: net.installed_plugins(),
            };
            if let Err(err) = api.notify(hello) {
                eprintln!(
                    "tamuco: server '{}' ({}) failed to send PluginHello: {err}",
                    config.name,
                    config.address()
                );
                net.set_runtime(
                    index,
                    generation,
                    ServerStatus::Error,
                    Some(err.to_string()),
                );
                return;
            }
        }
    }

    loop {
        if !net.is_current(index, generation) {
            return;
        }

        // Uploads run before chat creation so an avatar referenced by a new
        // chat is already stored when the server accepts it. A whole window is
        // written before reading acknowledgements: this keeps TCP busy and
        // avoids one round trip per chunk. The window may contain chunks of
        // several files, so acknowledgements are matched by digest.
        let chunks = net.next_upload_batch(index);
        if !chunks.is_empty() {
            let mut pending: HashMap<String, VecDeque<u64>> = HashMap::new();
            for chunk in &chunks {
                pending
                    .entry(chunk.sha256.clone())
                    .or_default()
                    .push_back(chunk.data.len() as u64);
            }
            let ack_count = chunks.len();

            for chunk in chunks {
                let packet = Client::UploadFile {
                    sha256: chunk.sha256,
                    offset: chunk.offset,
                    total_size: chunk.total_size,
                    data: chunk.data,
                };
                if let Err(err) = api.notify(packet) {
                    eprintln!(
                        "tamuco: server '{}' ({}) upload failed: {err}",
                        config.name,
                        config.address()
                    );
                    net.set_runtime(
                        index,
                        generation,
                        ServerStatus::Error,
                        Some(err.to_string()),
                    );
                    return;
                }
            }

            for _ in 0..ack_count {
                match receive_upload_ack(&mut api, net, index) {
                    Ok(Server::FileUploaded { sha256, .. }) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        let Some(sent) =
                            pending.get_mut(&sha256).and_then(|sizes| sizes.pop_front())
                        else {
                            eprintln!(
                                "tamuco: server '{}' ({}) sent an unexpected upload ack for {sha256}",
                                config.name,
                                config.address()
                            );
                            net.set_runtime(
                                index,
                                generation,
                                ServerStatus::Error,
                                Some("unexpected upload acknowledgement".to_string()),
                            );
                            return;
                        };
                        net.advance_upload(index, &sha256, sent);
                    }
                    Ok(Server::FileError { sha256, reason }) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        if pending
                            .get_mut(&sha256)
                            .and_then(|sizes| sizes.pop_front())
                            .is_none()
                        {
                            eprintln!(
                                "tamuco: server '{}' ({}) sent an unexpected upload error for {sha256}",
                                config.name,
                                config.address()
                            );
                            net.set_runtime(
                                index,
                                generation,
                                ServerStatus::Error,
                                Some("unexpected upload error".to_string()),
                            );
                            return;
                        }
                        net.fail_upload(index, &sha256, reason);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        eprintln!(
                            "tamuco: server '{}' ({}) upload failed: {err}",
                            config.name,
                            config.address()
                        );
                        net.set_runtime(index, generation, ServerStatus::Error, Some(err));
                        return;
                    }
                }
            }
        }

        // Once the avatar file is stored, bind it to the user. Sending `None`
        // clears an avatar that was removed from the config.
        if !avatar_announced && !net.upload_pending(index) {
            let announce = if profile.avatar.is_none() {
                Some(None)
            } else {
                match &avatar {
                    Some((_, sha256)) if net.is_uploaded(index, sha256) => {
                        Some(Some(sha256.clone()))
                    }
                    _ => None,
                }
            };

            if let Some(avatar_sha256) = announce {
                let requested = avatar_sha256.clone();
                match request_until(
                    &mut api,
                    net,
                    index,
                    Client::SetUserAvatar { avatar_sha256 },
                    |packet| matches!(packet, Server::UserAvatarUpdated { .. }),
                ) {
                    Ok(Server::UserAvatarUpdated { avatar_sha256 }) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        if avatar_sha256 == requested {
                            avatar_announced = true;
                        } else {
                            // The server no longer has the file (for example
                            // after its storage was wiped); upload it again.
                            eprintln!(
                                "tamuco: server '{}' ({}) rejected avatar update",
                                config.name,
                                config.address()
                            );
                            if let Some((path, sha256)) = &avatar {
                                net.forget_uploaded(index, sha256);
                                net.queue_upload(index, path.clone(), sha256.clone());
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        eprintln!(
                            "tamuco: server '{}' ({}) avatar update failed: {err}",
                            config.name,
                            config.address()
                        );
                        net.set_runtime(index, generation, ServerStatus::Error, Some(err));
                        return;
                    }
                }
            }
        }

        // History pages are loaded lazily when a chat is opened and whenever
        // the user asks for older messages.
        if let Some(request) = net.next_history_request(index) {
            let packet = Client::GetChatHistory {
                chat: request.chat,
                before: request.before,
                limit: MAX_CHAT_HISTORY_MESSAGES,
            };
            match request_until(&mut api, net, index, packet, |packet| {
                matches!(packet, Server::ChatHistory { .. })
            }) {
                Ok(Server::ChatHistory {
                    chat,
                    history,
                    has_more,
                }) => {
                    if !net.is_current(index, generation) {
                        return;
                    }
                    net.store_history(index, chat, history, has_more);
                }
                Ok(_) => {}
                Err(err) => {
                    if !net.is_current(index, generation) {
                        return;
                    }
                    net.fail_history(index, request.chat, err.clone());
                    eprintln!(
                        "tamuco: server '{}' ({}) history load failed: {err}",
                        config.name,
                        config.address()
                    );
                    net.set_runtime(index, generation, ServerStatus::Error, Some(err));
                    return;
                }
            }
        }

        if !net.upload_pending(index) {
            if let Some(request) = net.chat_create_to_send(index, Instant::now()) {
                let packet = Client::CreateChat {
                    name: request.name,
                    unique_name: request.unique_name,
                    description: request.description,
                    avatar_sha256: request.avatar_sha256,
                    members: request.members.into_boxed_slice(),
                };

                match request_until(&mut api, net, index, packet, |packet| {
                    matches!(packet, Server::NewChat(_) | Server::ChatCreationFailed(_))
                }) {
                    Ok(Server::NewChat(chat)) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        net.store_chat(index, chat);
                        net.finish_chat_create(index);
                    }
                    Ok(Server::ChatCreationFailed(reason)) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        net.fail_chat_create(index, chat_failure_text(reason));
                    }
                    Ok(_) => {}
                    Err(err) => {
                        eprintln!(
                            "tamuco: server '{}' ({}) create chat failed: {err}",
                            config.name,
                            config.address()
                        );
                        net.set_runtime(index, generation, ServerStatus::Error, Some(err));
                        return;
                    }
                }
                continue;
            }
        }

        if !net.upload_pending(index) {
            if let Some((chat, request)) = net.chat_update_to_send(index, Instant::now()) {
                let packet = chat_update_packet(chat, request);

                match request_until(&mut api, net, index, packet, |packet| match packet {
                    Server::ChatUpdated(updated) => updated.uuid == chat,
                    Server::ChatUpdateFailed { chat: failed, .. }
                    | Server::ChatRemoved { chat: failed } => *failed == chat,
                    _ => false,
                }) {
                    Ok(Server::ChatUpdated(updated)) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        net.store_chat(index, updated);
                        net.finish_chat_update(index, chat);
                    }
                    Ok(Server::ChatUpdateFailed {
                        chat: failed,
                        reason,
                    }) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        net.fail_chat_update(index, failed, reason);
                    }
                    Ok(Server::ChatRemoved { chat: removed }) => {
                        if !net.is_current(index, generation) {
                            return;
                        }
                        net.remove_chat(index, removed);
                    }
                    Ok(_) => {}
                    Err(err) => {
                        eprintln!(
                            "tamuco: server '{}' ({}) update chat failed: {err}",
                            config.name,
                            config.address()
                        );
                        net.set_runtime(index, generation, ServerStatus::Error, Some(err));
                        return;
                    }
                }
                continue;
            }
        }

        let due = net.due_messages(index, Instant::now());
        if due.is_empty() {
            // The session is idle, but the server can still push packets here:
            // messages from other users and chats we were just added to. Read
            // them before sleeping instead of waiting for the next request.
            match api.try_recv() {
                Ok(Some(packet)) => {
                    if let Some(other) = dispatch_push(net, index, packet) {
                        eprintln!(
                            "tamuco: server '{}' ({}) unexpected idle packet: {other:?}",
                            config.name,
                            config.address()
                        );
                    }
                }
                Ok(None) => std::thread::sleep(OUTBOX_POLL_INTERVAL),
                Err(err) => {
                    eprintln!(
                        "tamuco: server '{}' ({}) idle receive failed: {err}",
                        config.name,
                        config.address()
                    );
                    net.set_runtime(
                        index,
                        generation,
                        ServerStatus::Error,
                        Some(err.to_string()),
                    );
                    return;
                }
            }
            continue;
        }

        for pending in due {
            if !net.is_current(index, generation) {
                return;
            }

            let client_msg_id = pending.client_msg_id;
            let packet = Client::SendMessage {
                client_msg_id,
                chat: pending.chat,
                content: pending.content.clone(),
                formatting: pending.formatting.clone(),
                attachments: pending.attachments.clone(),
            };

            match request_until(&mut api, net, index, packet, |packet| match packet {
                Server::NewMessage {
                    client_msg_id: Some(echo),
                    ..
                } => *echo == client_msg_id,
                Server::SendMessageRejected {
                    client_msg_id: rejected,
                    ..
                } => *rejected == client_msg_id,
                _ => false,
            }) {
                Ok(Server::NewMessage { message, .. }) => {
                    if !net.is_current(index, generation) {
                        return;
                    }
                    net.complete_message(index, client_msg_id, message);
                }
                Ok(Server::SendMessageRejected {
                    client_msg_id,
                    chat,
                    reason,
                }) => {
                    if !net.is_current(index, generation) {
                        return;
                    }
                    net.reject_message(index, client_msg_id, chat, reason);
                }
                Ok(_) => {}
                Err(err) => {
                    eprintln!(
                        "tamuco: server '{}' ({}) send failed: {err}",
                        config.name,
                        config.address()
                    );
                    net.set_runtime(index, generation, ServerStatus::Error, Some(err));
                    return;
                }
            }
        }
    }
}

/// One download socket. It reserves chunks from the shared queue, requests
/// them one at a time, and writes each reply at its proper offset. A lost
/// connection only returns its current chunk to the queue; the file keeps its
/// progress and another worker (or a reconnect) continues from there.
pub(super) fn download_worker(
    index: usize,
    config: ServerConfig,
    generation: u64,
    keys_dir: PathBuf,
    net: Arc<NetState>,
) {
    let key_path = client_key_path(&keys_dir, &config);
    let mut api: Option<Api> = None;

    loop {
        if !net.is_current(index, generation) {
            return;
        }

        let Some(claim) = net.claim_download_chunk(index) else {
            std::thread::sleep(DOWNLOAD_POLL_INTERVAL);
            continue;
        };

        if api.is_none() {
            match connect_api_role(&config, &key_path, ConnectionRole::FileTransfer) {
                Ok((connection, ConnectionAccess::FULL, _)) => api = Some(connection),
                Ok((_, access, _)) => {
                    eprintln!(
                        "tamuco: server '{}' ({}) download connection has {access:?} access",
                        config.name,
                        config.address()
                    );
                    net.release_download_chunk(index, &claim.sha256, claim.offset);
                    std::thread::sleep(DOWNLOAD_RETRY_INTERVAL);
                    continue;
                }
                Err(err) => {
                    eprintln!(
                        "tamuco: server '{}' ({}) download connection failed: {err}",
                        config.name,
                        config.address()
                    );
                    net.release_download_chunk(index, &claim.sha256, claim.offset);
                    std::thread::sleep(DOWNLOAD_RETRY_INTERVAL);
                    continue;
                }
            }
        }

        if !net.is_current(index, generation) {
            return;
        }

        let packet = Client::RequestFile {
            sha256: claim.sha256.clone(),
            offset: claim.offset,
        };
        let response = {
            let connection = api.as_mut().expect("connected above");
            request_file_reply(connection, packet)
        };

        let response = match response {
            Ok(response) => response,
            Err(err) => {
                // The server or the network went away. Return the chunk so a
                // later connection can retry it; the staging file stays.
                api = None;
                net.release_download_chunk(index, &claim.sha256, claim.offset);
                eprintln!(
                    "tamuco: server '{}' ({}) download connection lost: {err}",
                    config.name,
                    config.address()
                );
                std::thread::sleep(DOWNLOAD_RETRY_INTERVAL);
                continue;
            }
        };

        if !net.is_current(index, generation) {
            return;
        }

        match response {
            Server::FileChunk {
                sha256,
                offset,
                more,
                data,
            } => {
                if let Err(reason) = net.receive_download_chunk(index, &sha256, offset, more, &data)
                {
                    // Another worker may have completed the file while this
                    // stale chunk was in flight; that is not an error.
                    if net.cached_file(&sha256).is_none() {
                        net.fail_download(index, &sha256, reason);
                    }
                }
            }
            Server::FileNotFound { sha256 } => {
                net.fail_download(index, &sha256, "файл не найден на сервере".to_string());
            }
            Server::FileError { sha256, reason } => {
                net.fail_download(index, &sha256, reason);
            }
            other => {
                eprintln!(
                    "tamuco: server '{}' ({}) unexpected download reply: {other:?}",
                    config.name,
                    config.address()
                );
                net.fail_download(
                    index,
                    &claim.sha256,
                    "unexpected reply from server".to_string(),
                );
            }
        }
    }
}

/// File-transfer sockets only carry file replies; there are no pushed chat
/// messages on them. Reading one exact reply also detects a server that mixed
/// up the streams.
fn request_file_reply(api: &mut Api, packet: Client) -> Result<Server, String> {
    api.notify(packet).map_err(|err| err.to_string())?;
    let response = api.recv().map_err(|err| err.to_string())?;
    match response {
        Server::FileChunk { .. } | Server::FileNotFound { .. } | Server::FileError { .. } => {
            Ok(response)
        }
        other => Err(format!("unexpected file-transfer packet: {other:?}")),
    }
}

/// Converts a server creation failure into a message the dialog can show.
fn chat_failure_text(reason: CreateChatFailedReason) -> String {
    match reason {
        CreateChatFailedReason::UniqueNameAlreadyExist => {
            "a chat with this unique name already exists".to_string()
        }
        CreateChatFailedReason::UuidMatchTryAgain => {
            "server could not allocate a chat UUID, please try again".to_string()
        }
        CreateChatFailedReason::InvalidRequest { reason } => reason,
    }
}

fn connect_api(
    config: &ServerConfig,
    key_path: &Path,
) -> Result<(Api, ConnectionAccess, ServerMetadata), String> {
    connect_api_role(config, key_path, ConnectionRole::Session)
}

fn connect_api_role(
    config: &ServerConfig,
    key_path: &Path,
    role: ConnectionRole,
) -> Result<(Api, ConnectionAccess, ServerMetadata), String> {
    let mut api = Api::load_or_create(config.client_uuid(), key_path)
        .map_err(|err| format!("client key: {err}"))?;

    match config.pinned_key() {
        Ok(Some(key)) => api.pin_server_key(key),
        Ok(None) => {}
        Err(err) => return Err(err),
    }

    let access = match role {
        ConnectionRole::Session => api.connect(&config.host, config.port),
        ConnectionRole::FileTransfer => api.connect_file_transfer(&config.host, config.port),
    }
    .map_err(|err| err.to_string())?;
    let metadata = api
        .server_metadata()
        .cloned()
        .ok_or_else(|| "server metadata missing after connect".to_string())?;

    Ok((api, access, metadata))
}
