//! File upload/request packet handling on the blocking executor.

use std::path::Path;

use uuid::Uuid;

use crate::protocol::packets::packets::{Client, Server};
use crate::server::files::{UploadManager, UploadOutcome};
use crate::server::router::RouterHandle;

use super::PacketOutcome;

/// Handles one file packet without holding the shared state lock.
///
/// The connection task runs this on the blocking executor, so disk IO and
/// hashing a large finished upload do not block the async reactor. The
/// connection owns `uploads`, which keeps staging files open across chunks.
pub fn handle_file_packet(
    files_dir: &Path,
    uploads: &mut UploadManager,
    router: &RouterHandle,
    uuid: Uuid,
    connection_id: u64,
    packet: Client,
) -> PacketOutcome {
    match packet {
        Client::UploadFile {
            sha256,
            offset,
            total_size,
            data,
        } => {
            let reply =
                match uploads.handle_chunk(files_dir, uuid, &sha256, offset, total_size, &data) {
                    UploadOutcome::Ongoing | UploadOutcome::Stored { .. } => Server::FileUploaded {
                        sha256: sha256.clone(),
                        total_size,
                    },
                    UploadOutcome::Rejected(reason) => Server::FileError { sha256, reason },
                };
            let _ = router.send_to_connection(connection_id, reply);
            PacketOutcome::Continue
        }

        Client::RequestFile { sha256, offset } => {
            let reply = match crate::server::files::read_chunk(files_dir, &sha256, offset) {
                Some((more, data)) => Server::FileChunk {
                    sha256,
                    offset,
                    more,
                    data,
                },
                None => Server::FileNotFound { sha256 },
            };
            let _ = router.send_to_connection(connection_id, reply);
            PacketOutcome::Continue
        }

        _ => PacketOutcome::Continue,
    }
}
