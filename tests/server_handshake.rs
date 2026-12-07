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
use tamuco::protocol::plugin::{PLUGIN_API_VERSION, PluginManifest};
use tamuco::server::connection::{ServerContext, serve_connection};
use tamuco::server::frame::{MAX_FRAME_LEN, read_frame, write_frame};
use tamuco::server::handlers::hash_recovery_secret;
use tamuco::server::plugins::{Context, Plugin, PluginHost};
use tamuco::server::router::RouterHandle;
use tamuco::server::data::ServerVars;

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
    context_with_plugins(vars, router, PluginHost::empty())
}

fn context_with_plugins(
    vars: Arc<Mutex<ServerVars>>,
    router: RouterHandle,
    plugins: PluginHost,
) -> ServerContext {
    ServerContext {
        vars,
        router,
        plugins: Arc::new(Mutex::new(plugins)),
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

/// A plugin that advertises itself and echoes packets back, so the test can
/// check the whole session path without a real dynamic loader.
struct EchoPlugin {
    manifest: PluginManifest,
}

impl Plugin for EchoPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn on_plugin_packet(
        &mut self,
        _ctx: &mut Context<'_>,
        payload: &[u8],
    ) -> tamuco::server::plugins::PluginReply {
        tamuco::server::plugins::PluginReply::Reply(payload.to_vec())
    }
}

fn echo_plugin(id: u16, required: bool) -> PluginHost {
    PluginHost::new(vec![Box::new(EchoPlugin {
        manifest: PluginManifest::new(id, format!("echo-{id}")).required(required),
    })])
    .unwrap()
}

#[test]
fn plugin_adverts_and_required_refusal() {
    smol::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        let vars = Arc::new(Mutex::new(ServerVars::new()));
        let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
        let ctx = context_with_plugins(
            Arc::clone(&vars),
            router,
            echo_plugin(11, true),
        );

        let server = smol::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            serve_connection(stream, peer, ctx).await;
        });

        let mut client = TcpStream::connect(address).await.unwrap();
        let uuid = Uuid::new_v4();
        let (mut transport, _) = client_handshake(&mut client, uuid).await;
        register_client(&mut client, &mut transport, "last-chance").await;

        match recv_encrypted(&mut client, &mut transport).await {
            Server::PluginAdverts {
                api,
                plugins,
                required,
            } => {
                assert_eq!(api, PLUGIN_API_VERSION);
                assert_eq!(plugins.len(), 1);
                assert_eq!(plugins[0].id, 11);
                assert!(plugins[0].required);
                assert_eq!(required, vec![11]);
            }
            other => panic!("expected PluginAdverts, got {other:?}"),
        }

        send_encrypted_client(
            &mut client,
            &mut transport,
            &Client::PluginHello {
                api: PLUGIN_API_VERSION,
                plugins: Vec::new(),
            },
        )
        .await;

        match recv_encrypted(&mut client, &mut transport).await {
            Server::PluginRequired { missing } => assert_eq!(missing, vec![11]),
            other => panic!("expected PluginRequired, got {other:?}"),
        }

        // The session is closed after the required-plugin refusal.
        assert!(read_frame(&mut client, MAX_FRAME_LEN).await.is_err());

        client.close().await.unwrap();
        server.await;
    });
}

#[test]
fn plugin_packets_roundtrip_and_unknown_ids_error() {
    smol::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        let vars = Arc::new(Mutex::new(ServerVars::new()));
        let router = RouterHandle::new(Arc::new(Logger::new("test-router", LogLevel::ERR)));
        let ctx = context_with_plugins(Arc::clone(&vars), router, echo_plugin(21, false));

        let server = smol::spawn(async move {
            let (stream, peer) = listener.accept().await.unwrap();
            serve_connection(stream, peer, ctx).await;
        });

        let mut client = TcpStream::connect(address).await.unwrap();
        let uuid = Uuid::new_v4();
        let (mut transport, _) = client_handshake(&mut client, uuid).await;
        register_client(&mut client, &mut transport, "last-chance").await;

        match recv_encrypted(&mut client, &mut transport).await {
            Server::PluginAdverts { plugins, .. } => assert_eq!(plugins[0].id, 21),
            other => panic!("expected PluginAdverts, got {other:?}"),
        }

        send_encrypted_client(
            &mut client,
            &mut transport,
            &Client::PluginHello {
                api: PLUGIN_API_VERSION,
                plugins: vec![21],
            },
        )
        .await;

        send_encrypted_client(
            &mut client,
            &mut transport,
            &Client::Plugin {
                plugin_id: 21,
                payload: b"ping".to_vec(),
            },
        )
        .await;
        match recv_encrypted(&mut client, &mut transport).await {
            Server::Plugin {
                plugin_id,
                payload,
            } => {
                assert_eq!(plugin_id, 21);
                assert_eq!(payload, b"ping");
            }
            other => panic!("expected Plugin reply, got {other:?}"),
        }

        send_encrypted_client(
            &mut client,
            &mut transport,
            &Client::Plugin {
                plugin_id: 99,
                payload: b"ping".to_vec(),
            },
        )
        .await;
        match recv_encrypted(&mut client, &mut transport).await {
            Server::PluginError { plugin_id, reason } => {
                assert_eq!(plugin_id, 99);
                assert!(reason.contains("no such plugin"));
            }
            other => panic!("expected PluginError, got {other:?}"),
        }

        client.close().await.unwrap();
        server.await;
    });
}
