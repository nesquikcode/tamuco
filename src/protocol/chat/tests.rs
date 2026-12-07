//! Tests for postcard compatibility and attachment helpers.

use super::*;

fn encode(attachment: &Attachments) -> Vec<u8> {
    postcard::to_extend(attachment, Vec::new()).expect("attachment should encode")
}

fn photo_url() -> Attachments {
    Attachments::PhotoUrl {
        url: "https://example.com/photo.jpg".to_string(),
        preview: [0u8; 4096],
        preview_width: 16,
        preview_height: 8,
    }
}

fn photo() -> Attachments {
    Attachments::Photo {
        photo_sha256: "a".repeat(64),
        width: 640,
        height: 480,
        preview: [0u8; 4096],
        preview_width: 16,
        preview_height: 8,
    }
}

fn file() -> Attachments {
    Attachments::File {
        file_sha256: "b".repeat(64),
        name: "notes.txt".to_string(),
        size: 12,
    }
}

fn photo_file() -> Attachments {
    Attachments::PhotoFile {
        file_sha256: "c".repeat(64),
        name: "photo.jpg".to_string(),
        size: 34,
        width: 640,
        height: 480,
        preview: vec![1, 2, 3],
        preview_width: 16,
        preview_height: 8,
    }
}

fn video() -> Attachments {
    Attachments::Video {
        file_sha256: "d".repeat(64),
        name: "clip.mp4".to_string(),
        size: 56,
        width: 640,
        height: 480,
        duration_ms: 7_000,
        preview: vec![4, 5, 6],
        preview_width: 16,
        preview_height: 8,
    }
}

fn audio() -> Attachments {
    Attachments::Audio {
        file_sha256: "e".repeat(64),
        name: "track.mp3".to_string(),
        size: 78,
        duration_ms: 12_000,
    }
}

// Postcard encodes an enum variant as its index. Appending variants is
// safe only as long as the earlier indices never move.
#[test]
fn attachment_variant_indices_are_stable() {
    let variants = [photo_url(), photo(), file(), photo_file(), video(), audio()];
    for (index, attachment) in variants.iter().enumerate() {
        assert_eq!(
            encode(attachment).first().copied(),
            Some(index as u8),
            "variant {attachment:?} moved"
        );
    }
}

#[test]
fn attachment_roundtrip_keeps_media_metadata() {
    let encoded = encode(&video());
    match postcard::from_bytes::<Attachments>(&encoded).expect("video should decode") {
        Attachments::Video {
            file_sha256,
            name,
            size,
            width,
            height,
            duration_ms,
            preview,
            preview_width,
            preview_height,
        } => {
            assert_eq!(file_sha256, "d".repeat(64));
            assert_eq!(name, "clip.mp4");
            assert_eq!(size, 56);
            assert_eq!((width, height), (640, 480));
            assert_eq!(duration_ms, 7_000);
            assert_eq!(preview, vec![4, 5, 6]);
            assert_eq!((preview_width, preview_height), (16, 8));
        }
        other => panic!("unexpected attachment: {other:?}"),
    }

    let encoded = encode(&audio());
    match postcard::from_bytes::<Attachments>(&encoded).expect("audio should decode") {
        Attachments::Audio {
            file_sha256,
            name,
            size,
            duration_ms,
        } => {
            assert_eq!(file_sha256, "e".repeat(64));
            assert_eq!(name, "track.mp3");
            assert_eq!(size, 78);
            assert_eq!(duration_ms, 12_000);
        }
        other => panic!("unexpected attachment: {other:?}"),
    }
}

#[test]
fn attachment_helpers_expose_only_stored_files() {
    assert_eq!(photo_url().file_sha256(), None);
    assert_eq!(photo_url().size(), None);
    assert_eq!(photo_url().name(), None);

    assert_eq!(photo().file_sha256(), Some("a".repeat(64).as_str()));
    assert_eq!(photo().size(), None);
    assert_eq!(photo().name(), None);

    for attachment in [file(), photo_file(), video(), audio()] {
        assert!(attachment.file_sha256().is_some());
        assert!(attachment.size().is_some());
        assert!(attachment.name().is_some());
    }
}
