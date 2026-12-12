//! Attachment thumbnails that are not stored inside the attachment itself.
//!
//! Photos and videos carry a small JPEG preview in the message, so the chat can
//! draw them before the original is downloaded. Videos are decoded through
//! `ffmpeg` when it is available on `PATH`; files without a visual preview fall
//! back to their extension label.
//!
//! The work is split by concern: the `chat_image` child owns the bounded chat
//! thumbnail cache and its decode pool, the `video` child extracts first frames
//! and media durations, and the `preview` child encodes the previews embedded
//! in the message.

mod chat_image;
mod preview;
#[cfg(test)]
mod tests;
mod video;

pub use chat_image::{
    chat_decode_active, chat_image, chat_image_pending, chat_image_revision, clear_chat_image,
    has_chat_image, release_evicted_chat_images, video_chat_image,
};
pub use preview::{
    MediaPreview, extension_label, is_audio, is_video, jpeg_preview, photo_preview, raw_preview,
};
pub use video::{media_duration_ms, video_details};
