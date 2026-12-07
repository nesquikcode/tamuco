//! The authenticated session loop: packet dispatch, outgoing writer and
//! disconnect/unregister handling.

use std::sync::{Arc, Mutex};

use smol::io::AsyncWriteExt;
use smol::net::TcpStream;
use snow::TransportState;
use uuid::Uuid;

use crate::protocol::ConnectionRole;
use crate::protocol::packets::ConnectionAccess;
use crate::protocol::packets::packets::{Client, Server};
use crate::server::files::UploadManager;
use crate::server::handlers;
use crate::server::router::Connection;

use super::{ServerContext, read_encrypted_packet, write_encrypted_packet};

pub(super) async fn full_session(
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
