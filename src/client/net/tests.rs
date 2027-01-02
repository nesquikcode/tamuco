//! Unit tests for the per-server network state.

use super::*;

use crate::protocol::FILE_CHUNK_SIZE;
use crate::protocol::SHA256_HEX_LEN;
use crate::protocol::chat::{ChatPreview, SizedNickname};

use super::chats::{chat_file_hashes, trim_retained_history};
use super::files::should_auto_download;

pub(crate) fn test_net() -> NetState {
    let cache_dir = std::env::temp_dir().join(format!("tamuco-test-cache-{}", Uuid::new_v4()));
    NetState {
        runtimes: Mutex::new(Vec::new()),
        configs: Mutex::new(Vec::new()),
        keys_dir: PathBuf::from("."),
        profile: Mutex::new(ProfileConfig::default()),
        avatar_hashes: Mutex::new(HashMap::new()),
        chat_previews: Mutex::new(HashMap::new()),
        username_errors: Mutex::new(HashMap::new()),
        outbox: Mutex::new(Vec::new()),
        chat_messages: Mutex::new(HashMap::new()),
        history_states: Mutex::new(HashMap::new()),
        history_requests: Mutex::new(Vec::new()),
        chats: Mutex::new(HashMap::new()),
        chat_creates: Mutex::new(HashMap::new()),
        chat_create_attempts: Mutex::new(HashMap::new()),
        chat_create_errors: Mutex::new(HashMap::new()),
        chat_updates: Mutex::new(HashMap::new()),
        chat_update_attempts: Mutex::new(HashMap::new()),
        chat_update_errors: Mutex::new(HashMap::new()),
        rejected: Mutex::new(Vec::new()),
        registration: Mutex::new(Arc::new(Vec::new())),
        recovery_submissions: Mutex::new(HashMap::new()),
        chat_cache_dir: cache_dir.join("chats"),
        cache_dir,
        cache_analysis: Mutex::new(None),
        uploads: Mutex::new(Vec::new()),
        uploaded: Mutex::new(HashSet::new()),
        local_files: Mutex::new(HashMap::new()),
        downloads: Mutex::new(Vec::new()),
        file_errors: Mutex::new(HashMap::new()),
        plugin_pushes: Mutex::new(Vec::new()),
        installed_plugins: Mutex::new(Vec::new()),
        plugin_adverts: Mutex::new(HashMap::new()),
        plugin_required: Mutex::new(HashMap::new()),
        auto_download_limit: AtomicU64::new(10 * 1024 * 1024),
        revision: AtomicU64::new(0),
        statuses_cache: Mutex::new(None),
        status_revision: AtomicU64::new(0),
        metadata_revision: AtomicU64::new(0),
    }
}

pub(super) fn test_net_with_cache(cache_dir: PathBuf) -> NetState {
    NetState {
        chat_cache_dir: cache_dir.join("chats"),
        cache_dir,
        ..test_net()
    }
}

/// Acknowledges upload chunks the way the session loop does, for tests that
/// live outside the `net` module.
pub(crate) fn advance_upload(net: &NetState, server_index: usize, sha256: &str, sent: u64) {
    net.advance_upload(server_index, sha256, sent);
}

/// Fails a queued upload the way the session loop does, for tests that live
/// outside the `net` module.
pub(crate) fn fail_upload(net: &NetState, server_index: usize, sha256: &str, reason: &str) {
    net.fail_upload(server_index, sha256, reason.to_string());
}

/// Whether any staging file is left under the cache root, including the
/// two-hex shard directories.
fn has_staging_file(dir: &std::path::Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            return has_staging_file(&entry.path());
        }
        name.contains(".tmp-") || name.ends_with(".part")
    })
}

fn message(chat: Uuid, sent_at: u64) -> ClientMessage {
    ClientMessage {
        sent_at,
        uuid: Uuid::new_v4(),
        chat_uuid: chat,
        author: Arc::new(SizedNickname {
            text: "tester".to_string(),
        }),
        content: Arc::new(SizedContent {
            text: "hello".to_string(),
        }),
        formatting: Vec::new().into(),
        attachments: Vec::new().into(),
    }
}

fn chat_row(chat: Uuid, name: &str) -> ClientChat {
    ClientChat {
        uuid: chat,
        name: name.to_string(),
        unique_name: None,
        description: None,
        avatar_sha256: None,
        members: Vec::new().into(),
    }
}

fn chat_create_request(name: &str) -> ChatCreateRequest {
    ChatCreateRequest {
        name: name.to_string(),
        unique_name: None,
        description: None,
        avatar_sha256: None,
        members: Vec::new(),
    }
}

#[test]
fn outbox_retries_until_confirmed() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let client_msg_id = net.queue_message(
        0,
        chat,
        SizedContent {
            text: "hello".to_string(),
        },
        Vec::new(),
        Vec::new(),
    );

    assert_eq!(net.pending_messages(0).len(), 1);

    let now = Instant::now();
    let due = net.due_messages(0, now);
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].client_msg_id, client_msg_id);

    // The next attempt is scheduled into the future.
    assert!(net.due_messages(0, now).is_empty());

    net.complete_message(0, client_msg_id, message(chat, 100));
    assert!(net.pending_messages(0).is_empty());
    assert_eq!(net.messages(0, chat).len(), 1);
}

#[test]
fn confirmed_messages_deduplicate_by_sent_at() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let echoed = message(chat, 100);

    net.store_message(0, echoed.clone());
    net.store_message(0, echoed);

    assert_eq!(net.messages(0, chat).len(), 1);
}

#[test]
fn mutators_bump_the_ui_revision() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let baseline = net.revision();

    // A live message moves the revision.
    net.store_message(0, message(chat, 100));
    assert!(
        net.revision() > baseline,
        "store_message must bump the revision"
    );
    let after_message = net.revision();

    // A chat-list update moves it again.
    net.store_chat(0, chat_row(chat, "A"));
    assert!(
        net.revision() > after_message,
        "store_chat must bump the revision"
    );
    let after_chat = net.revision();

    // A status change moves it too. `start_attempt` needs a runtime slot, so
    // add a server first (which itself bumps).
    let net = Arc::new(net);
    net.add_server(0, crate::client::config::ServerConfig::default());
    let after_add = net.revision();
    assert!(after_add > after_chat, "add_server must bump the revision");
    net.start_attempt(0)
        .expect("a runtime exists after add_server");
    let after_attempt = net.revision();
    assert!(
        after_attempt > after_add,
        "start_attempt must bump the revision"
    );
    net.set_runtime(
        0,
        net.runtimes()[0].generation,
        crate::client::state::ServerStatus::Online,
        None,
    );
    assert!(
        net.revision() > after_attempt,
        "set_runtime must bump the revision"
    );
}

#[test]
fn statuses_snapshot_is_cached_until_a_status_changes() {
    let net = Arc::new(test_net());
    net.add_server(
        0,
        crate::client::config::ServerConfig {
            auto_connect: false,
            ..Default::default()
        },
    );

    let first = net.statuses();
    let second = net.statuses();
    assert!(
        Arc::ptr_eq(&first, &second),
        "statuses must be shared while nothing changes"
    );
    assert_eq!(
        first.to_vec(),
        vec![crate::client::state::ServerStatus::Offline]
    );

    let generation = net.runtimes()[0].generation;
    net.set_runtime(
        0,
        generation,
        crate::client::state::ServerStatus::Online,
        None,
    );
    let third = net.statuses();
    assert!(!Arc::ptr_eq(&first, &third));
    assert_eq!(
        third.to_vec(),
        vec![crate::client::state::ServerStatus::Online]
    );
}

#[test]
fn metadata_revision_moves_only_when_metadata_changes() {
    let net = Arc::new(test_net());
    net.add_server(
        0,
        crate::client::config::ServerConfig {
            auto_connect: false,
            ..Default::default()
        },
    );
    let baseline = net.metadata_revision();
    let generation = net.start_attempt(0).expect("runtime exists");
    assert_eq!(
        net.metadata_revision(),
        baseline,
        "a connection attempt does not change metadata"
    );

    let metadata = ServerMetadata {
        protover: 2,
        strver: "0.0.1".to_string(),
        server_name: "Test Server".to_string(),
    };
    net.set_metadata(0, generation, metadata.clone());
    let after_metadata = net.metadata_revision();
    assert!(after_metadata > baseline);
    assert_eq!(net.metadata(0).unwrap().server_name, "Test Server");

    // Re-advertising the same metadata on reconnect is not a change.
    net.set_metadata(0, generation, metadata);
    assert_eq!(net.metadata_revision(), after_metadata);

    // A different advertised name moves the revision again.
    net.set_metadata(
        0,
        generation,
        ServerMetadata {
            protover: 2,
            strver: "0.0.1".to_string(),
            server_name: "Renamed".to_string(),
        },
    );
    assert!(net.metadata_revision() > after_metadata);
}

#[test]
fn registration_requests_snapshot_is_shared_until_it_changes() {
    let net = Arc::new(test_net());
    let server = crate::client::config::ServerConfig {
        auto_connect: false,
        ..Default::default()
    };
    net.add_server(0, server.clone());

    let empty = net.registration_requests();
    assert!(Arc::ptr_eq(&empty, &net.registration_requests()));
    assert!(empty.is_empty());

    let generation = net.runtimes()[0].generation;
    net.begin_registration(0, &server, generation, false);
    let waiting = net.registration_requests();
    assert!(!Arc::ptr_eq(&empty, &waiting));
    assert_eq!(waiting.len(), 1);
    assert!(!waiting[0].recovery);

    net.set_registration_error(0, generation, "wrong password".to_string());
    let failed = net.registration_requests();
    assert!(!Arc::ptr_eq(&waiting, &failed));
    assert_eq!(failed[0].error.as_deref(), Some("wrong password"));

    net.clear_registration(0);
    let cleared = net.registration_requests();
    assert!(cleared.is_empty());
    assert!(!Arc::ptr_eq(&empty, &cleared));
}

#[test]
fn trim_retained_history_keeps_the_newest_entries() {
    let chat = Uuid::new_v4();
    let mut messages = (0..10)
        .map(|sent_at| message(chat, sent_at))
        .collect::<Vec<_>>();
    assert_eq!(trim_retained_history(&mut messages, 4), 6);
    assert_eq!(
        messages.iter().map(|m| m.sent_at).collect::<Vec<_>>(),
        vec![6, 7, 8, 9]
    );
    assert_eq!(trim_retained_history(&mut messages, 4), 0);
    assert_eq!(trim_retained_history(&mut messages, 10), 0);
}

#[test]
fn history_pages_prepend_under_the_cap_and_keep_the_cursor() {
    let net = test_net();
    let chat = Uuid::new_v4();

    // Newest page: 1000..=1031; the server still has older pages.
    let newest = (1000..1032).map(|sent_at| message(chat, sent_at)).collect();
    net.store_history(0, chat, newest, true);
    let status = net.history_status(0, chat);
    assert!(status.loaded && status.has_more && !status.capped);

    // Requesting older uses the oldest retained message as the `before`
    // cursor; storing the response prepends and advances the cursor.
    assert!(net.request_older_history(0, chat));
    assert_eq!(net.next_history_request(0).unwrap().before, Some(1000));
    let older = (968..1000).map(|sent_at| message(chat, sent_at)).collect();
    net.store_history(0, chat, older, true);

    let messages = net.messages(0, chat);
    assert_eq!(messages.len(), 64);
    assert_eq!(messages.first().unwrap().sent_at, 968);
    let status = net.history_status(0, chat);
    assert!(status.has_more && !status.capped);

    // Re-delivering the same page is append-safe: no duplicates, no growth.
    let repeated = (968..1000).map(|sent_at| message(chat, sent_at)).collect();
    net.store_history(0, chat, repeated, true);
    assert_eq!(net.messages(0, chat).len(), 64);

    assert!(net.request_older_history(0, chat));
    assert_eq!(net.next_history_request(0).unwrap().before, Some(968));
}

#[test]
fn history_retention_caps_the_newest_pages_and_stops_paging() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let page_size = crate::protocol::MAX_CHAT_HISTORY_MESSAGES as usize;
    let mut loaded = 0usize;

    // Pages arrive newest first: page k holds the messages just older than
    // the previous one.
    for page in 0..HISTORY_RETAINED_PAGES {
        if page > 0 {
            assert!(net.request_older_history(0, chat));
            let expected_before = ((HISTORY_RETAINED_PAGES - page) * page_size + 1) as u64;
            assert_eq!(
                net.next_history_request(0).unwrap().before,
                Some(expected_before)
            );
        }
        let end = (HISTORY_RETAINED_PAGES - page) * page_size;
        let history = ((end - page_size + 1)..=end)
            .map(|sent_at| message(chat, sent_at as u64))
            .collect();
        net.store_history(0, chat, history, true);
        loaded += page_size;
        assert_eq!(net.messages(0, chat).len(), loaded);
    }

    let messages = net.messages(0, chat);
    assert_eq!(messages.len(), HISTORY_RETAINED_MESSAGES);
    assert_eq!(messages.first().unwrap().sent_at, 1);
    let status = net.history_status(0, chat);
    assert!(status.capped, "the cap is recorded for the view");
    assert!(
        !status.has_more,
        "no more pages are offered once the cap is reached"
    );
    assert!(!net.request_older_history(0, chat));

    // A page that was already in flight still merges safely: the oldest
    // entries are dropped again, so the retained newest window does not grow
    // and nothing is duplicated.
    let in_flight = (0..page_size)
        .map(|sent_at| message(chat, sent_at as u64))
        .collect();
    net.store_history(0, chat, in_flight, true);
    let messages = net.messages(0, chat);
    assert_eq!(messages.len(), HISTORY_RETAINED_MESSAGES);
    assert_eq!(messages.first().unwrap().sent_at, 1);
    let status = net.history_status(0, chat);
    assert!(status.capped && !status.has_more);
}

#[test]
fn history_retention_trims_a_partial_page_at_the_cap() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let kept = HISTORY_RETAINED_MESSAGES - 5;
    let seed = ((1000)..(1000 + kept))
        .map(|sent_at| message(chat, sent_at as u64))
        .collect();
    net.store_history(0, chat, seed, true);
    assert!(net.request_older_history(0, chat));
    assert_eq!(net.next_history_request(0).unwrap().before, Some(1000));

    let older = (968..1000).map(|sent_at| message(chat, sent_at)).collect();
    net.store_history(0, chat, older, true);

    let messages = net.messages(0, chat);
    assert_eq!(messages.len(), HISTORY_RETAINED_MESSAGES);
    // The newest 5 messages of the older page fit; the 27 oldest of the
    // merged set were trimmed, so the retained prepend count stays exact.
    assert_eq!(messages.first().unwrap().sent_at, 995);
    assert_eq!(
        messages.partition_point(|message| message.sent_at < 1000),
        5
    );
    let status = net.history_status(0, chat);
    assert!(status.capped && !status.has_more);
}

#[test]
fn live_message_at_the_retention_cap_evicts_the_oldest() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let start = 1000u64;
    let seed = (start..start + HISTORY_RETAINED_MESSAGES as u64)
        .map(|sent_at| message(chat, sent_at))
        .collect();
    net.store_history(0, chat, seed, false);

    let newest = start + HISTORY_RETAINED_MESSAGES as u64 + 10;
    net.store_message(0, message(chat, newest));
    let messages = net.messages(0, chat);
    assert_eq!(messages.len(), HISTORY_RETAINED_MESSAGES);
    assert_eq!(messages.first().unwrap().sent_at, start + 1);
    assert_eq!(messages.last().unwrap().sent_at, newest);
    let status = net.history_status(0, chat);
    assert!(status.capped && !status.has_more);

    // A repeated echo is still deduplicated and leaves the window alone.
    net.store_message(0, message(chat, newest));
    assert_eq!(net.messages(0, chat).len(), HISTORY_RETAINED_MESSAGES);
}

#[test]
fn failed_older_page_error_is_cleared_at_the_retention_cap() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let start = 1000u64;
    let kept = HISTORY_RETAINED_MESSAGES - 2;
    let seed = (start..start + kept as u64)
        .map(|sent_at| message(chat, sent_at))
        .collect();
    net.store_history(0, chat, seed, true);

    // The older page fails and records the footer error.
    assert!(net.request_older_history(0, chat));
    net.fail_history(0, chat, "older page failed".to_string());
    assert_eq!(
        net.history_status(0, chat).error.as_deref(),
        Some("older page failed")
    );

    // Live messages fill the last two slots: the window is now at the cap.
    let next = start + kept as u64;
    net.store_message(0, message(chat, next));
    net.store_message(0, message(chat, next + 1));
    let status = net.history_status(0, chat);
    assert!(status.capped && !status.has_more);
    assert!(
        status.error.is_none(),
        "the cap supersedes the stale older-page error"
    );

    // Retrying is a clean no-op, never a silent failure with a dead footer.
    assert!(!net.retry_history(0, chat));
    let after = net.history_status(0, chat);
    assert!(after.error.is_none());
    assert!(after.capped && !after.has_more && !after.loading);
    assert!(net.next_history_request(0).is_none());
}

#[test]
fn retry_history_at_the_cap_clears_a_late_failed_page() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let start = 1000u64;
    let seed = (start..start + HISTORY_RETAINED_MESSAGES as u64)
        .map(|sent_at| message(chat, sent_at))
        .collect();
    net.store_history(0, chat, seed, true);
    let status = net.history_status(0, chat);
    assert!(status.capped && !status.has_more);

    // An older-page request that was in flight when the window filled fails
    // afterwards; `history_footer` prioritizes Failed over Capped.
    net.fail_history(0, chat, "older page failed".to_string());
    assert_eq!(
        net.history_status(0, chat).error.as_deref(),
        Some("older page failed")
    );

    assert!(!net.retry_history(0, chat));
    let after = net.history_status(0, chat);
    assert!(
        after.error.is_none(),
        "retry clears the stale error at the cap"
    );
    assert!(after.capped && !after.has_more && !after.loading);
    assert!(net.next_history_request(0).is_none());
}

#[test]
fn cap_refusals_bump_the_revision_only_when_state_changes() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let start = 1000u64;
    let seed = (start..start + HISTORY_RETAINED_MESSAGES as u64)
        .map(|sent_at| message(chat, sent_at))
        .collect();
    net.store_history(0, chat, seed, true);
    let capped = net.history_status(0, chat);
    assert!(capped.capped && !capped.has_more);

    // A late failure leaves Failed; retrying at the cap clears it and returns
    // false, so the revision must move for the idle poll to repaint the
    // footer.
    net.fail_history(0, chat, "older page failed".to_string());
    let before = net.revision();
    assert!(!net.retry_history(0, chat));
    let after = net.revision();
    assert!(after > before, "clearing the stale error reaches the UI");
    assert!(net.history_status(0, chat).error.is_none());

    // A second retry changes nothing: the revision stays put.
    let before = net.revision();
    assert!(!net.retry_history(0, chat));
    assert_eq!(net.revision(), before);

    // Same for `request_older_history`: a refusal that flips flags bumps the
    // revision. (Force the stale `has_more` that an in-flight page leaves.)
    net.history_states
        .lock()
        .unwrap()
        .get_mut(&(0, chat))
        .unwrap()
        .has_more = true;
    let before = net.revision();
    assert!(!net.request_older_history(0, chat));
    assert!(net.revision() > before);
    let status = net.history_status(0, chat);
    assert!(status.capped && !status.has_more);

    // Once the flags are settled, the refusal is a pure no-op.
    let before = net.revision();
    assert!(!net.request_older_history(0, chat));
    assert_eq!(net.revision(), before);
}

#[test]
fn live_message_filling_the_cap_clears_a_late_failure() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let start = 1000u64;
    let kept = HISTORY_RETAINED_MESSAGES - 1;
    let seed = (start..start + kept as u64)
        .map(|sent_at| message(chat, sent_at))
        .collect();
    // The server says there are no older pages: `has_more` is already false.
    net.store_history(0, chat, seed, false);
    let loaded = net.history_status(0, chat);
    assert!(loaded.loaded && !loaded.has_more);

    // A late failure arrives for a page that is no longer offered.
    net.fail_history(0, chat, "late failure".to_string());
    assert_eq!(
        net.history_status(0, chat).error.as_deref(),
        Some("late failure")
    );

    // One live message reaches exactly the cap: the stale error must clear
    // even though `has_more` was already false.
    net.store_message(0, message(chat, start + kept as u64));
    assert_eq!(net.messages(0, chat).len(), HISTORY_RETAINED_MESSAGES);
    let status = net.history_status(0, chat);
    assert!(status.error.is_none(), "the cap clears a late failure");
    assert!(!status.has_more);
    assert!(!net.retry_history(0, chat));
    assert!(net.history_status(0, chat).error.is_none());
}

#[test]
fn live_messages_at_the_cap_set_flags_without_prior_history_state() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let start = 1000u64;

    // No store_history/ensure_history: the chat has never opened its
    // history, so the live pushes create the state entry themselves.
    for offset in 0..HISTORY_RETAINED_MESSAGES as u64 {
        net.store_message(0, message(chat, start + offset));
    }
    let filled = net.history_status(0, chat);
    assert!(
        !filled.capped,
        "filling the window alone does not prove the history is truncated"
    );
    assert!(!filled.has_more);

    // One more live message evicts the oldest entry: the cap flags must land
    // on the newly created entry.
    net.store_message(0, message(chat, start + HISTORY_RETAINED_MESSAGES as u64));
    let status = net.history_status(0, chat);
    assert!(status.capped, "the new state entry records the eviction");
    assert!(!status.has_more);
    assert!(!status.loaded);
    assert!(status.error.is_none());
    assert!(!net.request_older_history(0, chat));

    let messages = net.messages(0, chat);
    assert_eq!(messages.len(), HISTORY_RETAINED_MESSAGES);
    assert_eq!(messages.first().unwrap().sent_at, start + 1);
    assert_eq!(
        messages.last().unwrap().sent_at,
        start + HISTORY_RETAINED_MESSAGES as u64
    );
}

#[test]
fn chat_cache_load_trims_to_the_retention_cap() {
    let cache = std::env::temp_dir().join(format!("tamuco-history-cap-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cache).unwrap();
    let server = ServerConfig {
        name: "test".to_string(),
        host: "127.0.0.1".to_string(),
        port: 1234,
        ..Default::default()
    };

    let net = test_net_with_cache(cache.clone());
    net.configs.lock().unwrap().push(server.clone());
    let chat = Uuid::new_v4();
    net.store_chats(0, vec![chat_row(chat, "Cached")]);
    let dir = net.server_cache_dir(0).expect("configured server dir");
    let messages = (0..HISTORY_RETAINED_MESSAGES + 16)
        .map(|sent_at| message(chat, sent_at as u64))
        .collect::<Vec<_>>();
    let bytes = postcard::to_extend(&messages, Vec::<u8>::new()).unwrap();
    std::fs::write(dir.join(format!("{chat}.bin")), bytes).unwrap();
    drop(net);

    let restored = test_net_with_cache(cache.clone());
    restored.load_chat_cache(std::slice::from_ref(&server));
    let loaded = restored.messages(0, chat);
    assert_eq!(loaded.len(), HISTORY_RETAINED_MESSAGES);
    assert_eq!(loaded.first().unwrap().sent_at, 16);
    assert_eq!(
        loaded.last().unwrap().sent_at,
        (HISTORY_RETAINED_MESSAGES + 15) as u64
    );

    drop(restored);
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn chats_store_without_duplicating_same_uuid() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let first = chat_row(chat, "A");
    net.store_chat(0, first);
    let updated = chat_row(chat, "B");
    net.store_chat(0, updated);

    assert_eq!(net.chats(0).len(), 1);
    assert_eq!(net.chats(0)[0].name, "B");
}

#[test]
fn chat_file_hashes_include_chat_and_member_avatars() {
    let chat_avatar = "a".repeat(64);
    let member_avatar = "b".repeat(64);
    let mut chat = chat_row(Uuid::new_v4(), "A");
    chat.avatar_sha256 = Some(chat_avatar.clone());
    chat.members = vec![ClientChatMember {
        uuid: Uuid::new_v4(),
        permissions: Default::default(),
        username: None,
        nickname: None,
        avatar_sha256: Some(member_avatar.clone()),
    }]
    .into_boxed_slice();

    let hashes = chat_file_hashes(&chat);
    assert!(hashes.contains(&chat_avatar));
    assert!(hashes.contains(&member_avatar));
}

#[test]
fn auto_download_respects_the_configured_limit() {
    let limit = 10 * 1024 * 1024;
    assert!(should_auto_download(Some(5 * 1024 * 1024), limit));
    assert!(should_auto_download(Some(limit), limit));
    assert!(!should_auto_download(Some(limit + 1), limit));
    assert!(!should_auto_download(Some(0), limit));
    // Legacy photos have no size in their metadata.
    assert!(should_auto_download(None, limit));
}

#[test]
fn zero_limit_disables_automatic_downloads() {
    assert!(!should_auto_download(Some(1), 0));
    assert!(!should_auto_download(None, 0));
}

#[test]
fn upload_batches_pipeline_chunks_and_track_progress() {
    let path = std::env::temp_dir().join(format!("tamuco-upload-{}", Uuid::new_v4()));
    let size = FILE_CHUNK_SIZE * 2 + 7;
    std::fs::write(&path, vec![9u8; size]).unwrap();
    let sha256 = "a".repeat(SHA256_HEX_LEN);
    let net = test_net();

    assert!(net.queue_upload(0, path.clone(), sha256.clone()));
    let batch = net.next_upload_batch(0);
    assert_eq!(batch.len(), 3);
    assert_eq!(batch[0].offset, 0);
    assert_eq!(batch[1].offset, FILE_CHUNK_SIZE as u64);
    assert_eq!(batch[2].offset, (FILE_CHUNK_SIZE * 2) as u64);
    assert_eq!(batch[2].data.len(), 7);
    assert_eq!(net.upload_progress(0, &sha256), Some(0.0));

    net.advance_upload(0, &sha256, FILE_CHUNK_SIZE as u64);
    let progress = net.upload_progress(0, &sha256).unwrap();
    assert!(progress > 0.0 && progress < 1.0);

    net.advance_upload(0, &sha256, size as u64);
    assert_eq!(net.upload_progress(0, &sha256), None);
    assert!(net.is_uploaded(0, &sha256));

    let _ = std::fs::remove_file(path);
}

#[test]
fn upload_batches_share_the_window_between_files() {
    let first_path = std::env::temp_dir().join(format!("tamuco-upload-first-{}", Uuid::new_v4()));
    let second_path = std::env::temp_dir().join(format!("tamuco-upload-second-{}", Uuid::new_v4()));
    let first_size = FILE_CHUNK_SIZE + 11;
    let second_size = FILE_CHUNK_SIZE * 2 + 3;
    std::fs::write(&first_path, vec![1u8; first_size]).unwrap();
    std::fs::write(&second_path, vec![2u8; second_size]).unwrap();
    let first_sha = "a".repeat(SHA256_HEX_LEN);
    let second_sha = "b".repeat(SHA256_HEX_LEN);
    let net = test_net();

    assert!(net.queue_upload(0, first_path.clone(), first_sha.clone()));
    assert!(net.queue_upload(0, second_path.clone(), second_sha.clone()));

    let batch = net.next_upload_batch(0);
    assert_eq!(batch.len(), 5);
    assert_ne!(batch[0].sha256, batch[1].sha256);

    let first_offsets = batch
        .iter()
        .filter(|chunk| chunk.sha256 == first_sha)
        .map(|chunk| chunk.offset)
        .collect::<Vec<_>>();
    assert_eq!(first_offsets, vec![0, FILE_CHUNK_SIZE as u64]);

    let second_offsets = batch
        .iter()
        .filter(|chunk| chunk.sha256 == second_sha)
        .map(|chunk| chunk.offset)
        .collect::<Vec<_>>();
    assert_eq!(
        second_offsets,
        vec![0, FILE_CHUNK_SIZE as u64, (FILE_CHUNK_SIZE * 2) as u64]
    );

    for chunk in &batch {
        net.advance_upload(0, &chunk.sha256, chunk.data.len() as u64);
    }
    assert!(net.is_uploaded(0, &first_sha));
    assert!(net.is_uploaded(0, &second_sha));

    let _ = std::fs::remove_file(first_path);
    let _ = std::fs::remove_file(second_path);
}

#[test]
fn sender_sees_its_uploaded_file_without_downloading_it_back() {
    let cache = std::env::temp_dir().join(format!("tamuco-sent-cache-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cache).unwrap();
    let net = test_net_with_cache(cache.clone());
    let path = std::env::temp_dir().join(format!("tamuco-sent-{}", Uuid::new_v4()));
    let bytes = b"already local";
    std::fs::write(&path, bytes).unwrap();
    let sha256 = "9".repeat(SHA256_HEX_LEN);

    assert!(net.queue_upload(0, path.clone(), sha256.clone()));
    let cached = net
        .cached_file(&sha256)
        .expect("the sender already has the bytes");
    assert_eq!(std::fs::read(&cached).unwrap(), bytes);
    assert!(!net.is_uploaded(0, &sha256));

    net.advance_upload(0, &sha256, bytes.len() as u64);
    assert!(net.is_uploaded(0, &sha256));
    assert!(!net.download_pending(0));
    let cached = net
        .cached_file(&sha256)
        .expect("the sender still has the bytes");
    assert_eq!(std::fs::read(&cached).unwrap(), bytes);

    drop(net);
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn chat_cache_survives_a_restart() {
    let cache = std::env::temp_dir().join(format!("tamuco-chat-cache-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cache).unwrap();
    let server = ServerConfig {
        name: "test".to_string(),
        host: "127.0.0.1".to_string(),
        port: 1234,
        ..Default::default()
    };

    let net = test_net_with_cache(cache.clone());
    net.configs.lock().unwrap().push(server.clone());

    let chat = Uuid::new_v4();
    net.store_chats(0, vec![chat_row(chat, "Cached")]);
    net.store_message(0, message(chat, 42));

    drop(net);

    let restored = test_net_with_cache(cache.clone());
    restored.load_chat_cache(std::slice::from_ref(&server));

    assert_eq!(restored.chats(0).len(), 1);
    assert_eq!(restored.chats(0)[0].name, "Cached");
    let messages = restored.messages(0, chat);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].sent_at, 42);
    assert_eq!(restored.last_message(0, chat).unwrap().sent_at, 42);

    drop(restored);
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn previews_keep_the_latest_message_and_clear_missing_chats() {
    let net = test_net();
    let chat = Uuid::new_v4();
    net.store_previews(
        0,
        vec![ChatPreview {
            chat,
            message: Some(message(chat, 100)),
        }],
    );
    assert_eq!(net.last_message(0, chat).unwrap().sent_at, 100);

    // A live message upgrades the cached preview.
    net.store_message(0, message(chat, 120));
    assert_eq!(net.last_message(0, chat).unwrap().sent_at, 120);

    // An older response must not downgrade it.
    net.store_previews(
        0,
        vec![ChatPreview {
            chat,
            message: Some(message(chat, 90)),
        }],
    );
    assert_eq!(net.last_message(0, chat).unwrap().sent_at, 120);

    // A chat without messages loses its stale preview.
    net.store_previews(
        0,
        vec![ChatPreview {
            chat,
            message: None,
        }],
    );
    assert!(net.last_message(0, chat).is_none());
}

#[test]
fn download_reports_progress_and_stores_completed_file() {
    let cache = std::env::temp_dir().join(format!("tamuco-download-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cache).unwrap();
    let net = test_net_with_cache(cache.clone());
    let sha256 = "c".repeat(64);
    let total = FILE_CHUNK_SIZE * 2 + 4;

    assert!(net.queue_download_sized(0, &sha256, Some(total as u64)));
    assert!(net.is_downloading(0, &sha256));
    assert_eq!(net.download_progress(0, &sha256), Some(0.0));

    let first = net.claim_download_chunk(0).expect("first chunk");
    assert_eq!(first.offset, 0);
    let second = net.claim_download_chunk(0).expect("second chunk");
    assert_eq!(second.offset, FILE_CHUNK_SIZE as u64);
    let third = net.claim_download_chunk(0).expect("third chunk");
    assert_eq!(third.offset, (FILE_CHUNK_SIZE * 2) as u64);
    assert_eq!(first.sha256, sha256);
    assert_eq!(second.sha256, sha256);

    // Chunks may arrive out of order; the staging file is written at the
    // offset carried by each reply.
    assert!(
        !net.receive_download_chunk(0, &sha256, third.offset, false, &[7, 8, 9, 10])
            .unwrap()
    );
    let progress = net.download_progress(0, &sha256).unwrap();
    assert!(progress > 0.0 && progress < 1.0);

    let first_data = vec![1u8; FILE_CHUNK_SIZE];
    assert!(
        !net.receive_download_chunk(0, &sha256, first.offset, true, &first_data)
            .unwrap()
    );
    let second_data = vec![2u8; FILE_CHUNK_SIZE];
    assert!(
        net.receive_download_chunk(0, &sha256, second.offset, true, &second_data)
            .unwrap()
    );

    assert!(!net.is_downloading(0, &sha256));
    assert!(net.download_progress(0, &sha256).is_none());
    let path = net.cached_file(&sha256).expect("completed file is cached");
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(bytes.len(), total);
    assert_eq!(&bytes[..FILE_CHUNK_SIZE], &first_data[..]);
    assert_eq!(
        &bytes[FILE_CHUNK_SIZE..FILE_CHUNK_SIZE * 2],
        &second_data[..]
    );
    assert_eq!(&bytes[FILE_CHUNK_SIZE * 2..], &[7, 8, 9, 10]);

    drop(net);
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn completed_download_lands_in_its_shard_and_legacy_files_migrate() {
    let cache = std::env::temp_dir().join(format!("tamuco-shard-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cache).unwrap();
    let net = test_net_with_cache(cache.clone());

    let sha256 = "ab".to_string() + &"7".repeat(62);
    assert!(net.queue_download_sized(0, &sha256, Some(3)));
    let chunk = net.claim_download_chunk(0).expect("chunk");
    assert!(
        net.receive_download_chunk(0, &sha256, chunk.offset, true, &[1, 2, 3])
            .unwrap()
    );
    let path = net.cached_file(&sha256).expect("completed download");
    assert_eq!(path, cache.join("ab").join("77").join(&sha256));
    assert_eq!(std::fs::read(path).unwrap(), [1, 2, 3]);

    // A blob written by a pre-sharding build is moved into its shard on the
    // first lookup and keeps working from there.
    let legacy_sha = "cd".to_string() + &"8".repeat(62);
    let legacy = cache.join(&legacy_sha);
    std::fs::write(&legacy, [4u8; 2]).unwrap();
    let migrated = net.cached_file(&legacy_sha).expect("legacy blob");
    assert_eq!(migrated, cache.join("cd").join("88").join(&legacy_sha));
    assert!(
        !legacy.exists(),
        "the flat copy moved instead of being duplicated"
    );
    assert_eq!(std::fs::read(migrated).unwrap(), [4, 4]);

    drop(net);
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn unknown_size_downloads_use_an_ordered_stream() {
    let cache = std::env::temp_dir().join(format!("tamuco-download-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cache).unwrap();
    let net = test_net_with_cache(cache.clone());
    let sha256 = "e".repeat(64);

    assert!(net.queue_download_sized(0, &sha256, None));
    let first = net.claim_download_chunk(0).expect("first chunk");
    assert_eq!(first.offset, 0);
    assert!(net.claim_download_chunk(0).is_none(), "one ordered stream");
    assert!(
        !net.receive_download_chunk(0, &sha256, 0, true, &[1, 2, 3])
            .unwrap()
    );

    let second = net.claim_download_chunk(0).expect("second chunk");
    assert_eq!(second.offset, 3);
    assert!(
        net.receive_download_chunk(0, &sha256, 3, false, &[4, 5])
            .unwrap()
    );
    assert_eq!(
        std::fs::read(net.cached_file(&sha256).unwrap()).unwrap(),
        [1, 2, 3, 4, 5]
    );

    drop(net);
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn resetting_claims_makes_interrupted_chunks_available_again() {
    let cache = std::env::temp_dir().join(format!("tamuco-download-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cache).unwrap();
    let net = test_net_with_cache(cache.clone());
    let sha256 = "f".repeat(64);
    let total = FILE_CHUNK_SIZE + 1;

    assert!(net.queue_download_sized(0, &sha256, Some(total as u64)));
    let first = net.claim_download_chunk(0).expect("first chunk");
    assert_eq!(first.offset, 0);
    assert_eq!(
        net.claim_download_chunk(0).expect("second chunk").offset,
        FILE_CHUNK_SIZE as u64
    );

    net.reset_download_claims(0);
    let claimed = net.claim_download_chunk(0).expect("chunk after reset");
    assert!(claimed.offset == 0 || claimed.offset == FILE_CHUNK_SIZE as u64);

    drop(net);
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn download_size_mismatch_is_rejected_and_staging_is_removed() {
    let cache = std::env::temp_dir().join(format!("tamuco-download-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cache).unwrap();
    let net = test_net_with_cache(cache.clone());
    let sha256 = "d".repeat(64);

    net.fail_download(0, &sha256, "previous failure".to_string());
    assert!(net.download_error(0, &sha256).is_some());

    assert!(net.queue_download_sized(0, &sha256, Some(4)));
    assert!(
        net.download_error(0, &sha256).is_none(),
        "starting a retry clears the old error"
    );
    let error = net
        .receive_download_chunk(0, &sha256, 0, false, &[1, 2, 3])
        .expect_err("short download must fail");
    assert!(error.contains("expected 4"));
    net.fail_download(0, &sha256, error.clone());
    assert!(!net.is_downloading(0, &sha256));
    assert!(net.cached_file(&sha256).is_none());
    assert_eq!(
        net.download_error(0, &sha256).as_deref(),
        Some(error.as_str())
    );
    assert!(!has_staging_file(&cache));

    drop(net);
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn storing_chats_and_avatar_updates_queue_downloads() {
    let cache = std::env::temp_dir().join(format!("tamuco-cache-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cache).unwrap();
    let net = test_net_with_cache(cache.clone());

    let chat_uuid = Uuid::new_v4();
    let member_uuid = Uuid::new_v4();
    let chat_avatar = "a".repeat(64);
    let member_avatar = "b".repeat(64);

    let mut chat = chat_row(chat_uuid, "A");
    chat.avatar_sha256 = Some(chat_avatar.clone());
    chat.members = vec![ClientChatMember {
        uuid: member_uuid,
        permissions: Default::default(),
        username: None,
        nickname: None,
        avatar_sha256: None,
    }]
    .into_boxed_slice();
    net.store_chats(0, vec![chat]);

    assert!(net.download_pending(0));
    assert_eq!(net.downloads.lock().unwrap().len(), 1);

    net.update_member_avatar(0, chat_uuid, member_uuid, Some(member_avatar.clone()));
    assert_eq!(
        net.chats(0)[0].members[0].avatar_sha256.as_deref(),
        Some(member_avatar.as_str())
    );
    assert_eq!(net.downloads.lock().unwrap().len(), 2);

    net.update_member_username(0, chat_uuid, member_uuid, Some("handle".to_string()));
    net.update_member_nickname(0, chat_uuid, member_uuid, "Display".to_string());
    let member = &net.chats(0)[0].members[0];
    assert_eq!(member.username.as_deref(), Some("handle"));
    assert_eq!(member.nickname.as_deref(), Some("Display"));

    drop(net);
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn second_chat_create_queue_is_rejected() {
    let net = test_net();
    let request = ChatCreateRequest {
        name: "chat".into(),
        unique_name: None,
        description: None,
        avatar_sha256: None,
        members: Vec::new(),
    };
    assert!(net.queue_chat_create(0, request.clone()));
    assert!(!net.queue_chat_create(0, request.clone()));
    assert!(net.pending_chat_create(0));
}

#[test]
fn chat_create_retries_until_finish() {
    let net = test_net();
    let request = ChatCreateRequest {
        name: "chat".into(),
        unique_name: None,
        description: None,
        avatar_sha256: None,
        members: Vec::new(),
    };
    net.queue_chat_create(0, request.clone());
    let now = Instant::now();

    // First attempt is due immediately.
    assert!(net.chat_create_to_send(0, now).is_some());
    // The next attempt is pushed into the future.
    assert!(net.chat_create_to_send(0, now).is_none());

    // A success clears the whole queue.
    net.finish_chat_create(0);
    assert!(!net.pending_chat_create(0));
    assert!(net.chat_create_error(0).is_none());
}

#[test]
fn full_chat_list_removes_chats_the_server_no_longer_has() {
    let cache = std::env::temp_dir().join(format!("tamuco-reconcile-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cache).unwrap();
    let server = ServerConfig {
        name: "test".to_string(),
        host: "127.0.0.1".to_string(),
        port: 1234,
        ..Default::default()
    };
    let net = test_net_with_cache(cache.clone());
    net.configs.lock().unwrap().push(server);

    let kept = Uuid::new_v4();
    let stale = Uuid::new_v4();
    net.store_chats(0, vec![chat_row(kept, "Kept"), chat_row(stale, "Stale")]);
    net.store_message(0, message(stale, 10));
    net.ensure_history(0, stale);
    assert_eq!(net.messages(0, stale).len(), 1);
    assert!(net.last_message(0, stale).is_some());
    assert!(net.next_history_request(0).is_some());

    let stale_file = net
        .server_cache_dir(0)
        .expect("configured server has a cache dir")
        .join(format!("{stale}.bin"));
    assert!(stale_file.exists(), "the history file was persisted");

    // A full list without the cached chat is authoritative.
    net.store_chats(0, vec![chat_row(kept, "Kept")]);

    assert_eq!(net.chats(0).len(), 1);
    assert_eq!(net.chats(0)[0].uuid, kept);
    assert!(net.messages(0, stale).is_empty());
    assert!(net.last_message(0, stale).is_none());
    assert_eq!(net.history_status(0, stale), ChatHistoryStatus::default());
    assert!(
        net.next_history_request(0).is_none(),
        "queued history requests for a removed chat are dropped"
    );
    assert!(!stale_file.exists(), "the stale history file is deleted");

    drop(net);
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn empty_chat_list_clears_every_non_pending_chat() {
    let net = test_net();
    let chat = Uuid::new_v4();
    net.store_chats(0, vec![chat_row(chat, "A")]);
    assert_eq!(net.chats(0).len(), 1);

    net.store_chats(0, Vec::new());
    assert!(net.chats(0).is_empty());
}

#[test]
fn pending_chat_create_survives_a_list_fetched_before_the_echo() {
    let net = test_net();
    let fresh = Uuid::new_v4();
    let stale = Uuid::new_v4();
    assert!(net.queue_chat_create(0, chat_create_request("Fresh")));

    // The cached list holds an unrelated chat that no longer exists plus the
    // chat whose creation is still outstanding.
    net.store_chats(0, vec![chat_row(stale, "Stale")]);
    net.store_chat(0, chat_row(fresh, "Fresh"));
    assert_eq!(net.chats(0).len(), 2);

    // The list was produced before the create committed: the pending chat
    // stays, while the unrelated stale chat is still reconciled away.
    net.store_chats(0, Vec::new());
    assert_eq!(net.chats(0).len(), 1);
    assert_eq!(net.chats(0)[0].uuid, fresh);

    // Once the create is finished (echo applied), the next full list is
    // authoritative again and drops the chat.
    net.finish_chat_create(0);
    net.store_chats(0, Vec::new());
    assert!(net.chats(0).is_empty());
}

#[test]
fn shared_cache_blobs_survive_chat_reconciliation() {
    use super::cache::sharded_path;

    let cache = std::env::temp_dir().join(format!("tamuco-shared-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&cache).unwrap();
    let net = test_net_with_cache(cache.clone());

    let shared = "ab".to_string() + &"7".repeat(62);
    let blob = sharded_path(&cache, &shared);
    std::fs::create_dir_all(blob.parent().unwrap()).unwrap();
    std::fs::write(&blob, b"shared bytes").unwrap();

    let mut kept = chat_row(Uuid::new_v4(), "Kept");
    kept.avatar_sha256 = Some(shared.clone());
    let mut stale = chat_row(Uuid::new_v4(), "Stale");
    stale.avatar_sha256 = Some(shared.clone());
    net.store_chats(0, vec![kept.clone(), stale]);
    assert!(blob.exists());

    // The removed chat references the same digest as the kept one; the blob
    // must stay because it is shared cache, not per-chat state.
    net.store_chats(0, vec![kept]);
    assert_eq!(net.chats(0).len(), 1);
    assert!(blob.exists(), "a shared attachment blob must survive");
    assert_eq!(std::fs::read(&blob).unwrap(), b"shared bytes");

    drop(net);
    let _ = std::fs::remove_dir_all(cache);
}

#[test]
fn plugin_pushes_are_capped_and_drained() {
    let net = test_net();
    for i in 0..(PLUGIN_PUSH_LIMIT + 5) {
        net.store_plugin_push(0, 7, (i as u64).to_le_bytes().to_vec());
    }

    let pushes = net.take_plugin_pushes();
    assert_eq!(pushes.len(), PLUGIN_PUSH_LIMIT);
    assert_eq!(pushes[0].server_index, 0);
    assert_eq!(pushes[0].plugin_id, 7);
    // The oldest pushes were dropped.
    assert_eq!(pushes[0].payload, 5u64.to_le_bytes());
    assert_eq!(
        pushes.last().unwrap().payload,
        ((PLUGIN_PUSH_LIMIT + 4) as u64).to_le_bytes()
    );
    assert!(net.take_plugin_pushes().is_empty());
}

#[test]
fn plugin_adverts_required_and_installed_are_stored_per_server() {
    use crate::protocol::plugin::PluginAdvert;

    let net = test_net();
    let advert = PluginAdvert::new(3, "demo", true);
    net.store_plugin_adverts(0, 1, vec![advert.clone()], vec![3]);

    let stored = net.plugin_adverts(0).expect("adverts are stored");
    assert_eq!(stored.api, 1);
    assert_eq!(stored.plugins, vec![advert]);
    assert_eq!(stored.required, vec![3]);
    assert!(net.plugin_adverts(1).is_none());

    net.store_plugin_required(0, vec![9]);
    assert_eq!(net.plugin_required(0), vec![9]);
    assert!(net.plugin_required(1).is_empty());

    net.set_installed_plugins(vec![1, 2]);
    assert_eq!(net.installed_plugins(), vec![1, 2]);
}

#[test]
fn chat_updates_are_queued_once_per_chat_and_retry() {
    let net = test_net();
    let chat = Uuid::new_v4();
    let request = ChatUpdateRequest::Profile {
        name: "renamed".to_string(),
        description: Some("description".to_string()),
        avatar_sha256: None,
    };

    assert!(net.queue_chat_update(0, chat, request.clone()));
    assert!(!net.queue_chat_update(0, chat, request));
    assert!(net.pending_chat_update(0, chat));
    assert!(net.chat_update_error(0, chat).is_none());

    let now = Instant::now();
    let due = net
        .chat_update_to_send(0, now)
        .expect("first attempt is due");
    assert_eq!(due.0, chat);
    // The next attempt is pushed into the future.
    assert!(net.chat_update_to_send(0, now).is_none());

    net.finish_chat_update(0, chat);
    assert!(!net.pending_chat_update(0, chat));
}

#[test]
fn failed_chat_update_keeps_the_reason_until_cleared() {
    let net = test_net();
    let chat = Uuid::new_v4();
    assert!(net.queue_chat_update(0, chat, ChatUpdateRequest::RemoveMember(Uuid::new_v4()),));

    net.fail_chat_update(0, chat, "missing permission KickChatMember".to_string());
    assert!(!net.pending_chat_update(0, chat));
    assert_eq!(
        net.chat_update_error(0, chat).as_deref(),
        Some("missing permission KickChatMember")
    );
    net.clear_chat_update_error(0, chat);
    assert!(net.chat_update_error(0, chat).is_none());
}

#[test]
fn chat_subtitle_is_reused_until_the_preview_changes() {
    let net = test_net();
    let chat = Uuid::new_v4();

    // A chat without a preview message shows the empty subtitle.
    let empty = net.chat_subtitle(Some(0), chat);
    assert_eq!(&*empty, "Нет сообщений");

    // Without a server index the preview is not consulted at all, so the
    // server-0 preview cached below must not leak into that answer.
    net.store_preview(0, message(chat, 100));
    let no_server = net.chat_subtitle(None, chat);
    assert_eq!(&*no_server, "Нет сообщений");
    assert!(
        Arc::ptr_eq(&no_server, &empty),
        "the empty subtitle must be shared, not rebuilt"
    );

    // With a preview the subtitle is `author: preview`.
    let text = net.chat_subtitle(Some(0), chat);
    assert_eq!(&*text, "tester: hello");

    // Asking again with the same stored preview reuses the cached text.
    let cached = net.chat_subtitle(Some(0), chat);
    assert_eq!(&*cached, "tester: hello");
    assert!(
        Arc::ptr_eq(&text, &cached),
        "an unchanged preview rebuilt the subtitle"
    );

    // Another server index has no preview of its own.
    assert_eq!(&*net.chat_subtitle(Some(1), chat), "Нет сообщений");

    // Replacing the stored message with an equal but freshly allocated copy
    // recomputes the text, so a new `Arc` never reuses the stale string.
    net.store_preview(0, message(chat, 100));
    let recomputed = net.chat_subtitle(Some(0), chat);
    assert_eq!(&*recomputed, "tester: hello");
    assert!(
        !Arc::ptr_eq(&text, &recomputed),
        "a replaced message reused the stale subtitle"
    );

    // A newer preview changes the subtitle.
    let mut newer = message(chat, 200);
    newer.content = Arc::new(SizedContent {
        text: "second".to_string(),
    });
    net.store_preview(0, newer);
    let updated = net.chat_subtitle(Some(0), chat);
    assert_eq!(&*updated, "tester: second");
    assert!(!Arc::ptr_eq(&recomputed, &updated));

    // A chat listed without messages drops back to the empty subtitle.
    net.store_previews(
        0,
        vec![ChatPreview {
            chat,
            message: None,
        }],
    );
    let cleared = net.chat_subtitle(Some(0), chat);
    assert_eq!(&*cleared, "Нет сообщений");
    assert!(Arc::ptr_eq(&cleared, &empty));
}

#[test]
fn upload_states_are_exclusive_across_the_animation_inputs() {
    // `sync_upload_animations` reads progress first, then the stored flag,
    // then the error. That order is only safe while at most one of the three
    // describes a file; this walks each transition to confirm it.
    let path = std::env::temp_dir().join(format!("tamuco-upload-state-{}", Uuid::new_v4()));
    let size = FILE_CHUNK_SIZE + 5;
    std::fs::write(&path, vec![4u8; size]).unwrap();
    let sha256 = "d".repeat(SHA256_HEX_LEN);
    let net = test_net();

    let state = |net: &NetState| {
        (
            net.upload_progress(0, &sha256),
            net.is_uploaded(0, &sha256),
            net.upload_error(0, &sha256),
        )
    };

    // Never queued: no progress, not stored, no error.
    assert_eq!(state(&net), (None, false, None));

    // Queued: progress exists and nothing else claims the file.
    assert!(net.queue_upload(0, path.clone(), sha256.clone()));
    assert_eq!(state(&net), (Some(0.0), false, None));
    assert_eq!(
        net.upload_progress(1, &sha256),
        None,
        "progress leaked across servers"
    );

    // Failed: the job is gone, the error stays, the digest is not stored.
    fail_upload(&net, 0, &sha256, "denied");
    assert_eq!(state(&net), (None, false, Some("denied".to_string())));
    assert_eq!(net.upload_error(1, &sha256), None);

    // Re-queuing clears the error and starts over at zero.
    assert!(net.queue_upload(0, path.clone(), sha256.clone()));
    assert_eq!(state(&net), (Some(0.0), false, None));

    // Stored: the job is gone and the digest is flagged as uploaded.
    net.advance_upload(0, &sha256, size as u64);
    assert_eq!(state(&net), (None, true, None));

    // A stored digest is not queued again.
    assert!(net.queue_upload(0, path.clone(), sha256.clone()));
    assert_eq!(state(&net), (None, true, None));

    let _ = std::fs::remove_file(path);
}
