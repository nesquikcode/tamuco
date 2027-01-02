//! Messages, history pages, chat lists/previews, chat creation and the pending
//! message outbox.

use std::cell::RefCell;
use std::sync::OnceLock;

use crate::protocol::chat::ChatPreview;

use super::*;

impl NetState {
    /// Queues a message locally. The worker sends it and retries with the same
    /// `client_msg_id` until the server echoes it or rejects it.
    pub fn queue_message(
        &self,
        server_index: usize,
        chat: Uuid,
        content: SizedContent,
        formatting: Vec<TextFormatting>,
        attachments: Vec<Attachments>,
    ) -> Uuid {
        let client_msg_id = Uuid::new_v4();
        self.outbox.lock().unwrap().push(PendingMessage {
            server_index,
            client_msg_id,
            chat,
            content,
            formatting,
            attachments,
            attempts: 0,
            next_attempt: Instant::now(),
        });
        client_msg_id
    }

    pub fn pending_messages(&self, server_index: usize) -> Vec<PendingMessage> {
        self.outbox
            .lock()
            .unwrap()
            .iter()
            .filter(|message| message.server_index == server_index)
            .cloned()
            .collect()
    }

    pub fn rejected_messages(&self) -> Vec<RejectedMessage> {
        self.rejected.lock().unwrap().clone()
    }

    /// Removes and returns the latest send rejection for one chat. Rejections
    /// for other chats stay queued until that chat is opened.
    pub fn take_rejected_message(
        &self,
        server_index: usize,
        chat: Uuid,
    ) -> Option<RejectedMessage> {
        let mut rejected = self.rejected.lock().unwrap();
        let mut latest = None;
        rejected.retain(|rejection| {
            if rejection.server_index == server_index && rejection.chat == chat {
                latest = Some(rejection.clone());
                false
            } else {
                true
            }
        });
        latest
    }

    /// Returns messages whose retry timer expired and marks them as attempted.
    pub(super) fn due_messages(&self, server_index: usize, now: Instant) -> Vec<PendingMessage> {
        let mut outbox = self.outbox.lock().unwrap();
        let mut due = Vec::new();

        for message in outbox.iter_mut() {
            if message.server_index != server_index || message.next_attempt > now {
                continue;
            }
            message.attempts += 1;
            message.next_attempt = now + MESSAGE_RETRY_INTERVAL;
            due.push(message.clone());
        }

        due
    }

    /// Returns the loaded messages without copying the whole history. The
    /// chat view keeps this snapshot for one frame; new pages replace the
    /// `Arc` contents only when no frame is reading it.
    pub fn messages(&self, server_index: usize, chat: Uuid) -> Arc<Vec<ClientMessage>> {
        self.chat_messages
            .lock()
            .unwrap()
            .get(&(server_index, chat))
            .cloned()
            .unwrap_or_default()
    }

    pub fn history_status(&self, server_index: usize, chat: Uuid) -> ChatHistoryStatus {
        self.history_states
            .lock()
            .unwrap()
            .get(&(server_index, chat))
            .cloned()
            .unwrap_or_default()
    }

    /// Requests the newest history page once per chat. Later renders are
    /// no-ops until the response (or an error) updates the state.
    pub fn ensure_history(&self, server_index: usize, chat: Uuid) {
        let should_request = {
            let states = self.history_states.lock().unwrap();
            match states.get(&(server_index, chat)) {
                None => true,
                Some(state) => !state.loaded && !state.loading && state.error.is_none(),
            }
        };
        if should_request {
            self.enqueue_history(server_index, chat, None);
        }
    }

    /// Asks for the page before the oldest loaded message.
    pub fn request_older_history(&self, server_index: usize, chat: Uuid) -> bool {
        let should_request = {
            let states = self.history_states.lock().unwrap();
            match states.get(&(server_index, chat)) {
                Some(state) if state.loaded && state.has_more && !state.loading => true,
                _ => false,
            }
        };
        if !should_request {
            return false;
        }

        let messages = self.messages(server_index, chat);
        // At the retention cap an older page would have to be dropped again
        // immediately; refuse instead of cycling the network and the cursor.
        if messages.len() >= HISTORY_RETAINED_MESSAGES {
            let changed = {
                let mut states = self.history_states.lock().unwrap();
                match states.get_mut(&(server_index, chat)) {
                    Some(state) => {
                        let changed = state.has_more || !state.capped;
                        state.has_more = false;
                        state.capped = true;
                        changed
                    }
                    None => false,
                }
            };
            if changed {
                // The refusal changed what the footer paints; bump so the
                // idle revision poll picks it up without a caller notify.
                self.bump_revision();
            }
            return false;
        }
        let Some(before) = messages.first().map(|message| message.sent_at) else {
            return false;
        };
        self.enqueue_history(server_index, chat, Some(before))
    }

    /// Retries the last failed page, or starts from the newest page when
    /// nothing was loaded.
    pub fn retry_history(&self, server_index: usize, chat: Uuid) -> bool {
        let at_cap = self.messages(server_index, chat).len() >= HISTORY_RETAINED_MESSAGES;
        let (changed, request_older) = {
            let mut states = self.history_states.lock().unwrap();
            let state = states.entry((server_index, chat)).or_default();
            if state.loading {
                return false;
            }
            // Clear the error even at the cap: `history_footer` prioritizes
            // Failed over Capped, so leaving it behind would keep a "retry"
            // control whose click is a no-op.
            let error_cleared = state.error.take().is_some();
            if at_cap {
                let flags_changed = state.has_more || !state.capped;
                state.has_more = false;
                state.capped = true;
                (error_cleared || flags_changed, false)
            } else {
                (error_cleared, state.loaded && state.has_more)
            }
        };
        if changed {
            // A refusal at the cap returned `false`, so the caller may skip
            // `cx.notify()`; bump so the idle revision poll repaints the
            // cleared footer.
            self.bump_revision();
        }
        if at_cap {
            return false;
        }
        if request_older {
            return self.request_older_history(server_index, chat);
        }

        let has_messages = !self.messages(server_index, chat).is_empty();
        let before = self
            .messages(server_index, chat)
            .first()
            .map(|message| message.sent_at)
            .filter(|_| has_messages);
        self.enqueue_history(server_index, chat, before)
    }

    fn enqueue_history(&self, server_index: usize, chat: Uuid, before: Option<u64>) -> bool {
        {
            let mut states = self.history_states.lock().unwrap();
            let state = states.entry((server_index, chat)).or_default();
            if state.loading {
                return false;
            }
            state.loading = true;
            state.error = None;
        }

        self.history_requests.lock().unwrap().push(HistoryRequest {
            server_index,
            chat,
            before,
        });
        true
    }

    /// Oldest pending page for this server, without removing it: a dropped
    /// connection can retry the same request after reconnect.
    pub(super) fn next_history_request(&self, server_index: usize) -> Option<HistoryRequest> {
        self.history_requests
            .lock()
            .unwrap()
            .iter()
            .find(|request| request.server_index == server_index)
            .cloned()
    }

    pub(super) fn store_history(
        &self,
        server_index: usize,
        chat: Uuid,
        history: Vec<ClientMessage>,
        has_more: bool,
    ) {
        let mut auto_download: Vec<(usize, Arc<[Attachments]>)> = Vec::new();
        let (retained, dropped) = {
            let mut messages = self.chat_messages.lock().unwrap();
            let list = messages.entry((server_index, chat)).or_default();
            let list = Arc::make_mut(list);
            for message in history {
                auto_download.push((server_index, message.attachments.clone()));
                if !list
                    .iter()
                    .any(|existing| existing.sent_at == message.sent_at)
                {
                    list.push(message);
                }
            }
            list.sort_by_key(|message| message.sent_at);
            let dropped = trim_retained_history(list, HISTORY_RETAINED_MESSAGES);
            (list.len(), dropped)
        };
        // Automatic downloads stage files, so they run after the message
        // store releases its lock.
        for (server_index, attachments) in auto_download {
            self.auto_download_attachments(server_index, &attachments);
        }

        self.history_requests
            .lock()
            .unwrap()
            .retain(|request| !(request.server_index == server_index && request.chat == chat));
        let mut states = self.history_states.lock().unwrap();
        let state = states.entry((server_index, chat)).or_default();
        state.loaded = true;
        state.loading = false;
        // Once the cap is reached, older pages can no longer be retained:
        // stop offering them and remember that the history was truncated at
        // the newest retained window rather than at the real beginning.
        let at_cap = retained >= HISTORY_RETAINED_MESSAGES;
        state.has_more = has_more && !at_cap;
        state.capped = dropped > 0 || (at_cap && has_more);
        state.error = None;
        drop(states);
        self.save_chat_messages(server_index, chat);
        self.bump_revision();
    }

    pub(super) fn fail_history(&self, server_index: usize, chat: Uuid, reason: String) {
        self.history_requests
            .lock()
            .unwrap()
            .retain(|request| !(request.server_index == server_index && request.chat == chat));
        let mut states = self.history_states.lock().unwrap();
        let state = states.entry((server_index, chat)).or_default();
        state.loading = false;
        state.error = Some(reason);
    }

    /// Chats known for a server, in the order the server delivered them.
    ///
    /// Shared rather than copied: the view reads this on every frame, and a
    /// deep clone of every chat (including its member list and permission
    /// sets) is pure overhead when the frame only needs to look at it.
    pub fn chats(&self, server_index: usize) -> Arc<Vec<ClientChat>> {
        self.chats
            .lock()
            .unwrap()
            .get(&server_index)
            .cloned()
            .unwrap_or_default()
    }

    /// Inserts or refreshes one chat, keeping the server's order.
    ///
    /// This is additive: a live single-chat push (or the `NewChat` echo of a
    /// creation) must never be interpreted as a complete list, so it cannot
    /// remove other chats. Only [`Self::store_chats`] reconciles a full list.
    pub fn store_chat(&self, server_index: usize, chat: ClientChat) {
        let hashes = chat_file_hashes(&chat);
        {
            let mut chats = self.chats.lock().unwrap();
            let list = Arc::make_mut(chats.entry(server_index).or_default());
            if let Some(existing) = list.iter_mut().find(|existing| existing.uuid == chat.uuid) {
                *existing = chat;
            } else {
                list.push(chat);
            }
        }
        for hash in hashes {
            self.queue_download(server_index, &hash);
        }
        self.save_chats(server_index);
        self.bump_revision();
    }

    /// Replaces the cached chat list with the server's authoritative
    /// `ChatList` and purges every chat the server no longer returns.
    ///
    /// Reconciliation rule: a chat absent from the incoming list is removed
    /// from memory (list, messages, preview, history state, queued history
    /// requests) and its per-chat history file is deleted. The only exception
    /// is the chat a pending creation is about: the list snapshot may have been
    /// produced before the create committed, so that one keeps its place until
    /// the next full list. Unrelated chats are reconciled even while a creation
    /// is pending. Shared attachment blobs under `cache/` are never deleted
    /// because several chats (or servers) can reference the same digest.
    /// `store_chat` stays additive for live single-chat updates; only a complete
    /// `ChatList` reconciles.
    pub fn store_chats(&self, server_index: usize, incoming: Vec<ClientChat>) {
        // The create request was sent before the server allocated a UUID, so
        // the chosen name is the only stable link to the echoed chat.
        let pending_create = self
            .chat_creates
            .lock()
            .unwrap()
            .get(&server_index)
            .cloned();

        let mut hashes = Vec::new();
        let mut removed = Vec::new();
        {
            let mut chats = self.chats.lock().unwrap();
            let previous = chats.get(&server_index).cloned().unwrap_or_default();

            let mut next: Vec<ClientChat> = Vec::with_capacity(incoming.len());
            for chat in incoming {
                hashes.extend(chat_file_hashes(&chat));
                // The wire list should be unique; keep the first occurrence.
                if next.iter().any(|kept| kept.uuid == chat.uuid) {
                    continue;
                }
                next.push(chat);
            }

            for chat in previous.iter() {
                if next.iter().any(|kept| kept.uuid == chat.uuid) {
                    continue;
                }
                if let Some(request) = &pending_create
                    && matches_pending_create(chat, request)
                {
                    // The list may predate the create the server is still
                    // committing; keep the chat until the next full list.
                    hashes.extend(chat_file_hashes(chat));
                    next.push(chat.clone());
                } else {
                    removed.push(chat.uuid);
                }
            }

            chats.insert(server_index, Arc::new(next));
        }

        for chat in removed {
            self.purge_chat(server_index, chat);
        }

        hashes.sort();
        hashes.dedup();
        for hash in hashes {
            self.queue_download(server_index, &hash);
        }
        self.save_chats(server_index);
        self.bump_revision();
    }

    /// Drops every cached trace of a chat the server stopped listing.
    ///
    /// Blobs under `cache/` stay: an attachment digest is shared by every chat
    /// that references it, so removing one chat must not delete the bytes of
    /// another. Only the per-chat `<uuid>.bin` history file is owned here.
    fn purge_chat(&self, server_index: usize, chat: Uuid) {
        self.chat_messages
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
        self.chat_previews
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
        self.history_states
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
        self.history_requests
            .lock()
            .unwrap()
            .retain(|request| !(request.server_index == server_index && request.chat == chat));

        let Some(dir) = self.server_cache_dir(server_index) else {
            return;
        };
        let path = dir.join(format!("{chat}.bin"));
        match std::fs::remove_file(&path) {
            Ok(()) => crate::client::path_cache::record(&path, false),
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => eprintln!(
                "tamuco: failed to remove stale chat cache '{}': {err}",
                path.display()
            ),
            Err(_) => {}
        }
    }

    /// Applies a live member avatar update and fetches the new image.
    pub(super) fn update_member_avatar(
        &self,
        server_index: usize,
        chat_uuid: Uuid,
        member_uuid: Uuid,
        avatar_sha256: Option<String>,
    ) {
        {
            let mut chats = self.chats.lock().unwrap();
            let Some(list) = chats.get_mut(&server_index) else {
                return;
            };
            let Some(chat) = Arc::make_mut(list)
                .iter_mut()
                .find(|chat| chat.uuid == chat_uuid)
            else {
                return;
            };
            let Some(member) = chat
                .members
                .iter_mut()
                .find(|member| member.uuid == member_uuid)
            else {
                return;
            };
            member.avatar_sha256 = avatar_sha256.clone();
        }

        if let Some(hash) = avatar_sha256 {
            self.queue_download(server_index, &hash);
        }
        self.save_chats(server_index);
    }

    /// Applies a live nickname update to the cached chat member.
    pub(super) fn update_member_nickname(
        &self,
        server_index: usize,
        chat_uuid: Uuid,
        member_uuid: Uuid,
        nickname: String,
    ) {
        {
            let mut chats = self.chats.lock().unwrap();
            let Some(list) = chats.get_mut(&server_index) else {
                return;
            };
            let Some(chat) = Arc::make_mut(list)
                .iter_mut()
                .find(|chat| chat.uuid == chat_uuid)
            else {
                return;
            };
            let Some(member) = chat
                .members
                .iter_mut()
                .find(|member| member.uuid == member_uuid)
            else {
                return;
            };
            member.nickname = Some(nickname);
        }
        self.save_chats(server_index);
    }

    /// Applies a live username update to the cached chat member.
    pub(super) fn update_member_username(
        &self,
        server_index: usize,
        chat_uuid: Uuid,
        member_uuid: Uuid,
        username: Option<String>,
    ) {
        {
            let mut chats = self.chats.lock().unwrap();
            let Some(list) = chats.get_mut(&server_index) else {
                return;
            };
            let Some(chat) = Arc::make_mut(list)
                .iter_mut()
                .find(|chat| chat.uuid == chat_uuid)
            else {
                return;
            };
            let Some(member) = chat
                .members
                .iter_mut()
                .find(|member| member.uuid == member_uuid)
            else {
                return;
            };
            member.username = username;
        }
        self.save_chats(server_index);
    }

    /// Queues a chat creation. Returns `false` when one is already pending for
    /// this server.
    pub fn queue_chat_create(&self, server_index: usize, request: ChatCreateRequest) -> bool {
        let mut creates = self.chat_creates.lock().unwrap();
        if creates.contains_key(&server_index) {
            return false;
        }
        creates.insert(server_index, request);
        self.chat_create_attempts
            .lock()
            .unwrap()
            .insert(server_index, Instant::now());
        self.chat_create_errors
            .lock()
            .unwrap()
            .remove(&server_index);
        true
    }

    pub fn pending_chat_create(&self, server_index: usize) -> bool {
        self.chat_creates
            .lock()
            .unwrap()
            .contains_key(&server_index)
    }

    pub fn chat_create_error(&self, server_index: usize) -> Option<String> {
        self.chat_create_errors
            .lock()
            .unwrap()
            .get(&server_index)
            .cloned()
    }

    pub fn clear_chat_create_error(&self, server_index: usize) {
        self.chat_create_errors
            .lock()
            .unwrap()
            .remove(&server_index);
    }

    /// Returns the pending creation when its retry timer expired, and pushes
    /// the next attempt into the future so the worker never hammers the server.
    pub(super) fn chat_create_to_send(
        &self,
        server_index: usize,
        now: Instant,
    ) -> Option<ChatCreateRequest> {
        let mut attempts = self.chat_create_attempts.lock().unwrap();
        let due = attempts.get(&server_index).is_some_and(|next| *next <= now);
        if !due {
            return None;
        }
        attempts.insert(server_index, now + MESSAGE_RETRY_INTERVAL);
        self.chat_creates
            .lock()
            .unwrap()
            .get(&server_index)
            .cloned()
    }

    pub(super) fn finish_chat_create(&self, server_index: usize) {
        self.chat_creates.lock().unwrap().remove(&server_index);
        self.chat_create_attempts
            .lock()
            .unwrap()
            .remove(&server_index);
        self.chat_create_errors
            .lock()
            .unwrap()
            .remove(&server_index);
        self.bump_revision();
    }

    pub(super) fn fail_chat_create(&self, server_index: usize, error: String) {
        self.chat_creates.lock().unwrap().remove(&server_index);
        self.chat_create_attempts
            .lock()
            .unwrap()
            .remove(&server_index);
        self.chat_create_errors
            .lock()
            .unwrap()
            .insert(server_index, error);
        self.bump_revision();
    }

    /// Queues an edit of an existing chat. Returns `false` when another update
    /// for the same chat is still in flight.
    pub fn queue_chat_update(
        &self,
        server_index: usize,
        chat: Uuid,
        request: ChatUpdateRequest,
    ) -> bool {
        let mut updates = self.chat_updates.lock().unwrap();
        if updates.contains_key(&(server_index, chat)) {
            return false;
        }
        updates.insert((server_index, chat), request);
        self.chat_update_attempts
            .lock()
            .unwrap()
            .insert((server_index, chat), Instant::now());
        self.chat_update_errors
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
        self.bump_revision();
        true
    }

    pub fn pending_chat_update(&self, server_index: usize, chat: Uuid) -> bool {
        self.chat_updates
            .lock()
            .unwrap()
            .contains_key(&(server_index, chat))
    }

    pub fn chat_update_error(&self, server_index: usize, chat: Uuid) -> Option<String> {
        self.chat_update_errors
            .lock()
            .unwrap()
            .get(&(server_index, chat))
            .cloned()
    }

    pub fn clear_chat_update_error(&self, server_index: usize, chat: Uuid) {
        self.chat_update_errors
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
    }

    /// Returns the pending edit of one chat when its retry timer expired.
    ///
    /// The server may lose the response after applying the edit, so the same
    /// packet is resent until an acknowledgement arrives; every operation is
    /// idempotent or reports a harmless "already applied" rejection.
    pub(super) fn chat_update_to_send(
        &self,
        server_index: usize,
        now: Instant,
    ) -> Option<(Uuid, ChatUpdateRequest)> {
        let due_chat = {
            let attempts = self.chat_update_attempts.lock().unwrap();
            attempts.iter().find_map(|((index, chat), next)| {
                (*index == server_index && *next <= now).then_some(*chat)
            })
        }?;

        let request = self
            .chat_updates
            .lock()
            .unwrap()
            .get(&(server_index, due_chat))
            .cloned()?;
        self.chat_update_attempts
            .lock()
            .unwrap()
            .insert((server_index, due_chat), now + MESSAGE_RETRY_INTERVAL);
        Some((due_chat, request))
    }

    pub(super) fn finish_chat_update(&self, server_index: usize, chat: Uuid) {
        self.chat_updates
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
        self.chat_update_attempts
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
        self.chat_update_errors
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
        self.bump_revision();
    }

    pub(super) fn fail_chat_update(&self, server_index: usize, chat: Uuid, error: String) {
        self.chat_updates
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
        self.chat_update_attempts
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
        self.chat_update_errors
            .lock()
            .unwrap()
            .insert((server_index, chat), error);
        self.bump_revision();
    }

    /// Drops a chat the server says the viewer is no longer a member of.
    ///
    /// Unlike [`Self::store_chats`], which reconciles a complete list, this is
    /// a live per-chat push: only that chat and its pending edit are removed.
    pub(super) fn remove_chat(&self, server_index: usize, chat: Uuid) {
        self.chat_updates
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
        self.chat_update_attempts
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
        self.chat_update_errors
            .lock()
            .unwrap()
            .remove(&(server_index, chat));
        self.purge_chat(server_index, chat);
        {
            let mut chats = self.chats.lock().unwrap();
            if let Some(list) = chats.get_mut(&server_index) {
                let list = Arc::make_mut(list);
                list.retain(|existing| existing.uuid != chat);
            }
        }
        self.save_chats(server_index);
        self.bump_revision();
    }

    /// Stores the authoritative echo. Duplicate `sent_at` values are ignored,
    /// so a repeated echo or a reconnect backfill cannot double-insert.
    pub(super) fn store_message(&self, server_index: usize, message: ClientMessage) {
        self.auto_download_attachments(server_index, &message.attachments);
        let chat = message.chat_uuid;
        let preview = message.clone();
        let (retained, dropped) = {
            let mut messages = self.chat_messages.lock().unwrap();
            let list = messages.entry((server_index, chat)).or_default();
            let list = Arc::make_mut(list);

            if list
                .iter()
                .any(|existing| existing.sent_at == message.sent_at)
            {
                drop(messages);
                self.store_preview(server_index, preview);
                return;
            }

            list.push(message);
            list.sort_by_key(|message| message.sent_at);
            let dropped = trim_retained_history(list, HISTORY_RETAINED_MESSAGES);
            (list.len(), dropped)
        };
        if dropped > 0 || retained >= HISTORY_RETAINED_MESSAGES {
            // The retained window is full: a live message evicted the oldest
            // entries (or filled the window), so the history starts at the
            // cap now. A chat that never opened its history has no state
            // entry yet, so create one instead of dropping the flags.
            let mut states = self.history_states.lock().unwrap();
            let state = states.entry((server_index, chat)).or_default();
            // A late `fail_history` can arrive after the window filled and
            // `has_more` was already cleared; clear the stale error at the
            // cap regardless so the footer cannot stay on Failed.
            state.error = None;
            if dropped > 0 {
                state.capped = true;
                state.has_more = false;
            } else if state.has_more {
                state.has_more = false;
                state.capped = true;
            }
        }
        self.store_preview(server_index, preview);
        self.save_chat_messages(server_index, chat);
        self.bump_revision();
    }

    pub(super) fn store_preview(&self, server_index: usize, message: ClientMessage) {
        let mut previews = self.chat_previews.lock().unwrap();
        let slot = previews
            .entry((server_index, message.chat_uuid))
            .or_insert_with(|| message.clone());
        if message.sent_at >= slot.sent_at {
            *slot = message;
        }
        self.bump_revision();
    }

    /// Applies the latest-message response for the chat list.
    pub(super) fn store_previews(&self, server_index: usize, previews: Vec<ChatPreview>) {
        let mut stored = self.chat_previews.lock().unwrap();
        for preview in previews {
            match preview.message {
                Some(message) => {
                    let slot = stored
                        .entry((server_index, preview.chat))
                        .or_insert_with(|| message.clone());
                    if message.sent_at >= slot.sent_at {
                        *slot = message;
                    }
                }
                None => {
                    stored.remove(&(server_index, preview.chat));
                }
            }
        }
        self.bump_revision();
    }

    /// Latest known message for a chat, used by the chat list.
    pub fn last_message(&self, server_index: usize, chat: Uuid) -> Option<ClientMessage> {
        self.chat_previews
            .lock()
            .unwrap()
            .get(&(server_index, chat))
            .cloned()
    }

    /// Chat-list subtitle for one chat: `author: preview` of the stored
    /// preview message, or `Нет сообщений` when there is none.
    ///
    /// The chat list redraws every visible row on every frame, and formatting
    /// the subtitle allocated (`user_name`, `message_preview`, `format!`) per
    /// row. The text is memoized instead and rebuilt only when the stored
    /// preview message is replaced. The cache is per thread because rows are
    /// built on the UI thread, so the lookup takes no extra lock; the message
    /// is cloned only on a miss, after the previews lock is released.
    pub fn chat_subtitle(&self, server_index: Option<usize>, chat: Uuid) -> Arc<str> {
        let Some(server_index) = server_index else {
            return no_messages_subtitle();
        };

        SUBTITLE_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            let key = (server_index, chat);
            let previews = self.chat_previews.lock().unwrap();
            let current = previews.get(&key);
            if let Some(entry) = cache.get(&key) {
                if entry.matches(current) {
                    return Arc::clone(&entry.text);
                }
            }
            let source = current.cloned();
            drop(previews);

            let text: Arc<str> = match &source {
                Some(message) => Arc::from(subtitle_text(message)),
                None => no_messages_subtitle(),
            };
            if cache.len() >= SUBTITLE_CACHE_LIMIT {
                cache.clear();
            }
            cache.insert(
                key,
                CachedSubtitle {
                    source,
                    text: Arc::clone(&text),
                },
            );
            text
        })
    }

    pub(super) fn complete_message(
        &self,
        server_index: usize,
        client_msg_id: Uuid,
        message: ClientMessage,
    ) {
        self.outbox
            .lock()
            .unwrap()
            .retain(|pending| pending.client_msg_id != client_msg_id);
        self.store_message(server_index, message);
    }

    pub(super) fn reject_message(
        &self,
        server_index: usize,
        client_msg_id: Uuid,
        chat: Uuid,
        reason: String,
    ) {
        self.outbox
            .lock()
            .unwrap()
            .retain(|pending| pending.client_msg_id != client_msg_id);
        self.rejected.lock().unwrap().push(RejectedMessage {
            server_index,
            client_msg_id,
            chat,
            reason,
        });
        self.bump_revision();
    }
}

/// Drops the oldest messages so `messages` keeps at most `limit` entries.
///
/// `messages` is sorted by `sent_at`, so the removed prefix is always the
/// oldest part of the retained window. Returns how many entries were dropped.
/// The caller updates the history state (cap flags) from that count; the
/// pagination cursor stays `messages.first().sent_at`, which after a trim is
/// the oldest retained message and therefore still contiguous with the
/// server's older pages.
pub(super) fn trim_retained_history(messages: &mut Vec<ClientMessage>, limit: usize) -> usize {
    if messages.len() <= limit {
        return 0;
    }
    let excess = messages.len() - limit;
    messages.drain(..excess);
    excess
}

/// Whether a locally known chat is the one a pending creation is about.
///
/// A create request carries no UUID because the server allocates it, so the
/// name the user chose is the only stable link between the request and a chat
/// learned before the echo. The server only trims the name and the client
/// truncates it before sending, so the comparison is exact.
fn matches_pending_create(chat: &ClientChat, request: &ChatCreateRequest) -> bool {
    match request.unique_name.as_deref() {
        Some(unique) => chat
            .unique_name
            .as_deref()
            .is_some_and(|value| value.eq_ignore_ascii_case(unique)),
        None => chat.name.trim() == request.name.trim(),
    }
}

/// How many chat subtitles one thread keeps before the cache is dropped. A
/// bound only matters for a long session that cycles through many servers and
/// chats; clearing just costs one re-format per row.
const SUBTITLE_CACHE_LIMIT: usize = 4096;

std::thread_local! {
    /// Chat-list subtitles keyed by `(server index, chat uuid)`.
    ///
    /// GPUI builds list rows on the UI thread, so a per-thread map needs no
    /// lock and the network workers keep writing `chat_previews` as before.
    static SUBTITLE_CACHE: RefCell<HashMap<(usize, Uuid), CachedSubtitle>> =
        RefCell::new(HashMap::new());
}

/// One memoized chat-list subtitle and the preview message it was built from.
///
/// `source` keeps the message's `Arc` fields alive, so pointer equality proves
/// the stored message is still the one the text describes: a replaced message
/// allocates new `Arc`s and cannot reuse a live address.
struct CachedSubtitle {
    source: Option<ClientMessage>,
    text: Arc<str>,
}

impl CachedSubtitle {
    /// Whether `current` is still the message this entry was built from.
    fn matches(&self, current: Option<&ClientMessage>) -> bool {
        match (&self.source, current) {
            (None, None) => true,
            (Some(cached), Some(message)) => {
                cached.uuid == message.uuid
                    && cached.sent_at == message.sent_at
                    && Arc::ptr_eq(&cached.author, &message.author)
                    && Arc::ptr_eq(&cached.content, &message.content)
                    && Arc::ptr_eq(&cached.attachments, &message.attachments)
            }
            _ => false,
        }
    }
}

/// Subtitle of a chat without a preview message; shared so an empty chat
/// neither allocates nor formats per frame.
fn no_messages_subtitle() -> Arc<str> {
    static NO_MESSAGES: OnceLock<Arc<str>> = OnceLock::new();
    Arc::clone(NO_MESSAGES.get_or_init(|| Arc::from("Нет сообщений")))
}

/// Formats one chat-list subtitle: `author: preview`.
///
/// Same rules the chat list used inline: the author name comes from the
/// message (`display::user_name`) and the preview is shared with OS
/// notifications (`notifications::message_preview`).
fn subtitle_text(message: &ClientMessage) -> String {
    format!(
        "{}: {}",
        crate::client::display::user_name(Some(&message.author.text), message.uuid),
        crate::client::notifications::message_preview(message)
    )
}

/// Every stored digest referenced by a chat or one of its members.
pub(super) fn chat_file_hashes(chat: &ClientChat) -> Vec<String> {
    let mut hashes = Vec::new();
    if let Some(hash) = &chat.avatar_sha256 {
        hashes.push(hash.clone());
    }
    for member in chat.members.iter() {
        if let Some(hash) = &member.avatar_sha256 {
            hashes.push(hash.clone());
        }
    }
    hashes
}
