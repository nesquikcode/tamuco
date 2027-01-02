//! Unit tests for the chat frame helpers: attachment classification, media
//! sizing, author grouping and the message time label.

use std::sync::Arc;

use super::attachments::{
    ATTACHMENT_GAP, MEDIA_THUMBNAIL_SIZE, album_row_layout, album_single_layout, media_dimensions,
    media_only,
};
use super::messages::{
    HistoryFooter, MESSAGE_GROUP_WINDOW_MS, ROW_ID_CACHE_CAPACITY, RowIdKind, TimePlacement,
    WRAPPED_WIDTH_CACHE_CAPACITY, WrappedText, WrappedWidthCache, WrappedWidthKey, history_footer,
    message_time_label, row_element_id, row_id_cache_len, starts_message_group, time_placement,
};
use super::*;
use crate::protocol::chat::{Attachments, ClientMessage, SizedContent, SizedNickname};
use gpui::{FontId, SharedString};
use uuid::Uuid;

#[test]
fn member_label_uses_russian_plurals() {
    assert_eq!(members_label(1), "1 участник");
    assert_eq!(members_label(2), "2 участника");
    assert_eq!(members_label(5), "5 участников");
    assert_eq!(members_label(11), "11 участников");
    assert_eq!(members_label(21), "21 участник");
}

#[test]
fn image_files_become_photo_attachments_with_a_preview() {
    let path = std::env::temp_dir().join(format!("tamuco-attachment-{}.png", uuid::Uuid::new_v4()));
    image::RgbaImage::from_pixel(64, 32, image::Rgba([1, 2, 3, 255]))
        .save(&path)
        .unwrap();

    let attachment = pending_attachment(&path).expect("image should be attached");
    let file_size = std::fs::metadata(&path).unwrap().len();
    match attachment.attachment {
        Attachments::PhotoFile {
            width,
            height,
            preview,
            name,
            size,
            ..
        } => {
            assert_eq!((width, height), (64, 32));
            assert!(name.ends_with(".png"));
            assert_eq!(size, file_size);
            assert!(!preview.is_empty());
            assert!(preview.len() <= 4096);
        }
        other => panic!("unexpected attachment: {other:?}"),
    }
    assert!(matches!(
        attachment.thumbnail,
        AttachmentThumbnail::Image(_)
    ));

    let _ = std::fs::remove_file(path);
}

#[test]
fn other_files_become_generic_file_attachments() {
    let path = std::env::temp_dir().join(format!("tamuco-attachment-{}.bin", uuid::Uuid::new_v4()));
    std::fs::write(&path, b"not an image").unwrap();

    let attachment = pending_attachment(&path).expect("file should be attached");
    match attachment.attachment {
        Attachments::File { name, size, .. } => {
            assert!(name.ends_with(".bin"));
            assert_eq!(size, 12);
        }
        other => panic!("unexpected attachment: {other:?}"),
    }
    assert!(matches!(
        attachment.thumbnail,
        AttachmentThumbnail::Extension(label) if label == ".BIN"
    ));

    let _ = std::fs::remove_file(path);
}

#[test]
fn media_dimensions_preserves_aspect_ratio() {
    // Landscape photo is limited by the bubble width.
    let (width, height) = media_dimensions(4000, 3000, 240.0);
    assert!((width - 240.0).abs() < 0.01, "width was {width}");
    assert!((height - 180.0).abs() < 0.01, "height was {height}");

    // Tall portrait is limited by the thumbnail height cap and still keeps
    // its 1:2 ratio.
    let (width, height) = media_dimensions(2000, 4000, 240.0);
    assert!((width - 160.0).abs() < 0.01, "width was {width}");
    assert!(
        (height - MEDIA_THUMBNAIL_SIZE).abs() < 0.01,
        "height was {height}"
    );
}

#[test]
fn media_dimensions_caps_wide_panes_at_thumbnail_size() {
    // A desktop pane offers far more width than a thumbnail should use.
    let (width, height) = media_dimensions(1920, 1080, 900.0);
    assert!(
        (width - MEDIA_THUMBNAIL_SIZE).abs() < 0.01,
        "width was {width}"
    );
    assert!((height - 180.0).abs() < 0.01, "height was {height}");
}

#[test]
fn album_row_fills_the_bubble_with_one_shared_height() {
    // Portrait 3:4 next to landscape 16:9: the pair must cover the width the
    // bubble takes from the widest single tile, and neither may be cropped.
    let aspects = [0.75, 16.0 / 9.0];
    let sizes = album_row_layout(320.0, &aspects);
    assert_eq!(sizes.len(), 2);
    assert!(
        (sizes[0].1 - sizes[1].1).abs() < 0.001,
        "tiles must share one height: {sizes:?}"
    );
    let used: f32 = sizes.iter().map(|(width, _)| *width).sum::<f32>() + ATTACHMENT_GAP;
    assert!((used - 320.0).abs() < 0.01, "row used {used}");
    for (size, aspect) in sizes.iter().zip(aspects) {
        assert!(
            (size.0 / size.1 - aspect).abs() < 0.001,
            "tile {size:?} does not keep aspect {aspect}"
        );
        assert!(size.1 <= MEDIA_THUMBNAIL_SIZE);
    }
}

#[test]
fn album_row_caps_degenerate_tall_pairs() {
    let sizes = album_row_layout(320.0, &[0.01, 0.01]);
    assert!(sizes.iter().all(|(width, height)| {
        *height <= MEDIA_THUMBNAIL_SIZE && *width >= 1.0 && *width <= MEDIA_THUMBNAIL_SIZE
    }));
}

#[test]
fn album_remainder_fills_the_bubble_width() {
    // A portrait left over after a mixed pair must take the full bubble width;
    // keeping its natural 240 px width was the right-hand gap.
    let (width, height) = album_single_layout(320.0, 0.75);
    assert!((width - 320.0).abs() < 0.01, "width was {width}");
    assert!(
        (width / height - 0.75).abs() < 0.01,
        "aspect was {}",
        width / height
    );

    // A degenerate tall image is capped, and `ObjectFit::Cover` handles it.
    let (_, height) = album_single_layout(320.0, 0.01);
    assert!(height <= MEDIA_THUMBNAIL_SIZE * 2.0);
    assert!(height >= 1.0);
}

#[test]
fn only_photos_and_videos_count_as_media_only() {
    let photo = Attachments::Photo {
        photo_sha256: "a".repeat(64),
        width: 4,
        height: 3,
        preview: [0; 4096],
        preview_width: 4,
        preview_height: 3,
    };
    let video = Attachments::Video {
        file_sha256: "b".repeat(64),
        name: "clip.mp4".to_string(),
        size: 10,
        width: 16,
        height: 9,
        duration_ms: 1_000,
        preview: Vec::new(),
        preview_width: 0,
        preview_height: 0,
    };

    // Thumbnail-only messages paint the timestamp over the last tile; a file
    // or audio attachment keeps it on its own row under the bubble.
    assert!(media_only(&[photo.clone(), video.clone()]));
    assert!(!media_only(&[]));
    assert!(!media_only(&[Attachments::File {
        file_sha256: "c".repeat(64),
        name: "notes.txt".to_string(),
        size: 10,
    }]));
    assert!(!media_only(&[Attachments::Audio {
        file_sha256: "d".repeat(64),
        name: "voice.ogg".to_string(),
        size: 10,
        duration_ms: 1_000,
    }]));
    assert!(!media_only(&[
        photo,
        Attachments::PhotoUrl {
            url: "https://example.com/photo".to_string(),
            preview: [0; 4096],
            preview_width: 0,
            preview_height: 0,
        }
    ]));
}

fn test_message(uuid: Uuid, sent_at: u64) -> ClientMessage {
    ClientMessage {
        sent_at,
        uuid,
        chat_uuid: Uuid::nil(),
        author: Arc::new(SizedNickname {
            text: "tester".to_string(),
        }),
        content: Arc::new(SizedContent {
            text: "hello".to_string(),
        }),
        formatting: Vec::new().into(),
        attachments: Vec::new().into(),
    }
}

#[test]
fn message_group_starts_without_previous_message() {
    let message = test_message(Uuid::from_u128(1), 1_000);
    assert!(starts_message_group(None, &message));
}

#[test]
fn same_author_inside_or_at_the_window_continues_group() {
    let author = Uuid::from_u128(1);
    let previous = test_message(author, 1_000);
    let inside = test_message(author, 1_000 + MESSAGE_GROUP_WINDOW_MS - 1);
    let at_window = test_message(author, 1_000 + MESSAGE_GROUP_WINDOW_MS);
    assert!(!starts_message_group(Some(&previous), &inside));
    assert!(!starts_message_group(Some(&previous), &at_window));
}

#[test]
fn same_author_beyond_the_window_starts_group() {
    let author = Uuid::from_u128(1);
    let previous = test_message(author, 1_000);
    let later = test_message(author, 1_000 + MESSAGE_GROUP_WINDOW_MS + 1);
    assert!(starts_message_group(Some(&previous), &later));
}

#[test]
fn different_author_starts_group() {
    let previous = test_message(Uuid::from_u128(1), 1_000);
    let message = test_message(Uuid::from_u128(2), 1_001);
    assert!(starts_message_group(Some(&previous), &message));
}

#[test]
fn message_time_label_formats_hh_mm() {
    let label = message_time_label(1_700_000_000_000);
    assert_eq!(label.len(), 5, "label was {label:?}");
    let bytes = label.as_bytes();
    assert_eq!(bytes[2], b':');
    assert!(bytes[0..2].iter().all(u8::is_ascii_digit));
    assert!(bytes[3..5].iter().all(u8::is_ascii_digit));

    let hours: u32 = label[0..2].parse().unwrap();
    let minutes: u32 = label[3..5].parse().unwrap();
    assert!(hours < 24, "hours were {hours}");
    assert!(minutes < 60, "minutes were {minutes}");
}

#[test]
fn message_time_label_hides_out_of_range_timestamp() {
    assert_eq!(message_time_label(u64::MAX).as_str(), "");
}

#[test]
fn wrapped_width_cache_reuses_a_key_and_stays_bounded() {
    let mut cache = WrappedWidthCache::default();
    let key = WrappedWidthKey::new(
        SharedString::from("hello".to_string()),
        14.0,
        240.0,
        FontId(7),
        0,
    );
    let sample = WrappedText {
        widest: 123.0,
        rows: 2,
        last_row: 40.0,
    };
    assert_eq!(cache.get(&key), None, "empty cache returned a width");
    cache.insert(key.clone(), sample);
    assert_eq!(cache.get(&key), Some(sample));

    // Rebuilding the same inputs hits the entry, and each input is part of the
    // identity: a different size, wrap width, font or run formatting must miss.
    let same = WrappedWidthKey::new(
        SharedString::from("hello".to_string()),
        14.0,
        240.0,
        FontId(7),
        0,
    );
    assert_eq!(cache.get(&same), Some(sample));
    let other_size = WrappedWidthKey::new(
        SharedString::from("hello".to_string()),
        15.0,
        240.0,
        FontId(7),
        0,
    );
    assert_eq!(cache.get(&other_size), None);
    let other_width = WrappedWidthKey::new(
        SharedString::from("hello".to_string()),
        14.0,
        200.0,
        FontId(7),
        0,
    );
    assert_eq!(cache.get(&other_width), None);
    let other_font = WrappedWidthKey::new(
        SharedString::from("hello".to_string()),
        14.0,
        240.0,
        FontId(8),
        0,
    );
    assert_eq!(cache.get(&other_font), None);
    let other_formatting = WrappedWidthKey::new(
        SharedString::from("hello".to_string()),
        14.0,
        240.0,
        FontId(7),
        42,
    );
    assert_eq!(cache.get(&other_formatting), None);

    // A long scroll can add more distinct rows than the cache holds; the
    // oldest entries are dropped instead of growing without a bound.
    for index in 0..(WRAPPED_WIDTH_CACHE_CAPACITY + 64) {
        cache.insert(
            WrappedWidthKey::new(
                SharedString::from(format!("message {index}")),
                14.0,
                240.0,
                FontId(7),
                0,
            ),
            WrappedText {
                widest: index as f32,
                rows: 1,
                last_row: index as f32,
            },
        );
    }
    assert!(
        cache.len() <= WRAPPED_WIDTH_CACHE_CAPACITY,
        "cache kept {} entries",
        cache.len()
    );
}

#[test]
fn time_placement_uses_the_free_tail_of_the_text() {
    let single = WrappedText {
        widest: 80.0,
        rows: 1,
        last_row: 80.0,
    };
    // A one-row message keeps the label on its row when the gap and the label
    // still fit; a narrow bubble pushes it back to its own row.
    assert_eq!(
        time_placement(true, false, false, single, 80.0, 200.0, 8.0, 24.0),
        TimePlacement::Inline
    );
    assert_eq!(
        time_placement(true, false, false, single, 80.0, 100.0, 8.0, 24.0),
        TimePlacement::Below
    );

    // A wrapped paragraph uses the short last row and only falls back when
    // that row is full too.
    let wrapped = WrappedText {
        widest: 200.0,
        rows: 3,
        last_row: 60.0,
    };
    assert_eq!(
        time_placement(true, false, false, wrapped, 200.0, 200.0, 8.0, 24.0),
        TimePlacement::LastRow
    );
    let full = WrappedText {
        widest: 200.0,
        rows: 2,
        last_row: 180.0,
    };
    assert_eq!(
        time_placement(true, false, false, full, 200.0, 200.0, 8.0, 24.0),
        TimePlacement::Below
    );

    // Media keeps the label on its own row, and a painted overlay or a missing
    // label means no row at all.
    assert_eq!(
        time_placement(true, true, false, single, 80.0, 200.0, 8.0, 24.0),
        TimePlacement::Below
    );
    assert_eq!(
        time_placement(false, false, false, single, 80.0, 200.0, 8.0, 24.0),
        TimePlacement::None
    );
}

fn width_key(text: &str) -> WrappedWidthKey {
    WrappedWidthKey::new(
        SharedString::from(text.to_string()),
        14.0,
        240.0,
        FontId(7),
        0,
    )
}

#[test]
fn wrapped_width_cache_separates_identities_that_share_a_bucket() {
    let first = WrappedText {
        widest: 80.0,
        rows: 1,
        last_row: 80.0,
    };
    let second = WrappedText {
        widest: 120.0,
        rows: 2,
        last_row: 40.0,
    };
    let other = WrappedText {
        widest: 200.0,
        rows: 3,
        last_row: 10.0,
    };
    let first_key = width_key("hello");
    let second_key = width_key("world");
    let third_key = width_key("third");

    // Distinct identities normally land in distinct buckets.
    let mut split = WrappedWidthCache::default();
    split.insert(first_key.clone(), first);
    split.insert(second_key.clone(), second);
    assert_eq!(split.len(), 2);
    assert_eq!(split.bucket_count(), 2);
    assert_eq!(split.get(&first_key), Some(first));
    assert_eq!(split.get(&second_key), Some(second));

    // Two colliding identities share one bucket. The bucket scan must still
    // tell them apart by identity, not by hash alone.
    let mut collisions = WrappedWidthCache::default();
    collisions.insert(first_key.clone(), first);
    collisions.push_into_bucket_of(&first_key, second_key.clone(), second);
    assert_eq!(collisions.len(), 2);
    assert_eq!(collisions.bucket_count(), 1);
    assert_eq!(
        collisions.bucket_get(&first_key, &first_key),
        Some(first),
        "a bucket holding two entries lost the first one"
    );
    assert_eq!(collisions.bucket_get(&first_key, &second_key), Some(second));
    assert_eq!(
        collisions.bucket_get(&first_key, &third_key),
        None,
        "a key that is not in the bucket must miss"
    );

    // Re-inserting a cached identity updates it in place even when a
    // colliding identity sits in the same bucket.
    collisions.insert(first_key.clone(), other);
    assert_eq!(collisions.len(), 2, "an update must not add an entry");
    assert_eq!(collisions.bucket_count(), 1);
    assert_eq!(collisions.get(&first_key), Some(other));
    assert_eq!(collisions.bucket_get(&first_key, &second_key), Some(second));
}

#[test]
fn wrapped_width_cache_clear_drops_buckets_and_count() {
    let mut cache = WrappedWidthCache::default();
    for index in 0..WRAPPED_WIDTH_CACHE_CAPACITY {
        cache.insert(
            width_key(&format!("row {index}")),
            WrappedText {
                widest: index as f32,
                rows: 1,
                last_row: index as f32,
            },
        );
    }
    assert_eq!(cache.len(), WRAPPED_WIDTH_CACHE_CAPACITY);
    assert_eq!(cache.bucket_count(), WRAPPED_WIDTH_CACHE_CAPACITY);

    // One insert past the cap clears every bucket, and the count follows.
    let fresh = width_key("row fresh");
    let sample = WrappedText {
        widest: 7.0,
        rows: 1,
        last_row: 7.0,
    };
    cache.insert(fresh.clone(), sample);
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.bucket_count(), 1);
    assert_eq!(
        cache.get(&width_key("row 0")),
        None,
        "cleared buckets still answered"
    );
    assert_eq!(cache.get(&fresh), Some(sample));
}

#[test]
fn row_element_ids_are_stable_across_frames() {
    let chat = Uuid::from_u128(0x11);
    let message = Uuid::from_u128(0x22);

    let first = row_element_id(RowIdKind::MessageFade, chat, message);
    let second = row_element_id(RowIdKind::MessageFade, chat, message);
    assert_eq!(first.as_str(), second.as_str());
    assert_eq!(
        first.as_ptr(),
        second.as_ptr(),
        "a repeated row id must reuse the cached SharedString"
    );
    assert_eq!(first.as_str(), format!("message-{chat}-{message}"));

    // Another row, another chat or another kind never shares the name.
    let other_message = row_element_id(RowIdKind::MessageFade, chat, Uuid::from_u128(0x33));
    assert_ne!(other_message.as_str(), first.as_str());
    let other_chat = row_element_id(RowIdKind::MessageFade, Uuid::from_u128(0x44), message);
    assert_ne!(other_chat.as_str(), first.as_str());
    let other_kind = row_element_id(RowIdKind::PendingFade, chat, message);
    assert_eq!(other_kind.as_str(), format!("pending-{chat}-{message}"));

    // The text and spinner names keep the format the selectable text and the
    // spinner animation were created with.
    assert_eq!(
        row_element_id(RowIdKind::MessageText, chat, message).as_str(),
        format!("message-text-{message}")
    );
    assert_eq!(
        row_element_id(RowIdKind::PendingText, chat, message).as_str(),
        format!("pending-text-{message}")
    );
    assert_eq!(
        row_element_id(RowIdKind::PendingSpinner, chat, message).as_str(),
        format!("pending-spinner-{message}")
    );
}

#[test]
fn row_element_id_cache_stays_bounded() {
    let chat = Uuid::from_u128(0x55);
    for index in 0..(ROW_ID_CACHE_CAPACITY + 64) {
        let _ = row_element_id(
            RowIdKind::MessageText,
            chat,
            Uuid::from_u128(index as u128 + 1),
        );
    }
    assert!(
        row_id_cache_len() <= ROW_ID_CACHE_CAPACITY,
        "row id cache kept {} entries",
        row_id_cache_len()
    );

    // A cleared cache formats the same names again.
    let message = Uuid::from_u128(7);
    let before = row_element_id(RowIdKind::MessageText, chat, message);
    let after = row_element_id(RowIdKind::MessageText, chat, message);
    assert_eq!(before.as_str(), format!("message-text-{message}"));
    assert_eq!(before.as_str(), after.as_str());
}

#[test]
fn message_time_label_is_memoized_consistently() {
    let first = message_time_label(1_700_000_000_000);
    let second = message_time_label(1_700_000_000_000);
    assert_eq!(first.as_str(), second.as_str());
    assert_eq!(first.len(), 5, "label was {first:?}");

    // A different timestamp is its own entry, not an alias of the first.
    let later = message_time_label(1_700_003_600_000);
    assert_eq!(later.len(), 5, "label was {later:?}");
    assert_ne!(later.as_str(), first.as_str());

    // Out-of-range timestamps stay hidden across calls.
    assert_eq!(message_time_label(u64::MAX).as_str(), "");
    assert_eq!(message_time_label(u64::MAX).as_str(), "");

    // A full cache clear only costs a reformat: the text does not change.
    for step in 0..300u64 {
        let _ = message_time_label(1_700_000_000_000 + step * 60_000);
    }
    assert_eq!(
        message_time_label(1_700_000_000_000).as_str(),
        first.as_str()
    );
}

fn history_status(
    loaded: bool,
    loading: bool,
    has_more: bool,
    capped: bool,
    error: Option<&str>,
) -> ChatHistoryStatus {
    ChatHistoryStatus {
        loaded,
        loading,
        has_more,
        error: error.map(str::to_owned),
        capped,
    }
}

#[test]
fn capped_history_shows_its_own_hint_instead_of_the_start() {
    // A loaded history that hit the retention cap must not claim it starts at
    // the beginning of the conversation.
    let capped = history_status(true, false, false, true, None);
    assert_eq!(history_footer(&capped), HistoryFooter::Capped);

    let start = history_status(true, false, false, false, None);
    assert_eq!(history_footer(&start), HistoryFooter::Start);
}

#[test]
fn history_footer_priority_keeps_controls_over_the_capped_hint() {
    // Loading and errors win over everything else.
    assert_eq!(
        history_footer(&history_status(false, true, true, false, Some("boom"))),
        HistoryFooter::Loading
    );
    assert_eq!(
        history_footer(&history_status(true, false, true, true, Some("boom"))),
        HistoryFooter::Failed
    );
    // Older pages can still be requested, so the load-more control stays even
    // at the cap.
    assert_eq!(
        history_footer(&history_status(true, false, true, true, None)),
        HistoryFooter::HasMore
    );
    // An empty, unloaded status renders no footer at all.
    assert_eq!(
        history_footer(&history_status(false, false, false, false, None)),
        HistoryFooter::Nothing
    );
}
