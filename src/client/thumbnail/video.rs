//! Video and audio container detection, first-frame extraction and duration
//! probing.
//!
//! Android reads frames and durations through the platform media APIs over JNI;
//! desktop shells out to `ffmpeg` and `ffprobe`.

use super::*;

use std::path::Path;
#[cfg(not(target_os = "android"))]
use std::process::{Command, Stdio};
use std::sync::Arc;

use gpui::Image;

use crate::client::avatar;

use super::preview::encode_preview;

/// Containers `ffmpeg` is asked to decode. The list only decides whether a
/// process is started; an unsupported codec simply falls back to the label.
pub(super) const VIDEO_EXTENSIONS: &[&str] = &[
    "3g2", "3gp", "asf", "avi", "divx", "f4v", "flv", "m2ts", "m4v", "mkv", "mov", "mp4", "mpeg",
    "mpg", "mts", "mxf", "ogv", "rm", "rmvb", "ts", "vob", "webm", "wmv",
];

pub(super) const AUDIO_EXTENSIONS: &[&str] = &[
    "aac", "aif", "aiff", "alac", "flac", "m4a", "mp3", "oga", "ogg", "opus", "wav", "wma",
];

/// First video frame as the aspect-preserving preview that travels with the
/// message and the square thumbnail of the upload tray. Both come from a single
/// decode: on Android the frame is extracted through `MediaMetadataRetriever`,
/// on desktop through ffmpeg.
pub fn video_details(path: &Path) -> (Option<MediaPreview>, Option<Arc<Image>>) {
    let Some(frame) = first_video_frame(path) else {
        return (None, None);
    };
    let preview = encode_preview(&frame);
    let thumbnail = avatar::square_decoded(frame);
    (preview, thumbnail)
}

/// Total media duration through the platform metadata reader (Android) or
/// `ffprobe` (desktop), when either is available.
pub fn media_duration_ms(path: &Path) -> Option<u64> {
    #[cfg(target_os = "android")]
    {
        android_media_duration_ms(path)
    }

    #[cfg(not(target_os = "android"))]
    {
        let output = ffprobe_command(path).output().ok()?;
        if !output.status.success() {
            return None;
        }
        let value = std::str::from_utf8(&output.stdout)
            .ok()?
            .trim()
            .parse::<f64>()
            .ok()?;
        if !value.is_finite() || value <= 0.0 {
            return None;
        }
        Some((value * 1000.0).round() as u64)
    }
}

/// Longest side of the frame extracted for an upload preview. Large enough for
/// a crisp thumbnail, small enough for the 4 KiB preview budget after
/// [`encode_preview`] downscales it.
#[cfg(target_os = "android")]
const ANDROID_VIDEO_FRAME_SIDE: i32 = 320;

#[cfg(target_os = "android")]
pub(super) fn first_video_frame(path: &Path) -> Option<image::DynamicImage> {
    let bytes = android_video_frame(path)?;
    image::load_from_memory(&bytes).ok()
}

/// Asks the Activity for the first video frame as JPEG bytes. The platform's
/// `MediaMetadataRetriever` handles every container the system codecs support,
/// which is the only decoder available on a phone.
#[cfg(target_os = "android")]
fn android_video_frame(path: &Path) -> Option<Vec<u8>> {
    use gpui_mobile::android::jni::{activity, with_env};
    use jni::objects::{JByteArray, JValue};

    let path = path.to_string_lossy().into_owned();
    with_env(|env| {
        let activity = activity(env)?;
        let path = env
            .new_string(path.clone())
            .map_err(|err| err.to_string())?;
        let array = env
            .call_method(
                &activity,
                jni::jni_str!("videoFrame"),
                jni::jni_sig!("(Ljava/lang/String;I)[B"),
                &[JValue::Object(&path), JValue::Int(ANDROID_VIDEO_FRAME_SIDE)],
            )
            .and_then(|value| value.l())
            .map_err(|err| err.to_string())?;
        if array.is_null() {
            return Ok(None);
        }
        let array = JByteArray::cast_local(env, array).map_err(|err| err.to_string())?;
        let bytes = env
            .convert_byte_array(&array)
            .map_err(|err| err.to_string())?;
        if bytes.is_empty() {
            Ok(None)
        } else {
            Ok(Some(bytes))
        }
    })
    .ok()
    .flatten()
}

#[cfg(target_os = "android")]
fn android_media_duration_ms(path: &Path) -> Option<u64> {
    use gpui_mobile::android::jni::{activity, with_env};
    use jni::objects::JValue;

    let path = path.to_string_lossy().into_owned();
    let duration = with_env(|env| {
        let activity = activity(env)?;
        let path = env
            .new_string(path.clone())
            .map_err(|err| err.to_string())?;
        env.call_method(
            &activity,
            jni::jni_str!("videoDurationMs"),
            jni::jni_sig!("(Ljava/lang/String;)J"),
            &[JValue::Object(&path)],
        )
        .and_then(|value| value.j())
        .map_err(|err| err.to_string())
    })
    .ok()?;

    u64::try_from(duration)
        .ok()
        .filter(|duration| *duration > 0)
}

#[cfg(not(target_os = "android"))]
pub(super) fn first_video_frame(path: &Path) -> Option<image::DynamicImage> {
    let output = video_command(path).output().ok()?;
    if !output.status.success() || output.stdout.is_empty() {
        return None;
    }
    image::load_from_memory(&output.stdout).ok()
}

#[cfg(not(target_os = "android"))]
fn video_command(path: &Path) -> Command {
    let mut command = Command::new("ffmpeg");
    command
        .arg("-v")
        .arg("error")
        .arg("-nostdin")
        .arg("-i")
        .arg(path)
        .arg("-frames:v")
        .arg("1")
        .arg("-f")
        .arg("image2pipe")
        .arg("-vcodec")
        .arg("png")
        .arg("-")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    hide_console(&mut command);
    command
}

#[cfg(not(target_os = "android"))]
fn ffprobe_command(path: &Path) -> Command {
    let mut command = Command::new("ffprobe");
    command
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    hide_console(&mut command);
    command
}

#[cfg(not(target_os = "android"))]
fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = command;
}
