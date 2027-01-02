//! Chat cache persistence and the upload/download file-transfer queues.

use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::Ordering,
};

use crate::client::config::sanitize_file_stem;
use crate::client::path_cache;
use crate::protocol::{FILE_CHUNK_SIZE, MAX_FILE_SIZE, SHA256_HEX_LEN};

use super::cache::{sharded_path, staging_path};
use super::chats::trim_retained_history;
use super::*;

impl NetState {
    /// Restores the chat list and the newest cached messages of every
    /// configured server. Decode errors and missing files just leave the chat
    /// empty; `ensure_history` still requests the newest page after connect,
    /// and the `sent_at` dedupe merges the cache with that page.
    pub(super) fn load_chat_cache(&self, servers: &[ServerConfig]) {
        for (server_index, server) in servers.iter().enumerate() {
            let dir = self
                .chat_cache_dir
                .join(sanitize_file_stem(&server.address()));
            let Some(chats) = std::fs::read(dir.join("chats.bin"))
                .ok()
                .and_then(|bytes| postcard::from_bytes::<Vec<ClientChat>>(&bytes).ok())
                .filter(|chats| !chats.is_empty())
            else {
                continue;
            };

            for chat in &chats {
                let messages = std::fs::read(dir.join(format!("{}.bin", chat.uuid)))
                    .ok()
                    .and_then(|bytes| postcard::from_bytes::<Vec<ClientMessage>>(&bytes).ok());
                let Some(mut messages) = messages else {
                    continue;
                };
                messages.sort_by_key(|message| message.sent_at);
                // A cache file written by a build with a larger retention
                // window still must not exceed the in-memory cap.
                trim_retained_history(&mut messages, HISTORY_RETAINED_MESSAGES);
                if let Some(last) = messages.last() {
                    self.store_preview(server_index, last.clone());
                }
                self.chat_messages
                    .lock()
                    .unwrap()
                    .insert((server_index, chat.uuid), Arc::new(messages));
            }

            self.chats
                .lock()
                .unwrap()
                .insert(server_index, Arc::new(chats));
        }
    }

    /// Persists the chat list of one server. Runs on worker threads, so the
    /// lock is only held long enough to clone the shared list.
    pub(super) fn save_chats(&self, server_index: usize) {
        let chats = self.chats.lock().unwrap().get(&server_index).cloned();
        let (Some(chats), Some(dir)) = (chats, self.server_cache_dir(server_index)) else {
            return;
        };
        let Ok(bytes) = postcard::to_extend(&*chats, Vec::<u8>::new()) else {
            return;
        };
        write_atomic(&dir.join("chats.bin"), &bytes);
    }

    /// Persists the newest messages of one chat. Older pages are refetchable,
    /// so the file stays small.
    pub(super) fn save_chat_messages(&self, server_index: usize, chat: Uuid) {
        let messages = self
            .chat_messages
            .lock()
            .unwrap()
            .get(&(server_index, chat))
            .cloned();
        let (Some(messages), Some(dir)) = (messages, self.server_cache_dir(server_index)) else {
            return;
        };
        let start = messages.len().saturating_sub(CHAT_CACHE_MESSAGES_LIMIT);
        let Ok(bytes) = postcard::to_extend(&messages[start..], Vec::<u8>::new()) else {
            return;
        };
        write_atomic(&dir.join(format!("{chat}.bin")), &bytes);
    }

    /// Path of a cached file, when the digest is valid and the file exists.
    /// A file uploaded from this client is also available from its original
    /// path, so the sender never sees a download badge for its own file.
    pub fn cached_file(&self, sha256: &str) -> Option<PathBuf> {
        if !is_sha256_hex(sha256) {
            return None;
        }
        let path = sharded_path(&self.cache_dir, sha256);
        if path_cache::exists(&path) {
            return Some(path);
        }
        // Pre-sharding builds stored the blob directly in `cache/`. Move it
        // into its shard on first use; if the move fails (read-only store,
        // Windows sharing), keep serving the old path.
        let legacy = self.cache_dir.join(sha256);
        if path_cache::exists(&legacy) {
            if let Some(parent) = path.parent()
                && std::fs::create_dir_all(parent).is_ok()
                && std::fs::rename(&legacy, &path).is_ok()
            {
                path_cache::record(&legacy, false);
                path_cache::record(&path, true);
                return Some(path);
            }
            return Some(legacy);
        }
        self.local_files
            .lock()
            .unwrap()
            .get(sha256)
            .filter(|path| path_cache::exists(path))
            .cloned()
    }

    pub fn is_uploaded(&self, server_index: usize, sha256: &str) -> bool {
        self.uploaded
            .lock()
            .unwrap()
            .contains(&(server_index, sha256.to_string()))
    }

    pub(super) fn forget_uploaded(&self, server_index: usize, sha256: &str) {
        self.uploaded
            .lock()
            .unwrap()
            .remove(&(server_index, sha256.to_string()));
    }

    /// Queues a file upload. Returns `false` for an invalid digest or a file
    /// that cannot be uploaded (missing, empty or over the protocol limit).
    pub fn queue_upload(&self, server_index: usize, path: PathBuf, sha256: String) -> bool {
        if !is_sha256_hex(&sha256) {
            return false;
        }
        let Ok(metadata) = std::fs::metadata(&path) else {
            return false;
        };
        let total_size = metadata.len();
        if total_size == 0 || total_size > MAX_FILE_SIZE {
            return false;
        }

        self.local_files
            .lock()
            .unwrap()
            .insert(sha256.clone(), path.clone());
        path_cache::record(&path, true);

        // Keep the sender's bytes in the shared cache so the attachment is
        // available immediately after a restart. The copy is detached: a slow
        // disk must not delay the send and a failure just falls back to a
        // download from the server.
        {
            let cache_dir = self.cache_dir.clone();
            let source = path.clone();
            let sha256 = sha256.clone();
            let _ = std::thread::Builder::new()
                .name("tamuco-local-copy".to_string())
                .spawn(move || copy_uploaded_file(&cache_dir, &source, &sha256));
        }

        let key = (server_index, sha256.clone());
        if self.uploaded.lock().unwrap().contains(&key) {
            return true;
        }
        let mut uploads = self.uploads.lock().unwrap();
        if uploads
            .iter()
            .any(|job| job.server_index == server_index && job.sha256 == sha256)
        {
            return true;
        }
        uploads.push(UploadJob {
            server_index,
            sha256,
            total_size,
            path,
            offset: 0,
        });
        drop(uploads);

        self.file_errors.lock().unwrap().remove(&key);
        true
    }

    /// True while this server still has file chunks to receive.
    pub fn upload_pending(&self, server_index: usize) -> bool {
        self.uploads
            .lock()
            .unwrap()
            .iter()
            .any(|job| job.server_index == server_index)
    }

    pub fn upload_error(&self, server_index: usize, sha256: &str) -> Option<String> {
        self.file_errors
            .lock()
            .unwrap()
            .get(&(server_index, sha256.to_string()))
            .cloned()
    }

    /// Fraction of a queued upload the server has acknowledged. `None` means
    /// the file is not queued (already stored, failed, or never requested).
    pub fn upload_progress(&self, server_index: usize, sha256: &str) -> Option<f32> {
        let uploads = self.uploads.lock().unwrap();
        let job = uploads
            .iter()
            .find(|job| job.server_index == server_index && job.sha256 == sha256)?;
        if job.total_size == 0 {
            return Some(1.0);
        }
        Some((job.offset as f32 / job.total_size as f32).clamp(0.0, 1.0))
    }

    /// Reads the next window of chunks from several queued files.
    ///
    /// Files are served round-robin inside the window, so all progress bars
    /// move and a small attachment does not wait for a large one. Each file's
    /// chunks remain in order, which is what the server requires. Sending a
    /// window before reading acknowledgements removes the per-chunk round trip
    /// that otherwise limits uploads to one chunk per RTT.
    pub(super) fn next_upload_batch(&self, server_index: usize) -> Vec<UploadChunk> {
        let mut jobs = {
            let uploads = self.uploads.lock().unwrap();
            uploads
                .iter()
                .filter(|job| job.server_index == server_index && job.offset < job.total_size)
                .cloned()
                .collect::<Vec<_>>()
        };
        if jobs.is_empty() {
            return Vec::new();
        }

        // Least-progressed first. Cross multiplication avoids float rounding
        // for files with different sizes.
        jobs.sort_by(|left, right| {
            let left_progress = left.offset as u128 * right.total_size as u128;
            let right_progress = right.offset as u128 * left.total_size as u128;
            left_progress
                .cmp(&right_progress)
                .then_with(|| left.sha256.cmp(&right.sha256))
        });
        jobs.truncate(UPLOAD_BATCH_FILES);

        struct Reader {
            job: UploadJob,
            file: File,
            next_offset: u64,
        }

        let mut readers = Vec::new();
        for job in jobs {
            let mut file = match File::open(&job.path) {
                Ok(file) => file,
                Err(err) => {
                    self.fail_upload(
                        server_index,
                        &job.sha256,
                        format!("open '{}': {err}", job.path.display()),
                    );
                    continue;
                }
            };
            if let Err(err) = file.seek(SeekFrom::Start(job.offset)) {
                self.fail_upload(
                    server_index,
                    &job.sha256,
                    format!("read '{}': {err}", job.path.display()),
                );
                continue;
            }
            readers.push(Reader {
                next_offset: job.offset,
                job,
                file,
            });
        }

        let mut chunks = Vec::new();
        while chunks.len() < UPLOAD_WINDOW_CHUNKS {
            let mut progressed = false;
            for reader in &mut readers {
                if chunks.len() >= UPLOAD_WINDOW_CHUNKS {
                    break;
                }
                if reader.next_offset >= reader.job.total_size {
                    continue;
                }

                let wanted = (reader.job.total_size - reader.next_offset)
                    .min(FILE_CHUNK_SIZE as u64) as usize;
                let mut data = vec![0u8; wanted];
                if let Err(err) = reader.file.read_exact(&mut data) {
                    self.fail_upload(
                        server_index,
                        &reader.job.sha256,
                        format!("read '{}': {err}", reader.job.path.display()),
                    );
                    reader.next_offset = reader.job.total_size;
                    continue;
                }

                chunks.push(UploadChunk {
                    sha256: reader.job.sha256.clone(),
                    offset: reader.next_offset,
                    total_size: reader.job.total_size,
                    data,
                });
                reader.next_offset += wanted as u64;
                progressed = true;
            }
            if !progressed {
                break;
            }
        }

        chunks
    }

    pub(super) fn advance_upload(&self, server_index: usize, sha256: &str, sent: u64) {
        let mut uploads = self.uploads.lock().unwrap();
        let Some(position) = uploads
            .iter()
            .position(|job| job.server_index == server_index && job.sha256 == sha256)
        else {
            return;
        };

        let done = {
            let job = &mut uploads[position];
            job.offset = (job.offset + sent).min(job.total_size);
            job.offset >= job.total_size
        };

        if done {
            uploads.remove(position);
            self.uploaded
                .lock()
                .unwrap()
                .insert((server_index, sha256.to_string()));
        }
        self.bump_revision();
    }

    pub(super) fn fail_upload(&self, server_index: usize, sha256: &str, reason: String) {
        self.uploads
            .lock()
            .unwrap()
            .retain(|job| !(job.server_index == server_index && job.sha256 == sha256));
        self.file_errors
            .lock()
            .unwrap()
            .insert((server_index, sha256.to_string()), reason.clone());

        // A chat that references this avatar cannot be created with a hash the
        // server never stored; report the failure through the chat dialog.
        let referenced = self
            .chat_creates
            .lock()
            .unwrap()
            .get(&server_index)
            .and_then(|request| request.avatar_sha256.as_deref())
            == Some(sha256);
        if referenced {
            self.fail_chat_create(server_index, format!("avatar upload failed: {reason}"));
        }
        self.bump_revision();
    }

    /// Queues a download whose size is unknown (for example an avatar).
    pub fn queue_download(&self, server_index: usize, sha256: &str) -> bool {
        self.queue_download_sized(server_index, sha256, None)
    }

    /// Queues a download unless the file is already cached. Returns `false`
    /// only for an invalid digest or when staging cannot be created.
    pub fn queue_download_sized(
        &self,
        server_index: usize,
        sha256: &str,
        total_size: Option<u64>,
    ) -> bool {
        if !is_sha256_hex(sha256) {
            return false;
        }
        if self.cached_file(sha256).is_some() {
            return true;
        }
        if total_size.is_some_and(|size| size == 0 || size > MAX_FILE_SIZE) {
            self.file_errors.lock().unwrap().insert(
                (server_index, sha256.to_string()),
                "invalid attachment size".to_string(),
            );
            return false;
        }

        let mut downloads = self.downloads.lock().unwrap();
        if downloads
            .iter()
            .any(|job| job.server_index == server_index && job.sha256 == sha256)
        {
            return true;
        }

        let staging = staging_path(&self.cache_dir, server_index, sha256);
        if let Some(parent) = staging.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            self.file_errors.lock().unwrap().insert(
                (server_index, sha256.to_string()),
                format!("create cache directory: {err}"),
            );
            return false;
        }
        if let Err(err) = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&staging)
        {
            self.file_errors.lock().unwrap().insert(
                (server_index, sha256.to_string()),
                format!("create staging file: {err}"),
            );
            return false;
        }

        // A known size is split into fixed chunks; workers may fetch any
        // chunk in any order and write it at its final offset. Unknown sizes
        // use one ordered stream.
        let pending = total_size
            .map(|total| {
                let mut offsets = VecDeque::new();
                let mut offset = 0;
                while offset < total {
                    offsets.push_back(offset);
                    offset += FILE_CHUNK_SIZE as u64;
                }
                offsets
            })
            .unwrap_or_default();

        downloads.push(DownloadJob {
            server_index,
            sha256: sha256.to_string(),
            total_size,
            staging,
            in_flight: HashSet::new(),
            received: HashSet::new(),
            pending,
            received_bytes: 0,
            next_offset: 0,
        });
        drop(downloads);

        self.file_errors
            .lock()
            .unwrap()
            .remove(&(server_index, sha256.to_string()));
        self.bump_revision();
        true
    }

    /// Updates the automatic download threshold. `0` turns it off.
    pub fn set_auto_download_limit(&self, limit: u64) {
        self.auto_download_limit.store(limit, Ordering::Relaxed);
    }

    /// Queues every attachment that fits the automatic download limit.
    /// Called for stored messages, both history and live traffic.
    pub(super) fn auto_download_attachments(
        &self,
        server_index: usize,
        attachments: &[Attachments],
    ) {
        let limit = self.auto_download_limit.load(Ordering::Relaxed);
        if limit == 0 {
            return;
        }
        // Check what is already local under a short lock; staging the files
        // below does synchronous I/O and must not block other file lookups.
        let pending: Vec<(String, Option<u64>)> = {
            let local = self.local_files.lock().unwrap();
            attachments
                .iter()
                .filter_map(|attachment| {
                    let sha256 = attachment.file_sha256()?;
                    if local.contains_key(sha256) || !should_auto_download(attachment.size(), limit)
                    {
                        return None;
                    }
                    Some((sha256.to_string(), attachment.size()))
                })
                .collect()
        };
        for (sha256, size) in pending {
            self.queue_download_sized(server_index, &sha256, size);
        }
    }

    pub fn download_pending(&self, server_index: usize) -> bool {
        self.downloads
            .lock()
            .unwrap()
            .iter()
            .any(|job| job.server_index == server_index)
    }

    pub fn download_error(&self, server_index: usize, sha256: &str) -> Option<String> {
        self.file_errors
            .lock()
            .unwrap()
            .get(&(server_index, sha256.to_string()))
            .cloned()
    }

    /// Fraction of an in-flight download. `None` when it is not queued or its
    /// size is unknown.
    pub fn download_progress(&self, server_index: usize, sha256: &str) -> Option<f32> {
        let downloads = self.downloads.lock().unwrap();
        let job = downloads
            .iter()
            .find(|job| job.server_index == server_index && job.sha256 == sha256)?;
        let total = job.total_size?;
        (total > 0).then(|| (job.received_bytes as f32 / total as f32).clamp(0.0, 1.0))
    }

    /// True while the file has a queued or active download, even when the
    /// attachment did not carry its size.
    pub fn is_downloading(&self, server_index: usize, sha256: &str) -> bool {
        self.downloads
            .lock()
            .unwrap()
            .iter()
            .any(|job| job.server_index == server_index && job.sha256 == sha256)
    }

    /// Reserves one chunk for a download worker. Known-size files can have
    /// several chunks in flight; unknown-size files are reserved as a whole.
    /// The least-loaded file wins, so several attachments move together.
    pub(super) fn claim_download_chunk(&self, server_index: usize) -> Option<DownloadClaim> {
        let mut downloads = self.downloads.lock().unwrap();

        let mut best = None;
        for (index, job) in downloads.iter().enumerate() {
            if job.server_index != server_index {
                continue;
            }
            let available = if job.total_size.is_some() {
                !job.pending.is_empty()
            } else {
                job.in_flight.is_empty()
            };
            if !available {
                continue;
            }
            let load = job.in_flight.len();
            if best.is_none_or(|current: usize| load < downloads[current].in_flight.len()) {
                best = Some(index);
            }
        }

        let index = best?;
        let job = &mut downloads[index];
        if job.total_size.is_some() {
            while let Some(offset) = job.pending.pop_front() {
                if job.received.contains(&offset) || job.in_flight.contains(&offset) {
                    continue;
                }
                job.in_flight.insert(offset);
                return Some(DownloadClaim {
                    sha256: job.sha256.clone(),
                    offset,
                });
            }
            None
        } else {
            let offset = job.next_offset;
            job.in_flight.insert(offset);
            Some(DownloadClaim {
                sha256: job.sha256.clone(),
                offset,
            })
        }
    }

    /// Returns an unfinished chunk to the queue after a connection failure.
    pub(super) fn release_download_chunk(&self, server_index: usize, sha256: &str, offset: u64) {
        let mut downloads = self.downloads.lock().unwrap();
        let Some(job) = downloads
            .iter_mut()
            .find(|job| job.server_index == server_index && job.sha256 == sha256)
        else {
            return;
        };
        if job.in_flight.remove(&offset) && job.total_size.is_some() {
            job.pending.push_back(offset);
        }
    }

    /// Drops reservations left by the previous session generation.
    pub(super) fn reset_download_claims(&self, server_index: usize) {
        let mut downloads = self.downloads.lock().unwrap();
        for job in downloads
            .iter_mut()
            .filter(|job| job.server_index == server_index)
        {
            if job.total_size.is_some() {
                for offset in job.in_flight.drain() {
                    job.pending.push_back(offset);
                }
            } else {
                job.in_flight.clear();
            }
        }
    }

    /// Writes one received chunk. Returns `true` when the whole file is now
    /// stored and the job was removed.
    pub(super) fn receive_download_chunk(
        &self,
        server_index: usize,
        sha256: &str,
        offset: u64,
        more: bool,
        data: &[u8],
    ) -> Result<bool, String> {
        // Validate and claim the chunk under the lock, then write it outside:
        // the UI locks the same list to paint download progress, and a flash
        // write must not stall a frame. Claiming `received` before the write
        // keeps a duplicate reply from being counted twice.
        let staging = {
            let mut downloads = self.downloads.lock().unwrap();
            let Some(position) = downloads
                .iter()
                .position(|job| job.server_index == server_index && job.sha256 == sha256)
            else {
                return Err("download is not pending".to_string());
            };

            let job = &downloads[position];
            let total = job.total_size;
            if let Some(expected) = total {
                if offset % FILE_CHUNK_SIZE as u64 != 0 || offset >= expected {
                    return Err(format!(
                        "invalid chunk offset {offset} for {expected} bytes"
                    ));
                }
                let wanted = (expected - offset).min(FILE_CHUNK_SIZE as u64) as usize;
                if data.len() != wanted {
                    return Err(format!(
                        "chunk at {offset} has {} bytes, expected {wanted}",
                        data.len()
                    ));
                }
            } else if offset != job.next_offset {
                return Err(format!(
                    "chunk offset {offset} does not follow {}",
                    job.next_offset
                ));
            }

            // A stale worker can arrive after its reservation was reset. The
            // bytes are identical, so ignore the duplicate instead of failing
            // the whole download.
            if job.received.contains(&offset) {
                downloads[position].in_flight.remove(&offset);
                return Ok(false);
            }

            let staging = job.staging.clone();
            let job = &mut downloads[position];
            job.received.insert(offset);
            job.in_flight.remove(&offset);
            staging
        };

        {
            let mut file = OpenOptions::new()
                .write(true)
                .open(&staging)
                .map_err(|err| format!("open staging file: {err}"))?;
            file.seek(SeekFrom::Start(offset))
                .map_err(|err| format!("seek staging file: {err}"))?;
            file.write_all(data)
                .map_err(|err| format!("write chunk: {err}"))?;
        }

        let mut downloads = self.downloads.lock().unwrap();
        let Some(position) = downloads
            .iter()
            .position(|job| job.server_index == server_index && job.sha256 == sha256)
        else {
            // The job was cancelled while this chunk was being written.
            return Ok(false);
        };
        let complete = {
            let job = &mut downloads[position];
            job.received_bytes += data.len() as u64;

            match job.total_size {
                Some(total) => {
                    if job.received_bytes > total {
                        return Err(format!(
                            "downloaded {} bytes, expected {total}",
                            job.received_bytes
                        ));
                    }
                    job.received_bytes == total
                }
                None => !more,
            }
        };

        if !complete {
            let job = &mut downloads[position];
            if job.total_size.is_none() {
                job.next_offset = offset + data.len() as u64;
            }
            self.bump_revision();
            return Ok(false);
        }

        let job = &downloads[position];
        if let Some(expected) = job.total_size
            && job.received_bytes != expected
        {
            return Err(format!(
                "downloaded {} bytes, expected {expected}",
                job.received_bytes
            ));
        }

        let staging = job.staging.clone();
        let sha256 = job.sha256.clone();
        let final_path = sharded_path(&self.cache_dir, &sha256);
        if let Some(parent) = final_path.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            let _ = std::fs::remove_file(&staging);
            downloads.remove(position);
            return Err(format!("create cache directory: {err}"));
        }
        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        if let Err(err) = std::fs::rename(&staging, &final_path) {
            let _ = std::fs::remove_file(&staging);
            downloads.remove(position);
            return Err(format!("store downloaded file: {err}"));
        }
        // The UI asks `cached_file` on every frame; publish the finished file
        // now instead of waiting for a cached negative lookup to expire.
        path_cache::record(&final_path, true);
        downloads.remove(position);
        drop(downloads);
        self.file_errors
            .lock()
            .unwrap()
            .remove(&(server_index, sha256.to_string()));
        self.bump_revision();

        Ok(true)
    }

    pub(super) fn fail_download(&self, server_index: usize, sha256: &str, reason: String) {
        let mut downloads = self.downloads.lock().unwrap();
        if let Some(position) = downloads
            .iter()
            .position(|job| job.server_index == server_index && job.sha256 == sha256)
        {
            let job = downloads.remove(position);
            let _ = std::fs::remove_file(&job.staging);
        }
        drop(downloads);

        self.file_errors
            .lock()
            .unwrap()
            .insert((server_index, sha256.to_string()), reason);
        self.bump_revision();
    }
}

/// Writes `bytes` to `path` through a temporary file, so a crash or a failed
/// rename never leaves a half-written cache file behind.
fn write_atomic(path: &Path, bytes: &[u8]) {
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(err) = std::fs::create_dir_all(parent) {
        eprintln!(
            "tamuco: failed to create chat cache directory '{}': {err}",
            parent.display()
        );
        return;
    }

    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);

    if let Err(err) = std::fs::write(&tmp, bytes) {
        eprintln!(
            "tamuco: failed to write chat cache file '{}': {err}",
            tmp.display()
        );
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    // `rename` replaces the destination on Unix but not on Windows.
    let _ = std::fs::remove_file(path);
    if let Err(err) = std::fs::rename(&tmp, path) {
        eprintln!(
            "tamuco: failed to store chat cache file '{}': {err}",
            path.display()
        );
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Copies a just-uploaded file into `cache/AA/BB/<sha256>` on a detached
/// thread, so the sender still has its attachment after a restart. Any
/// failure is harmless: the file is downloaded from the server later.
fn copy_uploaded_file(cache_dir: &Path, source: &Path, sha256: &str) {
    let final_path = sharded_path(cache_dir, sha256);
    if final_path.exists() {
        path_cache::record(&final_path, true);
        return;
    }

    // Must not look like a digest, so `cached_file` never returns a partial
    // file while the copy is running.
    let Some(shard) = final_path.parent() else {
        return;
    };
    let staging = shard.join(format!("{sha256}.upload-part"));
    let result = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(shard)?;
        std::fs::copy(source, &staging)?;
        if final_path.exists() {
            let _ = std::fs::remove_file(&final_path);
        }
        std::fs::rename(&staging, &final_path)?;
        Ok(())
    })();
    match result {
        Ok(()) => path_cache::record(&final_path, true),
        Err(_) => {
            let _ = std::fs::remove_file(&staging);
        }
    }
}

/// Whether an attachment of this size may download without a click.
///
/// `limit == 0` disables automatic downloads. Attachments without a size in
/// their metadata (legacy photos) are treated as small enough.
pub(super) fn should_auto_download(size: Option<u64>, limit: u64) -> bool {
    limit > 0 && size.is_none_or(|size| size > 0 && size <= limit)
}

/// Lowercase hex SHA-256 digest, the only form the server stores.
pub(super) fn is_sha256_hex(value: &str) -> bool {
    value.len() == SHA256_HEX_LEN
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
