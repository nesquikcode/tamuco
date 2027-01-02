//! Desktop media library: recursive scan of the standard user folders and
//! path-based thumbnails.
//!
//! The scan runs on the listing worker, never on the render thread. It is
//! bounded on every axis — folder depth, visited entries and collected items —
//! so a huge `Downloads` folder cannot freeze the app or balloon memory.
//! Folders are resolved from the environment without extra crates:
//! `USERPROFILE` + OneDrive (Windows), `HOME` (macOS) and XDG user dirs
//! (`~/.config/user-dirs.dirs`, falling back to `HOME` subfolders) on Linux.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use gpui::{Image, ImageFormat};

use crate::client::thumbnail;

use super::{LoadResult, MediaItem, MediaKind, MediaSource, MediaTab, classify_extension, fnv1a64};

/// Deepest subfolder level visited below a root folder.
const MAX_SCAN_DEPTH: usize = 6;

/// Directory entries inspected per scan before giving up. Keeps the worker
/// time and memory bounded on very large folders.
const MAX_SCAN_VISITED: usize = 20_000;

/// Media items a single tab may collect.
const MAX_SCAN_ITEMS: usize = 5_000;

/// Longest side of a grid thumbnail. Matches the chat tile thumbnails
/// (`thumbnail::chat_image` uses 512 for a wider bubble; the attachment grid
/// tile is smaller, so 256 keeps memory and JPEG encoding cheap).
const THUMBNAIL_SIDE: u32 = 256;

const THUMBNAIL_JPEG_QUALITY: u8 = 85;

/// Largest image file read for a grid thumbnail. `std::fs::read` would
/// otherwise pull a multi-gigabyte file into RAM on a thumbnail worker; such
/// entries simply show the icon fallback.
const MAX_THUMBNAIL_SOURCE_BYTES: u64 = 64 << 20;

/// Windows junction / reparse-point attribute (`FILE_ATTRIBUTE_REPARSE_POINT`).
#[cfg(target_os = "windows")]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Directories that never contain user media worth listing (or are not ours
/// to walk).
const SKIPPED_DIRS: &[&str] = &[
    "$RECYCLE.BIN",
    "System Volume Information",
    "node_modules",
    "__pycache__",
];

/// Partially downloaded files that would only clutter the Files tab.
const SKIPPED_EXTENSIONS: &[&str] = &["tmp", "part", "crdownload", "download"];

/// Desktop ignores the offset: one scan returns the whole tab and the state
/// splits it into pages.
pub(super) fn load_page(tab: MediaTab, _offset: usize, _page_size: usize) -> LoadResult {
    LoadResult::CompleteList(scan_tab(tab))
}

/// Desktop entries are read in place; the attachment flow opens the original
/// path directly, so no cache copy is needed.
pub(super) fn import(item: &MediaItem) -> Result<PathBuf, String> {
    let MediaSource::LocalPath(path) = &item.source else {
        return Err("выбранный файл недоступен".to_string());
    };
    if !path.is_file() {
        return Err("файл не найден".to_string());
    }
    Ok(path.clone())
}

/// Runs on a thumbnail worker; never call it from the render thread.
pub(super) fn thumbnail(item: &MediaItem, _key: &str) -> Option<Arc<Image>> {
    let MediaSource::LocalPath(path) = &item.source else {
        return None;
    };
    match item.kind {
        MediaKind::Image => image_thumbnail(path),
        // `video_details` extracts one frame through ffmpeg and returns the
        // square-cropped 256 px thumbnail the upload tray also uses.
        MediaKind::Video => thumbnail::video_details(path).1,
        MediaKind::Audio | MediaKind::Other => None,
    }
}

/// Whether a source file of `size` bytes may be read for a thumbnail: empty
/// files are useless and huge ones would dominate RAM on the decode worker.
fn thumbnail_source_allowed(size: u64, limit: u64) -> bool {
    size > 0 && size <= limit
}

/// Reads the file length and applies [`thumbnail_source_allowed`]. `None`
/// means skip the file (missing, empty, or larger than `limit`).
fn thumbnail_source_size(path: &Path, limit: u64) -> Option<u64> {
    let size = std::fs::metadata(path).ok()?.len();
    thumbnail_source_allowed(size, limit).then_some(size)
}

fn image_thumbnail(path: &Path) -> Option<Arc<Image>> {
    thumbnail_source_size(path, MAX_THUMBNAIL_SOURCE_BYTES)?;
    let bytes = std::fs::read(path).ok()?;
    let decoded = image::load_from_memory(&bytes).ok()?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return None;
    }
    // `thumbnail` preserves the aspect ratio and does not upscale small images.
    let resized = if width <= THUMBNAIL_SIDE && height <= THUMBNAIL_SIDE {
        decoded
    } else {
        decoded.thumbnail(THUMBNAIL_SIDE, THUMBNAIL_SIDE)
    };
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, THUMBNAIL_JPEG_QUALITY)
        .encode_image(&resized)
        .ok()?;
    Some(Arc::new(Image::from_bytes(ImageFormat::Jpeg, jpeg)))
}

fn scan_tab(tab: MediaTab) -> Vec<MediaItem> {
    scan_tab_in(&scan_roots(), tab)
}

/// Testable core: scans the given roots and returns newest-first items of one
/// tab.
pub(super) fn scan_tab_in(roots: &[PathBuf], tab: MediaTab) -> Vec<MediaItem> {
    let mut items = Vec::new();
    let mut visited = 0usize;
    for root in roots {
        scan_dir(root, 0, tab, &mut items, &mut visited);
        if items.len() >= MAX_SCAN_ITEMS || visited >= MAX_SCAN_VISITED {
            break;
        }
    }
    items.sort_by(|left, right| {
        right
            .date_ms
            .cmp(&left.date_ms)
            .then_with(|| left.name.cmp(&right.name))
    });
    items.truncate(MAX_SCAN_ITEMS);
    items
}

fn scan_dir(
    dir: &Path,
    depth: usize,
    tab: MediaTab,
    items: &mut Vec<MediaItem>,
    visited: &mut usize,
) {
    if depth > MAX_SCAN_DEPTH || items.len() >= MAX_SCAN_ITEMS || *visited >= MAX_SCAN_VISITED {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if items.len() >= MAX_SCAN_ITEMS || *visited >= MAX_SCAN_VISITED {
            return;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.starts_with('.') || SKIPPED_DIRS.contains(&name) {
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        // Symlinks are skipped: they can loop and can point outside the user
        // folders the library is allowed to show. On Windows junctions and
        // mount points are directory links that `is_symlink()` misses, so
        // *directory* reparse points are skipped too. File reparse points are
        // kept: OneDrive Files On-Demand cloud placeholders carry a reparse
        // attribute and are ordinary readable files.
        let is_dir = file_type.is_dir();
        let reparse = is_dir && is_reparse_point(&entry);
        if is_skipped_link(is_dir, file_type.is_symlink(), reparse) {
            *visited += 1;
            continue;
        }
        *visited += 1;
        if is_dir {
            scan_dir(&entry.path(), depth + 1, tab, items, visited);
            continue;
        }
        if !file_type.is_file() {
            continue;
        }
        let path = entry.path();
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("");
        if SKIPPED_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()) {
            continue;
        }
        let kind = classify_extension(extension);
        if kind.tab() != tab {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let size = metadata.len();
        // Empty files cannot be attached (`pending_attachment` rejects them).
        if size == 0 {
            continue;
        }
        let date_ms = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX));
        let display_name: String = name.chars().take(160).collect();
        items.push(MediaItem {
            id: path_id(&path),
            name: display_name,
            size,
            kind,
            // Desktop probing would spawn ffprobe per entry during the scan;
            // the duration is probed after selection by the upload flow.
            duration_ms: None,
            date_ms,
            source: MediaSource::LocalPath(path),
        });
    }
}

/// Whether a scanned entry must be skipped as a link.
///
/// * symlinks are links on every platform;
/// * a Windows reparse point is a link only when it is a *directory*
///   (junction / mount point / directory symlink that `is_symlink()` misses).
///   Reparse points on files are not links: OneDrive Files On-Demand cloud
///   placeholders carry a reparse attribute but are ordinary readable files,
///   so treating every reparse attribute as a link would hide whole OneDrive
///   Pictures/Videos/Documents trees.
fn is_skipped_link(is_dir: bool, is_symlink: bool, reparse_attribute: bool) -> bool {
    is_symlink || (is_dir && reparse_attribute)
}

/// Whether `entry` carries `FILE_ATTRIBUTE_REPARSE_POINT` (Windows junctions,
/// mount points, directory symlinks that `is_symlink` misses, cloud
/// placeholders). `DirEntry` metadata describes the link itself, not its
/// target. Callers must only skip directories on this signal — see
/// [`is_skipped_link`].
#[cfg(target_os = "windows")]
fn is_reparse_point(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    match entry.metadata() {
        Ok(metadata) => metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0,
        Err(_) => false,
    }
}

/// Non-Windows filesystems have no reparse points; symlinks are handled by
/// `file_type.is_symlink()`.
#[cfg(not(target_os = "windows"))]
fn is_reparse_point(_entry: &std::fs::DirEntry) -> bool {
    false
}

fn path_id(path: &Path) -> String {
    format!("{:016x}", fnv1a64(path.to_string_lossy().as_bytes()))
}

fn scan_roots() -> Vec<PathBuf> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    #[cfg(target_os = "windows")]
    {
        let names = ["Pictures", "Videos", "Music", "Downloads", "Documents"];
        for name in names {
            candidates.push(home.join(name));
        }
        // OneDrive can redirect the known folders; list both locations when
        // they exist, duplicates are removed below.
        for variable in ["OneDrive", "OneDriveConsumer"] {
            if let Some(onedrive) = std::env::var_os(variable) {
                let onedrive = PathBuf::from(onedrive);
                for name in names {
                    candidates.push(onedrive.join(name));
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        for name in ["Pictures", "Movies", "Music", "Downloads", "Documents"] {
            candidates.push(home.join(name));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        candidates.extend(xdg_user_dirs(&home));
        for name in ["Pictures", "Videos", "Music", "Downloads", "Documents"] {
            candidates.push(home.join(name));
        }
    }
    let mut unique: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        if candidate.is_dir() && !unique.contains(&candidate) {
            unique.push(candidate);
        }
        if unique.len() >= 16 {
            break;
        }
    }
    unique
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE").map(PathBuf::from)
            && profile.is_dir()
        {
            return Some(profile);
        }
        let drive = std::env::var_os("HOMEDRIVE")?;
        let mut path = PathBuf::from(drive);
        path.push(std::env::var_os("HOMEPATH")?);
        Some(path)
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
    }
}

/// Localized XDG user folders from `user-dirs.dirs` (Linux). Entries that use
/// `$HOME/...` are resolved against `home`; absolute entries are kept as-is.
#[cfg(all(unix, not(target_os = "macos")))]
fn xdg_user_dirs(home: &Path) -> Vec<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let Ok(contents) = std::fs::read_to_string(config.join("user-dirs.dirs")) else {
        return Vec::new();
    };
    let mut directories = Vec::new();
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !matches!(
            key.trim(),
            "XDG_PICTURES_DIR"
                | "XDG_VIDEOS_DIR"
                | "XDG_MUSIC_DIR"
                | "XDG_DOWNLOAD_DIR"
                | "XDG_DOCUMENTS_DIR"
        ) {
            continue;
        }
        let value = value.trim().trim_matches('"');
        if let Some(relative) = value.strip_prefix("$HOME/") {
            if !relative.is_empty() {
                directories.push(home.join(relative));
            }
        } else if value.starts_with('/') {
            directories.push(PathBuf::from(value));
        }
    }
    directories
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn path_ids_are_stable_and_depend_on_the_path() {
        let first = path_id(Path::new("/tmp/photos/a.jpg"));
        assert_eq!(first, path_id(Path::new("/tmp/photos/a.jpg")));
        assert_ne!(first, path_id(Path::new("/tmp/photos/b.jpg")));
        assert_eq!(first.len(), 16);
        let unique: HashSet<String> = [
            path_id(Path::new("/tmp/a.jpg")),
            path_id(Path::new("/tmp/b.jpg")),
            path_id(Path::new("/tmp/c.jpg")),
        ]
        .into_iter()
        .collect();
        assert_eq!(unique.len(), 3);
    }

    #[test]
    fn thumbnail_source_skips_empty_and_oversized_files() {
        assert!(thumbnail_source_allowed(
            MAX_THUMBNAIL_SOURCE_BYTES,
            MAX_THUMBNAIL_SOURCE_BYTES
        ));
        assert!(!thumbnail_source_allowed(0, MAX_THUMBNAIL_SOURCE_BYTES));
        assert!(!thumbnail_source_allowed(
            MAX_THUMBNAIL_SOURCE_BYTES + 1,
            MAX_THUMBNAIL_SOURCE_BYTES
        ));

        let root =
            std::env::temp_dir().join(format!("tamuco-thumb-limit-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let small = root.join("small.png");
        std::fs::write(&small, [1u8; 4]).unwrap();
        assert_eq!(thumbnail_source_size(&small, 4), Some(4));
        assert_eq!(thumbnail_source_size(&small, 3), None);
        assert_eq!(thumbnail_source_size(&root.join("missing.png"), 4), None);
        let empty = root.join("empty.png");
        std::fs::write(&empty, []).unwrap();
        assert_eq!(thumbnail_source_size(&empty, 4), None);
        // A sparse file past the cap is rejected from metadata alone.
        let huge = root.join("huge.png");
        let file = std::fs::File::create(&huge).unwrap();
        file.set_len(MAX_THUMBNAIL_SOURCE_BYTES + 1).unwrap();
        drop(file);
        assert_eq!(
            thumbnail_source_size(&huge, MAX_THUMBNAIL_SOURCE_BYTES),
            None
        );
        // A regular directory is not a reparse point.
        let child = root.join("dir");
        std::fs::create_dir_all(&child).unwrap();
        let entry = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .find(|entry| entry.file_name() == "dir")
            .expect("dir entry");
        assert!(!is_reparse_point(&entry));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn file_reparse_points_stay_visible_while_directory_links_are_skipped() {
        // OneDrive Files On-Demand placeholders are files with a reparse
        // attribute: they must not be treated as links.
        assert!(!is_skipped_link(false, false, true));
        // Directory reparse points (junctions / mount points) are links.
        assert!(is_skipped_link(true, false, true));
        // Symlinks are links regardless of the reparse attribute.
        assert!(is_skipped_link(true, true, false));
        assert!(is_skipped_link(false, true, false));
        assert!(!is_skipped_link(true, false, false));
        assert!(!is_skipped_link(false, false, false));

        // End-to-end scan: a regular image next to a simulated cloud
        // placeholder file stays visible.
        let root = std::env::temp_dir().join(format!("tamuco-reparse-{}", uuid::Uuid::new_v4()));
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let photo = sub.join("photo.jpg");
        std::fs::write(&photo, [1u8; 8]).unwrap();
        let items = scan_tab_in(&[root.clone()], MediaTab::Media);
        assert!(
            items.iter().any(|entry| entry.name == "photo.jpg"),
            "regular file inside a scanned folder is listed"
        );
        // The same file decision with a reparse attribute keeps the file.
        let file_type = std::fs::metadata(&photo).unwrap().file_type();
        assert!(!is_skipped_link(
            file_type.is_dir(),
            file_type.is_symlink(),
            true
        ));
        // The directory decision with a reparse attribute skips the directory.
        let dir_type = std::fs::metadata(&sub).unwrap().file_type();
        assert!(is_skipped_link(
            dir_type.is_dir(),
            dir_type.is_symlink(),
            true
        ));
        let _ = std::fs::remove_dir_all(root);
    }
}
