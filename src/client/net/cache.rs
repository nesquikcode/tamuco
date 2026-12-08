//! Cache sharding, the cached-file hierarchy shown by the memory page and
//! deletion of selected blobs.
//!
//! Files are stored osu!-style under `cache/AA/BB/<sha256>`, where `AA` and
//! `BB` are the first four hex characters of the digest. That keeps any one
//! directory small on Android's FUSE-backed storage. Files written by older
//! builds lived directly in `cache/<sha256>`; [`NetState::cached_file`]
//! migrates them on first use, so no separate migration pass is needed.
//!
//! The memory page paints `Server -> Image/Video/Audio/Files -> file (size)`.
//! Building that hierarchy walks the cache directory once at startup on a
//! detached thread and keeps the result in [`NetState::cache_analysis`]; the
//! UI only reads the memoized tree.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    thread,
};

use crate::client::display::user_name;
use crate::client::path_cache;
use crate::protocol::chat::Attachments;

use super::NetState;
use super::files::is_sha256_hex;

/// Bucket a cached file is shown under.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CacheKind {
    Image,
    Video,
    Audio,
    File,
}

impl CacheKind {
    /// Display order inside one server, matching the memory page.
    pub const ALL: [Self; 4] = [Self::Image, Self::Video, Self::Audio, Self::File];

    pub fn label(self) -> &'static str {
        match self {
            Self::Image => "Images",
            Self::Video => "Videos",
            Self::Audio => "Audio",
            Self::File => "Files",
        }
    }
}

/// One blob on disk as the memory page needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedBlob {
    pub sha256: String,
    pub name: String,
    /// Actual bytes on disk, not the size claimed by the attachment metadata.
    pub size: u64,
    pub kind: CacheKind,
}

/// One top-level node of the tree: a configured server, or the group of files
/// no cached message references any more.
#[derive(Clone, Debug)]
pub struct CacheGroup {
    /// `None` for the unlinked bucket.
    pub server_index: Option<usize>,
    pub label: String,
    /// Sorted by kind, then largest first.
    pub blobs: Vec<CachedBlob>,
}

impl CacheGroup {
    /// Stable key for expansion/checkbox state, independent of the label.
    pub fn key(&self) -> String {
        match self.server_index {
            Some(index) => format!("server-{index}"),
            None => "unlinked".to_string(),
        }
    }

    pub fn total_size(&self) -> u64 {
        self.blobs.iter().map(|blob| blob.size).sum()
    }

    pub fn blobs_of(&self, kind: CacheKind) -> impl Iterator<Item = &CachedBlob> {
        self.blobs.iter().filter(move |blob| blob.kind == kind)
    }
}

/// Memoized result of one cache scan.
#[derive(Clone, Debug, Default)]
pub struct CacheAnalysis {
    pub groups: Vec<CacheGroup>,
    /// Sum over unique digests; a file referenced by two servers is stored
    /// once and must not count twice.
    pub total_size: u64,
}

impl CacheAnalysis {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    pub fn hashes(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut hashes = Vec::new();
        for blob in self.groups.iter().flat_map(|group| group.blobs.iter()) {
            if seen.insert(blob.sha256.as_str()) {
                hashes.push(blob.sha256.clone());
            }
        }
        hashes
    }

    /// Size of the given digests, counting a shared file once.
    pub fn selected_size(&self, selected: &HashSet<String>) -> u64 {
        let mut seen = HashSet::new();
        self.groups
            .iter()
            .flat_map(|group| group.blobs.iter())
            .filter(|blob| selected.contains(&blob.sha256))
            .filter(|blob| seen.insert(blob.sha256.as_str()))
            .map(|blob| blob.size)
            .sum()
    }
}

/// Result of deleting cache blobs. A partial failure still reports what was
/// removed so the page can refresh and show the first error.
#[derive(Clone, Debug, Default)]
pub struct DeletedCache {
    pub files: usize,
    pub bytes: u64,
    pub error: Option<String>,
}

/// `cache/AA/BB/<sha256>`.
pub(super) fn sharded_path(cache_dir: &Path, sha256: &str) -> PathBuf {
    debug_assert!(is_sha256_hex(sha256), "cache paths need a full digest");
    cache_dir
        .join(&sha256[..2])
        .join(&sha256[2..4])
        .join(sha256)
}

/// Staging file next to its final shard. `cache` and `chats` share a
/// filesystem, so the finishing rename stays atomic.
pub(super) fn staging_path(cache_dir: &Path, server_index: usize, sha256: &str) -> PathBuf {
    debug_assert!(is_sha256_hex(sha256), "cache paths need a full digest");
    cache_dir
        .join(&sha256[..2])
        .join(&sha256[2..4])
        .join(format!(".tmp-{server_index}-{sha256}.part"))
}

/// Metadata learned from cached messages for one digest.
#[derive(Clone, Debug, Default)]
struct BlobMeta {
    name: Option<String>,
    kind: Option<CacheKind>,
    servers: HashSet<usize>,
}

impl NetState {
    /// Starts the background cache scan unless a hierarchy is already known.
    ///
    /// Called once at startup. The scan reads chat caches and the blob
    /// directory on its own thread; the UI sees `None` until it lands and
    /// repaints through the normal revision poll.
    pub fn start_cache_analysis(self: &Arc<Self>) {
        if self.cache_analysis.lock().unwrap().is_some() {
            return;
        }
        let net = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("tamuco-cache-scan".to_string())
            .spawn(move || {
                let analysis = net.build_cache_analysis();
                *net.cache_analysis.lock().unwrap() = Some(Arc::new(analysis));
                net.bump_revision();
            });
        if let Err(err) = spawned {
            eprintln!("tamuco: failed to start cache analysis: {err}");
        }
    }

    pub fn cache_analysis(&self) -> Option<Arc<CacheAnalysis>> {
        self.cache_analysis.lock().unwrap().clone()
    }

    /// Deletes cached blobs by digest, together with the legacy flat path a
    /// pre-sharding build may have left behind. Updates the memoized analysis
    /// in place so the page reflects the deletion on the next frame.
    pub fn delete_cached_files(&self, hashes: &[String]) -> DeletedCache {
        let mut deleted = DeletedCache::default();
        for sha256 in hashes {
            if !is_sha256_hex(sha256) {
                continue;
            }
            let mut removed_here = false;
            let sharded = sharded_path(&self.cache_dir, sha256);
            for path in [sharded, self.cache_dir.join(sha256)] {
                match std::fs::metadata(&path) {
                    Ok(meta) if meta.is_file() => match std::fs::remove_file(&path) {
                        Ok(()) => {
                            path_cache::record(&path, false);
                            deleted.files += 1;
                            deleted.bytes += meta.len();
                            removed_here = true;
                        }
                        Err(err) if deleted.error.is_none() => {
                            deleted.error = Some(format!("delete '{}': {err}", path.display()));
                        }
                        Err(_) => {}
                    },
                    _ => path_cache::record(&path, false),
                }
            }
            if removed_here {
                prune_empty_shards(&self.cache_dir, sha256);
            }
        }

        if deleted.files > 0 {
            self.forget_analysis_blobs(hashes);
        }
        self.bump_revision();
        deleted
    }

    fn build_cache_analysis(&self) -> CacheAnalysis {
        let files = scan_cached_blobs(&self.cache_dir);
        let metas = self.cache_attachment_meta();
        let labels = self
            .runtimes()
            .iter()
            .map(|runtime| {
                let name = runtime.name.trim();
                if name.is_empty() {
                    runtime.address.clone()
                } else {
                    name.to_string()
                }
            })
            .collect::<Vec<_>>();
        assemble_analysis(files, &metas, &labels)
    }

    /// Names, kinds and owners learned from the cached messages and chat
    /// lists. Only the newest page per chat is persisted, so a very old
    /// attachment may end up in the unlinked group; it is still listed and
    /// deletable.
    fn cache_attachment_meta(&self) -> HashMap<String, BlobMeta> {
        let mut metas: HashMap<String, BlobMeta> = HashMap::new();

        {
            let messages = self.chat_messages.lock().unwrap();
            for ((server_index, _), history) in messages.iter() {
                for message in history.iter() {
                    for attachment in message.attachments.iter() {
                        let Some(sha256) = attachment.file_sha256() else {
                            continue;
                        };
                        if !is_sha256_hex(sha256) {
                            continue;
                        }
                        let meta = metas.entry(sha256.to_string()).or_default();
                        meta.servers.insert(*server_index);
                        meta.kind.get_or_insert(attachment_kind(attachment));
                        if let Some(name) = attachment.name().map(str::trim)
                            && !name.is_empty()
                        {
                            meta.name.get_or_insert_with(|| name.to_string());
                        }
                    }
                }
            }
        }

        {
            let chats = self.chats.lock().unwrap();
            for (server_index, list) in chats.iter() {
                for chat in list.iter() {
                    if let Some(sha256) = chat.avatar_sha256.as_deref()
                        && is_sha256_hex(sha256)
                    {
                        let meta = metas.entry(sha256.to_string()).or_default();
                        meta.servers.insert(*server_index);
                        meta.kind.get_or_insert(CacheKind::Image);
                        meta.name
                            .get_or_insert_with(|| format!("{} avatar", chat.name));
                    }
                    for member in chat.members.iter() {
                        let Some(sha256) = member.avatar_sha256.as_deref() else {
                            continue;
                        };
                        if !is_sha256_hex(sha256) {
                            continue;
                        }
                        let meta = metas.entry(sha256.to_string()).or_default();
                        meta.servers.insert(*server_index);
                        meta.kind.get_or_insert(CacheKind::Image);
                        let name = user_name(
                            member.nickname.as_deref().or(member.username.as_deref()),
                            member.uuid,
                        );
                        meta.name.get_or_insert_with(|| format!("{name} avatar"));
                    }
                }
            }
        }

        metas
    }

    /// Drops deleted digests from the memoized tree without rescanning the
    /// disk.
    fn forget_analysis_blobs(&self, hashes: &[String]) {
        let doomed = hashes.iter().map(String::as_str).collect::<HashSet<_>>();
        let mut memo = self.cache_analysis.lock().unwrap();
        let Some(analysis) = memo.as_ref() else {
            return;
        };
        let mut next = CacheAnalysis::default();
        for group in &analysis.groups {
            let blobs = group
                .blobs
                .iter()
                .filter(|blob| !doomed.contains(blob.sha256.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            if !blobs.is_empty() {
                next.groups.push(CacheGroup {
                    server_index: group.server_index,
                    label: group.label.clone(),
                    blobs,
                });
            }
        }
        next.total_size = unique_size(&next.groups);
        *memo = Some(Arc::new(next));
    }
}

/// Groups scanned blobs under their owners. Kept free of `NetState` so the
/// hierarchy can be tested with plain maps.
fn assemble_analysis(
    files: HashMap<String, u64>,
    metas: &HashMap<String, BlobMeta>,
    server_labels: &[String],
) -> CacheAnalysis {
    let mut per_server = vec![Vec::new(); server_labels.len()];
    let mut unlinked = Vec::new();
    let mut total_size = 0u64;

    for (sha256, size) in files {
        total_size += size;
        let meta = metas.get(&sha256);
        let name = meta
            .and_then(|meta| meta.name.clone())
            .unwrap_or_else(|| short_digest(&sha256));
        let kind = meta
            .and_then(|meta| meta.kind)
            .unwrap_or_else(|| kind_from_name(&name));
        let blob = CachedBlob {
            sha256,
            name,
            size,
            kind,
        };

        match meta {
            Some(meta) if !meta.servers.is_empty() => {
                // A digest referenced by a server that is no longer configured
                // stays visible in the unlinked group instead of vanishing.
                let mut placed = false;
                for &server_index in &meta.servers {
                    if let Some(bucket) = per_server.get_mut(server_index) {
                        bucket.push(blob.clone());
                        placed = true;
                    }
                }
                if !placed {
                    unlinked.push(blob);
                }
            }
            _ => unlinked.push(blob),
        }
    }

    let mut groups = Vec::new();
    for (server_index, (label, mut blobs)) in server_labels.iter().zip(per_server).enumerate() {
        if blobs.is_empty() {
            continue;
        }
        sort_blobs(&mut blobs);
        groups.push(CacheGroup {
            server_index: Some(server_index),
            label: label.clone(),
            blobs,
        });
    }
    if !unlinked.is_empty() {
        sort_blobs(&mut unlinked);
        groups.push(CacheGroup {
            server_index: None,
            label: "Not linked to a cached chat".to_string(),
            blobs: unlinked,
        });
    }

    CacheAnalysis { groups, total_size }
}

fn sort_blobs(blobs: &mut [CachedBlob]) {
    blobs.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| b.size.cmp(&a.size))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

fn unique_size(groups: &[CacheGroup]) -> u64 {
    let mut seen = HashSet::new();
    groups
        .iter()
        .flat_map(|group| group.blobs.iter())
        .filter(|blob| seen.insert(blob.sha256.as_str()))
        .map(|blob| blob.size)
        .sum()
}

/// Walks the cache root for digest-named blobs. Shard directories are two
/// hex characters; `chats/` and temporary files are skipped.
fn scan_cached_blobs(root: &Path) -> HashMap<String, u64> {
    let mut found = HashMap::new();
    scan_cache_dir(root, 0, &mut found);
    found
}

fn scan_cache_dir(dir: &Path, depth: usize, found: &mut HashMap<String, u64>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if file_type.is_dir() {
            if depth < 2 && is_shard_dir(name) {
                scan_cache_dir(&entry.path(), depth + 1, found);
            }
            continue;
        }
        if !file_type.is_file() || !is_sha256_hex(name) {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            found.insert(name.to_string(), meta.len());
        }
    }
}

fn is_shard_dir(name: &str) -> bool {
    name.len() == 2 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Removes empty shard directories after deleting a blob, then the two-char
/// parent if this was its last file. Failures are expected (another file is
/// still there) and ignored.
fn prune_empty_shards(cache_dir: &Path, sha256: &str) {
    let shard = cache_dir.join(&sha256[..2]).join(&sha256[2..4]);
    let _ = std::fs::remove_dir(&shard);
    let _ = std::fs::remove_dir(cache_dir.join(&sha256[..2]));
}

fn short_digest(sha256: &str) -> String {
    format!("{}…", &sha256[..8])
}

fn attachment_kind(attachment: &Attachments) -> CacheKind {
    match attachment {
        Attachments::PhotoUrl { .. } | Attachments::Photo { .. } => CacheKind::Image,
        Attachments::PhotoFile { .. } => CacheKind::Image,
        Attachments::Video { .. } => CacheKind::Video,
        Attachments::Audio { .. } => CacheKind::Audio,
        Attachments::File { name, .. } => kind_from_name(name),
    }
}

fn kind_from_name(name: &str) -> CacheKind {
    let extension = name
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp" | "heic" | "avif" => CacheKind::Image,
        "mp4" | "m4v" | "webm" | "mkv" | "mov" | "avi" | "3gp" => CacheKind::Video,
        "mp3" | "m4a" | "aac" | "ogg" | "oga" | "opus" | "wav" | "flac" => CacheKind::Audio,
        _ => CacheKind::File,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!("tamuco-{label}-{}", Uuid::new_v4()))
    }

    #[test]
    fn shard_path_uses_the_first_four_hex_characters() {
        let root = Path::new("/cache");
        let sha256 = "abcdef".to_string() + &"0".repeat(58);
        assert_eq!(
            sharded_path(root, &sha256),
            root.join("ab").join("cd").join(&sha256)
        );
        assert_eq!(
            staging_path(root, 3, &sha256),
            root.join("ab")
                .join("cd")
                .join(format!(".tmp-3-{sha256}.part"))
        );
    }

    #[test]
    fn scan_finds_sharded_and_legacy_blobs_only() {
        let root = temp_dir("cache-scan");
        let sharded = "aa".to_string() + &"1".repeat(62);
        let legacy = "bb".to_string() + &"2".repeat(62);
        let shard = sharded_path(&root, &sharded);
        std::fs::create_dir_all(shard.parent().unwrap()).unwrap();
        std::fs::create_dir_all(root.join("chats").join("server")).unwrap();
        std::fs::write(&shard, [1u8; 3]).unwrap();
        std::fs::write(root.join(&legacy), [2u8; 5]).unwrap();
        std::fs::write(root.join(format!(".tmp-0-{sharded}.part")), [3u8; 9]).unwrap();
        std::fs::write(
            root.join("chats").join("server").join("chats.bin"),
            [4u8; 7],
        )
        .unwrap();

        let files = scan_cached_blobs(&root);
        assert_eq!(files.get(&sharded), Some(&3));
        assert_eq!(files.get(&legacy), Some(&5));
        assert_eq!(files.len(), 2);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn extension_classifies_generic_files() {
        assert_eq!(kind_from_name("photo.JPG"), CacheKind::Image);
        assert_eq!(kind_from_name("clip.webm"), CacheKind::Video);
        assert_eq!(kind_from_name("song.flac"), CacheKind::Audio);
        assert_eq!(kind_from_name("archive.zip"), CacheKind::File);
        assert_eq!(kind_from_name("no-extension"), CacheKind::File);
    }

    #[test]
    fn hierarchy_groups_by_server_kind_and_size() {
        let first = "aa".to_string() + &"1".repeat(62);
        let second = "bb".to_string() + &"2".repeat(62);
        let shared = "cc".to_string() + &"3".repeat(62);
        let orphan = "dd".to_string() + &"4".repeat(62);

        let mut metas = HashMap::new();
        metas.insert(
            first.clone(),
            BlobMeta {
                name: Some("photo.jpg".to_string()),
                kind: Some(CacheKind::Image),
                servers: [0usize].into_iter().collect(),
            },
        );
        metas.insert(
            second.clone(),
            BlobMeta {
                name: Some("clip.mp4".to_string()),
                kind: Some(CacheKind::Video),
                servers: [1usize].into_iter().collect(),
            },
        );
        // A file both servers reference is listed under each, but counted
        // once in the total.
        metas.insert(
            shared.clone(),
            BlobMeta {
                name: Some("song.mp3".to_string()),
                kind: Some(CacheKind::Audio),
                servers: [0usize, 1usize].into_iter().collect(),
            },
        );

        let files = [
            (first.clone(), 10),
            (second.clone(), 20),
            (shared.clone(), 30),
            (orphan.clone(), 40),
        ]
        .into_iter()
        .collect();

        let analysis = assemble_analysis(files, &metas, &["One".to_string(), "Two".to_string()]);
        assert_eq!(analysis.total_size, 100);
        assert_eq!(analysis.groups.len(), 3);

        let one = &analysis.groups[0];
        assert_eq!(one.server_index, Some(0));
        assert_eq!(one.key(), "server-0");
        assert_eq!(
            one.blobs.iter().map(|blob| blob.kind).collect::<Vec<_>>(),
            [CacheKind::Image, CacheKind::Audio]
        );

        let two = &analysis.groups[1];
        assert_eq!(two.label, "Two");
        assert_eq!(two.total_size(), 50);

        let unlinked = &analysis.groups[2];
        assert_eq!(unlinked.server_index, None);
        assert_eq!(unlinked.key(), "unlinked");
        assert_eq!(unlinked.blobs[0].size, 40);
        assert_eq!(unlinked.blobs[0].kind, CacheKind::File);
        assert_eq!(unlinked.blobs[0].name, "dd444444…");

        let selected = [first, shared.clone()].into_iter().collect();
        assert_eq!(analysis.selected_size(&selected), 40);
        assert_eq!(analysis.hashes().len(), 4);
    }

    #[test]
    fn deletion_removes_sharded_and_legacy_copies() {
        let root = temp_dir("cache-delete");
        std::fs::create_dir_all(&root).unwrap();
        let sharded = "ee".to_string() + &"5".repeat(62);
        let legacy = "ff".to_string() + &"6".repeat(62);
        let sharded_path = sharded_path(&root, &sharded);
        std::fs::create_dir_all(sharded_path.parent().unwrap()).unwrap();
        std::fs::write(&sharded_path, [1u8; 4]).unwrap();
        std::fs::write(root.join(&legacy), [2u8; 6]).unwrap();

        let net = super::super::tests::test_net_with_cache(root.clone());
        let deleted = net.delete_cached_files(&[sharded.clone(), legacy.clone()]);
        assert_eq!(deleted.files, 2);
        assert_eq!(deleted.bytes, 10);
        assert!(deleted.error.is_none());
        assert!(!sharded_path.exists());
        assert!(!root.join(&legacy).exists());
        assert!(!root.join("ee").exists(), "empty shard is pruned");

        let _ = std::fs::remove_dir_all(root);
    }
}
