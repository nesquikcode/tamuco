//! Short-lived memoization for `Path::exists`.
//!
//! The view asks whether avatar and attachment files exist on every frame.
//! On Android those paths often live on FUSE-backed external storage where a
//! `stat` is noticeably more expensive than a hash lookup, and a full history
//! can ask about many files per frame. Results are therefore trusted for a
//! couple of seconds, which is far shorter than any window in which a file is
//! expected to appear after the UI hears about it.
//!
//! Writers that already know the answer (a finished download, a freshly
//! picked avatar) can publish it with [`record`] so the UI sees it on the very
//! next frame instead of waiting for the entry to expire.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

/// How long a cached existence check is trusted without touching the disk.
const TTL: Duration = Duration::from_secs(2);

type Entry = (bool, Instant);

fn cache() -> &'static Mutex<HashMap<PathBuf, Entry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, Entry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Whether `path` exists, reusing a recent result when there is one.
pub fn exists(path: &Path) -> bool {
    if let Ok(cache) = cache().lock()
        && let Some((exists, checked)) = cache.get(path)
        && checked.elapsed() < TTL
    {
        return *exists;
    }

    let exists = path.exists();
    record(path, exists);
    exists
}

/// Stores a known result, replacing any expired or stale entry.
pub fn record(path: &Path, exists: bool) {
    if let Ok(mut cache) = cache().lock() {
        cache.insert(path.to_path_buf(), (exists, Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_path_is_cached_and_can_be_corrected() {
        let path = std::env::temp_dir().join("tamuco-path-cache-missing");
        assert!(!exists(&path));

        record(&path, true);
        assert!(exists(&path));
    }

    #[test]
    fn record_reports_new_files_without_a_stat() {
        let path = std::env::temp_dir().join("tamuco-path-cache-present");
        record(&path, false);
        assert!(!exists(&path));
        record(&path, true);
        assert!(exists(&path));
    }
}
