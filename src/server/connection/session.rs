//! The authenticated session loop: packet dispatch, outgoing writer and
//! disconnect/unregister handling.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use smol::io::AsyncWriteExt;
use smol::net::TcpStream;
use snow::TransportState;
use uuid::Uuid;

use crate::protocol::ConnectionRole;
use crate::protocol::packets::ConnectionAccess;
use crate::protocol::packets::packets::{Client, Server};
use crate::protocol::plugin::PLUGIN_API_VERSION;
use crate::server::files::UploadManager;
use crate::server::handlers;
use crate::server::plugins::PluginDispatch;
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
    // state; take the directory and the metadata key once so chunk handling
    // never holds the lock. The manager is connection-local: it keeps staging
    // files open across interleaved chunks of several uploads and closes them
    // when the connection ends.
    let (files_dir, master_key) = {
        let vars = ctx.vars.lock().unwrap();
        (vars.files_dir.clone(), vars.master_key().cloned())
    };
    let uploads = Arc::new(Mutex::new(UploadManager::new(master_key)));

    ctx.router.register(Connection {
        id,
        uuid: real_uuid,
        virtual_uuid,
        access: ConnectionAccess::FULL,
        outgoing,
        role,
    });

    // Advertise plugins as the first encrypted session packet, before the
    // read loop can answer anything. It shares the connection's outgoing
    // channel, so responses queued later are written after it. File-transfer
    // sockets use a strict request/response stream and never get adverts.
    if role == ConnectionRole::Session {
        let host = ctx.plugins.lock().unwrap();
        if !host.is_empty() {
            let _ = ctx.router.send_to(
                real_uuid,
                Server::PluginAdverts {
                    api: PLUGIN_API_VERSION,
                    plugins: host.adverts(),
                    required: host.required(),
                },
            );
        }
    }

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
                // Plugin negotiation is handled here and never reaches
                // `handle_packet`: the session owns the API version check and
                // the required-plugin gate.
                Client::PluginHello { api, plugins } => {
                    if api != PLUGIN_API_VERSION {
                        ctx.logger.warn(&format!(
                            "{real_uuid}: unsupported plugin api {api}; ignoring PluginHello"
                        ));
                        handlers::PacketOutcome::Continue
                    } else {
                        let missing = ctx.plugins.lock().unwrap().missing_required(&plugins);
                        if missing.is_empty() {
                            handlers::PacketOutcome::Continue
                        } else {
                            ctx.logger.debug(&format!(
                                "{real_uuid}: missing required plugins {missing:?}"
                            ));
                            let _ = ctx
                                .router
                                .send_to(real_uuid, Server::PluginRequired { missing });
                            // Let the write loop flush the rejection before the
                            // session is torn down.
                            smol::Timer::after(Duration::from_millis(50)).await;
                            handlers::PacketOutcome::Close
                        }
                    }
                }
                Client::Plugin { plugin_id, payload } => {
                    let mut vars = ctx.vars.lock().unwrap();
                    let mut plugins = ctx.plugins.lock().unwrap();
                    let dispatch = plugins.handle_packet(
                        real_uuid,
                        ConnectionAccess::FULL,
                        &mut vars,
                        &ctx.router,
                        &ctx.logger,
                        plugin_id,
                        &payload,
                    );
                    drop(plugins);
                    drop(vars);

                    match dispatch {
                        PluginDispatch::Unknown => {
                            let _ = ctx.router.send_to(
                                real_uuid,
                                Server::PluginError {
                                    plugin_id,
                                    reason: String::from("no such plugin"),
                                },
                            );
                        }
                        PluginDispatch::Handled => {}
                        PluginDispatch::Reply { plugin_id, payload } => {
                            let _ = ctx
                                .router
                                .send_to(real_uuid, Server::Plugin { plugin_id, payload });
                        }
                        PluginDispatch::Error { plugin_id, reason } => {
                            let _ = ctx
                                .router
                                .send_to(real_uuid, Server::PluginError { plugin_id, reason });
                        }
                    }

                    handlers::PacketOutcome::Continue
                }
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
                    let mut plugins = ctx.plugins.lock().unwrap();
                    handlers::handle_packet(
                        &mut vars,
                        &ctx.router,
                        &mut plugins,
                        real_uuid,
                        packet,
                        &ctx.logger,
                    )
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
