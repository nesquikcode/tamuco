//! Reading, deleting and metadata helpers for stored files.

use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::protocol::{FILE_CHUNK_SIZE, SHA256_HEX_LEN};
use crate::server::crypto::{self, MasterKey};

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
///
/// Metadata written by this build is an at-rest envelope; a legacy plaintext
/// JSON file is still accepted. `master_key = None` can only read the legacy
/// form (the in-memory test state has no key).
pub fn read_metadata(
    files_dir: &Path,
    sha256: &str,
    master_key: Option<&MasterKey>,
) -> Option<serde_json::Value> {
    let raw = fs::read(files_dir.join(format!("{sha256}.meta"))).ok()?;
    let plaintext = if crypto::is_envelope(&raw) {
        let key = master_key?;
        crypto::open(&key.meta_key(), &raw).ok()?
    } else {
        raw
    };
    serde_json::from_slice(&plaintext).ok()
}

pub(super) fn is_valid_hash(sha256: &str) -> bool {
    sha256.len() == SHA256_HEX_LEN
        && sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Writes the metadata JSON as an at-rest envelope.
///
/// `master_key = None` only exists for the in-memory unit-test state. Metadata
/// is then not written at all: writing it in plaintext would silently downgrade
/// the on-disk format, and no production path runs without a key.
pub(super) fn write_metadata(
    files_dir: &Path,
    master_key: Option<&MasterKey>,
    sha256: &str,
    size: u64,
) {
    let Some(master_key) = master_key else {
        eprintln!("tamuco: refusing to write file metadata without a master key");
        return;
    };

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
    let sealed = crypto::seal(&master_key.meta_key(), &encoded);

    let path = files_dir.join(format!("{sha256}.meta"));
    let temp = files_dir.join(format!("{sha256}.meta.tmp"));
    if fs::write(&temp, sealed).is_ok() && fs::rename(&temp, &path).is_err() {
        let _ = fs::remove_file(&temp);
    }
}

pub(super) fn encode_hex(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut encoded, "{byte:02x}");
    }
    encoded
}

pub(super) fn file_len(path: &Path) -> u64 {
    fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

fn remove_file_if_exists(path: &Path) -> bool {
    match fs::remove_file(path) {
        Ok(()) => true,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => false,
    }
}
