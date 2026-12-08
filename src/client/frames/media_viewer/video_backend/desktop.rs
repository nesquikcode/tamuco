//! Desktop video backend: decoded frames from `ffmpeg`, audio from `ffplay`.

use std::ffi::OsStr;
use std::io::Read;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use gpui::{Image, ImageFormat};

use super::Source;

/// `ffmpeg`/`ffplay` input: a cache file or the loopback stream of a file
/// that is still downloading.
#[derive(Clone, Debug)]
enum Target {
    File(PathBuf),
    Url(String),
}

impl Target {
    fn as_os_str(&self) -> &OsStr {
        match self {
            Target::File(path) => path.as_os_str(),
            Target::Url(url) => OsStr::new(url),
        }
    }
}

pub struct Backend {
    target: Target,
    width: u32,
    height: u32,
    frame: Arc<Mutex<Option<Arc<Image>>>>,
    stop: Option<Arc<AtomicBool>>,
    child: Option<Arc<Mutex<Option<Child>>>>,
    thread: Option<JoinHandle<()>>,
    ended: Arc<AtomicBool>,
    audio: Option<Child>,
    muted: bool,
    error: Option<String>,
}

impl Backend {
    pub fn open(source: Source, width: u16, height: u16) -> (Self, Option<Duration>) {
        let (width, height) = target_size(width, height);
        let target = match source {
            Source::File(path) => Target::File(path.to_path_buf()),
            Source::Url(url) => Target::Url(url.to_string()),
        };
        (
            Self {
                target,
                width,
                height,
                frame: Arc::new(Mutex::new(None)),
                stop: None,
                child: None,
                thread: None,
                ended: Arc::new(AtomicBool::new(false)),
                audio: None,
                muted: false,
                error: None,
            },
            None,
        )
    }

    pub fn error(&self) -> Option<String> {
        self.error.clone()
    }

    pub fn frame(&self) -> Option<Arc<Image>> {
        self.frame.lock().ok().and_then(|slot| slot.clone())
    }

    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }

    pub fn play(&mut self, position: Duration) -> Result<(), String> {
        self.stop_frames();
        self.start_frames(position)?;
        self.start_audio(position);
        Ok(())
    }

    pub fn pause(&mut self) {
        self.stop_frames();
        self.stop_audio();
    }

    pub fn seek(&mut self, position: Duration, playing: bool) -> Result<(), String> {
        if playing {
            self.play(position)
        } else {
            self.stop_frames();
            self.stop_audio();
            Ok(())
        }
    }

    pub fn set_muted(&mut self, muted: bool, position: Duration, playing: bool) {
        if self.muted == muted {
            return;
        }
        self.muted = muted;
        if playing {
            self.stop_audio();
            self.start_audio(position);
        }
    }

    pub fn sync(&mut self) {}

    /// Kills the decoder and the audio process. The viewer calls this before
    /// dropping the video so closing the player never leaves `ffplay` running.
    pub fn stop(&mut self) {
        self.stop_frames();
        self.stop_audio();
    }

    fn start_frames(&mut self, position: Duration) -> Result<(), String> {
        let mut command = Command::new("ffmpeg");
        command
            .arg("-v")
            .arg("error")
            .arg("-nostdin")
            .arg("-re")
            .arg("-ss")
            .arg(format!("{:.3}", position.as_secs_f64()))
            .arg("-i")
            .arg(self.target.as_os_str())
            .arg("-an")
            .arg("-sn")
            .arg("-vf")
            .arg(format!("scale={}:{}", self.width, self.height))
            .arg("-r")
            .arg("12")
            .arg("-f")
            .arg("rawvideo")
            .arg("-pix_fmt")
            .arg("rgba")
            .arg("-")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        hide_console(&mut command);

        let mut child = command
            .spawn()
            .map_err(|err| format!("ffmpeg недоступен: {err}"))?;
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("ffmpeg: нет видеопотока".to_string());
        };

        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::clone(&self.ended);
        ended.store(false, Ordering::Relaxed);
        let slot = Arc::clone(&self.frame);
        let stop_thread = Arc::clone(&stop);
        let width = self.width;
        let height = self.height;
        *slot.lock().unwrap_or_else(|err| err.into_inner()) = None;

        let thread = std::thread::spawn(move || {
            let mut reader = std::io::BufReader::new(stdout);
            let frame_len = (width as usize) * (height as usize) * 4;
            while !stop_thread.load(Ordering::Relaxed) {
                let mut buffer = vec![0u8; frame_len];
                if reader.read_exact(&mut buffer).is_err() {
                    break;
                }
                if let Some(image) = rgba_to_image(buffer, width, height)
                    && let Ok(mut slot) = slot.lock()
                {
                    *slot = Some(Arc::new(image));
                }
            }
            ended.store(true, Ordering::Relaxed);
        });

        self.error = None;
        self.stop = Some(stop);
        self.child = Some(Arc::new(Mutex::new(Some(child))));
        self.thread = Some(thread);
        Ok(())
    }

    fn stop_frames(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::Relaxed);
        }
        if let Some(child) = self.child.take() {
            let mut guard = child.lock().unwrap_or_else(|err| err.into_inner());
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    fn start_audio(&mut self, position: Duration) {
        self.stop_audio();
        let volume = if self.muted {
            "0".to_string()
        } else {
            "100".to_string()
        };
        let mut command = Command::new("ffplay");
        command
            .arg("-nodisp")
            .arg("-autoexit")
            .arg("-loglevel")
            .arg("error")
            .arg("-vn")
            .arg("-ss")
            .arg(format!("{:.3}", position.as_secs_f64()))
            .arg("-volume")
            .arg(volume)
            .arg("-i")
            .arg(self.target.as_os_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hide_console(&mut command);
        self.audio = command.spawn().ok();
    }

    fn stop_audio(&mut self) {
        if let Some(mut child) = self.audio.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.stop();
    }
}

fn rgba_to_image(buffer: Vec<u8>, width: u32, height: u32) -> Option<Image> {
    let rgba = image::RgbaImage::from_raw(width, height, buffer)?;
    let dynamic = image::DynamicImage::ImageRgba8(rgba);
    let mut jpeg = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82);
    encoder.encode_image(&dynamic).ok()?;
    Some(Image::from_bytes(ImageFormat::Jpeg, jpeg))
}

/// Longest decoded side. The viewer does not need more than a few hundred
/// pixels; keeping the pipe small keeps the background encoder cheap.
fn target_size(width: u16, height: u16) -> (u32, u32) {
    const MAX_SIDE: f32 = 640.0;
    let source_width = f32::from(width.max(1));
    let source_height = f32::from(height.max(1));
    let scale = (MAX_SIDE / source_width)
        .min(MAX_SIDE / source_height)
        .min(1.0);
    let width = ((source_width * scale).round() as u32).max(2);
    let height = ((source_height * scale).round() as u32).max(2);
    (width - width % 2, height - height % 2)
}

fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = command;
}
