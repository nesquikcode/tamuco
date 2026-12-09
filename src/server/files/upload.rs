//! Upload sessions: chunk validation, staging files and finalization.

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Instant,
};

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::protocol::{FILE_CHUNK_SIZE, MAX_FILE_SIZE};
use crate::server::crypto::MasterKey;

use super::storage::{encode_hex, file_len, is_valid_hash, write_metadata};

/// Result of handling one upload chunk.
pub enum UploadOutcome {
    /// Chunk accepted; the upload is not finished yet.
    Ongoing,
    /// The complete file was verified and stored.
    Stored { total_size: u64 },
    /// The upload is invalid (bad hash, oversize, gap, mismatch).
    Rejected(String),
}

/// Open staging files kept by one connection. More files are handled by
/// closing the least recently used session; its staging file stays on disk
/// and is reopened (and re-hashed) when a later chunk arrives.
const MAX_OPEN_UPLOADS: usize = 32;

/// Per-connection upload sessions.
///
/// The connection task owns one manager and calls it from the blocking
/// executor, so disk IO never runs on the async reactor. Different
/// connections have independent managers, while the staging file name still
/// separates uploads of the same content by uploader UUID.
pub struct UploadManager {
    sessions: HashMap<(Uuid, String), UploadSession>,
    dir_ready: bool,
    /// Metadata encryption key; `None` only for the in-memory test state.
    master_key: Option<MasterKey>,
}

impl Default for UploadManager {
    fn default() -> Self {
        Self {
            sessions: HashMap::new(),
            dir_ready: false,
            master_key: None,
        }
    }
}

struct UploadSession {
    file: File,
    hasher: Sha256,
    staged: u64,
    total_size: u64,
    last_used: Instant,
}

impl UploadManager {
    /// Creates a manager that seals `files/<sha>.meta` with `master_key`.
    pub fn new(master_key: Option<MasterKey>) -> Self {
        Self {
            master_key,
            ..Self::default()
        }
    }

    /// Handles one upload chunk. `uploader` only separates staging files of
    /// concurrent uploads of the same content.
    pub fn handle_chunk(
        &mut self,
        files_dir: &Path,
        uploader: Uuid,
        sha256: &str,
        offset: u64,
        total_size: u64,
        data: &[u8],
    ) -> UploadOutcome {
        if !is_valid_hash(sha256) {
            return UploadOutcome::Rejected("malformed sha256".to_string());
        }
        if data.is_empty() {
            return UploadOutcome::Rejected("empty chunk".to_string());
        }
        if data.len() > FILE_CHUNK_SIZE {
            return UploadOutcome::Rejected(format!("chunk exceeds {FILE_CHUNK_SIZE} bytes"));
        }
        if total_size == 0 || total_size > MAX_FILE_SIZE {
            return UploadOutcome::Rejected(format!(
                "file size must be between 1 and {MAX_FILE_SIZE} bytes"
            ));
        }
        let Some(chunk_end) = offset.checked_add(data.len() as u64) else {
            return UploadOutcome::Rejected("chunk offset overflow".to_string());
        };
        if chunk_end > total_size {
            return UploadOutcome::Rejected("chunk exceeds the declared total_size".to_string());
        }

        let final_path = files_dir.join(sha256);
        let staging = staging_path(files_dir, sha256, uploader);
        let key = (uploader, sha256.to_string());

        // Idempotent: already stored, nothing left to do. The final chunk still
        // gets a `FileUploaded` so a client that lost the previous ack advances.
        if final_path.exists() {
            self.sessions.remove(&key);
            let _ = fs::remove_file(&staging);
            return UploadOutcome::Stored {
                total_size: file_len(&final_path),
            };
        }

        if !self.dir_ready {
            if let Err(err) = fs::create_dir_all(files_dir) {
                return UploadOutcome::Rejected(format!("create files dir: {err}"));
            }
            self.dir_ready = true;
        }

        if !self.sessions.contains_key(&key) {
            self.evict_oldest();
            let session = match open_session(&staging, total_size) {
                Ok(session) => session,
                Err(reason) => {
                    // The directory may have been removed while the server was
                    // running; retry `create_dir_all` on the next chunk.
                    self.dir_ready = false;
                    return UploadOutcome::Rejected(reason);
                }
            };
            self.sessions.insert(key.clone(), session);
        }

        let mut failure = None;
        let mut ready = false;
        {
            let session = self.sessions.get_mut(&key).expect("session inserted above");

            if session.total_size != total_size {
                return UploadOutcome::Rejected(format!(
                    "total_size changed from {} to {total_size}",
                    session.total_size
                ));
            }
            session.last_used = Instant::now();

            if offset > session.staged {
                return UploadOutcome::Rejected(format!(
                    "chunk offset {offset} does not follow the staged size {}",
                    session.staged
                ));
            }

            if chunk_end > session.staged {
                // `offset <= staged < chunk_end`: only a chunk that starts
                // exactly at the staged end may extend the file.
                if offset != session.staged {
                    return UploadOutcome::Rejected("chunk overlaps staged data".to_string());
                }
                match session.file.write_all(data) {
                    Ok(()) => {
                        session.hasher.update(data);
                        session.staged += data.len() as u64;
                    }
                    Err(err) => failure = Some(format!("write chunk: {err}")),
                }
            }

            if failure.is_none() {
                if session.staged > total_size {
                    failure = Some("staged file grew past total_size".to_string());
                } else if session.staged == total_size {
                    ready = true;
                }
            }
        }

        if let Some(reason) = failure {
            self.sessions.remove(&key);
            let _ = fs::remove_file(&staging);
            return UploadOutcome::Rejected(reason);
        }
        if !ready {
            return UploadOutcome::Ongoing;
        }

        // Drop the open handle before renaming: Windows refuses to rename a
        // file that is still open.
        let UploadSession {
            file,
            hasher,
            staged,
            ..
        } = self
            .sessions
            .remove(&key)
            .expect("finished session is present");
        let digest = hasher.finalize();
        drop(file);
        finalize(
            files_dir,
            self.master_key.as_ref(),
            &staging,
            &final_path,
            sha256,
            staged,
            &digest[..],
        )
    }

    fn evict_oldest(&mut self) {
        if self.sessions.len() < MAX_OPEN_UPLOADS {
            return;
        }
        if let Some(key) = self
            .sessions
            .iter()
            .min_by_key(|(_, session)| session.last_used)
            .map(|(key, _)| key.clone())
        {
            self.sessions.remove(&key);
        }
    }
}

fn open_session(staging: &Path, total_size: u64) -> Result<UploadSession, String> {
    let mut file = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(staging)
        .map_err(|err| format!("open staging file: {err}"))?;

    let staged = file
        .metadata()
        .map_err(|err| format!("stat staging file: {err}"))?
        .len();
    if staged > total_size {
        drop(file);
        let _ = fs::remove_file(staging);
        return Err("staged file grew past total_size".to_string());
    }

    // A reconnect reopens the staging file left by the previous connection.
    // Rebuild the incremental hasher from the bytes already on disk.
    let mut hasher = Sha256::new();
    if staged > 0 {
        file.seek(SeekFrom::Start(0))
            .map_err(|err| format!("seek staging file: {err}"))?;
        let mut remaining = staged;
        let mut buffer = vec![0u8; FILE_CHUNK_SIZE];
        while remaining > 0 {
            let wanted = remaining.min(FILE_CHUNK_SIZE as u64) as usize;
            file.read_exact(&mut buffer[..wanted])
                .map_err(|err| format!("read staging file: {err}"))?;
            hasher.update(&buffer[..wanted]);
            remaining -= wanted as u64;
        }
    }

    Ok(UploadSession {
        file,
        hasher,
        staged,
        total_size,
        last_used: Instant::now(),
    })
}

fn staging_path(files_dir: &Path, sha256: &str, uploader: Uuid) -> PathBuf {
    files_dir.join(format!(".tmp-{sha256}-{uploader}.part"))
}

/// Verifies the staged file's digest and atomically renames it into place.
fn finalize(
    files_dir: &Path,
    master_key: Option<&MasterKey>,
    staging: &Path,
    final_path: &Path,
    sha256: &str,
    size: u64,
    digest: &[u8],
) -> UploadOutcome {
    if encode_hex(digest) != sha256 {
        let _ = fs::remove_file(staging);
        return UploadOutcome::Rejected("sha256 mismatch after upload".to_string());
    }

    if let Err(err) = fs::rename(staging, final_path) {
        // Another uploader may have stored the same content first.
        if final_path.exists() {
            let _ = fs::remove_file(staging);
            return UploadOutcome::Stored {
                total_size: file_len(final_path),
            };
        }
        return UploadOutcome::Rejected(format!("store file: {err}"));
    }

    write_metadata(files_dir, master_key, sha256, size);
    UploadOutcome::Stored { total_size: size }
}
