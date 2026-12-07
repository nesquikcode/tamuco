//! Pre-session handshake steps: connection request/challenge, the Noise XX
//! key exchange and the registration/recovery sessions.

use std::sync::{Arc, Mutex};

use smol::net::TcpStream;
use snow::{HandshakeState, TransportState, params::NoiseParams};
use uuid::Uuid;

use crate::protocol::ConnectionRole;
use crate::protocol::PROTOVER;
use crate::protocol::challenge::server as challenge_server;
use crate::protocol::chat::{ServerUser, UuidPair};
use crate::protocol::packets::packets::{Client, Server};
use crate::protocol::packets::{ConnectionAccess, ServerMetadata};
use crate::server::data::ServerVars;
use crate::server::frame::{MAX_FRAME_LEN, read_frame, write_frame};
use crate::server::handlers;
use crate::server::keys::NOISE_PATTERN;

use super::{
    HandshakeResult, ServerContext, ServerError, ServerResult, read_encrypted_packet,
    read_plain_packet, write_encrypted_packet, write_plain_packet,
};

const SERVER_NAME: &str = "tamuco";

pub(super) async fn handshake(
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

pub(super) async fn registration_session(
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

pub(super) async fn recovery_session(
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
