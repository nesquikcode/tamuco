//! Tests for the data module: state logic, persistence and legacy upgrades.

use super::persisted::{
    AvatarPersistedChat, AvatarPersistedUser, AvatarServerChat, AvatarServerChatMember,
    AvatarServerData, LegacyPersistedChat, LegacyPersistedUser, LegacyServerChat,
    LegacyServerChatMember, LegacyServerData, ServerData,
};
use super::*;

use uuid::Uuid;

use crate::protocol::MAX_MESSAGE_ATTACHMENTS;
use crate::protocol::chat::{
    Attachments, ChatPermissions, ClientChatMember, ServerChat, ServerChatMember, ServerUser,
    SizedContent, UuidPair,
};
use crate::protocol::packets::CreateChatFailedReason;
use crate::server::crypto::{self, MasterKey};

fn test_master_key() -> MasterKey {
    MasterKey::from_bytes([0x42; 32])
}

fn test_user(real_uuid: Uuid, virtual_uuid: Uuid, username: &str) -> ServerUser {
    ServerUser {
        uuids: UuidPair {
            real_uuid,
            virtual_uuid,
        },
        pubkey: Box::new([]),
        secret_hash: String::new(),
        username: Some(username.to_string()),
        nickname: Some(username.to_string()),
        avatar_sha256: None,
        last_username_change: None,
    }
}

fn vars_with_chat() -> (ServerVars, Uuid, Uuid) {
    let chat_uuid = Uuid::new_v4();
    let real_uuid = Uuid::new_v4();
    let virtual_uuid = Uuid::new_v4();

    let mut vars = ServerVars::new();
    vars.users
        .insert(real_uuid, test_user(real_uuid, virtual_uuid, "tester"));
    vars.chats.insert(
        chat_uuid,
        ServerChat {
            uuid: chat_uuid,
            name: "chat".to_string(),
            unique_name: Some("chat".to_string()),
            description: None,
            avatar_sha256: None,
            members: Box::new([ServerChatMember::new_admin(
                UuidPair {
                    real_uuid,
                    virtual_uuid,
                },
                Some("tester".to_string()),
                Some("tester".to_string()),
                None,
            )]),
        },
    );

    (vars, chat_uuid, real_uuid)
}

fn content(text: &str) -> SizedContent {
    SizedContent {
        text: text.to_string(),
    }
}

fn send(
    vars: &mut ServerVars,
    author: Uuid,
    chat: Uuid,
    client_msg_id: Uuid,
    text: &str,
) -> AcceptedMessage {
    vars.accept_message(
        author,
        chat,
        client_msg_id,
        content(text),
        Vec::new(),
        Vec::new(),
    )
    .expect("message should be accepted")
}

#[test]
fn sent_at_is_strictly_increasing_per_chat() {
    let (mut vars, chat, author) = vars_with_chat();

    let first = send(&mut vars, author, chat, Uuid::new_v4(), "first");
    let second = send(&mut vars, author, chat, Uuid::new_v4(), "second");

    assert!(second.message.sent_at > first.message.sent_at);
    assert_eq!(vars.messages.get(&chat).unwrap().len(), 2);
}

#[test]
fn unnamed_author_is_left_empty_for_the_client_uuid_fallback() {
    let (mut vars, chat, author) = vars_with_chat();
    let user = vars.users.get_mut(&author).unwrap();
    user.nickname = None;
    user.username = None;

    let message = send(&mut vars, author, chat, Uuid::new_v4(), "hello");

    assert!(message.message.author.text.is_empty());
}

#[test]
fn attachment_only_message_is_accepted() {
    let (mut vars, chat, author) = vars_with_chat();
    let files_dir = std::env::temp_dir().join(format!("tamuco-files-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&files_dir).unwrap();
    vars.files_dir = files_dir.clone();
    let sha256 = "a".repeat(64);
    std::fs::write(files_dir.join(&sha256), b"hello world!").unwrap();

    let accepted = vars
        .accept_message(
            author,
            chat,
            Uuid::new_v4(),
            content(""),
            Vec::new(),
            vec![Attachments::File {
                file_sha256: sha256,
                name: "notes.txt".to_string(),
                size: 12,
            }],
        )
        .expect("a message may contain only attachments");

    assert!(accepted.message.content.text.is_empty());
    assert_eq!(accepted.message.attachments.len(), 1);

    let _ = std::fs::remove_dir_all(files_dir);
}

#[test]
fn attachment_message_is_rejected_when_its_file_is_missing() {
    let (mut vars, chat, author) = vars_with_chat();
    let files_dir = std::env::temp_dir().join(format!("tamuco-files-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&files_dir).unwrap();
    vars.files_dir = files_dir.clone();

    let result = vars.accept_message(
        author,
        chat,
        Uuid::new_v4(),
        content(""),
        Vec::new(),
        vec![Attachments::File {
            file_sha256: "b".repeat(64),
            name: "missing.bin".to_string(),
            size: 4,
        }],
    );

    assert!(result.is_err());
    assert!(vars.messages.get(&chat).is_none());

    let _ = std::fs::remove_dir_all(files_dir);
}

#[test]
fn attachment_message_is_rejected_when_its_declared_size_is_wrong() {
    let (mut vars, chat, author) = vars_with_chat();
    let files_dir = std::env::temp_dir().join(format!("tamuco-files-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&files_dir).unwrap();
    vars.files_dir = files_dir.clone();
    let sha256 = "c".repeat(64);
    std::fs::write(files_dir.join(&sha256), b"hello world!").unwrap();

    let result = vars.accept_message(
        author,
        chat,
        Uuid::new_v4(),
        content(""),
        Vec::new(),
        vec![Attachments::File {
            file_sha256: sha256,
            name: "notes.txt".to_string(),
            size: 99,
        }],
    );

    assert!(result.is_err());
    assert!(vars.messages.get(&chat).is_none());

    let _ = std::fs::remove_dir_all(files_dir);
}

#[test]
fn message_with_too_many_attachments_is_rejected() {
    let (mut vars, chat, author) = vars_with_chat();
    let attachments = (0..=MAX_MESSAGE_ATTACHMENTS)
        .map(|_| Attachments::PhotoUrl {
            url: String::new(),
            preview: [0; 4096],
            preview_width: 0,
            preview_height: 0,
        })
        .collect::<Vec<_>>();

    let result = vars.accept_message(
        author,
        chat,
        Uuid::new_v4(),
        content(""),
        Vec::new(),
        attachments,
    );

    assert!(result.is_err());
    assert!(vars.messages.get(&chat).is_none());
}

#[test]
fn empty_message_without_attachments_is_rejected() {
    let (mut vars, chat, author) = vars_with_chat();

    let result = vars.accept_message(
        author,
        chat,
        Uuid::new_v4(),
        content(""),
        Vec::new(),
        Vec::new(),
    );

    assert!(result.is_err());
}

#[test]
fn duplicate_client_msg_id_is_not_stored_twice() {
    let (mut vars, chat, author) = vars_with_chat();
    let client_msg_id = Uuid::new_v4();

    let first = send(&mut vars, author, chat, client_msg_id, "hello");
    let retry = send(&mut vars, author, chat, client_msg_id, "hello");

    assert!(!first.duplicate);
    assert!(retry.duplicate);
    assert_eq!(first.message.sent_at, retry.message.sent_at);
    assert_eq!(vars.messages.get(&chat).unwrap().len(), 1);
}

#[test]
fn nickname_update_reaches_every_chat_member_with_per_viewer_uuid() {
    let (mut vars, chat, real_uuid) = vars_with_chat();
    let virtual_uuid = vars.users[&real_uuid].uuids.virtual_uuid;

    let other_real = Uuid::new_v4();
    let other_virtual = Uuid::new_v4();
    vars.users
        .insert(other_real, test_user(other_real, other_virtual, "other"));

    let chat_ref = vars.chats.get_mut(&chat).unwrap();
    let mut members = chat_ref.members.to_vec();
    members.push(ServerChatMember::new_member(
        UuidPair {
            real_uuid: other_real,
            virtual_uuid: other_virtual,
        },
        Some("other".to_string()),
        Some("other".to_string()),
        None,
    ));
    chat_ref.members = members.into_boxed_slice();

    let updates = vars.update_nickname(real_uuid, "  new name  ");
    assert_eq!(updates.len(), 2);

    let own = updates
        .iter()
        .find(|update| update.recipient == real_uuid)
        .unwrap();
    assert_eq!(own.chat, chat);
    assert_eq!(own.uuid, real_uuid);
    assert_eq!(own.nickname, "new name");

    let other = updates
        .iter()
        .find(|update| update.recipient == other_real)
        .unwrap();
    assert_eq!(other.chat, chat);
    assert_eq!(other.uuid, virtual_uuid);
    assert_eq!(other.nickname, "new name");

    assert_eq!(vars.users[&real_uuid].nickname.as_deref(), Some("new name"));
    let member = vars.chats[&chat]
        .members
        .iter()
        .find(|member| member.uuids.real_uuid == real_uuid)
        .unwrap();
    assert_eq!(member.nickname.as_deref(), Some("new name"));

    // The same nickname is a no-op, so clients are not spammed.
    assert!(vars.update_nickname(real_uuid, "new name").is_empty());
}

#[test]
fn rejects_message_from_non_member() {
    let (mut vars, chat, _author) = vars_with_chat();

    let result = vars.accept_message(
        Uuid::new_v4(),
        chat,
        Uuid::new_v4(),
        content("hello"),
        Vec::new(),
        Vec::new(),
    );

    assert!(result.is_err());
    assert!(vars.messages.get(&chat).is_none());
}

#[test]
fn create_chat_makes_creator_admin_and_ignores_client_fields() {
    let (mut vars, _chat, creator) = vars_with_chat();
    let other_real = Uuid::new_v4();
    let other_virtual = Uuid::new_v4();
    vars.users
        .insert(other_real, test_user(other_real, other_virtual, "other"));

    let requested = ClientChatMember {
        uuid: other_virtual,
        permissions: [ChatPermissions::ChangeUserPermissions]
            .into_iter()
            .collect(),
        username: Some("forged".to_string()),
        nickname: Some("forged".to_string()),
        avatar_sha256: None,
    };

    let chat = vars
        .create_chat(
            creator,
            "  New chat  ".to_string(),
            Some("new-chat".to_string()),
            Some("  description  ".to_string()),
            None,
            &[requested],
        )
        .expect("chat should be created");

    assert_eq!(chat.name, "New chat");
    assert_eq!(chat.description.as_deref(), Some("description"));
    assert_eq!(chat.members.len(), 2);

    let creator_member = &chat.members[0];
    assert_eq!(creator_member.uuids.real_uuid, creator);
    assert!(
        creator_member
            .permissions
            .contains(&ChatPermissions::ChangeUserPermissions)
    );

    let other_member = &chat.members[1];
    assert_eq!(other_member.uuids.real_uuid, other_real);
    assert_eq!(other_member.username.as_deref(), Some("other"));
    assert!(
        !other_member
            .permissions
            .contains(&ChatPermissions::ChangeUserPermissions)
    );

    let view = chat.to_client(creator).expect("creator is a member");
    assert_eq!(view.members[0].uuid, creator);
    assert_eq!(view.members[1].uuid, other_virtual);
}

#[test]
fn create_chat_rejects_duplicate_unique_name_case_insensitively() {
    let (mut vars, _chat, creator) = vars_with_chat();

    let result = vars.create_chat(
        creator,
        "Another chat".to_string(),
        Some("CHAT".to_string()),
        None,
        None,
        &[],
    );

    assert_eq!(
        result.unwrap_err(),
        CreateChatFailedReason::UniqueNameAlreadyExist
    );
    assert_eq!(vars.chats.len(), 1);
}

#[test]
fn create_chat_rejects_unknown_member() {
    let (mut vars, _chat, creator) = vars_with_chat();
    let requested = ClientChatMember {
        uuid: Uuid::new_v4(),
        permissions: Default::default(),
        username: None,
        nickname: None,
        avatar_sha256: None,
    };

    let result = vars.create_chat(
        creator,
        "Another chat".to_string(),
        None,
        None,
        None,
        &[requested],
    );

    assert!(matches!(
        result,
        Err(CreateChatFailedReason::InvalidRequest { .. })
    ));
    assert_eq!(vars.chats.len(), 1);
}

#[test]
fn avatar_update_reaches_every_chat_member_with_per_viewer_uuid() {
    let (mut vars, chat, real_uuid) = vars_with_chat();
    let virtual_uuid = vars.users[&real_uuid].uuids.virtual_uuid;
    let other_real = Uuid::new_v4();
    let other_virtual = Uuid::new_v4();
    vars.users
        .insert(other_real, test_user(other_real, other_virtual, "other"));

    let chat_ref = vars.chats.get_mut(&chat).unwrap();
    let mut members = chat_ref.members.to_vec();
    members.push(ServerChatMember::new_member(
        UuidPair {
            real_uuid: other_real,
            virtual_uuid: other_virtual,
        },
        Some("other".to_string()),
        Some("other".to_string()),
        None,
    ));
    chat_ref.members = members.into_boxed_slice();

    let avatar = "a".repeat(64);
    let updates = vars.update_avatar(real_uuid, Some(avatar.clone()));
    assert_eq!(updates.len(), 2);

    let own = updates
        .iter()
        .find(|update| update.recipient == real_uuid)
        .unwrap();
    assert_eq!(own.chat, chat);
    assert_eq!(own.uuid, real_uuid);
    assert_eq!(own.avatar_sha256.as_deref(), Some(avatar.as_str()));

    let other = updates
        .iter()
        .find(|update| update.recipient == other_real)
        .unwrap();
    assert_eq!(other.chat, chat);
    assert_eq!(other.uuid, virtual_uuid);
    assert_eq!(other.avatar_sha256.as_deref(), Some(avatar.as_str()));

    assert_eq!(
        vars.users[&real_uuid].avatar_sha256.as_deref(),
        Some(avatar.as_str())
    );
    let member = vars.chats[&chat]
        .members
        .iter()
        .find(|member| member.uuids.real_uuid == real_uuid)
        .unwrap();
    assert_eq!(member.avatar_sha256.as_deref(), Some(avatar.as_str()));

    // The same digest is a no-op, so clients are not spammed.
    assert!(vars.update_avatar(real_uuid, Some(avatar)).is_empty());

    // Clearing the avatar reaches the members as `None`.
    let updates = vars.update_avatar(real_uuid, None);
    assert_eq!(updates.len(), 2);
    assert!(updates.iter().all(|update| update.avatar_sha256.is_none()));
}

#[test]
fn username_update_is_separate_from_nickname_and_reaches_members() {
    let (mut vars, chat, real_uuid) = vars_with_chat();
    let virtual_uuid = vars.users[&real_uuid].uuids.virtual_uuid;
    let other_real = Uuid::new_v4();
    let other_virtual = Uuid::new_v4();
    vars.users
        .insert(other_real, test_user(other_real, other_virtual, "other"));

    let chat_ref = vars.chats.get_mut(&chat).unwrap();
    let mut members = chat_ref.members.to_vec();
    members.push(ServerChatMember::new_member(
        UuidPair {
            real_uuid: other_real,
            virtual_uuid: other_virtual,
        },
        Some("other".to_string()),
        Some("other".to_string()),
        None,
    ));
    chat_ref.members = members.into_boxed_slice();

    let updates = vars.update_username(real_uuid, Some("New.Handle".to_string()));
    assert_eq!(updates.len(), 2);

    let own = updates
        .iter()
        .find(|update| update.recipient == real_uuid)
        .unwrap();
    assert_eq!(own.chat, chat);
    assert_eq!(own.uuid, real_uuid);
    assert_eq!(own.username.as_deref(), Some("New.Handle"));

    let other = updates
        .iter()
        .find(|update| update.recipient == other_real)
        .unwrap();
    assert_eq!(other.chat, chat);
    assert_eq!(other.uuid, virtual_uuid);
    assert_eq!(other.username.as_deref(), Some("New.Handle"));

    // The display nickname is untouched by a handle change.
    assert_eq!(vars.users[&real_uuid].nickname.as_deref(), Some("tester"));
    assert_eq!(
        vars.users[&real_uuid].username.as_deref(),
        Some("New.Handle")
    );
    let member = vars.chats[&chat]
        .members
        .iter()
        .find(|member| member.uuids.real_uuid == real_uuid)
        .unwrap();
    assert_eq!(member.username.as_deref(), Some("New.Handle"));
    assert_eq!(member.nickname.as_deref(), Some("tester"));

    // Uniqueness is case-insensitive and ignores the owner itself.
    assert!(vars.username_taken(other_real, "new.handle"));
    assert!(!vars.username_taken(real_uuid, "NEW.HANDLE"));

    // Clearing the handle produces `None` updates and keeps the nickname.
    let updates = vars.update_username(real_uuid, None);
    assert_eq!(updates.len(), 2);
    assert!(updates.iter().all(|update| update.username.is_none()));
    assert_eq!(vars.users[&real_uuid].username, None);
    assert_eq!(vars.users[&real_uuid].nickname.as_deref(), Some("tester"));
}

#[test]
fn create_chat_requires_stored_avatar_file_and_copies_member_avatars() {
    let (mut vars, _chat, creator) = vars_with_chat();
    let files_dir = std::env::temp_dir().join(format!("tamuco-files-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&files_dir).unwrap();
    vars.files_dir = files_dir.clone();
    let member_avatar = "e".repeat(64);
    vars.users.get_mut(&creator).unwrap().avatar_sha256 = Some(member_avatar.clone());

    let avatar = "b".repeat(64);
    let missing = vars
        .create_chat(
            creator,
            "Avatar chat".to_string(),
            None,
            None,
            Some(avatar.clone()),
            &[],
        )
        .unwrap_err();
    assert!(matches!(
        missing,
        CreateChatFailedReason::InvalidRequest { .. }
    ));

    std::fs::write(files_dir.join(&avatar), b"avatar").unwrap();
    let chat = vars
        .create_chat(
            creator,
            "Avatar chat".to_string(),
            None,
            None,
            Some(avatar.clone()),
            &[],
        )
        .expect("stored avatar should be accepted");

    assert_eq!(chat.avatar_sha256.as_deref(), Some(avatar.as_str()));
    assert_eq!(
        chat.members[0].avatar_sha256.as_deref(),
        Some(member_avatar.as_str())
    );

    let _ = std::fs::remove_file(files_dir.join(&avatar));
    let _ = std::fs::remove_dir_all(files_dir);
}

#[test]
fn legacy_data_without_avatars_still_loads() {
    let path = std::env::temp_dir().join(format!("tamuco-legacy-{}.bin", Uuid::new_v4()));
    let real_uuid = Uuid::new_v4();
    let chat_uuid = Uuid::new_v4();

    let legacy = LegacyServerData {
        chats: vec![LegacyPersistedChat {
            chat: LegacyServerChat {
                uuid: chat_uuid,
                name: "old chat".to_string(),
                unique_name: None,
                description: None,
                avatar_sha256: None,
                members: vec![LegacyServerChatMember {
                    uuids: UuidPair {
                        real_uuid,
                        virtual_uuid: real_uuid,
                    },
                    permissions: Default::default(),
                    username: Some("old".to_string()),
                }]
                .into_boxed_slice(),
            },
            messages: Vec::new(),
        }],
        users: vec![LegacyPersistedUser {
            uuids: UuidPair {
                real_uuid,
                virtual_uuid: real_uuid,
            },
            pubkey: Vec::new(),
            secret_hash: String::new(),
            username: Some("old".to_string()),
            last_username_change_ms: None,
        }],
    };
    let raw = postcard::to_extend(&legacy, Vec::<u8>::new()).unwrap();
    std::fs::write(&path, raw).unwrap();

    let loaded = ServerVars::load_or_create(Some(path.clone()), Some(test_master_key())).unwrap();
    assert_eq!(loaded.chats.len(), 1);
    assert_eq!(loaded.users.len(), 1);
    assert_eq!(loaded.users[&real_uuid].avatar_sha256, None);
    assert_eq!(loaded.users[&real_uuid].nickname.as_deref(), Some("old"));
    assert!(loaded.users[&real_uuid].username.is_none());
    assert_eq!(loaded.chats[&chat_uuid].members[0].avatar_sha256, None);
    assert_eq!(
        loaded.chats[&chat_uuid].members[0].nickname.as_deref(),
        Some("old")
    );

    let _ = std::fs::remove_file(path);
}

#[test]
fn avatar_layout_data_loads_usernames_as_nicknames() {
    let path = std::env::temp_dir().join(format!("tamuco-avatars-{}.bin", Uuid::new_v4()));
    let real_uuid = Uuid::new_v4();
    let chat_uuid = Uuid::new_v4();
    let avatar = "d".repeat(64);

    let avatar_data = AvatarServerData {
        chats: vec![AvatarPersistedChat {
            chat: AvatarServerChat {
                uuid: chat_uuid,
                name: "old chat".to_string(),
                unique_name: None,
                description: None,
                avatar_sha256: None,
                members: vec![AvatarServerChatMember {
                    uuids: UuidPair {
                        real_uuid,
                        virtual_uuid: real_uuid,
                    },
                    permissions: Default::default(),
                    username: Some("old display name".to_string()),
                    avatar_sha256: Some(avatar.clone()),
                }]
                .into_boxed_slice(),
            },
            messages: Vec::new(),
        }],
        users: vec![AvatarPersistedUser {
            uuids: UuidPair {
                real_uuid,
                virtual_uuid: real_uuid,
            },
            pubkey: Vec::new(),
            secret_hash: String::new(),
            username: Some("old display name".to_string()),
            last_username_change_ms: None,
            avatar_sha256: Some(avatar.clone()),
        }],
    };
    let raw = postcard::to_extend(&avatar_data, Vec::<u8>::new()).unwrap();
    std::fs::write(&path, raw).unwrap();

    let loaded = ServerVars::load_or_create(Some(path.clone()), Some(test_master_key())).unwrap();
    let user = &loaded.users[&real_uuid];
    assert_eq!(user.nickname.as_deref(), Some("old display name"));
    assert!(user.username.is_none());
    assert_eq!(user.avatar_sha256.as_deref(), Some(avatar.as_str()));

    let member = &loaded.chats[&chat_uuid].members[0];
    assert_eq!(member.nickname.as_deref(), Some("old display name"));
    assert!(member.username.is_none());
    assert_eq!(member.avatar_sha256.as_deref(), Some(avatar.as_str()));

    let _ = std::fs::remove_file(path);
}

#[test]
fn state_roundtrips_through_postcard_file() {
    let path = std::env::temp_dir().join(format!("tamuco-data-{}.bin", Uuid::new_v4()));
    let mut vars = ServerVars::load_or_create(Some(path.clone()), Some(test_master_key())).unwrap();

    let real_uuid = Uuid::new_v4();
    let virtual_uuid = Uuid::new_v4();
    vars.users
        .insert(real_uuid, test_user(real_uuid, virtual_uuid, "tester"));
    let avatar = "c".repeat(64);
    vars.users.get_mut(&real_uuid).unwrap().avatar_sha256 = Some(avatar.clone());

    let chat = vars
        .create_chat(
            real_uuid,
            "Persisted chat".to_string(),
            Some("persisted-chat".to_string()),
            None,
            None,
            &[],
        )
        .expect("chat should be created");

    vars.accept_message(
        real_uuid,
        chat.uuid,
        Uuid::new_v4(),
        content("hello"),
        Vec::new(),
        Vec::new(),
    )
    .expect("message should be accepted");
    vars.update_avatar(real_uuid, Some(avatar.clone()));
    vars.save().unwrap();

    let raw = std::fs::read(&path).unwrap();
    assert!(crypto::is_envelope(&raw), "saved state must be encrypted");
    assert!(
        !raw.windows(b"hello".len()).any(|window| window == b"hello"),
        "plaintext message text must not appear in the file"
    );

    let loaded = ServerVars::load_or_create(Some(path.clone()), Some(test_master_key())).unwrap();
    assert_eq!(loaded.chats.len(), 1);
    assert_eq!(loaded.users.len(), 1);
    assert_eq!(
        loaded.users.get(&real_uuid).unwrap().username.as_deref(),
        Some("tester")
    );
    assert_eq!(
        loaded.users.get(&real_uuid).unwrap().nickname.as_deref(),
        Some("tester")
    );
    assert_eq!(
        loaded.users[&real_uuid].avatar_sha256.as_deref(),
        Some(avatar.as_str())
    );
    assert_eq!(
        loaded.chats[&chat.uuid].members[0].avatar_sha256.as_deref(),
        Some(avatar.as_str())
    );
    assert_eq!(loaded.messages.get(&chat.uuid).unwrap().len(), 1);
    assert_eq!(
        loaded.last_sent_at.get(&chat.uuid).copied(),
        Some(loaded.messages[&chat.uuid][0].sent_at)
    );

    let _ = std::fs::remove_file(path);
}

#[test]
fn legacy_plaintext_data_loads_and_is_rewritten_encrypted() {
    let dir = std::env::temp_dir().join(format!("tamuco-legacy-encrypt-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("remuco-server.data");

    let legacy = ServerData {
        chats: Vec::new(),
        users: Vec::new(),
    };
    let plaintext = postcard::to_extend(&legacy, Vec::<u8>::new()).unwrap();
    std::fs::write(&path, &plaintext).unwrap();

    let key = test_master_key();
    let loaded = ServerVars::load_or_create(Some(path.clone()), Some(key.clone())).unwrap();
    assert!(loaded.chats.is_empty());

    let rewritten = std::fs::read(&path).unwrap();
    assert!(
        crypto::is_envelope(&rewritten),
        "a legacy plaintext file must be upgraded on load"
    );
    assert_ne!(rewritten, plaintext);
    assert_eq!(
        crypto::open(key.as_bytes(), &rewritten).unwrap(),
        postcard::to_extend(
            &ServerData {
                chats: Vec::new(),
                users: Vec::new(),
            },
            Vec::<u8>::new()
        )
        .unwrap()
    );

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn wrong_master_key_reports_an_error_instead_of_empty_state() {
    let dir = std::env::temp_dir().join(format!("tamuco-wrong-key-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("remuco-server.data");

    let writer =
        ServerVars::load_or_create(Some(path.clone()), Some(MasterKey::from_bytes([1; 32])))
            .unwrap();
    writer.save().unwrap();

    let result =
        ServerVars::load_or_create(Some(path.clone()), Some(MasterKey::from_bytes([2; 32])));
    let err = result
        .err()
        .expect("wrong key must not load an empty state");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("decrypt"));

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn truncated_envelope_is_rejected() {
    let dir = std::env::temp_dir().join(format!("tamuco-truncated-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("remuco-server.data");

    let key = test_master_key();
    let vars = ServerVars::load_or_create(Some(path.clone()), Some(key.clone())).unwrap();
    vars.save().unwrap();

    let mut raw = std::fs::read(&path).unwrap();
    raw.truncate(crypto::HEADER_LEN + 4);
    std::fs::write(&path, &raw).unwrap();

    let result = ServerVars::load_or_create(Some(path.clone()), Some(key));
    let err = result.err().expect("truncated envelope must be rejected");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn corrupt_envelope_is_rejected() {
    let dir = std::env::temp_dir().join(format!("tamuco-corrupt-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("remuco-server.data");

    let key = test_master_key();
    let vars = ServerVars::load_or_create(Some(path.clone()), Some(key.clone())).unwrap();
    vars.save().unwrap();

    let mut raw = std::fs::read(&path).unwrap();
    let last = raw.len() - 1;
    raw[last] ^= 0x80;
    std::fs::write(&path, &raw).unwrap();

    let result = ServerVars::load_or_create(Some(path.clone()), Some(key));
    assert!(result.is_err());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn persistence_disabled_does_not_need_a_key() {
    let mut vars = ServerVars::load_or_create(None, None).unwrap();
    let real_uuid = Uuid::new_v4();
    vars.users
        .insert(real_uuid, test_user(real_uuid, Uuid::new_v4(), "tester"));

    vars.save().unwrap();
    assert!(vars.master_key().is_none());
}

#[test]
fn a_persistent_state_requires_a_master_key() {
    let path = std::env::temp_dir().join(format!("tamuco-no-key-{}.bin", Uuid::new_v4()));
    let result = ServerVars::load_or_create(Some(path.clone()), None);
    let err = result
        .err()
        .expect("a persistent state must not load without a key");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(!path.exists());
}

fn add_user(vars: &mut ServerVars, username: &str) -> Uuid {
    let real = Uuid::new_v4();
    vars.users
        .insert(real, test_user(real, Uuid::new_v4(), username));
    real
}

fn add_member(vars: &mut ServerVars, chat: Uuid, requester: Uuid, username: &str) {
    let requested = ClientChatMember {
        uuid: Uuid::nil(),
        permissions: Default::default(),
        username: Some(username.to_string()),
        nickname: None,
        avatar_sha256: None,
    };
    vars.add_chat_member(requester, chat, &requested)
        .expect("member should be added");
}

#[test]
fn profile_edits_require_the_matching_permission() {
    let (mut vars, chat, creator) = vars_with_chat();
    let member = add_user(&mut vars, "member");
    add_member(&mut vars, chat, creator, "member");

    // A default member may not rename the chat.
    let err = vars
        .update_chat(member, chat, "renamed".to_string(), None, None)
        .unwrap_err();
    assert!(err.contains("ChangeChatName"), "{err}");

    // Granting only ChangeChatName lets the same edit through.
    vars.set_chat_member_permissions(creator, chat, member, &[ChatPermissions::ChangeChatName])
        .unwrap();
    let updated = vars
        .update_chat(member, chat, "renamed".to_string(), None, None)
        .expect("rename should be allowed");
    assert_eq!(updated.name, "renamed");
}

#[test]
fn members_can_leave_and_admins_can_kick() {
    let (mut vars, chat, creator) = vars_with_chat();
    let member = add_user(&mut vars, "member");
    add_member(&mut vars, chat, creator, "member");
    assert!(vars.chats[&chat].contains_user(member));

    // Leaving needs no Kick permission.
    vars.remove_chat_member(member, chat, member).unwrap();
    assert!(!vars.chats[&chat].contains_user(member));

    // Someone who is not a member can no longer act on the chat.
    let err = vars.remove_chat_member(member, chat, creator).unwrap_err();
    assert!(err.contains("not a chat member"), "{err}");

    add_member(&mut vars, chat, creator, "member");
    vars.remove_chat_member(creator, chat, member).unwrap();
    assert!(!vars.chats[&chat].contains_user(member));
}

#[test]
fn permission_edits_need_the_flag_and_cannot_target_self() {
    let (mut vars, chat, creator) = vars_with_chat();
    let member = add_user(&mut vars, "member");
    add_member(&mut vars, chat, creator, "member");

    let err = vars
        .set_chat_member_permissions(member, chat, creator, &[])
        .unwrap_err();
    assert!(err.contains("ChangeUserPermissions"), "{err}");

    let err = vars
        .set_chat_member_permissions(creator, chat, creator, &[])
        .unwrap_err();
    assert!(err.contains("own permissions"), "{err}");

    let updated = vars
        .set_chat_member_permissions(creator, chat, member, &[ChatPermissions::SendText])
        .expect("admin may change another member");
    let permissions = &updated
        .members
        .iter()
        .find(|entry| entry.uuids.real_uuid == member)
        .expect("member stays in the chat")
        .permissions;
    assert_eq!(permissions.len(), 1);
    assert!(permissions.contains(&ChatPermissions::SendText));
}

#[test]
fn removing_the_last_member_deletes_the_chat_and_its_history() {
    let (mut vars, chat, creator) = vars_with_chat();
    let (updated, removed) = vars.remove_chat_member(creator, chat, creator).unwrap();
    assert!(updated.members.is_empty());
    assert_eq!(removed, creator);
    assert!(!vars.chats.contains_key(&chat));
    assert!(!vars.messages.contains_key(&chat));
}
