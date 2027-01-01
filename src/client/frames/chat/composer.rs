//! Message composer: the draft input row, queued attachment chips, and the
//! upload progress overlays shown while a file is stored on the server.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    Bounds, Context, Div, FontStyle, FontWeight, Image, ObjectFit, PathBuilder, Pixels, Rgba,
    SharedString, TextRun, Window, canvas, div, img, point, prelude::*, px, rgba,
};
use sha2::Digest;

use super::attachments::size_chip;
use super::*;
use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::avatar;
use crate::client::formatting;
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag, field_long_press,
};
use crate::client::net::NetState;
use crate::client::theme::Theme;
use crate::client::thumbnail;
use crate::client::widgets::text_edit::TextCursor;
use crate::client::widgets::text_input::{TextField, TextScroll};
use crate::protocol::chat::Attachments;

/// Upload progress fills towards the server-reported value smoothly instead of
/// jumping once per acknowledgement.
const UPLOAD_PROGRESS_DURATION: std::time::Duration = std::time::Duration::from_millis(420);

/// Side length of an attachment thumbnail in the message input.
const ATTACHMENT_THUMBNAIL_SIZE: f32 = 64.0;

/// Composer fields and buttons are shorter than the shared dialog input so the
/// row stays compact. Kept as a factor of the theme metric so the user's UI
/// scale still applies without restyling the dialogs that share it.
const COMPOSER_HEIGHT_FACTOR: f32 = 0.82;
/// Horizontal text inset as a fraction of the control height.
const COMPOSER_PADDING_FACTOR: f32 = 0.30;
/// Icon box as a fraction of the control height.
const COMPOSER_ICON_FACTOR: f32 = 0.50;
/// The multi-line field may grow this many control heights before clipping.
const COMPOSER_MAX_LINES: f32 = 4.0;
const COMPOSER_MIN_HEIGHT: f32 = 28.0;

/// Geometry of the composer row, derived from the theme's input height so the
/// composer can be shorter and rounder than the dialog fields it shares the
/// metric with.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ComposerMetrics {
    /// Single-line height of the field and the diameter of the round buttons.
    control_height: f32,
    /// Pill radius: half the control height, so both ends are half circles.
    radius: f32,
    /// Horizontal inset of the text inside the field.
    padding: f32,
    /// Side of the square icon canvas inside a button.
    icon_size: f32,
    /// Height at which a growing draft stops expanding.
    max_height: f32,
}

fn composer_metrics(theme: &Theme) -> ComposerMetrics {
    let control_height = (theme.metrics.message_input_height * COMPOSER_HEIGHT_FACTOR)
        .round()
        .max(COMPOSER_MIN_HEIGHT);
    ComposerMetrics {
        control_height,
        radius: control_height / 2.0,
        padding: (control_height * COMPOSER_PADDING_FACTOR).round().max(10.0),
        icon_size: (control_height * COMPOSER_ICON_FACTOR).round().max(14.0),
        max_height: control_height * COMPOSER_MAX_LINES,
    }
}

/// Visual preview shown for a queued attachment.
#[derive(Clone, Debug)]
pub enum AttachmentThumbnail {
    /// Square-cropped photo or the first frame of a video.
    Image(Arc<Image>),
    /// `.PDF`-style label for files without a visual preview.
    Extension(String),
}

/// A file picked for the next message. The upload starts immediately, and the
/// attachment is sent once the whole file is stored on the server.
#[derive(Clone, Debug)]
pub struct PendingAttachment {
    pub path: PathBuf,
    pub sha256: String,
    pub attachment: Attachments,
    pub thumbnail: AttachmentThumbnail,
    /// Animated upload fraction in `0..=1`, updated by `MainView::render`.
    pub upload: Tween,
}

/// Moves each attachment's displayed upload progress towards the value the
/// server has acknowledged. Updates the stored tweens in place and returns
/// nothing; the ring tile requests animation frames while its tween runs.
pub fn sync_upload_animations(
    attachments: &mut [PendingAttachment],
    server_index: usize,
    net: &NetState,
    now: Instant,
) {
    let spec = AnimationSpec::new(UPLOAD_PROGRESS_DURATION, Easing::Linear);

    for attachment in attachments {
        // A queued upload is the common case while the animation runs, and the
        // progress query is the only one that neither allocates a key nor takes
        // a second lock. A finished or failed upload has no queued job, so the
        // progress query returns `None` and only then are the other two states
        // read.
        let target = if let Some(progress) = net.upload_progress(server_index, &attachment.sha256) {
            progress
        } else if net.is_uploaded(server_index, &attachment.sha256) {
            1.0
        } else if net.upload_error(server_index, &attachment.sha256).is_some() {
            // Keep the ring where it stopped; the failure overlay replaces it.
            attachment.upload.target()
        } else {
            0.0
        };

        attachment.upload.animate_to_with(target, now, spec);
    }
}

/// Reads a file and turns it into a message attachment. Decodable images use
/// the inline `Photo` variant; videos get a first-frame thumbnail and every
/// other file gets an extension label.
pub fn pending_attachment(path: &Path) -> Result<PendingAttachment, String> {
    let bytes = std::fs::read(path).map_err(|err| format!("не удалось прочитать файл: {err}"))?;
    if bytes.is_empty() {
        return Err("файл пуст".to_string());
    }

    let sha256 = hex_digest(&bytes);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| sha256.clone());
    let name = name.chars().take(128).collect::<String>();

    let decoded = image::load_from_memory(&bytes)
        .ok()
        .filter(|image| image.width() > 0 && image.height() > 0);

    let size = bytes.len() as u64;
    let (attachment, thumbnail) = match decoded {
        Some(decoded) => {
            let attachment = match thumbnail::photo_preview(&decoded) {
                Some(preview) => Attachments::PhotoFile {
                    file_sha256: sha256.clone(),
                    name: name.clone(),
                    size,
                    width: preview.width,
                    height: preview.height,
                    preview: preview.jpeg,
                    preview_width: preview.preview_width,
                    preview_height: preview.preview_height,
                },
                None => photo_attachment(&decoded, &sha256),
            };
            let thumbnail = avatar::square_decoded(decoded)
                .map(AttachmentThumbnail::Image)
                .unwrap_or_else(|| {
                    AttachmentThumbnail::Extension(thumbnail::extension_label(&name))
                });
            (attachment, thumbnail)
        }
        None if thumbnail::is_video(&name) => {
            let (preview, thumbnail) = thumbnail::video_details(path);
            let attachment = Attachments::Video {
                file_sha256: sha256.clone(),
                name: name.clone(),
                size,
                width: preview.as_ref().map_or(0, |preview| preview.width),
                height: preview.as_ref().map_or(0, |preview| preview.height),
                duration_ms: thumbnail::media_duration_ms(path).unwrap_or(0),
                preview: preview
                    .as_ref()
                    .map(|preview| preview.jpeg.clone())
                    .unwrap_or_default(),
                preview_width: preview.as_ref().map_or(0, |preview| preview.preview_width),
                preview_height: preview.as_ref().map_or(0, |preview| preview.preview_height),
            };
            let thumbnail = thumbnail
                .map(AttachmentThumbnail::Image)
                .unwrap_or_else(|| {
                    AttachmentThumbnail::Extension(thumbnail::extension_label(&name))
                });
            (attachment, thumbnail)
        }
        None if thumbnail::is_audio(&name) => {
            let attachment = Attachments::Audio {
                file_sha256: sha256.clone(),
                name: name.clone(),
                size,
                duration_ms: thumbnail::media_duration_ms(path).unwrap_or(0),
            };
            (
                attachment,
                AttachmentThumbnail::Extension(thumbnail::extension_label(&name)),
            )
        }
        None => {
            let attachment = Attachments::File {
                file_sha256: sha256.clone(),
                name: name.clone(),
                size,
            };
            (
                attachment,
                AttachmentThumbnail::Extension(thumbnail::extension_label(&name)),
            )
        }
    };

    Ok(PendingAttachment {
        path: path.to_path_buf(),
        sha256,
        attachment,
        thumbnail,
        upload: Tween::new(0.0),
    })
}

pub(super) fn input_area(
    theme: &Theme,
    draft: &str,
    spans: &[formatting::Span],
    cursor: TextCursor,
    focused: bool,
    scroll: &Rc<TextScroll>,
    attachments: &[PendingAttachment],
    server_index: Option<usize>,
    can_send: bool,
    error: Option<&str>,
    net: &NetState,
    cx: &mut Context<MainView>,
) -> Div {
    let mut frame = div()
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w_full()
        .border_t_1()
        .border_color(theme.colors.divider.rgba())
        .bg(theme.colors.chat_list.rgba());

    if !attachments.is_empty() {
        let mut chips = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(theme.metrics.small_spacing))
            .px(px(theme.metrics.spacing))
            .pt(px(theme.metrics.small_spacing))
            .overflow_hidden();

        for (index, attachment) in attachments.iter().enumerate() {
            chips = chips.child(attachment_chip(
                theme,
                index,
                attachment,
                server_index,
                net,
                cx,
            ));
        }

        frame = frame.child(chips);
    }

    if let Some(error) = error {
        frame = frame.child(
            div()
                .px(px(theme.metrics.spacing))
                .pt(px(4.0))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.danger.rgba())
                .child(error.to_string()),
        );
    }

    let metrics = composer_metrics(theme);
    // Bare icon buttons share the field height so the row reads as one pill
    // line; the send button is the only filled one.
    let icon_color = theme.colors.text_secondary.rgba();
    let send_icon_color = if can_send {
        theme.colors.text_primary.rgba()
    } else {
        theme.colors.text_muted.rgba()
    };

    frame.child(
        div()
            .flex()
            .items_center()
            .gap(px(theme.metrics.small_spacing))
            .px(px(theme.metrics.spacing))
            .py(px(theme.metrics.small_spacing))
            .child(
                div()
                    .id("attach-file")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(metrics.control_height))
                    .rounded_full()
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.colors.hover.rgba()))
                    .on_click(cx.listener(MainView::attach_message_file))
                    .child(attach_icon(icon_color, metrics.icon_size)),
            )
            .child(
                TextField::new("message-input", theme, draft.to_string(), "Сообщение...")
                    .focused(focused)
                    .editing(cursor)
                    .content_types(EditTarget::Message.content_types())
                    .grow()
                    .multiline()
                    .bare()
                    .runs(draft_runs(draft, spans, theme.colors.text_primary.rgba()))
                    .height(metrics.control_height)
                    .max_height(metrics.max_height)
                    .padding(metrics.padding)
                    .radius(metrics.radius)
                    .scroll(Rc::clone(scroll))
                    .on_activate(field_activate(cx, EditTarget::Message))
                    .on_drag(field_drag(cx, EditTarget::Message))
                    .on_context(field_context(cx, EditTarget::Message))
                    .on_long_press(field_long_press(cx, EditTarget::Message)),
            )
            .child(
                div()
                    .id("sticker-menu")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(metrics.control_height))
                    .rounded_full()
                    .text_size(px((metrics.control_height * 0.26).round().max(9.0)))
                    .text_color(icon_color)
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.colors.hover.rgba()))
                    .child("GIF"),
            )
            .child(
                div()
                    .id("send-message")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(metrics.control_height))
                    .rounded_full()
                    .bg(if can_send {
                        theme.colors.accent.rgba()
                    } else {
                        rgba(0x00000000)
                    })
                    .cursor_pointer()
                    .when(can_send, |this| {
                        this.hover(|style| style.bg(theme.colors.accent_hover.rgba()))
                    })
                    .on_click(cx.listener(MainView::send_message))
                    .child(send_icon(send_icon_color, metrics.icon_size)),
            ),
    )
}

/// Hand-drawn send affordance: a right-pointing paper plane. Painted from the
/// canvas bounds instead of a text glyph, because the bundled Android font has
/// no arrow characters.
fn send_icon(color: Rgba, size: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| paint_send_icon(bounds, color, window),
    )
    .size(px(size))
}

fn paint_send_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());
    let at = |x: f32, y: f32| point(px(left + width * x), px(top + height * y));

    // Nose on the right, two swept wings and a notched tail.
    let mut plane = PathBuilder::fill();
    plane.move_to(at(0.94, 0.50));
    plane.line_to(at(0.08, 0.10));
    plane.line_to(at(0.36, 0.50));
    plane.line_to(at(0.08, 0.90));
    plane.close();
    if let Ok(path) = plane.build() {
        window.paint_path(path, color);
    }
}

/// Hand-drawn paperclip for the file picker: one continuous wire with a wide
/// bottom turn, a narrow top turn and an inner hook.
fn attach_icon(color: Rgba, size: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| paint_attach_icon(bounds, color, window),
    )
    .size(px(size))
}

fn paint_attach_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());
    let at = |x: f32, y: f32| point(px(left + width * x), px(top + height * y));
    let radii = |r: f32| point(px(width * r), px(height * r));
    let thickness = px((width * 0.11).max(1.4));

    // The wire turns the same way at every bend, so one stroke reads as a clip.
    let mut clip = PathBuilder::stroke(thickness);
    clip.move_to(at(0.72, 0.20));
    clip.line_to(at(0.72, 0.62));
    clip.arc_to(radii(0.23), px(0.0), false, true, at(0.28, 0.62));
    clip.line_to(at(0.28, 0.28));
    clip.arc_to(radii(0.16), px(0.0), false, true, at(0.58, 0.28));
    clip.line_to(at(0.58, 0.54));
    clip.arc_to(radii(0.10), px(0.0), false, true, at(0.40, 0.54));
    clip.line_to(at(0.40, 0.34));
    if let Ok(path) = clip.build() {
        window.paint_path(path, color);
    }
}

/// Family of the bundled monospace face used for `Mono` spans.
const MONO_FONT_FAMILY: &str = "Lilex";

/// Builds the input field's styled runs from the composer's canonical spans.
///
/// Runs cover the whole draft (`StyledText::with_runs` requires their lengths to
/// sum to the text length), so unstyled segments get the inherited face and the
/// ordinary text colour. Spans that are stale or off a char boundary are ignored
/// instead of panicking the text system.
fn draft_runs(draft: &str, spans: &[formatting::Span], color: Rgba) -> Vec<TextRun> {
    if spans.is_empty() || draft.is_empty() {
        return Vec::new();
    }
    let mut boundaries = Vec::with_capacity(spans.len() * 2 + 2);
    boundaries.push(0);
    boundaries.push(draft.len());
    for span in spans {
        if span.range.start < span.range.end
            && span.range.end <= draft.len()
            && draft.is_char_boundary(span.range.start)
            && draft.is_char_boundary(span.range.end)
        {
            boundaries.push(span.range.start);
            boundaries.push(span.range.end);
        }
    }
    boundaries.sort_unstable();
    boundaries.dedup();

    let mut runs = Vec::with_capacity(boundaries.len().saturating_sub(1));
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0], pair[1]);
        if start >= end {
            continue;
        }
        let mut run = TextRun::default();
        run.len = end - start;
        run.color = color.into();
        if let Some(span) = spans
            .iter()
            .find(|span| span.range.start <= start && end <= span.range.end)
        {
            if span.attrs.bold {
                run.font.weight = FontWeight::BOLD;
            }
            if span.attrs.italic {
                run.font.style = FontStyle::Italic;
            }
            if span.attrs.mono {
                run.font.family = SharedString::from(MONO_FONT_FAMILY);
            }
            if let Some(color) = span.attrs.color {
                run.color = rgba(color.to_packed()).into();
            }
        }
        runs.push(run);
    }
    runs
}

fn attachment_chip(
    theme: &Theme,
    index: usize,
    attachment: &PendingAttachment,
    server_index: Option<usize>,
    net: &NetState,
    cx: &mut Context<MainView>,
) -> Div {
    let uploaded = server_index.is_some_and(|server| net.is_uploaded(server, &attachment.sha256));
    let failed = server_index
        .and_then(|server| net.upload_error(server, &attachment.sha256))
        .is_some();
    let now = Instant::now();
    let progress = attachment.upload.value(now);
    let animating = attachment.upload.is_animating(now);

    let mut tile = div()
        .relative()
        .size(px(ATTACHMENT_THUMBNAIL_SIZE))
        .rounded(px(theme.metrics.corner_radius))
        .overflow_hidden()
        .bg(theme.colors.input.rgba());

    tile = match &attachment.thumbnail {
        AttachmentThumbnail::Image(image) => tile.child(
            img(Arc::clone(image))
                .object_fit(ObjectFit::Fill)
                .size_full()
                .rounded(px(theme.metrics.corner_radius)),
        ),
        AttachmentThumbnail::Extension(label) => tile
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(theme.metrics.small_font_size))
            .text_color(theme.colors.text_secondary.rgba())
            .child(div().max_w(px(56.0)).truncate().child(label.clone())),
    };

    if failed {
        tile = tile.child(attachment_status_overlay(theme, "!", true));
    } else if !uploaded {
        tile = tile.child(upload_progress_overlay(theme, progress, animating));
    }

    if let Some(size) = attachment.attachment.size() {
        tile = tile.child(
            size_chip(theme, format_size(size))
                .absolute()
                .left(px(4.0))
                .bottom(px(4.0)),
        );
    }

    tile.child(
        remove_attachment_button(index, cx)
            .absolute()
            .top(px(2.0))
            .right(px(2.0))
            .size(px(16.0))
            .rounded_full()
            .bg(with_alpha(gpui::black().into(), 0.55))
            .text_size(px(10.0))
            .text_color(theme.colors.text_primary.rgba())
            .hover(|style| style.bg(theme.colors.danger.rgba())),
    )
}

fn remove_attachment_button(index: usize, cx: &mut Context<MainView>) -> gpui::Stateful<Div> {
    div()
        .id(("remove-attachment", index))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
            view.remove_message_attachment(index, cx);
        }))
        .child("×")
}

fn attachment_status_overlay(theme: &Theme, glyph: &str, danger: bool) -> Div {
    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(theme.metrics.corner_radius))
        .bg(with_alpha(gpui::black().into(), 0.55))
        .text_size(px(theme.metrics.title_font_size))
        .text_color(if danger {
            theme.colors.danger.rgba()
        } else {
            theme.colors.text_primary.rgba()
        })
        .child(glyph.to_string())
}

fn upload_progress_overlay(theme: &Theme, progress: f32, animating: bool) -> Div {
    let progress = progress.clamp(0.0, 1.0);
    let percent = (progress * 100.0).round() as u32;
    let track = with_alpha(theme.colors.text_primary.rgba(), 0.28);
    let fill = theme.colors.accent.rgba();
    let text_color = theme.colors.text_primary.rgba();

    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(theme.metrics.corner_radius))
        .bg(with_alpha(gpui::black().into(), 0.45))
        .child(
            div()
                .relative()
                .size(px(40.0))
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            paint_progress_ring(bounds, progress, track, fill, window);
                            if animating {
                                window.request_animation_frame();
                            }
                        },
                    )
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .size_full(),
                )
                .child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(10.0))
                        .text_color(text_color)
                        .child(format!("{percent}%")),
                ),
        )
}

pub(super) fn paint_progress_ring(
    bounds: Bounds<Pixels>,
    progress: f32,
    track: Rgba,
    fill: Rgba,
    window: &mut Window,
) {
    let diameter = f32::from(bounds.size.width).min(f32::from(bounds.size.height));
    let thickness = 3.0;
    let radius = (diameter - thickness) / 2.0 - 1.0;
    if radius <= 0.0 {
        return;
    }

    let center = bounds.center();
    let center_x = f32::from(center.x);
    let center_y = f32::from(center.y);
    let radii = point(px(radius), px(radius));
    let top = point(px(center_x), px(center_y - radius));
    let bottom = point(px(center_x), px(center_y + radius));

    let mut track_builder = PathBuilder::stroke(px(thickness));
    track_builder.move_to(top);
    track_builder.arc_to(radii, px(0.0), false, true, bottom);
    track_builder.arc_to(radii, px(0.0), false, true, top);
    if let Ok(path) = track_builder.build() {
        window.paint_path(path, track);
    }

    let progress = progress.clamp(0.0, 1.0);
    if progress <= 0.001 {
        return;
    }

    let start = -std::f32::consts::FRAC_PI_2;
    let start_point = point(
        px(center_x + radius * start.cos()),
        px(center_y + radius * start.sin()),
    );
    let mut builder = PathBuilder::stroke(px(thickness));
    builder.move_to(start_point);

    if progress >= 0.999 {
        // A 360° SVG arc is degenerate; two half circles draw the full ring.
        builder.arc_to(radii, px(0.0), false, true, bottom);
        builder.arc_to(radii, px(0.0), false, true, top);
    } else {
        let sweep = progress * std::f32::consts::TAU;
        let end = start + sweep;
        let end_point = point(
            px(center_x + radius * end.cos()),
            px(center_y + radius * end.sin()),
        );
        builder.arc_to(
            radii,
            px(0.0),
            sweep > std::f32::consts::PI,
            true,
            end_point,
        );
    }

    if let Ok(path) = builder.build() {
        window.paint_path(path, fill);
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write;

    let digest = sha2::Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Builds a 32×32 RGBA preview and the original dimensions.
fn photo_attachment(decoded: &image::DynamicImage, sha256: &str) -> Attachments {
    let (width, height) = (decoded.width(), decoded.height());

    let thumbnail = decoded.thumbnail(32, 32).to_rgba8();
    let mut preview = [0u8; 4096];
    for (index, pixel) in thumbnail.pixels().enumerate().take(32 * 32) {
        let offset = index * 4;
        preview[offset..offset + 4].copy_from_slice(&pixel.0);
    }

    Attachments::Photo {
        photo_sha256: sha256.to_string(),
        width: width.min(u16::MAX as u32) as u16,
        height: height.min(u16::MAX as u32) as u16,
        preview,
        preview_width: thumbnail.width() as u16,
        preview_height: thumbnail.height() as u16,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::net::tests::{advance_upload, fail_upload, test_net};
    use crate::protocol::FILE_CHUNK_SIZE;

    /// A queued composer attachment backed by a real temp file, so the upload
    /// job carries the same digest the file was hashed to.
    fn queued_attachment(bytes: usize) -> (PathBuf, PendingAttachment) {
        let path =
            std::env::temp_dir().join(format!("tamuco-upload-anim-{}.bin", uuid::Uuid::new_v4()));
        std::fs::write(&path, vec![3u8; bytes]).unwrap();
        let attachment = pending_attachment(&path).expect("file should be attachable");
        (path, attachment)
    }

    #[test]
    fn upload_animation_follows_queued_progress_and_completion() {
        let (path, attachment) = queued_attachment(FILE_CHUNK_SIZE + 5);
        let sha256 = attachment.sha256.clone();
        let net = test_net();
        assert!(net.queue_upload(0, path.clone(), sha256.clone()));

        let mut attachments = [attachment];
        let start = Instant::now();
        // Queued with nothing acknowledged yet: the ring stays empty.
        sync_upload_animations(&mut attachments, 0, &net, start);
        assert_eq!(attachments[0].upload.target(), 0.0);

        // Partially acknowledged: the ring animates to the reported fraction.
        advance_upload(&net, 0, &sha256, FILE_CHUNK_SIZE as u64);
        let progress = net
            .upload_progress(0, &sha256)
            .expect("a queued upload reports progress");
        assert!(progress > 0.0 && progress < 1.0, "progress was {progress}");
        sync_upload_animations(&mut attachments, 0, &net, start);
        assert_eq!(attachments[0].upload.target(), progress);
        let settled = attachments[0]
            .upload
            .value(start + UPLOAD_PROGRESS_DURATION);
        assert_eq!(settled, progress);

        // Stored: the job is gone, so the ring fills from the stored flag.
        advance_upload(&net, 0, &sha256, 5);
        assert!(net.is_uploaded(0, &sha256));
        let done = start + 2 * UPLOAD_PROGRESS_DURATION;
        sync_upload_animations(&mut attachments, 0, &net, done);
        assert_eq!(attachments[0].upload.target(), 1.0);
        assert_eq!(
            attachments[0].upload.value(done + UPLOAD_PROGRESS_DURATION),
            1.0
        );

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn failed_upload_keeps_the_ring_where_it_stopped() {
        let (path, attachment) = queued_attachment(FILE_CHUNK_SIZE + 5);
        let sha256 = attachment.sha256.clone();
        let net = test_net();
        assert!(net.queue_upload(0, path.clone(), sha256.clone()));

        let mut attachments = [attachment];
        let start = Instant::now();
        advance_upload(&net, 0, &sha256, FILE_CHUNK_SIZE as u64);
        sync_upload_animations(&mut attachments, 0, &net, start);
        let stopped = attachments[0].upload.target();
        assert!(stopped > 0.0 && stopped < 1.0, "target was {stopped}");

        // The failure overlay replaces the ring; the ring must not restart,
        // drop to zero, or keep animating.
        fail_upload(&net, 0, &sha256, "denied");
        assert!(net.upload_error(0, &sha256).is_some());
        let failed_at = start + UPLOAD_PROGRESS_DURATION;
        sync_upload_animations(&mut attachments, 0, &net, failed_at);
        assert_eq!(attachments[0].upload.target(), stopped);
        assert_eq!(
            attachments[0]
                .upload
                .value(failed_at + UPLOAD_PROGRESS_DURATION),
            stopped
        );
        assert!(!attachments[0].upload.is_animating(failed_at));

        // A file with no upload state at all settles at zero.
        let (other_path, other) = queued_attachment(FILE_CHUNK_SIZE);
        let mut unknown = [other];
        sync_upload_animations(&mut unknown, 0, &net, start);
        assert_eq!(unknown[0].upload.target(), 0.0);

        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(other_path);
    }

    #[test]
    fn composer_controls_are_shorter_and_rounder_than_dialog_fields() {
        let theme = Theme::default();
        let metrics = composer_metrics(&theme);

        assert!(metrics.control_height < theme.metrics.message_input_height);
        // Pill ends: half the control height on every corner.
        assert_eq!(metrics.radius, metrics.control_height / 2.0);
        // The icon keeps a margin inside the round button.
        assert!(metrics.icon_size < metrics.control_height);
        // Multi-line growth still has room for several lines.
        assert!(metrics.max_height >= metrics.control_height * 3.0);
    }

    #[test]
    fn composer_metrics_keep_a_usable_floor() {
        let mut theme = Theme::default();
        theme.metrics.message_input_height = 20.0;
        let metrics = composer_metrics(&theme);

        assert_eq!(metrics.control_height, COMPOSER_MIN_HEIGHT);
        assert!(metrics.padding >= 10.0);
        assert!(metrics.icon_size >= 14.0);
    }
}
