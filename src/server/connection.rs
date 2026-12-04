use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use smol::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use smol::net::TcpStream;
use snow::{HandshakeState, TransportState, params::NoiseParams};
use uuid::Uuid;

use crate::logging::logger::Logger;
use crate::protocol::ConnectionRole;
use crate::protocol::PROTOVER;
use crate::protocol::challenge::server as challenge_server;
use crate::protocol::chat::{ServerUser, UuidPair};
use crate::protocol::packets::packets::{Client, Server};
use crate::protocol::packets::{ConnectionAccess, ServerMetadata};
use crate::server::files::UploadManager;
use crate::server::frame::{MAX_FRAME_LEN, read_frame, write_frame};
use crate::server::handlers;
use crate::server::keys::NOISE_PATTERN;
use crate::server::router::{Connection, RouterHandle};
use crate::server::structs::ServerVars;

pub type ServerError = Box<dyn std::error::Error + Send + Sync>;
type ServerResult<T> = Result<T, ServerError>;

/// Difficulty is measured in leading zero bits of
/// SHA-256(seed || counter_le). Tune to the desired 1-2 second client budget.
pub const CHALLENGE_DIFFICULTY: u8 = 20;

/// Full pre-encryption handshake deadline. The challenge timestamp check is
/// stricter (2 seconds) once the response arrives.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

const SERVER_NAME: &str = "tamuco";

#[derive(Clone)]
pub struct ServerContext {
    pub vars: Arc<Mutex<ServerVars>>,
    pub router: RouterHandle,
    pub logger: Arc<Logger>,
    pub challenge: challenge_server::ServerConfig,
    pub noise_private: [u8; 32],
    pub challenge_difficulty: u8,
}

struct HandshakeResult {
    transport: Arc<Mutex<TransportState>>,
    auth_uuid: Uuid,
    real_uuid: Uuid,
    virtual_uuid: Uuid,
    access: ConnectionAccess,
    remote_static: Vec<u8>,
    role: ConnectionRole,
}

/// One task per TCP connection. The task owns the socket; the router owns only
/// the outbound `Sender<Server>`.
pub async fn serve_connection(mut stream: TcpStream, peer: SocketAddr, ctx: ServerContext) {
    if let Err(err) = stream.set_nodelay(true) {
        ctx.logger
            .warn(&format!("{peer}: failed to set TCP_NODELAY: {err}"));
    }

    let client_ip = match peer.ip() {
        std::net::IpAddr::V4(ip) => ip.octets(),
        std::net::IpAddr::V6(_) => {
            ctx.logger
                .warn(&format!("{peer}: challenge currently requires IPv4"));
            return;
        }
    };

    let handshake = smol::future::race(handshake(&mut stream, client_ip, &ctx), async {
        smol::Timer::after(HANDSHAKE_TIMEOUT).await;
        Err::<HandshakeResult, ServerError>("handshake timeout".into())
    })
    .await;

    let HandshakeResult {
        transport,
        auth_uuid,
        real_uuid,
        virtual_uuid,
        access,
        remote_static,
        role,
    } = match handshake {
        Ok(result) => result,
        Err(err) => {
            ctx.logger
                .debug(&format!("{peer}: handshake failed: {err}"));
            return;
        }
    };

    ctx.logger
        .debug(&format!("{peer}: access {:?} for uuid {real_uuid}", access));

    if access == ConnectionAccess::REGISTERING {
        if let Err(err) = registration_session(&mut stream, &transport, &ctx, auth_uuid).await {
            ctx.logger
                .debug(&format!("{peer}: registration session ended: {err}"));
            return;
        }

        ctx.logger
            .debug(&format!("{peer}: uuid {real_uuid} finished registration"));
    }

    if access == ConnectionAccess::RECOVERY {
        if let Err(err) =
            recovery_session(&mut stream, &transport, &ctx, auth_uuid, &remote_static).await
        {
            ctx.logger
                .debug(&format!("{peer}: recovery session ended: {err}"));
            return;
        }

        ctx.logger
            .debug(&format!("{peer}: uuid {real_uuid} recovered to FULL"));
    }

    full_session(stream, transport, ctx, real_uuid, virtual_uuid, role).await;
}

async fn handshake(
    stream: &mut TcpStream,
    client_ip: [u8; 4],
    ctx: &ServerContext,
) -> ServerResult<HandshakeResult> {
    // C -> ConnectionRequest
    match read_plain_packet(stream).await? {
        Client::ConnectionRequest {} => {}
        _ => return Err("expected ConnectionRequest".into()),
    }

    // S -> ChallengeRequest
    //
    // The current wire type has no client nonce in ConnectionRequest, so the
    // server generates it and the client echoes it back in ChallengeResponse.
    let client_nonce: [u8; 16] = rand::random();
    let challenge = challenge_server::generate_challenge(
        &ctx.challenge,
        &client_nonce,
        &client_ip,
        ctx.challenge_difficulty,
    );
    write_plain_packet(stream, &Server::ChallengeRequest(challenge)).await?;

    // C -> ChallengeResponse
    let response = match read_plain_packet(stream).await? {
        Client::ChallengeResponse(response) => response,
        _ => return Err("expected ChallengeResponse".into()),
    };

    if let Err(err) = challenge_server::verify_challenge(
        &ctx.challenge,
        &response,
        &client_ip,
        challenge_server::DEFAULT_MAX_AGE_MS,
    ) {
        let _ = write_plain_packet(
            stream,
            &Server::ConnectionReject {
                reason: format!("challenge failed: {err}"),
            },
        )
        .await;
        return Err(format!("challenge failed: {err}").into());
    }

    // S -> ConnectionAccept
    write_plain_packet(
        stream,
        &Server::ConnectionAccept(ServerMetadata {
            protover: PROTOVER,
            strver: env!("CARGO_PKG_VERSION").to_string(),
            server_name: SERVER_NAME.to_string(),
        }),
    )
    .await?;

    // Noise XX, server is the responder:
    //   <- e
    //   -> e, ee, s, es
    //   <- s, se, payload(uuid[, role])
    let params: NoiseParams = NOISE_PATTERN
        .parse()
        .map_err(|err| format!("bad noise pattern: {err}"))?;

    let mut noise: HandshakeState = snow::Builder::new(params)
        .local_private_key(&ctx.noise_private)
        .map_err(|err| format!("noise local key: {err}"))?
        .build_responder()
        .map_err(|err| format!("noise responder: {err}"))?;

    let mut noise_buf = vec![0u8; MAX_FRAME_LEN];

    let first = read_frame(stream, MAX_FRAME_LEN).await?;
    noise
        .read_message(&first, &mut noise_buf)
        .map_err(|err| format!("noise message 1: {err}"))?;

    let len = noise
        .write_message(&[], &mut noise_buf)
        .map_err(|err| format!("noise message 2: {err}"))?;
    write_frame(stream, &noise_buf[..len]).await?;

    let third = read_frame(stream, MAX_FRAME_LEN).await?;
    let payload_len = noise
        .read_message(&third, &mut noise_buf)
        .map_err(|err| format!("noise message 3: {err}"))?;

    // Older clients sent only the 16-byte UUID. New ones append a role byte
    // so bulk-transfer sockets do not replace the primary session.
    let (uuid_len, role) = match payload_len {
        16 => (16, ConnectionRole::Session),
        17 => {
            let role = ConnectionRole::from_byte(noise_buf[16])
                .ok_or_else(|| format!("unknown connection role {}", noise_buf[16]))?;
            (16, role)
        }
        other => {
            return Err(format!(
                "noise payload must be a 16-byte uuid and optional role, got {other}"
            )
            .into());
        }
    };
    let auth_uuid = Uuid::from_slice(&noise_buf[..uuid_len])?;

    let remote_static = noise
        .get_remote_static()
        .ok_or_else(|| ServerError::from("noise: missing remote static key"))?
        .to_vec();

    if !noise.is_handshake_finished() {
        return Err("noise: handshake is not finished".into());
    }

    let transport = noise
        .into_transport_mode()
        .map_err(|err| format!("noise transport: {err}"))?;
    let transport = Arc::new(Mutex::new(transport));

    let (access, real_uuid, virtual_uuid) = resolve_access(&ctx.vars, auth_uuid, &remote_static);

    // S -> ConnectionAccess (encrypted)
    write_encrypted_packet(stream, &transport, &Server::ConnectionAccess(access)).await?;

    Ok(HandshakeResult {
        transport,
        auth_uuid,
        real_uuid,
        virtual_uuid,
        access,
        remote_static,
        role,
    })
}

/// Key of the first successful connection becomes the reference key for this
/// uuid. Unknown uuids are trusted on first use and must set a recovery secret
/// before getting `FULL` access.
fn resolve_access(
    vars: &Mutex<ServerVars>,
    uuid: Uuid,
    remote_static: &[u8],
) -> (ConnectionAccess, Uuid, Uuid) {
    let mut vars = vars.lock().unwrap();

    let (result, changed) = match vars.users.get_mut(&uuid) {
        Some(user) => {
            if user.pubkey.is_empty() {
                user.pubkey = remote_static.to_vec().into_boxed_slice();
                let access = if user.secret_hash.is_empty() {
                    ConnectionAccess::REGISTERING
                } else {
                    ConnectionAccess::FULL
                };
                (
                    (access, user.uuids.real_uuid, user.uuids.virtual_uuid),
                    true,
                )
            } else if constant_time_eq(&user.pubkey, remote_static) {
                let access = if user.secret_hash.is_empty() {
                    ConnectionAccess::REGISTERING
                } else {
                    ConnectionAccess::FULL
                };
                (
                    (access, user.uuids.real_uuid, user.uuids.virtual_uuid),
                    false,
                )
            } else {
                (
                    (
                        ConnectionAccess::RECOVERY,
                        user.uuids.real_uuid,
                        user.uuids.virtual_uuid,
                    ),
                    false,
                )
            }
        }
        None => {
            // The virtual UUID is what other users see; it must not reveal
            // the real (key) UUID.
            let virtual_uuid = Uuid::new_v4();
            vars.users.insert(
                uuid,
                ServerUser {
                    uuids: UuidPair {
                        real_uuid: uuid,
                        virtual_uuid,
                    },
                    pubkey: remote_static.to_vec().into_boxed_slice(),
                    secret_hash: String::new(),
                    username: None,
                    nickname: None,
                    avatar_sha256: None,
                    last_username_change: None,
                },
            );
            ((ConnectionAccess::REGISTERING, uuid, virtual_uuid), true)
        }
    };

    // Only new users and first-use key binding change persistent state.
    if changed {
        if let Err(err) = vars.save() {
            eprintln!("tamuco: failed to save server data after handshake: {err}");
        }
    }

    result
}

async fn registration_session(
    stream: &mut TcpStream,
    transport: &Mutex<TransportState>,
    ctx: &ServerContext,
    uuid: Uuid,
) -> ServerResult<()> {
    const MAX_RECOVERY_SECRET_SIZE: usize = 1024;

    let secret = match read_encrypted_packet(stream, transport).await? {
        Client::SetRecovery { secret } => secret,
        _ => return Err("only SetRecovery is allowed in REGISTERING mode".into()),
    };

    if secret.is_empty() {
        return Err("recovery secret is empty".into());
    }
    if secret.len() > MAX_RECOVERY_SECRET_SIZE {
        return Err(
            format!("recovery secret is longer than {MAX_RECOVERY_SECRET_SIZE} bytes").into(),
        );
    }

    {
        let mut vars = ctx.vars.lock().unwrap();
        let Some(user) = vars.users.get_mut(&uuid) else {
            return Err("unknown user".into());
        };
        user.secret_hash = handlers::hash_recovery_secret(&secret);
        if let Err(err) = vars.save() {
            eprintln!("tamuco: failed to save recovery secret: {err}");
        }
    }

    write_encrypted_packet(
        stream,
        transport,
        &Server::ConnectionAccess(ConnectionAccess::FULL),
    )
    .await?;

    Ok(())
}

async fn recovery_session(
    stream: &mut TcpStream,
    transport: &Mutex<TransportState>,
    ctx: &ServerContext,
    auth_uuid: Uuid,
    remote_static: &[u8],
) -> ServerResult<()> {
    let secret = match read_encrypted_packet(stream, transport).await? {
        Client::KeyRecovery { secret } => secret,
        _ => return Err("only KeyRecovery is allowed in recovery mode".into()),
    };

    let recovered = {
        let mut vars = ctx.vars.lock().unwrap();
        let recovered = handlers::try_recover_key(&mut vars, auth_uuid, &secret, remote_static);
        if recovered {
            if let Err(err) = vars.save() {
                eprintln!("tamuco: failed to save recovered key: {err}");
            }
        }
        recovered
    };

    if !recovered {
        let _ = write_encrypted_packet(
            stream,
            transport,
            &Server::ConnectionReject {
                reason: String::from("recovery failed"),
            },
        )
        .await;
        return Err("recovery secret rejected".into());
    }

    write_encrypted_packet(
        stream,
        transport,
        &Server::ConnectionAccess(ConnectionAccess::FULL),
    )
    .await?;

    Ok(())
}

async fn full_session(
    stream: TcpStream,
    transport: Arc<Mutex<TransportState>>,
    ctx: ServerContext,
    real_uuid: Uuid,
    virtual_uuid: Uuid,
    role: ConnectionRole,
) {
    let id = ctx.router.next_id();
    let (outgoing, outgoing_rx) = smol::channel::unbounded::<Server>();

    // File IO runs on the blocking executor and does not need the shared
    // state; take the directory once so chunk handling never holds the lock.
    // The manager is connection-local: it keeps staging files open across
    // interleaved chunks of several uploads and closes them when the
    // connection ends.
    let files_dir = ctx.vars.lock().unwrap().files_dir.clone();
    let uploads = Arc::new(Mutex::new(UploadManager::new()));

    ctx.router.register(Connection {
        id,
        uuid: real_uuid,
        virtual_uuid,
        access: ConnectionAccess::FULL,
        outgoing,
        role,
    });

    let (mut reader, mut writer) = smol::io::split(stream);

    let read_loop = async {
        loop {
            let packet = match read_encrypted_packet(&mut reader, &transport).await {
                Ok(packet) => packet,
                Err(err) => {
                    ctx.logger
                        .debug(&format!("{real_uuid}: read loop ended: {err}"));
                    break;
                }
            };

            if role == ConnectionRole::FileTransfer && !matches!(packet, Client::RequestFile { .. })
            {
                ctx.logger.warn(&format!(
                    "{real_uuid}: file-transfer connection sent a non-file packet"
                ));
                break;
            }

            let outcome = match packet {
                Client::UploadFile { .. } | Client::RequestFile { .. } => {
                    let files_dir = files_dir.clone();
                    let router = ctx.router.clone();
                    let uploads = Arc::clone(&uploads);
                    smol::unblock(move || {
                        let mut uploads = uploads.lock().unwrap();
                        handlers::handle_file_packet(
                            &files_dir,
                            &mut uploads,
                            &router,
                            real_uuid,
                            id,
                            packet,
                        )
                    })
                    .await
                }
                packet => {
                    let mut vars = ctx.vars.lock().unwrap();
                    handlers::handle_packet(&mut vars, &ctx.router, real_uuid, packet)
                }
            };

            if outcome == handlers::PacketOutcome::Close {
                break;
            }
        }
    };

    let write_loop = async {
        while let Ok(packet) = outgoing_rx.recv().await {
            if let Err(err) = write_encrypted_packet(&mut writer, &transport, &packet).await {
                ctx.logger
                    .debug(&format!("{real_uuid}: write loop ended: {err}"));
                break;
            }
        }
    };

    smol::future::race(read_loop, write_loop).await;

    ctx.router.unregister(id);
    let _ = writer.close().await;
}

async fn read_plain_packet<R: AsyncRead + Unpin>(reader: &mut R) -> ServerResult<Client> {
    let frame = read_frame(reader, MAX_FRAME_LEN).await?;
    Ok(postcard::from_bytes(&frame)?)
}

async fn write_plain_packet<W: AsyncWrite + Unpin>(
    writer: &mut W,
    packet: &Server,
) -> ServerResult<()> {
    let frame = postcard::to_extend(packet, Vec::<u8>::new())?;
    write_frame(writer, &frame).await?;
    Ok(())
}

async fn read_encrypted_packet<R: AsyncRead + Unpin>(
    reader: &mut R,
    transport: &Mutex<TransportState>,
) -> ServerResult<Client> {
    let ciphertext = read_frame(reader, MAX_FRAME_LEN).await?;
    let mut plaintext = vec![0u8; MAX_FRAME_LEN];

    let len = {
        let mut transport = transport.lock().unwrap();
        transport
            .read_message(&ciphertext, &mut plaintext)
            .map_err(|err| format!("noise decrypt: {err}"))?
    };

    plaintext.truncate(len);
    Ok(postcard::from_bytes(&plaintext)?)
}

async fn write_encrypted_packet<W: AsyncWrite + Unpin>(
    writer: &mut W,
    transport: &Mutex<TransportState>,
    packet: &Server,
) -> ServerResult<()> {
    let plaintext = postcard::to_extend(packet, Vec::<u8>::new())?;

    if plaintext.len() + 16 > MAX_FRAME_LEN {
        return Err("packet does not fit into one noise message".into());
    }

    let ciphertext = {
        let mut transport = transport.lock().unwrap();
        let mut ciphertext = vec![0u8; plaintext.len() + 16];
        let len = transport
            .write_message(&plaintext, &mut ciphertext)
            .map_err(|err| format!("noise encrypt: {err}"))?;
        ciphertext.truncate(len);
        ciphertext
    };

    write_frame(writer, &ciphertext).await?;
    Ok(())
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
