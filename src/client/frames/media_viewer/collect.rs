//! Media collection: the shared item model and the chat walk that fills it.

use std::sync::Arc;

use gpui::Image;

use crate::client::net::PendingMessage;
use crate::client::thumbnail;
use crate::protocol::chat::{Attachments, ClientMessage};

/// One photo or video collected from a chat message.
#[derive(Clone)]
pub struct MediaItem {
    pub sha256: String,
    pub server_index: usize,
    pub name: String,
    pub size: Option<u64>,
    pub width: u16,
    pub height: u16,
    pub duration_ms: u64,
    pub video: bool,
    /// JPEG preview embedded in the message, already decoded.
    pub preview: Option<Arc<Image>>,
}

/// Collects photos and videos in message order. Pending (outbox) messages are
/// appended after the confirmed ones, which is the order they will reach the
/// server in.
pub fn collect_media(
    messages: &[ClientMessage],
    pending: &[PendingMessage],
    server_index: usize,
) -> Vec<MediaItem> {
    let mut items = Vec::new();
    for message in messages {
        for attachment in message.attachments.iter() {
            push_attachment(&mut items, attachment, server_index);
        }
    }
    for message in pending {
        for attachment in message.attachments.iter() {
            push_attachment(&mut items, attachment, server_index);
        }
    }
    items
}

fn push_attachment(items: &mut Vec<MediaItem>, attachment: &Attachments, server_index: usize) {
    match attachment {
        Attachments::Photo {
            photo_sha256,
            width,
            height,
            preview,
            preview_width,
            preview_height,
        } => items.push(MediaItem {
            sha256: photo_sha256.clone(),
            server_index,
            name: "Фотография".to_string(),
            size: None,
            width: *width,
            height: *height,
            duration_ms: 0,
            video: false,
            preview: thumbnail::raw_preview(
                photo_sha256,
                &preview[..],
                *preview_width,
                *preview_height,
            ),
        }),
        Attachments::PhotoFile {
            file_sha256,
            name,
            size,
            width,
            height,
            preview,
            ..
        } => items.push(MediaItem {
            sha256: file_sha256.clone(),
            server_index,
            name: name.clone(),
            size: Some(*size),
            width: *width,
            height: *height,
            duration_ms: 0,
            video: false,
            preview: thumbnail::jpeg_preview(file_sha256, preview),
        }),
        Attachments::Video {
            file_sha256,
            name,
            size,
            width,
            height,
            duration_ms,
            preview,
            ..
        } => items.push(MediaItem {
            sha256: file_sha256.clone(),
            server_index,
            name: name.clone(),
            size: Some(*size),
            width: *width,
            height: *height,
            duration_ms: *duration_ms,
            video: true,
            preview: thumbnail::jpeg_preview(file_sha256, preview),
        }),
        // Audio, generic files and URL-only photos do not belong in the viewer.
        Attachments::Audio { .. } | Attachments::File { .. } | Attachments::PhotoUrl { .. } => {}
    }
}
