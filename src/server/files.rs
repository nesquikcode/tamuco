//! Server-side content-addressed file storage.
//!
//! Files live under `files/` next to the server data file and are named by
//! their lowercase hex SHA-256 digest: `files/<sha256>` plus a metadata file
//! `files/<sha256>.meta`. Storing and serving both go through the router, so a
//! whole file is transferred in [`crate::protocol::FILE_CHUNK_SIZE`]-byte
//! chunks. There is deliberately no garbage collector: a file is only ever
//! removed when its owner deletes it, so hash references in chat history stay
//! valid.
//!
//! Uploads are staged in `.tmp-<sha256>-<uploader>.part` and only become
//! visible after the last chunk passes the SHA-256 check and is renamed into
//! place. Chunks must arrive in order for one digest; chunks of different
//! files may be interleaved. [`UploadManager`] keeps the staging files open
//! across chunks, so the hot path does not open, stat and close the same file
//! for every 60 KiB chunk.

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::protocol::{FILE_CHUNK_SIZE, MAX_FILE_SIZE, SHA256_HEX_LEN};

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
}

impl Default for UploadManager {
    fn default() -> Self {
        Self {
            sessions: HashMap::new(),
            dir_ready: false,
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
    pub fn new() -> Self {
        Self::default()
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

/// Reads up to [`FILE_CHUNK_SIZE`] bytes starting at `offset`.
pub fn read_chunk(files_dir: &Path, sha256: &str, offset: u64) -> Option<(bool, Vec<u8>)> {
    if !is_valid_hash(sha256) {
        return None;
    }

    let path = files_dir.join(sha256);
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if offset >= len {
        return None;
    }

    file.seek(SeekFrom::Start(offset)).ok()?;
    let wanted = FILE_CHUNK_SIZE.min((len - offset) as usize);
    let mut data = vec![0u8; wanted];
    file.read_exact(&mut data).ok()?;

    let more = (offset + wanted as u64) < len;
    Some((more, data))
}

/// True when a file with this digest is already stored.
pub fn has_file(files_dir: &Path, sha256: &str) -> bool {
    is_valid_hash(sha256) && files_dir.join(sha256).exists()
}

/// Deletes a stored file and its metadata. Returns whether anything existed.
pub fn delete_file(files_dir: &Path, sha256: &str) -> bool {
    if !is_valid_hash(sha256) {
        return false;
    }
    let removed = remove_file_if_exists(&files_dir.join(sha256));
    let _ = remove_file_if_exists(&files_dir.join(format!("{sha256}.meta")));
    removed
}

/// Reads the stored metadata JSON, if present.
pub fn read_metadata(files_dir: &Path, sha256: &str) -> Option<serde_json::Value> {
    let raw = fs::read(files_dir.join(format!("{sha256}.meta"))).ok()?;
    serde_json::from_slice(&raw).ok()
}

fn is_valid_hash(sha256: &str) -> bool {
    sha256.len() == SHA256_HEX_LEN
        && sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Verifies the staged file's digest and atomically renames it into place.
fn finalize(
    files_dir: &Path,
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

    write_metadata(files_dir, sha256, size);
    UploadOutcome::Stored { total_size: size }
}

fn write_metadata(files_dir: &Path, sha256: &str, size: u64) {
    let stored_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0);
    let metadata = serde_json::json!({
        "sha256": sha256,
        "size": size,
        "stored_at_ms": stored_at_ms,
    });
    let Ok(encoded) = serde_json::to_vec(&metadata) else {
        return;
    };

    let path = files_dir.join(format!("{sha256}.meta"));
    let temp = files_dir.join(format!("{sha256}.meta.tmp"));
    if fs::write(&temp, encoded).is_ok() && fs::rename(&temp, &path).is_err() {
        let _ = fs::remove_file(&temp);
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut encoded, "{byte:02x}");
    }
    encoded
}

fn file_len(path: &Path) -> u64 {
    fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

fn remove_file_if_exists(path: &Path) -> bool {
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tamuco-files-{name}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn upload_all(dir: &Path, uploader: Uuid, bytes: &[u8]) -> UploadOutcome {
        let sha256 = encode_hex(&Sha256::digest(bytes));
        let mut uploads = UploadManager::new();
        let mut offset = 0;
        loop {
            let end = (offset + FILE_CHUNK_SIZE).min(bytes.len());
            let outcome = uploads.handle_chunk(
                dir,
                uploader,
                &sha256,
                offset as u64,
                bytes.len() as u64,
                &bytes[offset..end],
            );
            offset = end;
            if offset >= bytes.len() {
                return outcome;
            }
            assert!(matches!(outcome, UploadOutcome::Ongoing));
        }
    }

    #[test]
    fn upload_and_read_roundtrip() {
        let dir = temp_dir("roundtrip");
        let uploader = Uuid::new_v4();
        let bytes = vec![7u8; FILE_CHUNK_SIZE * 2 + 11];

        match upload_all(&dir, uploader, &bytes) {
            UploadOutcome::Stored { total_size } => assert_eq!(total_size, bytes.len() as u64),
            _ => panic!("upload did not finish"),
        }

        let sha256 = encode_hex(&Sha256::digest(&bytes));
        assert!(has_file(&dir, &sha256));
        assert_eq!(
            read_metadata(&dir, &sha256).unwrap()["size"],
            bytes.len() as u64
        );

        let (more, chunk) = read_chunk(&dir, &sha256, 0).unwrap();
        assert!(more);
        assert_eq!(chunk, bytes[..FILE_CHUNK_SIZE]);

        let last_offset = (bytes.len() - 11) as u64;
        let (more, chunk) = read_chunk(&dir, &sha256, last_offset).unwrap();
        assert!(!more);
        assert_eq!(chunk, bytes[last_offset as usize..]);
    }

    #[test]
    fn repeated_chunk_is_accepted() {
        let dir = temp_dir("repeat");
        let uploader = Uuid::new_v4();
        let bytes = vec![1u8; 100];
        let sha256 = encode_hex(&Sha256::digest(&bytes));
        let mut uploads = UploadManager::new();

        assert!(matches!(
            uploads.handle_chunk(&dir, uploader, &sha256, 0, 100, &bytes[..40]),
            UploadOutcome::Ongoing
        ));
        // Lost acknowledgement: the same chunk is sent again.
        assert!(matches!(
            uploads.handle_chunk(&dir, uploader, &sha256, 0, 100, &bytes[..40]),
            UploadOutcome::Ongoing
        ));
        assert!(matches!(
            uploads.handle_chunk(&dir, uploader, &sha256, 40, 100, &bytes[40..]),
            UploadOutcome::Stored { total_size: 100 }
        ));
    }

    #[test]
    fn reconnect_reopens_staging_and_accepts_retry() {
        let dir = temp_dir("reconnect");
        let uploader = Uuid::new_v4();
        let bytes = vec![8u8; 100];
        let sha256 = encode_hex(&Sha256::digest(&bytes));

        let mut first_connection = UploadManager::new();
        assert!(matches!(
            first_connection.handle_chunk(&dir, uploader, &sha256, 0, 100, &bytes[..40]),
            UploadOutcome::Ongoing
        ));
        drop(first_connection);

        let mut second_connection = UploadManager::new();
        // The retry of the already staged window rebuilds the hasher from disk.
        assert!(matches!(
            second_connection.handle_chunk(&dir, uploader, &sha256, 0, 100, &bytes[..40]),
            UploadOutcome::Ongoing
        ));
        assert!(matches!(
            second_connection.handle_chunk(&dir, uploader, &sha256, 40, 100, &bytes[40..]),
            UploadOutcome::Stored { total_size: 100 }
        ));
    }

    #[test]
    fn gap_is_rejected() {
        let dir = temp_dir("gap");
        let uploader = Uuid::new_v4();
        let bytes = vec![2u8; 100];
        let sha256 = encode_hex(&Sha256::digest(&bytes));
        let mut uploads = UploadManager::new();

        assert!(matches!(
            uploads.handle_chunk(&dir, uploader, &sha256, 40, 100, &bytes[40..]),
            UploadOutcome::Rejected(_)
        ));
    }

    #[test]
    fn hash_mismatch_is_rejected_and_staging_removed() {
        let dir = temp_dir("mismatch");
        let uploader = Uuid::new_v4();
        let bytes = vec![3u8; 64];
        let wrong = "0".repeat(SHA256_HEX_LEN);
        let mut uploads = UploadManager::new();

        assert!(matches!(
            uploads.handle_chunk(&dir, uploader, &wrong, 0, 64, &bytes),
            UploadOutcome::Rejected(_)
        ));
        assert!(!has_file(&dir, &wrong));
        assert!(!dir.join(format!(".tmp-{wrong}-{uploader}.part")).exists());
    }

    #[test]
    fn interleaved_files_use_separate_sessions() {
        let dir = temp_dir("interleaved");
        let uploader = Uuid::new_v4();
        let first = vec![4u8; FILE_CHUNK_SIZE + 17];
        let second = vec![5u8; FILE_CHUNK_SIZE * 2 + 3];
        let first_sha = encode_hex(&Sha256::digest(&first));
        let second_sha = encode_hex(&Sha256::digest(&second));
        let mut uploads = UploadManager::new();

        let mut first_offset = 0;
        let mut second_offset = 0;
        let mut first_done = false;
        let mut second_done = false;

        while !first_done || !second_done {
            if !first_done {
                let end = (first_offset + FILE_CHUNK_SIZE).min(first.len());
                let outcome = uploads.handle_chunk(
                    &dir,
                    uploader,
                    &first_sha,
                    first_offset as u64,
                    first.len() as u64,
                    &first[first_offset..end],
                );
                first_offset = end;
                if first_offset >= first.len() {
                    first_done = true;
                    assert!(matches!(
                        outcome,
                        UploadOutcome::Stored { total_size } if total_size == first.len() as u64
                    ));
                } else {
                    assert!(matches!(outcome, UploadOutcome::Ongoing));
                }
            }

            if !second_done {
                let end = (second_offset + FILE_CHUNK_SIZE).min(second.len());
                let outcome = uploads.handle_chunk(
                    &dir,
                    uploader,
                    &second_sha,
                    second_offset as u64,
                    second.len() as u64,
                    &second[second_offset..end],
                );
                second_offset = end;
                if second_offset >= second.len() {
                    second_done = true;
                    assert!(matches!(
                        outcome,
                        UploadOutcome::Stored { total_size } if total_size == second.len() as u64
                    ));
                } else {
                    assert!(matches!(outcome, UploadOutcome::Ongoing));
                }
            }
        }

        assert!(has_file(&dir, &first_sha));
        assert!(has_file(&dir, &second_sha));
    }
}
