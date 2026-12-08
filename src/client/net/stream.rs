//! Progressive playback of a video that is still downloading.
//!
//! File transfers use the app's own encrypted protocol, so the platform
//! player cannot read a server URL directly. Instead the viewer starts a
//! loopback HTTP server over the staging file: `MediaPlayer` (Android) or
//! `ffmpeg` (desktop) blocks on a socket read until the bytes it wants have
//! been written by the download workers, which is exactly progressive
//! playback. The download continues in parallel and the file is renamed into
//! the cache as usual; the server switches to the final path on the next read.
//!
//! Not every container tolerates this. MP4 is only streamable when `moov`
//! (or a `moof` fragment) precedes the media data, otherwise the player needs
//! the end of the file to even build the index. [`streamable_head`] answers
//! that question from the first bytes, and the viewer tells the user when the
//! format has to wait for the complete download.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::protocol::FILE_CHUNK_SIZE;

use super::NetState;

/// How much of the head the format probe reads. Big enough for the leading
/// boxes of a faststart MP4 and for the EBML header of a Matroska file.
pub const PROBE_BYTES: u64 = 512 * 1024;

/// Wait between polls while the player asks for bytes that have not been
/// downloaded yet.
const WAIT: Duration = Duration::from_millis(25);

/// Largest slice handed to the socket at once.
const CHUNK: u64 = 64 * 1024;

/// State of one in-flight download as seen by the stream server.
#[derive(Clone, Debug)]
pub struct StreamStatus {
    /// Staging file while downloading, final cache file afterwards.
    pub path: PathBuf,
    /// Bytes available contiguously from offset 0.
    pub prefix: u64,
    pub complete: bool,
    pub failed: bool,
}

impl NetState {
    /// Snapshot of the file behind a stream. `None` when the download was
    /// cancelled and no cache file exists.
    pub fn stream_status(&self, server_index: usize, sha256: &str) -> Option<StreamStatus> {
        if let Some(path) = self.cached_file(sha256) {
            let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
            return Some(StreamStatus {
                path,
                prefix: size,
                complete: true,
                failed: false,
            });
        }

        let (path, prefix, total) = {
            let downloads = self.downloads.lock().unwrap();
            let job = downloads
                .iter()
                .find(|job| job.server_index == server_index && job.sha256 == sha256)?;
            let prefix = match job.total_size {
                Some(total) => contiguous_prefix(total, |offset| job.received.contains(&offset)),
                None => job.next_offset,
            };
            (job.staging.clone(), prefix, job.total_size)
        };

        Some(StreamStatus {
            path,
            prefix,
            complete: total.is_some_and(|total| prefix >= total),
            failed: self
                .file_errors
                .lock()
                .unwrap()
                .contains_key(&(server_index, sha256.to_string())),
        })
    }
}

/// Number of leading bytes covered by received chunks.
fn contiguous_prefix(total: u64, received: impl Fn(u64) -> bool) -> u64 {
    let mut prefix = 0;
    while prefix < total && received(prefix) {
        prefix = (prefix + FILE_CHUNK_SIZE as u64).min(total);
    }
    prefix
}

/// Reads the first [`PROBE_BYTES`] of a file. The caller clamps the useful
/// length to the downloaded prefix.
pub fn read_head(path: &std::path::Path, limit: u64) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let mut head = Vec::new();
    file.take(limit).read_to_end(&mut head).ok()?;
    Some(head)
}

/// Decides whether a container can be played while it downloads.
///
/// `None` means "not enough bytes yet"; the caller retries once more of the
/// file arrived. MP4-family files are streamable only when the index (`moov`)
/// or a fragment (`moof`) comes before `mdat`; Matroska/WebM are always
/// streamable; anything else is not supported.
pub fn streamable_head(head: &[u8]) -> Option<bool> {
    if head.len() < 8 {
        return None;
    }
    // EBML magic: Matroska and WebM.
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some(true);
    }

    let first = &head[4..8];
    let mp4 = matches!(
        first,
        b"ftyp" | b"free" | b"wide" | b"skip" | b"moov" | b"moof"
    );
    if !mp4 {
        return Some(false);
    }

    let mut offset = 0usize;
    loop {
        if offset + 8 > head.len() {
            return None;
        }
        let size = u32::from_be_bytes([
            head[offset],
            head[offset + 1],
            head[offset + 2],
            head[offset + 3],
        ]) as u64;
        let kind = &head[offset + 4..offset + 8];
        match kind {
            b"moov" | b"moof" => return Some(true),
            b"mdat" => return Some(false),
            _ => {}
        }
        let step = match size {
            // Box extends to the end of the file: the index must be behind
            // it, so this copy cannot stream.
            0 => return Some(false),
            1 => 16,
            size => size,
        };
        if step < 8 {
            return Some(false);
        }
        let next = offset as u64 + step;
        if next >= head.len() as u64 {
            // The next box header has not arrived yet. A `moov` could still
            // sit behind this box, so keep waiting instead of refusing.
            return None;
        }
        offset = next as usize;
    }
}

/// One loopback server feeding a platform player. Dropping it stops the
/// accept loop; connection threads notice the flag within [`WAIT`].
pub struct StreamSession {
    url: String,
    sha256: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl StreamSession {
    /// Starts a server for one file. Returns `None` when the port cannot be
    /// bound or the thread cannot start; the viewer then simply waits for the
    /// complete download.
    pub fn open(
        net: Arc<NetState>,
        server_index: usize,
        sha256: &str,
        total: u64,
        name: &str,
    ) -> Option<Self> {
        if total == 0 {
            return None;
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
        let port = listener.local_addr().ok()?.port();
        listener.set_nonblocking(true).ok()?;
        let url = format!("http://127.0.0.1:{port}/{sha256}.{}", extension(name));
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let address = sha256.to_string();
        let thread = thread::Builder::new()
            .name("tamuco-video-stream".to_string())
            .spawn(move || {
                while !stop_thread.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((socket, _)) => {
                            let net = Arc::clone(&net);
                            let sha256 = address.clone();
                            let stop = Arc::clone(&stop_thread);
                            let _ = thread::Builder::new()
                                .name("tamuco-video-serve".to_string())
                                .spawn(move || {
                                    serve(&net, server_index, &sha256, total, &stop, socket);
                                });
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(WAIT);
                        }
                        Err(_) => break,
                    }
                }
            })
            .ok()?;
        Some(Self {
            url,
            sha256: sha256.to_string(),
            stop,
            thread: Some(thread),
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

impl Drop for StreamSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Serves one player connection: a whole file or one byte range, blocking
/// while the requested bytes are still on their way.
fn serve(
    net: &NetState,
    server_index: usize,
    sha256: &str,
    total: u64,
    stop: &AtomicBool,
    mut socket: TcpStream,
) {
    let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
    let Some(head) = read_request_head(&mut socket) else {
        return;
    };
    let Some(request) = Request::parse(&head) else {
        let _ = socket.write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n");
        return;
    };
    if request.path != sha256 {
        let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\nConnection: close\r\n\r\n");
        return;
    }

    let last = total - 1;
    let (start, end) = match request.range {
        Some((start, Some(end))) => (start.min(last), end.min(last)),
        Some((start, None)) => (start.min(last), last),
        None => (0, last),
    };
    if start > end {
        let _ =
            socket.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nConnection: close\r\n\r\n");
        return;
    }

    let headers = format!(
        "HTTP/1.1 206 Partial Content\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         Content-Range: bytes {start}-{end}/{total}\r\n\
         Accept-Ranges: bytes\r\n\
         Connection: close\r\n\r\n",
        request.content_type,
        end - start + 1,
    );
    if socket.write_all(headers.as_bytes()).is_err() {
        return;
    }
    if request.method == "HEAD" {
        return;
    }

    let mut offset = start;
    while offset <= end {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let Some(status) = net.stream_status(server_index, sha256) else {
            return;
        };
        if status.prefix <= offset {
            if status.failed {
                return;
            }
            thread::sleep(WAIT);
            continue;
        }
        let want = (end - offset + 1).min(status.prefix - offset).min(CHUNK) as usize;
        let Ok(mut file) = File::open(&status.path) else {
            thread::sleep(WAIT);
            continue;
        };
        if file.seek(SeekFrom::Start(offset)).is_err() {
            return;
        }
        let mut buffer = vec![0u8; want];
        if file.read_exact(&mut buffer).is_err() {
            // The file was renamed between the status snapshot and the read.
            thread::sleep(WAIT);
            continue;
        }
        if socket.write_all(&buffer).is_err() {
            return;
        }
        offset += want as u64;
    }
}

/// Reads request headers, one byte to eight kilobytes.
fn read_request_head(socket: &mut TcpStream) -> Option<String> {
    let mut buffer = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while buffer.len() < 8192 {
        match socket.read(&mut byte) {
            Ok(0) => return None,
            Ok(_) => {
                buffer.push(byte[0]);
                if buffer.ends_with(b"\r\n\r\n") {
                    return String::from_utf8(buffer).ok();
                }
            }
            Err(_) => return None,
        }
    }
    None
}

struct Request {
    method: String,
    /// Digest part of `/sha256.ext`.
    path: String,
    content_type: &'static str,
    /// `(start, end)`; `end` is `None` for `bytes=start-`.
    range: Option<(u64, Option<u64>)>,
}

impl Request {
    fn parse(head: &str) -> Option<Self> {
        let mut lines = head.split("\r\n");
        let mut request_line = lines.next()?.split_whitespace();
        let method = request_line.next()?.to_string();
        let target = request_line.next()?;
        let target = target.split('?').next()?;
        let file = target.trim_start_matches('/');
        let path = file.split('.').next()?.to_string();
        let content_type = content_type(file);
        let mut range = None;
        for line in lines {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            if name.eq_ignore_ascii_case("range") {
                range = parse_range(value.trim());
            }
        }
        Some(Self {
            method,
            path,
            content_type,
            range,
        })
    }
}

/// Parses `bytes=start-end`, `bytes=start-` and `bytes=start-<huge>`.
/// Suffix ranges (`bytes=-n`) are ignored; the server then sends the file from
/// the start, which every player accepts.
fn parse_range(value: &str) -> Option<(u64, Option<u64>)> {
    let spec = value.strip_prefix("bytes=")?;
    let (start, end) = spec.split_once('-')?;
    let start: u64 = start.trim().parse().ok()?;
    let end = end.trim();
    if end.is_empty() {
        return Some((start, None));
    }
    Some((start, Some(end.parse().ok()?)))
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| {
            !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric())
        })
        .unwrap_or_else(|| "bin".to_string())
}

fn content_type(path: &str) -> &'static str {
    // The request path is `<sha>.<ext>`; the digest has no dots.
    match path.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("") {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mov" => "video/quicktime",
        "3gp" => "video/3gpp",
        "ts" => "video/mp2t",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Convenience for tests: the contiguous prefix of a set of received chunk
    /// offsets.
    fn prefix_of(total: u64, received: &HashSet<u64>) -> u64 {
        contiguous_prefix(total, |offset| received.contains(&offset))
    }
    use std::collections::HashSet;

    fn boxed(kind: &[u8; 4], size: u32) -> Vec<u8> {
        let mut bytes = size.to_be_bytes().to_vec();
        bytes.extend_from_slice(kind);
        bytes
    }

    #[test]
    fn faststart_mp4_streams() {
        let mut head = boxed(b"ftyp", 16);
        head.extend_from_slice(&[0u8; 8]);
        head.extend_from_slice(&boxed(b"moov", 40));
        assert_eq!(streamable_head(&head), Some(true));
    }

    #[test]
    fn mp4_with_the_index_at_the_end_does_not_stream() {
        let mut head = boxed(b"ftyp", 16);
        head.extend_from_slice(&[0u8; 8]);
        head.extend_from_slice(&boxed(b"mdat", 4096));
        assert_eq!(streamable_head(&head), Some(false));
    }

    #[test]
    fn fragmented_mp4_streams() {
        let mut head = boxed(b"ftyp", 16);
        head.extend_from_slice(&[0u8; 8]);
        head.extend_from_slice(&boxed(b"moof", 64));
        assert_eq!(streamable_head(&head), Some(true));
    }

    #[test]
    fn matroska_streams() {
        let head = [0x1A, 0x45, 0xDF, 0xA3, 0, 0, 0, 0];
        assert_eq!(streamable_head(&head), Some(true));
    }

    #[test]
    fn unknown_containers_do_not_stream() {
        assert_eq!(streamable_head(b"RIFF\x00\x00\x00\x00AVI "), Some(false));
    }

    #[test]
    fn truncated_index_waits_for_more() {
        let mut head = boxed(b"ftyp", 16);
        head.extend_from_slice(&[0u8; 8]);
        // The next box starts beyond the bytes we have.
        head.extend_from_slice(&boxed(b"free", 200)[..4]);
        assert_eq!(streamable_head(&head), None);
        assert_eq!(streamable_head(b"ftyp"), None);
    }

    #[test]
    fn range_parsing() {
        assert_eq!(parse_range("bytes=100-199"), Some((100, Some(199))));
        assert_eq!(parse_range("bytes=100-"), Some((100, None)));
        assert_eq!(parse_range("bytes=-50"), None);
        assert_eq!(parse_range("items=0-1"), None);
    }

    #[test]
    fn requests_keep_the_digest_and_range() {
        let head = "GET /abc.mp4 HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=0-1023\r\n\r\n";
        let request = Request::parse(head).expect("request");
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "abc");
        assert_eq!(request.range, Some((0, Some(1023))));
    }

    #[test]
    fn prefixes_stop_at_the_first_hole() {
        let total = (FILE_CHUNK_SIZE * 4) as u64;
        let chunk = FILE_CHUNK_SIZE as u64;
        let mut received = HashSet::new();
        received.insert(0);
        received.insert(chunk);
        received.insert(chunk * 3);
        assert_eq!(prefix_of(total, &received), chunk * 2);
        received.insert(chunk * 2);
        received.insert(chunk * 3);
        assert_eq!(prefix_of(total, &received), total);
    }

    #[test]
    fn content_types_follow_the_extension() {
        assert_eq!(content_type("abc.mp4"), "video/mp4");
        assert_eq!(content_type("abc.webm"), "video/webm");
        assert_eq!(content_type("abc.unknown"), "application/octet-stream");
    }
}
