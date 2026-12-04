#![cfg(feature = "server")]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use smol::io::AsyncWriteExt;
use smol::net::{TcpListener, TcpStream};
use snow::{HandshakeState, TransportState, params::NoiseParams};
use uuid::Uuid;

use tamuco::logging::logger::{LogLevel, Logger};
use tamuco::protocol::challenge::client::solve_challenge;
use tamuco::protocol::challenge::server as challenge_server;
use tamuco::protocol::chat::{ServerUser, UuidPair};
use tamuco::protocol::packets::ConnectionAccess;
use tamuco::protocol::packets::packets::{Client, Server};
use tamuco::server::connection::{ServerContext, serve_connection};
use tamuco::server::frame::{MAX_FRAME_LEN, read_frame, write_frame};
use tamuco::server::handlers::hash_recovery_secret;
use tamuco::server::router::RouterHandle;
use tamuco::server::structs::ServerVars;

const NOISE_PATTERN: &str = "Noise_XX_25519_ChaChaPoly_BLAKE2s";

async fn recv_plain_server(stream: &mut TcpStream) -> Server {
    let frame = read_frame(stream, MAX_FRAME_LEN).await.unwrap();
    postcard::from_bytes(&frame).unwrap()
}

async fn send_plain_client(stream: &mut TcpStream, packet: &Client) {
    let frame = postcard::to_extend(packet, Vec::<u8>::new()).unwrap();
    write_frame(stream, &frame).await.unwrap();
}

async fn recv_encrypted(stream: &mut TcpStream, transport: &mut TransportState) -> Server {
    let ciphertext = read_frame(stream, MAX_FRAME_LEN).await.unwrap();
    let mut plaintext = vec![0u8; MAX_FRAME_LEN];
    let len = transport.read_message(&ciphertext, &mut plaintext).unwrap();
    postcard::from_bytes(&plaintext[..len]).unwrap()
}

async fn send_encrypted_client(
    stream: &mut TcpStream,
    transport: &mut TransportState,
    packet: &Client,
) {
    let plaintext = postcard::to_extend(packet, Vec::<u8>::new()).unwrap();
    let mut ciphertext = vec![0u8; plaintext.len() + 16];
    let len = transport
        .write_message(&plaintext, &mut ciphertext)
        .unwrap();
    write_frame(stream, &ciphertext[..len]).await.unwrap();
}

/// Runs the client side up to and including the Noise XX handshake.
/// Returns the transport state and the client's static public key.
async fn client_handshake(stream: &mut TcpStream, uuid: Uuid) -> (TransportState, Vec<u8>) {
    send_plain_client(stream, &Client::ConnectionRequest {}).await;

    let challenge = match recv_plain_server(stream).await {
        Server::ChallengeRequest(challenge) => challenge,
        other => panic!("expected ChallengeRequest, got {other:?}"),
    };

    send_plain_client(
        stream,
        &Client::ChallengeResponse(solve_challenge(&challenge)),
    )
    .await;

    match recv_plain_server(stream).await {
        Server::ConnectionAccept(_) => {}
        other => panic!("expected ConnectionAccept, got {other:?}"),
    }

    let params: NoiseParams = NOISE_PATTERN.parse().unwrap();
    let builder = snow::Builder::new(params);
    let keypair = builder.generate_keypair().unwrap();
    let public = keypair.public.clone();

    let mut noise: HandshakeState = builder
        .local_private_key(&keypair.private)
        .unwrap()
        .build_initiator()
        .unwrap();

    let mut buf = vec![0u8; MAX_FRAME_LEN];

    let len = noise.write_message(&[], &mut buf).unwrap();
    write_frame(stream, &buf[..len]).await.unwrap();

    let second = read_frame(stream, MAX_FRAME_LEN).await.unwrap();
    noise.read_message(&second, &mut buf).unwrap();

    let len = noise.write_message(uuid.as_bytes(), &mut buf).unwrap();
    write_frame(stream, &buf[..len]).await.unwrap();

    (noise.into_transport_mode().unwrap(), public)
}

/// Completes the first-connection registration: expects `REGISTERING`, sends
/// `SetRecovery` and expects `FULL`.
async fn register_client(stream: &mut TcpStream, transport: &mut TransportState, secret: &str) {
    match recv_encrypted(stream, transport).await {
        Server::ConnectionAccess(ConnectionAccess::REGISTERING) => {}
        other => panic!("expected REGISTERING access, got {other:?}"),
    }

    send_encrypted_client(
        stream,
        transport,
        &Client::SetRecovery {
            secret: String::from(secret),
        },
    )
    .await;

    match recv_encrypted(stream, transport).await {
        Server::ConnectionAccess(ConnectionAccess::FULL) => {}
        other => panic!("expected FULL after SetRecovery, got {other:?}"),
    }
}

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

#[test]
fn new_uuid_gets_full_access_and_receives_packets() {
    smol::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        let vars = Arc::new(Mutex::new(ServerVars::new()));
        let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
        let ctx = context(Arc::clone(&vars), router.clone());

        let server = smol::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            serve_connection(stream, peer, ctx).await;
        });

        let mut client = TcpStream::connect(address).await.unwrap();
        let uuid = Uuid::new_v4();
        let (mut transport, public) = client_handshake(&mut client, uuid).await;
        register_client(&mut client, &mut transport, "last-chance").await;

        smol::Timer::after(Duration::from_millis(50)).await;
        assert_eq!(router.connection_count(), 1);

        assert!(router.send_to(
            uuid,
            Server::ConnectionReject {
                reason: String::from("from router"),
            }
        ));

        match recv_encrypted(&mut client, &mut transport).await {
            Server::ConnectionReject { reason } => assert_eq!(reason, "from router"),
            other => panic!("expected packet from router, got {other:?}"),
        }

        {
            let vars = vars.lock().unwrap();
            let user = vars.users.get(&uuid).expect("user must be registered");
            assert_eq!(&user.pubkey[..], &public[..]);
            assert_eq!(user.secret_hash, hash_recovery_secret("last-chance"));
        }

        client.close().await.unwrap();
        server.await;
    });
}

#[test]
fn registering_client_is_closed_when_sending_normal_packets() {
    smol::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        let vars = Arc::new(Mutex::new(ServerVars::new()));
        let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
        let ctx = context(Arc::clone(&vars), router);

        let server = smol::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            serve_connection(stream, peer, ctx).await;
        });

        let mut client = TcpStream::connect(address).await.unwrap();
        let uuid = Uuid::new_v4();
        let (mut transport, _) = client_handshake(&mut client, uuid).await;

        match recv_encrypted(&mut client, &mut transport).await {
            Server::ConnectionAccess(ConnectionAccess::REGISTERING) => {}
            other => panic!("expected REGISTERING access, got {other:?}"),
        }

        send_encrypted_client(
            &mut client,
            &mut transport,
            &Client::ClientInfo {
                nickname: String::from("tester"),
                version: String::from("test"),
            },
        )
        .await;

        // Only SetRecovery is accepted while registering; the server closes.
        assert!(read_frame(&mut client, MAX_FRAME_LEN).await.is_err());

        client.close().await.unwrap();
        server.await;
    });
}

#[test]
fn mismatched_key_gets_recovery_and_can_replace_it() {
    smol::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        let uuid = Uuid::new_v4();
        let vars = Arc::new(Mutex::new(ServerVars::new()));
        vars.lock().unwrap().users.insert(
            uuid,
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
            },
        );

        let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
        let ctx = context(Arc::clone(&vars), router);

        let server = smol::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            serve_connection(stream, peer, ctx).await;
        });

        let mut client = TcpStream::connect(address).await.unwrap();
        let (mut transport, public) = client_handshake(&mut client, uuid).await;

        match recv_encrypted(&mut client, &mut transport).await {
            Server::ConnectionAccess(ConnectionAccess::RECOVERY) => {}
            other => panic!("expected RECOVERY access, got {other:?}"),
        }

        // The server must not send anything except in response to KeyRecovery.
        // The plaintext client packet is sent through the same encrypted channel.
        send_encrypted_client(
            &mut client,
            &mut transport,
            &Client::KeyRecovery {
                secret: String::from("last-chance"),
            },
        )
        .await;

        match recv_encrypted(&mut client, &mut transport).await {
            Server::ConnectionAccess(ConnectionAccess::FULL) => {}
            other => panic!("expected FULL after recovery, got {other:?}"),
        }

        {
            let vars = vars.lock().unwrap();
            let user = vars.users.get(&uuid).unwrap();
            assert_eq!(&user.pubkey[..], &public[..]);
        }

        client.close().await.unwrap();
        server.await;
    });
}

#[test]
fn wrong_recovery_secret_is_rejected_and_key_is_unchanged() {
    smol::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        let uuid = Uuid::new_v4();
        let vars = Arc::new(Mutex::new(ServerVars::new()));
        vars.lock().unwrap().users.insert(
            uuid,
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
            },
        );

        let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
        let ctx = context(Arc::clone(&vars), router);

        let server = smol::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            serve_connection(stream, peer, ctx).await;
        });

        let mut client = TcpStream::connect(address).await.unwrap();
        let (mut transport, _) = client_handshake(&mut client, uuid).await;

        match recv_encrypted(&mut client, &mut transport).await {
            Server::ConnectionAccess(ConnectionAccess::RECOVERY) => {}
            other => panic!("expected RECOVERY access, got {other:?}"),
        }

        send_encrypted_client(
            &mut client,
            &mut transport,
            &Client::KeyRecovery {
                secret: String::from("wrong-secret"),
            },
        )
        .await;

        match recv_encrypted(&mut client, &mut transport).await {
            Server::ConnectionReject { reason } => assert_eq!(reason, "recovery failed"),
            other => panic!("expected rejection, got {other:?}"),
        }

        {
            let vars = vars.lock().unwrap();
            let user = vars.users.get(&uuid).unwrap();
            assert_eq!(&user.pubkey[..], &[0u8; 32]);
        }

        client.close().await.unwrap();
        server.await;
    });
}

#[test]
fn invalid_challenge_mac_is_rejected() {
    smol::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        let vars = Arc::new(Mutex::new(ServerVars::new()));
        let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
        let ctx = context(Arc::clone(&vars), router);

        let server = smol::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            serve_connection(stream, peer, ctx).await;
        });

        let mut client = TcpStream::connect(address).await.unwrap();
        send_plain_client(&mut client, &Client::ConnectionRequest {}).await;

        let challenge = match recv_plain_server(&mut client).await {
            Server::ChallengeRequest(challenge) => challenge,
            other => panic!("expected ChallengeRequest, got {other:?}"),
        };

        let mut response = solve_challenge(&challenge);
        response.mac[0] ^= 0xFF;
        send_plain_client(&mut client, &Client::ChallengeResponse(response)).await;

        match recv_plain_server(&mut client).await {
            Server::ConnectionReject { reason } => {
                assert!(
                    reason.contains("challenge failed"),
                    "unexpected reason: {reason}"
                );
            }
            other => panic!("expected ConnectionReject, got {other:?}"),
        }

        client.close().await.unwrap();
        server.await;
    });
}

#[test]
fn create_chat_returns_new_chat_to_creator() {
    smol::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        let vars = Arc::new(Mutex::new(ServerVars::new()));
        let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
        let ctx = context(Arc::clone(&vars), router);

        let server = smol::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            serve_connection(stream, peer, ctx).await;
        });

        let mut client = TcpStream::connect(address).await.unwrap();
        let uuid = Uuid::new_v4();
        let (mut transport, _) = client_handshake(&mut client, uuid).await;
        register_client(&mut client, &mut transport, "last-chance").await;

        send_encrypted_client(
            &mut client,
            &mut transport,
            &Client::CreateChat {
                name: String::from("Test chat"),
                unique_name: Some(String::from("test-chat")),
                description: None,
                avatar_sha256: None,
                members: Vec::new().into_boxed_slice(),
            },
        )
        .await;

        match recv_encrypted(&mut client, &mut transport).await {
            Server::NewChat(chat) => {
                assert_eq!(chat.name, "Test chat");
                assert_eq!(chat.unique_name.as_deref(), Some("test-chat"));
                assert_eq!(chat.members.len(), 1);
                assert_eq!(chat.members[0].uuid, uuid);
            }
            other => panic!("expected NewChat, got {other:?}"),
        }

        {
            let vars = vars.lock().unwrap();
            assert_eq!(vars.chats.len(), 1);
        }

        client.close().await.unwrap();
        server.await;
    });
}

#[test]
fn server_keys_persist_across_loads() {
    use tamuco::server::keys;

    let path = std::env::temp_dir().join(format!("tamuco-server-{}.key", Uuid::new_v4()));

    let first = keys::load_or_create(Some(path.clone())).unwrap();
    let second = keys::load_or_create(Some(path.clone())).unwrap();

    assert_eq!(first.noise_private, second.noise_private);
    assert_eq!(first.challenge_secret, second.challenge_secret);
    assert_eq!(std::fs::read(&path).unwrap().len(), 64);

    let _ = std::fs::remove_file(path);
}
