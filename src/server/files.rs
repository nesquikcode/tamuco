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
//!
//! The implementation is split into the `upload` child module (sessions,
//! chunk handling, finalization) and the `storage` child module (reading,
//! deleting and metadata helpers); the public paths defined here stay
//! unchanged.
//!
//! `.meta` files are sealed with a key derived from the server master key
//! (`HKDF-SHA256(MK, "tamuco/meta/v1")`, see [`crate::server::crypto`]); the
//! content bytes under `files/<sha256>` are still plaintext in phase P0.

mod storage;
#[cfg(test)]
mod tests;
mod upload;

pub use storage::{delete_file, has_file, read_chunk, read_metadata};
pub use upload::{UploadManager, UploadOutcome};
