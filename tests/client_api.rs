#![cfg(all(feature = "client", feature = "server"))]

use std::sync::{Arc, Mutex};
use std::thread;

use tamuco::logging::logger::{LogLevel, Logger};
use tamuco::protocol::api::{Api, ApiError};
use tamuco::protocol::challenge::server as challenge_server;
use tamuco::protocol::chat::{ServerUser, UuidPair};
use tamuco::protocol::packets::ConnectionAccess;
use tamuco::server::connection::{ServerContext, serve_connection};
use tamuco::server::handlers::hash_recovery_secret;
use tamuco::server::plugins::PluginHost;
use tamuco::server::router::RouterHandle;
use tamuco::server::data::ServerVars;
use uuid::Uuid;

fn context(vars: Arc<Mutex<ServerVars>>, router: RouterHandle) -> ServerContext {
    ServerContext {
        vars,
        router,
        plugins: Arc::new(Mutex::new(PluginHost::empty())),
        logger: Arc::new(Logger::new("test", LogLevel::ERR)),
        challenge: challenge_server::ServerConfig { secret: [7u8; 32] },
        noise_private: [9u8; 32],
        challenge_difficulty: 8,
    }
}

fn serve_once(ctx: ServerContext) -> (u16, thread::JoinHandle<()>) {
    let (port_tx, port_rx) = std::sync::mpsc::channel();

    let handle = thread::spawn(move || {
        smol::block_on(async move {
            let listener = smol::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            port_tx.send(listener.local_addr().unwrap().port()).unwrap();

            let (stream, peer) = listener.accept().await.unwrap();
            serve_connection(stream, peer, ctx).await;
        });
    });

    let port = port_rx.recv().unwrap();
    (port, handle)
}

fn serve_connections(ctx: ServerContext, count: usize) -> (u16, thread::JoinHandle<()>) {
    let (port_tx, port_rx) = std::sync::mpsc::channel();

    let handle = thread::spawn(move || {
        smol::block_on(async move {
            let listener = smol::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            port_tx.send(listener.local_addr().unwrap().port()).unwrap();

            let mut tasks = Vec::with_capacity(count);
            for _ in 0..count {
                let (stream, peer) = listener.accept().await.unwrap();
                tasks.push(smol::spawn(serve_connection(stream, peer, ctx.clone())));
            }
            for task in tasks {
                task.await;
            }
        });
    });

    let port = port_rx.recv().unwrap();
    (port, handle)
}

fn recovery_user(uuid: Uuid) -> ServerUser {
    ServerUser {
        uuids: UuidPair {
            real_uuid: uuid,
            virtual_uuid: uuid,
        },
        pubkey: vec![0u8; 32].into_boxed_slice(),
        secret_hash: hash_recovery_secret("last-chance"),
        username: None,
        nickname: None,
        avatar_sha256: None,
        last_username_change: None,
    }
}

#[test]
fn connect_registers_new_client_and_returns_full_access() {
    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_once(context(Arc::clone(&vars), router));

    let mut api = Api::with_key(uuid, [9u8; 32]);
    let access = api.connect("127.0.0.1", port).unwrap();

    assert_eq!(access, ConnectionAccess::REGISTERING);
    assert_eq!(api.access(), Some(ConnectionAccess::REGISTERING));
    assert_eq!(
        api.set_recovery("last-chance").unwrap(),
        ConnectionAccess::FULL
    );
    assert!(api.is_connected());
    assert_eq!(api.access(), Some(ConnectionAccess::FULL));
    assert!(api.server_metadata().is_some());
    assert!(api.server_static_key().is_some());

    {
        let vars = vars.lock().unwrap();
        let user = vars
            .users
            .get(&uuid)
            .expect("server must bind the first key");
        assert_eq!(user.pubkey.len(), 32);
        assert_ne!(&user.pubkey[..], &[0u8; 32]);
        assert_eq!(user.secret_hash, hash_recovery_secret("last-chance"));
    }

    api.disconnect();
    server.join().unwrap();
}

#[test]
fn recovery_send_rebinds_key_after_encrypted_key_recovery() {
    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    vars.lock().unwrap().users.insert(uuid, recovery_user(uuid));

    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_once(context(Arc::clone(&vars), router));

    let mut api = Api::with_key(uuid, [4u8; 32]);
    assert_eq!(
        api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::RECOVERY
    );
    assert_eq!(api.access(), Some(ConnectionAccess::RECOVERY));

    assert_eq!(
        api.key_recovery("last-chance").unwrap(),
        ConnectionAccess::FULL
    );
    assert_eq!(api.access(), Some(ConnectionAccess::FULL));

    {
        let vars = vars.lock().unwrap();
        let user = vars.users.get(&uuid).unwrap();
        assert_eq!(user.pubkey.len(), 32);
        assert_ne!(&user.pubkey[..], &[0u8; 32]);
    }

    api.disconnect();
    server.join().unwrap();
}

#[test]
fn wrong_recovery_secret_is_reported() {
    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    vars.lock().unwrap().users.insert(uuid, recovery_user(uuid));

    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_once(context(Arc::clone(&vars), router));

    let mut api = Api::with_key(uuid, [5u8; 32]);
    assert_eq!(
        api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::RECOVERY
    );

    match api.key_recovery("wrong-secret") {
        Err(ApiError::ConnectionRejected(reason)) => assert_eq!(reason, "recovery failed"),
        other => panic!("expected recovery rejection, got {other:?}"),
    }

    assert!(!api.is_connected());

    {
        let vars = vars.lock().unwrap();
        let user = vars.users.get(&uuid).unwrap();
        assert_eq!(&user.pubkey[..], &[0u8; 32]);
    }

    server.join().unwrap();
}

#[test]
fn pinned_server_key_mismatch_is_rejected() {
    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_once(context(Arc::clone(&vars), router));

    let mut api = Api::with_key(uuid, [3u8; 32]);
    api.pin_server_key([1u8; 32]);

    match api.connect("127.0.0.1", port) {
        Err(ApiError::ServerKeyMismatch) => {}
        other => panic!("expected server key mismatch, got {other:?}"),
    }

    assert!(!api.is_connected());
    server.join().unwrap();
}

#[test]
fn client_key_persists_across_loads() {
    let path = std::env::temp_dir().join(format!("tamuco-client-{}.key", Uuid::new_v4()));
    let uuid = Uuid::new_v4();

    let first = Api::load_or_create(uuid, &path).unwrap();
    let second = Api::load_or_create(uuid, &path).unwrap();

    assert_eq!(first.noise_private(), second.noise_private());
    assert_eq!(std::fs::read(&path).unwrap().len(), 32);

    let _ = std::fs::remove_file(path);
}

#[test]
fn user_avatar_is_acknowledged_and_stored() {
    use sha2::{Digest, Sha256};
    use tamuco::protocol::packets::packets::{Client, Server};

    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let files_dir = std::env::temp_dir().join(format!("tamuco-files-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&files_dir).unwrap();
    vars.lock().unwrap().files_dir = files_dir.clone();

    let avatar = "ab".repeat(32);
    // `SetUserAvatar` only binds a digest; the server checks that the file was
    // already stored through the upload packets.
    std::fs::write(files_dir.join(&avatar), b"avatar").unwrap();

    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_once(context(Arc::clone(&vars), router));

    let mut api = Api::with_key(uuid, [12u8; 32]);
    assert_eq!(
        api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::REGISTERING
    );
    api.set_recovery("last-chance").unwrap();

    match api
        .send(Client::SetUserAvatar {
            avatar_sha256: Some(avatar.clone()),
        })
        .unwrap()
    {
        Server::UserAvatarUpdated { avatar_sha256 } => {
            assert_eq!(avatar_sha256.as_deref(), Some(avatar.as_str()));
        }
        other => panic!("unexpected avatar response: {other:?}"),
    }
    assert_eq!(
        vars.lock().unwrap().users[&uuid].avatar_sha256.as_deref(),
        Some(avatar.as_str())
    );

    match api
        .send(Client::SetUserAvatar {
            avatar_sha256: None,
        })
        .unwrap()
    {
        Server::UserAvatarUpdated { avatar_sha256 } => assert!(avatar_sha256.is_none()),
        other => panic!("unexpected avatar response: {other:?}"),
    }
    assert_eq!(vars.lock().unwrap().users[&uuid].avatar_sha256, None);

    // A digest that was never uploaded must not replace the stored avatar.
    let missing = hex_digest(&Sha256::digest(b"missing"));
    match api
        .send(Client::SetUserAvatar {
            avatar_sha256: Some(missing),
        })
        .unwrap()
    {
        Server::UserAvatarUpdated { avatar_sha256 } => assert!(avatar_sha256.is_none()),
        other => panic!("unexpected avatar response: {other:?}"),
    }

    api.disconnect();
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(files_dir);
}

fn hex_digest(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn username_is_acknowledged_and_stored_separately_from_nickname() {
    use tamuco::protocol::packets::packets::{Client, Server};

    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_once(context(Arc::clone(&vars), router));

    let mut api = Api::with_key(uuid, [14u8; 32]);
    assert_eq!(
        api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::REGISTERING
    );
    api.set_recovery("last-chance").unwrap();

    api.notify(Client::ClientInfo {
        nickname: "Display name".to_string(),
        version: "test".to_string(),
    })
    .unwrap();

    match api
        .send(Client::SetUsername {
            username: Some("alice".to_string()),
        })
        .unwrap()
    {
        Server::UsernameUpdated { username } => {
            assert_eq!(username.as_deref(), Some("alice"));
        }
        other => panic!("unexpected username response: {other:?}"),
    }

    {
        let vars = vars.lock().unwrap();
        let user = &vars.users[&uuid];
        assert_eq!(user.username.as_deref(), Some("alice"));
        assert_eq!(user.nickname.as_deref(), Some("Display name"));
    }

    // Invalid handles are rejected and leave the stored handle untouched.
    match api
        .send(Client::SetUsername {
            username: Some("not allowed".to_string()),
        })
        .unwrap()
    {
        Server::UsernameRejected { .. } => {}
        other => panic!("unexpected username response: {other:?}"),
    }
    assert_eq!(
        vars.lock().unwrap().users[&uuid].username.as_deref(),
        Some("alice")
    );

    match api.send(Client::SetUsername { username: None }).unwrap() {
        Server::UsernameUpdated { username } => assert!(username.is_none()),
        other => panic!("unexpected username response: {other:?}"),
    }
    assert!(vars.lock().unwrap().users[&uuid].username.is_none());

    api.disconnect();
    server.join().unwrap();
}

#[test]
fn chat_previews_return_the_latest_message() {
    use tamuco::protocol::chat::SizedContent;
    use tamuco::protocol::packets::packets::{Client, Server};

    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_once(context(Arc::clone(&vars), router));

    let mut api = Api::with_key(uuid, [15u8; 32]);
    assert_eq!(
        api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::REGISTERING
    );
    api.set_recovery("last-chance").unwrap();
    api.notify(Client::ClientInfo {
        nickname: "Preview User".to_string(),
        version: "test".to_string(),
    })
    .unwrap();

    let chat = match api
        .send(Client::CreateChat {
            name: "Preview chat".to_string(),
            unique_name: None,
            description: None,
            avatar_sha256: None,
            members: Box::new([]),
        })
        .unwrap()
    {
        Server::NewChat(chat) => chat,
        other => panic!("unexpected chat response: {other:?}"),
    };

    let client_msg_id = Uuid::new_v4();
    match api
        .send(Client::SendMessage {
            client_msg_id,
            chat: chat.uuid,
            content: SizedContent {
                text: "latest message".to_string(),
            },
            formatting: Vec::new(),
            attachments: Vec::new(),
        })
        .unwrap()
    {
        Server::NewMessage { message, .. } => {
            assert_eq!(message.content.text, "latest message");
        }
        other => panic!("unexpected message response: {other:?}"),
    }

    match api
        .send(Client::GetChatPreviews {
            chats: vec![chat.uuid],
        })
        .unwrap()
    {
        Server::ChatPreviews { previews } => {
            assert_eq!(previews.len(), 1);
            assert_eq!(previews[0].chat, chat.uuid);
            let message = previews[0].message.as_ref().expect("chat has a message");
            assert_eq!(message.content.text, "latest message");
            assert_eq!(message.author.text, "Preview User");
        }
        other => panic!("unexpected preview response: {other:?}"),
    }

    api.disconnect();
    server.join().unwrap();
}

#[test]
fn file_upload_and_download_roundtrip() {
    use sha2::{Digest, Sha256};
    use tamuco::protocol::FILE_CHUNK_SIZE;
    use tamuco::protocol::packets::packets::{Client, Server};

    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let files_dir = std::env::temp_dir().join(format!("tamuco-files-{}", Uuid::new_v4()));
    vars.lock().unwrap().files_dir = files_dir.clone();

    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_once(context(Arc::clone(&vars), router));

    let mut api = Api::with_key(uuid, [11u8; 32]);
    assert_eq!(
        api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::REGISTERING
    );
    api.set_recovery("last-chance").unwrap();

    let bytes = (0..FILE_CHUNK_SIZE + 123)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    let sha256 = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();

    let mut offset = 0;
    while offset < bytes.len() {
        let end = (offset + FILE_CHUNK_SIZE).min(bytes.len());
        let response = api
            .send(Client::UploadFile {
                sha256: sha256.clone(),
                offset: offset as u64,
                total_size: bytes.len() as u64,
                data: bytes[offset..end].to_vec(),
            })
            .unwrap();
        assert!(
            matches!(response, Server::FileUploaded { .. }),
            "unexpected upload response: {response:?}"
        );
        offset = end;
    }

    assert!(files_dir.join(&sha256).exists());

    let mut downloaded = Vec::new();
    let mut offset = 0u64;
    loop {
        let response = api
            .send(Client::RequestFile {
                sha256: sha256.clone(),
                offset,
            })
            .unwrap();
        match response {
            Server::FileChunk {
                offset: chunk_offset,
                more,
                data,
                ..
            } => {
                assert_eq!(chunk_offset, offset);
                downloaded.extend_from_slice(&data);
                offset += data.len() as u64;
                if !more {
                    break;
                }
            }
            other => panic!("unexpected download response: {other:?}"),
        }
    }
    assert_eq!(downloaded, bytes);

    api.disconnect();
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(files_dir);
}

#[test]
fn pipelined_file_upload_roundtrip() {
    use sha2::{Digest, Sha256};
    use tamuco::protocol::FILE_CHUNK_SIZE;
    use tamuco::protocol::packets::packets::{Client, Server};

    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let files_dir = std::env::temp_dir().join(format!("tamuco-pipeline-{}", Uuid::new_v4()));
    vars.lock().unwrap().files_dir = files_dir.clone();

    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_once(context(Arc::clone(&vars), router));

    let mut api = Api::with_key(uuid, [12u8; 32]);
    assert_eq!(
        api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::REGISTERING
    );
    api.set_recovery("last-chance").unwrap();

    let bytes = (0..FILE_CHUNK_SIZE * 2 + 123)
        .map(|index| (index % 253) as u8)
        .collect::<Vec<_>>();
    let sha256 = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();

    // Write the whole window before reading any acknowledgement, mirroring the
    // client upload worker.
    let chunks = bytes.len().div_ceil(FILE_CHUNK_SIZE);
    for (offset, chunk) in bytes.chunks(FILE_CHUNK_SIZE).enumerate() {
        api.notify(Client::UploadFile {
            sha256: sha256.clone(),
            offset: (offset * FILE_CHUNK_SIZE) as u64,
            total_size: bytes.len() as u64,
            data: chunk.to_vec(),
        })
        .unwrap();
    }
    for _ in 0..chunks {
        let response = api.recv().unwrap();
        assert!(
            matches!(response, Server::FileUploaded { .. }),
            "unexpected upload response: {response:?}"
        );
    }

    assert!(files_dir.join(&sha256).exists());

    api.disconnect();
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(files_dir);
}

#[test]
fn interleaved_file_uploads_share_one_connection() {
    use sha2::{Digest, Sha256};
    use tamuco::protocol::FILE_CHUNK_SIZE;
    use tamuco::protocol::packets::packets::{Client, Server};

    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let files_dir = std::env::temp_dir().join(format!("tamuco-interleaved-{}", Uuid::new_v4()));
    vars.lock().unwrap().files_dir = files_dir.clone();

    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_once(context(Arc::clone(&vars), router));

    let mut api = Api::with_key(uuid, [13u8; 32]);
    assert_eq!(
        api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::REGISTERING
    );
    api.set_recovery("last-chance").unwrap();

    let first = (0..FILE_CHUNK_SIZE + 17)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    let second = (0..FILE_CHUNK_SIZE * 2 + 3)
        .map(|index| (index % 249) as u8)
        .collect::<Vec<_>>();
    let first_sha = Sha256::digest(&first)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let second_sha = Sha256::digest(&second)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();

    let first_chunks = first.chunks(FILE_CHUNK_SIZE).collect::<Vec<_>>();
    let second_chunks = second.chunks(FILE_CHUNK_SIZE).collect::<Vec<_>>();
    let mut packets = Vec::new();
    for index in 0..first_chunks.len().max(second_chunks.len()) {
        if let Some(chunk) = first_chunks.get(index) {
            packets.push(Client::UploadFile {
                sha256: first_sha.clone(),
                offset: (index * FILE_CHUNK_SIZE) as u64,
                total_size: first.len() as u64,
                data: chunk.to_vec(),
            });
        }
        if let Some(chunk) = second_chunks.get(index) {
            packets.push(Client::UploadFile {
                sha256: second_sha.clone(),
                offset: (index * FILE_CHUNK_SIZE) as u64,
                total_size: second.len() as u64,
                data: chunk.to_vec(),
            });
        }
    }

    let ack_count = packets.len();
    for packet in packets {
        api.notify(packet).unwrap();
    }
    for _ in 0..ack_count {
        let response = api.recv().unwrap();
        assert!(
            matches!(response, Server::FileUploaded { .. }),
            "unexpected upload response: {response:?}"
        );
    }

    assert!(files_dir.join(&first_sha).exists());
    assert!(files_dir.join(&second_sha).exists());

    api.disconnect();
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(files_dir);
}

#[test]
fn parallel_file_transfers_keep_the_session_socket_usable() {
    use sha2::{Digest, Sha256};
    use tamuco::protocol::FILE_CHUNK_SIZE;
    use tamuco::protocol::packets::packets::{Client, Server};

    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let files_dir = std::env::temp_dir().join(format!("tamuco-parallel-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&files_dir).unwrap();
    vars.lock().unwrap().files_dir = files_dir.clone();

    let bytes = (0..FILE_CHUNK_SIZE * 2 + 17)
        .map(|index| (index % 241) as u8)
        .collect::<Vec<_>>();
    let sha256 = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    std::fs::write(files_dir.join(&sha256), &bytes).unwrap();

    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    // One session socket plus three file-transfer sockets.
    let (port, server) = serve_connections(context(Arc::clone(&vars), router), 4);

    let key = [17u8; 32];
    let mut session = Api::with_key(uuid, key);
    assert_eq!(
        session.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::REGISTERING
    );
    session.set_recovery("last-chance").unwrap();

    let offsets = [0u64, FILE_CHUNK_SIZE as u64, (FILE_CHUNK_SIZE * 2) as u64];
    let transfers = offsets
        .into_iter()
        .map(|offset| {
            let sha256 = sha256.clone();
            thread::spawn(move || {
                let mut api = Api::with_key(uuid, key);
                assert_eq!(
                    api.connect_file_transfer("127.0.0.1", port).unwrap(),
                    ConnectionAccess::FULL
                );
                let response = api.send(Client::RequestFile { sha256, offset }).unwrap();
                api.disconnect();
                response
            })
        })
        .collect::<Vec<_>>();

    let mut chunks = transfers
        .into_iter()
        .map(|transfer| match transfer.join().unwrap() {
            Server::FileChunk {
                offset, more, data, ..
            } => (offset, more, data),
            other => panic!("unexpected transfer response: {other:?}"),
        })
        .collect::<Vec<_>>();
    chunks.sort_by_key(|(offset, _, _)| *offset);

    assert_eq!(chunks.len(), 3);
    assert_eq!(chunks[0].0, 0);
    assert_eq!(chunks[1].0, FILE_CHUNK_SIZE as u64);
    assert_eq!(chunks[2].0, (FILE_CHUNK_SIZE * 2) as u64);
    assert!(chunks[0].1);
    assert!(chunks[1].1);
    assert!(!chunks[2].1);
    assert_eq!(chunks[0].2, bytes[..FILE_CHUNK_SIZE]);
    assert_eq!(chunks[1].2, bytes[FILE_CHUNK_SIZE..FILE_CHUNK_SIZE * 2]);
    assert_eq!(chunks[2].2, bytes[FILE_CHUNK_SIZE * 2..]);

    // The transfer sockets must not have replaced the session socket.
    match session
        .send(Client::GetChatPreviews { chats: Vec::new() })
        .unwrap()
    {
        Server::ChatPreviews { previews } => assert!(previews.is_empty()),
        other => panic!("unexpected session response: {other:?}"),
    }

    session.disconnect();
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(files_dir);
}

#[test]
fn send_message_with_a_missing_attachment_is_rejected() {
    use tamuco::protocol::chat::SizedContent;
    use tamuco::protocol::packets::packets::{Client, Server};

    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let files_dir = std::env::temp_dir().join(format!("tamuco-missing-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&files_dir).unwrap();
    vars.lock().unwrap().files_dir = files_dir.clone();

    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_once(context(Arc::clone(&vars), router));

    let mut api = Api::with_key(uuid, [18u8; 32]);
    assert_eq!(
        api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::REGISTERING
    );
    api.set_recovery("last-chance").unwrap();

    let chat = match api
        .send(Client::CreateChat {
            name: "missing attachment".to_string(),
            unique_name: None,
            description: None,
            avatar_sha256: None,
            members: Box::new([]),
        })
        .unwrap()
    {
        Server::NewChat(chat) => chat,
        other => panic!("unexpected create-chat response: {other:?}"),
    };

    let client_msg_id = Uuid::new_v4();
    match api
        .send(Client::SendMessage {
            client_msg_id,
            chat: chat.uuid,
            content: SizedContent {
                text: String::new(),
            },
            formatting: Vec::new(),
            attachments: vec![tamuco::protocol::chat::Attachments::File {
                file_sha256: "c".repeat(64),
                name: "missing.bin".to_string(),
                size: 4,
            }],
        })
        .unwrap()
    {
        Server::SendMessageRejected {
            client_msg_id: rejected_id,
            chat: rejected_chat,
            reason,
        } => {
            assert_eq!(rejected_id, client_msg_id);
            assert_eq!(rejected_chat, chat.uuid);
            assert!(reason.contains("not stored"), "reason: {reason}");
        }
        other => panic!("unexpected send response: {other:?}"),
    }

    assert!(
        vars.lock()
            .unwrap()
            .messages
            .get(&chat.uuid)
            .is_none_or(|messages| messages.is_empty())
    );

    api.disconnect();
    server.join().unwrap();
    let _ = std::fs::remove_dir_all(files_dir);
}

#[test]
fn added_member_receives_new_chat_as_an_idle_push() {
    use std::time::{Duration, Instant};
    use tamuco::protocol::chat::ClientChatMember;
    use tamuco::protocol::packets::packets::{Client, Server};

    let alice = Uuid::new_v4();
    let bob = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_connections(context(Arc::clone(&vars), router), 2);

    let mut alice_api = Api::with_key(alice, [21u8; 32]);
    assert_eq!(
        alice_api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::REGISTERING
    );
    alice_api.set_recovery("last-chance").unwrap();
    alice_api
        .send(Client::SetUsername {
            username: Some("alice".to_string()),
        })
        .unwrap();

    let mut bob_api = Api::with_key(bob, [22u8; 32]);
    assert_eq!(
        bob_api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::REGISTERING
    );
    bob_api.set_recovery("last-chance").unwrap();
    bob_api
        .send(Client::SetUsername {
            username: Some("bob".to_string()),
        })
        .unwrap();

    let chat = match alice_api
        .send(Client::CreateChat {
            name: "with bob".to_string(),
            unique_name: None,
            description: None,
            avatar_sha256: None,
            members: Box::new([ClientChatMember {
                uuid: Uuid::nil(),
                permissions: Default::default(),
                username: Some("bob".to_string()),
                nickname: None,
                avatar_sha256: None,
            }]),
        })
        .unwrap()
    {
        Server::NewChat(chat) => chat,
        other => panic!("unexpected create-chat response: {other:?}"),
    };
    assert_eq!(chat.members.len(), 2);

    // Bob's session worker is idle here, so the chat can only arrive as a
    // push read by `try_recv`, not as a response to something Bob sent.
    let deadline = Instant::now() + Duration::from_secs(2);
    let pushed = loop {
        match bob_api.try_recv().unwrap() {
            Some(Server::NewChat(chat)) => break chat,
            Some(other) => panic!("unexpected idle push: {other:?}"),
            None if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(10));
            }
            None => panic!("added member never received the new chat"),
        }
    };

    assert_eq!(pushed.uuid, chat.uuid);
    assert!(pushed.members.iter().any(|member| member.uuid == bob));
    assert!(
        pushed.members.iter().all(|member| member.uuid != alice),
        "another user's real UUID must stay private"
    );

    alice_api.disconnect();
    bob_api.disconnect();
    server.join().unwrap();
}

#[test]
fn chat_history_pages_backwards_and_hides_non_member_chats() {
    use tamuco::protocol::MAX_CHAT_HISTORY_MESSAGES;
    use tamuco::protocol::chat::SizedContent;
    use tamuco::protocol::packets::packets::{Client, Server};

    let alice = Uuid::new_v4();
    let bob = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_connections(context(Arc::clone(&vars), router), 2);

    let mut alice_api = Api::with_key(alice, [31u8; 32]);
    assert_eq!(
        alice_api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::REGISTERING
    );
    alice_api.set_recovery("last-chance").unwrap();

    let mut bob_api = Api::with_key(bob, [32u8; 32]);
    assert_eq!(
        bob_api.connect("127.0.0.1", port).unwrap(),
        ConnectionAccess::REGISTERING
    );
    bob_api.set_recovery("last-chance").unwrap();

    let chat = match alice_api
        .send(Client::CreateChat {
            name: "history chat".to_string(),
            unique_name: None,
            description: None,
            avatar_sha256: None,
            members: Box::new([]),
        })
        .unwrap()
    {
        Server::NewChat(chat) => chat,
        other => panic!("unexpected create-chat response: {other:?}"),
    };

    let total = usize::from(MAX_CHAT_HISTORY_MESSAGES) + 8;
    let mut sent_at = Vec::with_capacity(total);
    for index in 0..total {
        match alice_api
            .send(Client::SendMessage {
                client_msg_id: Uuid::new_v4(),
                chat: chat.uuid,
                content: SizedContent {
                    text: format!("message {index}"),
                },
                formatting: Vec::new(),
                attachments: Vec::new(),
            })
            .unwrap()
        {
            Server::NewMessage { message, .. } => sent_at.push(message.sent_at),
            other => panic!("unexpected message response: {other:?}"),
        }
    }

    // The newest page is capped by `MAX_CHAT_HISTORY_MESSAGES`, returned in
    // ascending order, and points at the boundary for the next request.
    let newest = match alice_api
        .send(Client::GetChatHistory {
            chat: chat.uuid,
            before: None,
            limit: u16::MAX,
        })
        .unwrap()
    {
        Server::ChatHistory {
            chat: response_chat,
            history,
            has_more,
        } => {
            assert_eq!(response_chat, chat.uuid);
            assert!(has_more);
            history
        }
        other => panic!("unexpected history response: {other:?}"),
    };
    assert_eq!(newest.len(), usize::from(MAX_CHAT_HISTORY_MESSAGES));
    assert_eq!(newest.first().unwrap().content.text, "message 8");
    assert_eq!(newest.last().unwrap().content.text, "message 39");
    assert!(
        newest
            .windows(2)
            .all(|pair| pair[0].sent_at < pair[1].sent_at)
    );

    let older = match alice_api
        .send(Client::GetChatHistory {
            chat: chat.uuid,
            before: Some(newest[0].sent_at),
            limit: u16::MAX,
        })
        .unwrap()
    {
        Server::ChatHistory {
            history, has_more, ..
        } => {
            assert!(!has_more);
            history
        }
        other => panic!("unexpected history response: {other:?}"),
    };
    assert_eq!(older.len(), 8);
    assert_eq!(older.first().unwrap().content.text, "message 0");
    assert_eq!(older.last().unwrap().content.text, "message 7");
    assert_eq!(older.last().unwrap().sent_at, sent_at[7]);
    assert!(older.last().unwrap().sent_at < newest[0].sent_at);

    // Bob is not a member, so the chat must look nonexistent to him.
    match bob_api
        .send(Client::GetChatHistory {
            chat: chat.uuid,
            before: None,
            limit: u16::MAX,
        })
        .unwrap()
    {
        Server::ChatHistory {
            chat: response_chat,
            history,
            has_more,
        } => {
            assert_eq!(response_chat, chat.uuid);
            assert!(history.is_empty());
            assert!(!has_more);
        }
        other => panic!("unexpected non-member history response: {other:?}"),
    }

    alice_api.disconnect();
    bob_api.disconnect();
    server.join().unwrap();
}
