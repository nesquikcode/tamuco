//! Per-connection server task: handshake, registration/recovery and the
//! authenticated session loop.
//!
//! The module root keeps the shared types ([`ServerContext`],
//! [`serve_connection`]) plus the plain/encrypted packet IO glue. The
//! pre-session steps live in `handshake`, the authenticated loop in `session`.

mod handshake;
mod session;

use std::{
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use smol::io::{AsyncRead, AsyncWrite};
use smol::net::TcpStream;
use snow::TransportState;
use uuid::Uuid;

use crate::logging::logger::Logger;
use crate::protocol::packets::ConnectionAccess;
use crate::protocol::ConnectionRole;
use crate::protocol::challenge::server as challenge_server;
use crate::protocol::packets::packets::{Client, Server};
use crate::server::data::ServerVars;
use crate::server::frame::{MAX_FRAME_LEN, read_frame, write_frame};
use crate::server::plugins::PluginHost;
use crate::server::router::RouterHandle;

pub type ServerError = Box<dyn std::error::Error + Send + Sync>;
type ServerResult<T> = Result<T, ServerError>;

/// Difficulty is measured in leading zero bits of
/// SHA-256(seed || counter_le). Tune to the desired 1-2 second client budget.
pub const CHALLENGE_DIFFICULTY: u8 = 20;

/// Full pre-encryption handshake deadline. The challenge timestamp check is
/// stricter (2 seconds) once the response arrives.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct ServerContext {
    pub vars: Arc<Mutex<ServerVars>>,
    pub router: RouterHandle,
    /// Loaded plugins, shared by every connection. Empty by default.
    pub plugins: Arc<Mutex<PluginHost>>,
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

    let handshake = smol::future::race(handshake::handshake(&mut stream, client_ip, &ctx), async {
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
        if let Err(err) =
            handshake::registration_session(&mut stream, &transport, &ctx, auth_uuid).await
        {
            ctx.logger
                .debug(&format!("{peer}: registration session ended: {err}"));
            return;
        }

        ctx.logger
            .debug(&format!("{peer}: uuid {real_uuid} finished registration"));
    }

    if access == ConnectionAccess::RECOVERY {
        if let Err(err) =
            handshake::recovery_session(&mut stream, &transport, &ctx, auth_uuid, &remote_static)
                .await
        {
            ctx.logger
                .debug(&format!("{peer}: recovery session ended: {err}"));
            return;
        }

        ctx.logger
            .debug(&format!("{peer}: uuid {real_uuid} recovered to FULL"));
    }

    session::full_session(stream, transport, ctx, real_uuid, virtual_uuid, role).await;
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
