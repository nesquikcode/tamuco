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
use tamuco::server::router::RouterHandle;
use tamuco::server::structs::ServerVars;
use uuid::Uuid;

fn context(vars: Arc<Mutex<ServerVars>>, router: RouterHandle) -> ServerContext {
    ServerContext {
        vars,
        router,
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

fn recovery_user(uuid: Uuid) -> ServerUser {
    ServerUser {
        uuids: UuidPair {
            real_uuid: uuid,
            virtual_uuid: uuid,
        },
        pubkey: vec![0u8; 32].into_boxed_slice(),
        secret_hash: hash_recovery_secret("last-chance"),
    }
}

#[test]
fn connect_performs_handshake_and_returns_full_access() {
    let uuid = Uuid::new_v4();
    let vars = Arc::new(Mutex::new(ServerVars::new()));
    let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
    let (port, server) = serve_once(context(Arc::clone(&vars), router));

    let mut api = Api::with_key(uuid, [9u8; 32]);
    let access = api.connect("127.0.0.1", port).unwrap();

    assert_eq!(access, ConnectionAccess::FULL);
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
