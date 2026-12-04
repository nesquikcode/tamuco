//! Minimal inline audio playback for chat attachments.
//!
//! On Windows this uses MCI (`winmm.dll`), which is available without an extra
//! crate and supports the common MP3/WAV files a chat is likely to receive.
//! Other platforms currently report that playback is unavailable; the chat
//! still renders the compact player and lets the user open the downloaded file.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

#[cfg(target_os = "windows")]
const ALIAS: &str = "tamuco_chat_audio";

pub struct AudioPlayer {
    path: PathBuf,
    duration: Duration,
    position: Duration,
    playing: bool,
}

impl AudioPlayer {
    /// Opens a cached attachment for playback. `name` supplies the extension
    /// because cached files are named by their SHA-256 digest.
    pub fn open(path: &Path, name: &str) -> Result<Self, String> {
        imp::open(path, name)?;
        let duration = imp::duration().unwrap_or_default();
        Ok(Self {
            path: path.to_path_buf(),
            duration,
            position: Duration::ZERO,
            playing: false,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }

    /// Uses the duration from the attachment when the platform decoder cannot
    /// report one (for example an extensionless cached file).
    pub fn set_fallback_duration(&mut self, duration: Duration) {
        if self.duration.is_zero() {
            self.duration = duration;
        }
    }

    pub fn position(&self) -> Duration {
        self.position
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn play(&mut self) -> Result<(), String> {
        if self.position >= self.duration && self.duration > Duration::ZERO {
            self.seek(Duration::ZERO)?;
        }
        imp::play()?;
        self.playing = true;
        Ok(())
    }

    pub fn pause(&mut self) -> Result<(), String> {
        imp::pause()?;
        self.playing = false;
        self.sync();
        Ok(())
    }

    pub fn toggle(&mut self) -> Result<(), String> {
        if self.playing {
            self.pause()
        } else {
            self.play()
        }
    }

    pub fn seek(&mut self, position: Duration) -> Result<(), String> {
        let position = position.min(self.duration);
        imp::seek(position)?;
        self.position = position;
        if self.playing {
            imp::play()?;
        }
        Ok(())
    }

    /// Refreshes the cached position. Called from the UI frame loop, not from
    /// the network thread.
    pub fn sync(&mut self) {
        if let Some(position) = imp::position() {
            self.position = position;
        }
        if self.playing && self.duration > Duration::ZERO && self.position >= self.duration {
            self.playing = false;
        }
    }
}

impl Drop for AudioPlayer {
    fn drop(&mut self) {
        imp::close();
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path, ptr, time::Duration};

    use super::ALIAS;

    #[link(name = "winmm")]
    unsafe extern "system" {
        fn mciSendStringW(
            command: *const u16,
            buffer: *mut u16,
            buffer_len: u32,
            callback: *mut core::ffi::c_void,
        ) -> u32;
        fn mciGetErrorStringW(error: u32, buffer: *mut u16, buffer_len: u32) -> i32;
    }

    fn wide(value: &str) -> Vec<u16> {
        OsStr::new(value)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn command(text: &str) -> Result<String, String> {
        let text = wide(text);
        let mut buffer = vec![0u16; 128];
        let result = unsafe {
            mciSendStringW(
                text.as_ptr(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                ptr::null_mut(),
            )
        };
        if result != 0 {
            let mut message = vec![0u16; 256];
            unsafe {
                mciGetErrorStringW(result, message.as_mut_ptr(), message.len() as u32);
            }
            let end = message.iter().position(|unit| *unit == 0).unwrap_or(0);
            let message = String::from_utf16_lossy(&message[..end]);
            return Err(if message.is_empty() {
                format!("MCI error {result}")
            } else {
                message
            });
        }

        let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(0);
        Ok(String::from_utf16_lossy(&buffer[..end]))
    }

    fn quoted(path: &Path) -> String {
        path.to_string_lossy().replace('"', "'")
    }

    pub fn open(path: &Path, name: &str) -> Result<(), String> {
        close();
        let path = quoted(path);
        let extension = Path::new(name)
            .extension()
            .and_then(OsStr::to_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        let media_type = match extension.as_str() {
            "wav" => Some("waveaudio"),
            "mp3" | "m4a" | "aac" | "wma" | "mp4" => Some("mpegvideo"),
            _ => None,
        };

        let result = match media_type {
            Some(media_type) => {
                command(&format!("open \"{path}\" type {media_type} alias {ALIAS}"))
            }
            None => command(&format!("open \"{path}\" alias {ALIAS}")),
        };
        if let Err(first) = result {
            // A container whose extension was not recognized may still be
            // playable through the MPEG audio backend.
            command(&format!("open \"{path}\" type mpegvideo alias {ALIAS}"))
                .map_err(|second| format!("{first}; {second}"))?;
        }
        command(&format!("set {ALIAS} time format milliseconds"))?;
        Ok(())
    }

    pub fn duration() -> Option<Duration> {
        let value = command(&format!("status {ALIAS} length")).ok()?;
        let millis = value.trim().parse::<u64>().ok()?;
        Some(Duration::from_millis(millis))
    }

    pub fn position() -> Option<Duration> {
        let value = command(&format!("status {ALIAS} position")).ok()?;
        let millis = value.trim().parse::<u64>().ok()?;
        Some(Duration::from_millis(millis))
    }

    pub fn play() -> Result<(), String> {
        command(&format!("play {ALIAS}")).map(|_| ())
    }

    pub fn pause() -> Result<(), String> {
        command(&format!("pause {ALIAS}")).map(|_| ())
    }

    pub fn seek(position: Duration) -> Result<(), String> {
        command(&format!("seek {ALIAS} to {}", position.as_millis())).map(|_| ())
    }

    pub fn close() {
        let _ = command(&format!("close {ALIAS}"));
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use std::{path::Path, time::Duration};

    pub fn open(_path: &Path, _name: &str) -> Result<(), String> {
        Err("audio playback is not implemented on this platform yet".to_string())
    }

    pub fn duration() -> Option<Duration> {
        None
    }

    pub fn position() -> Option<Duration> {
        None
    }

    pub fn play() -> Result<(), String> {
        Err("audio playback is not implemented on this platform yet".to_string())
    }

    pub fn pause() -> Result<(), String> {
        Err("audio playback is not implemented on this platform yet".to_string())
    }

    pub fn seek(_position: Duration) -> Result<(), String> {
        Err("audio playback is not implemented on this platform yet".to_string())
    }

    pub fn close() {}
}

/// Formats a media position as `m:ss`, or `--:--` when it is unknown.
pub fn format_time(duration: Duration) -> String {
    if duration.is_zero() {
        return "--:--".to_string();
    }
    let total = duration.as_secs();
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_time_is_minutes_and_seconds() {
        assert_eq!(format_time(Duration::ZERO), "--:--");
        assert_eq!(format_time(Duration::from_secs(5)), "0:05");
        assert_eq!(format_time(Duration::from_secs(65)), "1:05");
        assert_eq!(format_time(Duration::from_secs(3700)), "1:01:40");
    }
}
