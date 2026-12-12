//! Tests for thumbnail encoding, container detection, the bounded chat
//! thumbnail cache and the ffmpeg-generated video helpers.

use super::*;

use std::{
    io::Cursor,
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
};

use gpui::{Image, ImageFormat};

use super::chat_image::{
    CHAT_IMAGE_CACHE_LIMIT, CHAT_IMAGE_DECODE_MAX, CHAT_IMAGE_DECODE_MIN, ChatImages,
    chat_decode_limit, chat_images,
};

#[test]
fn extension_labels_are_uppercase_and_dot_prefixed() {
    assert_eq!(extension_label("report.pdf"), ".PDF");
    assert_eq!(extension_label("archive.TAR.GZ"), ".GZ");
    assert_eq!(extension_label("README"), "FILE");
}

#[test]
fn containers_are_detected_by_extension() {
    assert!(is_video("clip.MP4"));
    assert!(is_video("movie.mkv"));
    assert!(!is_video("photo.png"));
    assert!(!is_video("README"));
    assert!(is_audio("track.MP3"));
    assert!(is_audio("voice.ogg"));
    assert!(!is_audio("clip.mp4"));
}

#[test]
fn photo_preview_is_jpeg_and_keeps_aspect_ratio() {
    let decoded = image::RgbaImage::from_pixel(400, 100, image::Rgba([10, 20, 30, 255]));
    let preview = photo_preview(&image::DynamicImage::ImageRgba8(decoded)).unwrap();
    assert_eq!((preview.width, preview.height), (400, 100));
    assert_eq!((preview.preview_width, preview.preview_height), (128, 32));
    assert!(preview.jpeg.starts_with(&[0xff, 0xd8]));
    assert!(jpeg_preview("test", &preview.jpeg).is_some());
}

#[test]
fn first_video_frame_becomes_a_square_thumbnail() {
    let Some(path) = tiny_mp4() else {
        // Video thumbnails degrade to extension labels without ffmpeg.
        return;
    };

    let (preview, thumbnail) = video_details(&path);
    let preview = preview.expect("preview should encode");
    assert_eq!((preview.width, preview.height), (64, 32));
    assert_eq!((preview.preview_width, preview.preview_height), (128, 64));
    assert!(thumbnail.is_some(), "upload tray should get a thumbnail");

    let _ = std::fs::remove_file(path);
}

/// Generates a one-second 64×32 mp4 in the temp directory. Returns `None`
/// when ffmpeg is not installed, so video tests can skip quietly.
fn tiny_mp4() -> Option<std::path::PathBuf> {
    if Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_err()
    {
        return None;
    }

    let path = std::env::temp_dir().join(format!("tamuco-video-{}.mp4", uuid::Uuid::new_v4()));
    let generated = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=64x32:d=1",
            "-c:v",
            "mpeg4",
            "-pix_fmt",
            "yuv420p",
            "-y",
        ])
        .arg(&path)
        .status();
    if generated.is_ok_and(|status| status.success()) {
        Some(path)
    } else {
        let _ = std::fs::remove_file(path);
        None
    }
}

#[test]
fn video_chat_thumbnail_is_the_first_frame() {
    let Some(path) = tiny_mp4() else {
        // Without ffmpeg a downloaded video falls back to its label.
        return;
    };
    crate::client::path_cache::record(&path, true);

    let sha256 = format!("test-video-{}", uuid::Uuid::new_v4());
    assert!(
        video_chat_image(&sha256, &path).is_none(),
        "first call schedules a decode"
    );
    let image = wait_for_video_chat_image(&sha256, &path).expect("first frame should be decoded");
    assert!(
        image.bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "frame thumbnails are JPEG encoded"
    );
    let decoded = image::load_from_memory(&image.bytes).unwrap();
    assert_eq!(
        (decoded.width(), decoded.height()),
        (64, 32),
        "the frame keeps the video aspect ratio"
    );
    assert!(
        has_chat_image(&sha256),
        "the shared cache reports videos too"
    );
    assert!(
        !chat_image_pending(&sha256),
        "a cached video thumbnail is not pending"
    );

    clear_chat_image(&sha256);
    let _ = std::fs::remove_file(path);
}

fn wait_for_video_chat_image(sha256: &str, path: &Path) -> Option<Arc<Image>> {
    for _ in 0..500 {
        if let Some(image) = video_chat_image(sha256, path) {
            return Some(image);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    None
}

fn wait_for_chat_image(sha256: &str, path: &Path) -> Option<Arc<Image>> {
    for _ in 0..500 {
        if let Some(image) = chat_image(sha256, path) {
            return Some(image);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    None
}

fn wait_for_chat_failure(sha256: &str) -> bool {
    for _ in 0..500 {
        if let Ok(cache) = chat_images().lock()
            && cache.failed.contains(sha256)
            && !cache.in_flight.contains(sha256)
        {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

fn temp_png_path() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("tamuco-chat-{}.png", uuid::Uuid::new_v4()))
}

#[test]
fn chat_thumbnail_is_downscaled_and_reused() {
    let sha256 = format!("test-{}", uuid::Uuid::new_v4());
    let path = temp_png_path();
    image::RgbaImage::from_pixel(1600, 900, image::Rgba([10, 20, 30, 255]))
        .save(&path)
        .unwrap();
    crate::client::path_cache::record(&path, true);
    let revision = chat_image_revision();

    assert!(
        chat_image(&sha256, &path).is_none(),
        "first call schedules a decode"
    );
    let image = wait_for_chat_image(&sha256, &path).expect("thumbnail should be generated");
    assert!(
        chat_image_revision() > revision,
        "a finished decode notifies the poll through the revision counter"
    );
    assert!(
        image.bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "downscaled thumbnails are JPEG encoded"
    );
    let decoded = image::load_from_memory(&image.bytes).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (512, 288));
    assert!(
        chat_image(&sha256, &path).is_some(),
        "ready image comes from the cache"
    );

    clear_chat_image(&sha256);
    let _ = std::fs::remove_file(path);
}

#[test]
fn missing_chat_file_does_not_claim_an_in_flight_slot() {
    let sha256 = format!("test-{}", uuid::Uuid::new_v4());
    let path = temp_png_path();
    assert!(chat_image(&sha256, &path).is_none());

    {
        let cache = chat_images().lock().unwrap();
        assert!(
            !cache.in_flight.contains(sha256.as_str()),
            "no slot may leak"
        );
        assert!(
            !cache.failed.contains(sha256.as_str()),
            "a miss is not a failure"
        );
    }

    image::RgbaImage::from_pixel(64, 32, image::Rgba([10, 20, 30, 255]))
        .save(&path)
        .unwrap();
    crate::client::path_cache::record(&path, true);
    let image = wait_for_chat_image(&sha256, &path).expect("real file should decode");
    let decoded = image::load_from_memory(&image.bytes).unwrap();
    assert_eq!(
        (decoded.width(), decoded.height()),
        (64, 32),
        "small images are not scaled up"
    );

    clear_chat_image(&sha256);
    let _ = std::fs::remove_file(path);
}

#[test]
fn corrupt_chat_file_is_not_retried() {
    let sha256 = format!("test-{}", uuid::Uuid::new_v4());
    let path = temp_png_path();
    std::fs::write(&path, b"not a png").unwrap();
    crate::client::path_cache::record(&path, true);

    assert!(chat_image(&sha256, &path).is_none());
    assert!(wait_for_chat_failure(&sha256), "failure should be recorded");

    // Replace the corrupt bytes with a valid image. The negative cache
    // entry must prevent another decode attempt for the same digest.
    image::RgbaImage::from_pixel(64, 32, image::Rgba([10, 20, 30, 255]))
        .save(&path)
        .unwrap();
    crate::client::path_cache::record(&path, true);
    assert!(chat_image(&sha256, &path).is_none());
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert!(
        !has_chat_image(&sha256),
        "a failed digest must not be decoded again"
    );

    clear_chat_image(&sha256);
    let _ = std::fs::remove_file(path);
}

#[test]
fn chat_image_is_not_decoded_twice_while_in_flight() {
    let sha256 = format!("test-{}", uuid::Uuid::new_v4());
    let path = temp_png_path();
    image::RgbaImage::from_pixel(64, 32, image::Rgba([10, 20, 30, 255]))
        .save(&path)
        .unwrap();
    crate::client::path_cache::record(&path, true);

    let key: Arc<str> = Arc::from(sha256.as_str());
    chat_images().lock().unwrap().in_flight.insert(key.clone());
    assert!(chat_image(&sha256, &path).is_none());
    std::thread::sleep(std::time::Duration::from_millis(200));
    {
        let cache = chat_images().lock().unwrap();
        assert!(cache.in_flight.contains(&*key), "the claim stays untouched");
        assert!(!cache.images.contains_key(&*key), "no duplicate decode ran");
    }

    // Release the fake claim; the next call should schedule the real work.
    chat_images().lock().unwrap().in_flight.remove(&*key);
    assert!(wait_for_chat_image(&sha256, &path).is_some());

    clear_chat_image(&sha256);
    let _ = std::fs::remove_file(path);
}

#[test]
fn chat_image_cache_evicts_the_oldest_entry() {
    // Distinct bytes per entry so the ids, the atlas keys and the asset keys
    // match the real cache, where every digest is a different thumbnail.
    let images: Vec<Arc<Image>> = (0..=CHAT_IMAGE_CACHE_LIMIT)
        .map(|index| Arc::new(Image::from_bytes(ImageFormat::Jpeg, vec![index as u8, 0])))
        .collect();

    let mut cache = ChatImages::default();
    for (index, image) in images.iter().enumerate() {
        cache.insert(&index.to_string(), Arc::clone(image));
    }
    assert_eq!(cache.images.len(), CHAT_IMAGE_CACHE_LIMIT);
    assert!(!cache.images.contains_key("0"));
    assert!(
        cache
            .images
            .contains_key(CHAT_IMAGE_CACHE_LIMIT.to_string().as_str())
    );
    let evicted = cache.take_evicted();
    assert_eq!(
        evicted.len(),
        1,
        "the evicted image is handed to the UI thread"
    );
    assert!(
        Arc::ptr_eq(&evicted[0], &images[0]),
        "the evicted entry is the one that left the cache"
    );
    assert!(cache.take_evicted().is_empty(), "the queue is drained once");
}

#[test]
fn evicted_image_is_kept_when_the_same_bytes_are_still_cached() {
    // The asset cache and the atlas are keyed by the image id (the hash of the
    // bytes), not by the digest, so a duplicate thumbnail must not be released.
    let bytes = Arc::new(Image::from_bytes(ImageFormat::Jpeg, vec![7, 0]));
    let mut cache = ChatImages::default();
    for index in 0..CHAT_IMAGE_CACHE_LIMIT {
        cache.insert(&index.to_string(), Arc::clone(&bytes));
    }
    cache.insert(
        "newest",
        Arc::new(Image::from_bytes(ImageFormat::Jpeg, vec![9, 0])),
    );
    assert!(
        cache.take_evicted().is_empty(),
        "the evicted duplicate is still reachable through another digest"
    );
}

#[test]
fn chat_image_cache_keeps_recently_drawn_entries() {
    let image = tiny_png_image();

    let mut cache = ChatImages::default();
    for index in 0..CHAT_IMAGE_CACHE_LIMIT {
        cache.insert(&index.to_string(), Arc::clone(&image));
    }
    // Drawing the oldest photo moves it to the back of the eviction queue.
    assert!(cache.get("0").is_some());
    cache.insert("new", Arc::clone(&image));

    assert!(cache.images.contains_key("0"), "a drawn entry survives");
    assert!(!cache.images.contains_key("1"), "the idle entry is evicted");
}

#[test]
fn decode_pool_is_bounded_and_adaptive() {
    let limit = chat_decode_limit();
    assert!(
        (CHAT_IMAGE_DECODE_MIN..=CHAT_IMAGE_DECODE_MAX).contains(&limit),
        "pool stays within safe bounds"
    );
    assert_eq!(limit, chat_decode_limit(), "the pool size is computed once");
}

fn tiny_png_image() -> Arc<Image> {
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255]))
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    Arc::new(Image::from_bytes(ImageFormat::Png, png))
}
