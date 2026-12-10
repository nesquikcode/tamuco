//! Attachment tiles of the message list: photo and video thumbnails, generic
//! file rows, the audio player and their download and size overlays.

use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Bounds, DispatchPhase, Div, Image, MouseButton, ObjectFit, PathBuilder, Pixels, Rgba,
    WeakEntity, Window, canvas, div, fill, img, point, prelude::*, px, size,
};

use super::composer::paint_progress_ring;
use super::*;
use crate::client::audio;
use crate::client::frames::main::view_listener;
use crate::client::net::NetState;
use crate::client::theme::Theme;
use crate::client::thumbnail;
use crate::protocol::chat::Attachments;

/// Side length of a generic file thumbnail in the chat message list.
const FILE_THUMBNAIL_SIZE: f32 = 56.0;

/// Longest side of a photo or video thumbnail in the chat message list.
pub(super) const MEDIA_THUMBNAIL_SIZE: f32 = 320.0;

/// Fixed width of a generic file tile in the chat message list.
const FILE_TILE_WIDTH: f32 = 340.0;

/// Fixed width of an audio player tile in the chat message list.
const AUDIO_TILE_WIDTH: f32 = 360.0;

/// Round transport button of the audio mini-player. Big enough to be a
/// comfortable touch target on a phone.
const AUDIO_TRANSPORT_SIZE: f32 = 40.0;

/// Height of the seek row. The painted track is much thinner, so the whole row
/// stays a comfortable touch target instead of an 18 px sliver.
const AUDIO_SLIDER_HEIGHT: f32 = 30.0;

/// Thickness of the painted seek track.
const AUDIO_TRACK_HEIGHT: f32 = 6.0;

/// Diameter of the seek thumb. The track is inset by half of it so the thumb
/// never paints past the row's ends.
const AUDIO_THUMB_SIZE: f32 = 16.0;

/// One 2 px inset around every attachment of a message. The inset and the gap
/// between tiles are the same size, so stacked images look evenly spaced and
/// match the distance to the bubble edge.
pub(super) const ATTACHMENT_GAP: f32 = 2.0;

/// True when every attachment of a message is a photo or a video. Such a
/// message shows no text row, so its timestamp is painted over the last tile
/// instead of taking a line of its own under the media.
pub(super) fn media_only(attachments: &[Attachments]) -> bool {
    !attachments.is_empty() && attachments.iter().all(|item| media_aspect(item).is_some())
}

pub(super) fn attachments_container(
    theme: &Theme,
    attachments: &[Attachments],
    server_index: Option<usize>,
    max_width: f32,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    time_label: Option<&str>,
    net: &NetState,
    view: &WeakEntity<MainView>,
) -> Div {
    let mut container = div()
        .flex()
        .flex_col()
        .items_start()
        .p(px(ATTACHMENT_GAP))
        .gap(px(ATTACHMENT_GAP));

    // The message timestamp is painted once, on the last tile of the message,
    // in the corner opposite the video duration badge.
    let overlay_index = time_label.map(|_| attachments.len().saturating_sub(1));

    // The bubble is as wide as the widest attachment; album rows use that same
    // width so a portrait next to a landscape can never leave a gap on the
    // right.
    let block_width = attachment_content_width(attachments, max_width);

    let mut index = 0;
    while index < attachments.len() {
        if media_aspect(&attachments[index]).is_none() {
            container = container.child(attachment_view(
                theme,
                &attachments[index],
                server_index,
                max_width,
                audio_state,
                slider_bounds,
                (overlay_index == Some(index))
                    .then_some(time_label)
                    .flatten(),
                net,
                view,
                None,
            ));
            index += 1;
            continue;
        }

        // Group the run of consecutive photos/videos and put them on rows of
        // at most two. Mixed orientations then share one height and exactly
        // fill the bubble width instead of keeping their narrow natural size.
        let start = index;
        while index < attachments.len() && media_aspect(&attachments[index]).is_some() {
            index += 1;
        }
        for chunk_start in (start..index).step_by(2) {
            let chunk_end = (chunk_start + 2).min(index);
            let chunk = &attachments[chunk_start..chunk_end];
            let overlay = |offset: usize| {
                (overlay_index == Some(chunk_start + offset))
                    .then_some(time_label)
                    .flatten()
            };
            if let [attachment] = chunk {
                // A lone tile fills the bubble width. For a single-attachment
                // message that width is its own natural width, so this keeps
                // the old size; next to a file/audio tile it avoids the gap
                // the wider sibling would leave.
                let size =
                    media_aspect(attachment).map(|aspect| album_single_layout(block_width, aspect));
                container = container.child(attachment_view(
                    theme,
                    attachment,
                    server_index,
                    max_width,
                    audio_state,
                    slider_bounds,
                    overlay(0),
                    net,
                    view,
                    size,
                ));
                continue;
            }

            let aspects: Vec<f32> = chunk.iter().filter_map(media_aspect).collect();
            let sizes = album_row_layout(block_width, &aspects);
            let mut row = div()
                .flex()
                .flex_shrink_0()
                .gap(px(ATTACHMENT_GAP))
                .w(px(block_width));
            for (offset, (attachment, size)) in chunk.iter().zip(sizes).enumerate() {
                row = row.child(attachment_view(
                    theme,
                    attachment,
                    server_index,
                    max_width,
                    audio_state,
                    slider_bounds,
                    overlay(offset),
                    net,
                    view,
                    Some(size),
                ));
            }
            container = container.child(row);
        }
    }

    container
}

/// Width / height of a photo or video attachment. `None` for a row that has no
/// visual aspect ratio (files, audio, links).
fn media_aspect(attachment: &Attachments) -> Option<f32> {
    match attachment {
        Attachments::Photo { width, height, .. }
        | Attachments::PhotoFile { width, height, .. }
        | Attachments::Video { width, height, .. } => {
            Some((f32::from((*width).max(1)) / f32::from((*height).max(1))).clamp(0.01, 100.0))
        }
        Attachments::Audio { .. } | Attachments::File { .. } | Attachments::PhotoUrl { .. } => None,
    }
}

/// Splits a row of `aspects` at one shared height so the tiles and the gaps
/// between them add up to `row_width`. Each tile keeps its exact aspect ratio,
/// so nothing is cropped; only the shared height changes. The height is capped
/// at [`MEDIA_THUMBNAIL_SIZE`] for degenerate pairs of very tall images.
pub(super) fn album_row_layout(row_width: f32, aspects: &[f32]) -> Vec<(f32, f32)> {
    let gaps = ATTACHMENT_GAP * aspects.len().saturating_sub(1) as f32;
    let inner = (row_width - gaps).max(1.0);
    let total: f32 = aspects.iter().map(|aspect| aspect.max(0.01)).sum();
    let height = (inner / total.max(f32::EPSILON)).clamp(1.0, MEDIA_THUMBNAIL_SIZE);
    aspects
        .iter()
        .map(|aspect| {
            let aspect = aspect.max(0.01);
            (height * aspect, height)
        })
        .collect()
}

/// Full-width layout of the odd last tile of a run. Unlike a pair, the width is
/// fixed to the bubble content width and the height follows the aspect ratio,
/// so the tile cannot leave a gap on the right. The height cap only bends
/// degenerate 1:20 panoramas, where `ObjectFit::Cover` crops the excess.
pub(super) fn album_single_layout(row_width: f32, aspect: f32) -> (f32, f32) {
    let aspect = aspect.clamp(0.01, 100.0);
    let height = (row_width / aspect).clamp(1.0, MEDIA_THUMBNAIL_SIZE * 2.0);
    (row_width, height)
}

/// Natural width of the widest attachment of one message. The bubble uses it
/// as its content width; single tiles keep their aspect-ratio size, album rows
/// scale their tiles to fill exactly this width.
pub(super) fn attachment_content_width(attachments: &[Attachments], media_max_width: f32) -> f32 {
    attachments
        .iter()
        .map(|attachment| attachment_min_width(attachment, media_max_width))
        .fold(0.0_f32, f32::max)
}

fn attachment_min_width(attachment: &Attachments, max_media_width: f32) -> f32 {
    match attachment {
        Attachments::Photo { width, height, .. }
        | Attachments::PhotoFile { width, height, .. }
        | Attachments::Video { width, height, .. } => {
            media_dimensions(*width, *height, max_media_width).0
        }
        Attachments::Audio { .. } => audio_tile_width(max_media_width),
        Attachments::File { .. } => FILE_TILE_WIDTH.min(max_media_width),
        Attachments::PhotoUrl { .. } => 0.0,
    }
}

fn attachment_view(
    theme: &Theme,
    attachment: &Attachments,
    server_index: Option<usize>,
    max_width: f32,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    // Message timestamp painted over a media tile. `None` for every tile but
    // the last of a thumbnail-only message.
    time_label: Option<&str>,
    net: &NetState,
    view: &WeakEntity<MainView>,
    // Album rows hand every tile a size from `album_row_layout`; `None` keeps
    // the natural aspect-ratio size used by single tiles. Distinct from the
    // `size` field of the file attachments, which is the byte length.
    tile_size: Option<(f32, f32)>,
) -> gpui::AnyElement {
    // Resolved once per attachment: the tile needs the downloaded path for its
    // thumbnail lookup and the failure label needs to know the file is absent.
    // `cached_file` consults the path cache and, on a miss, the local-file map,
    // so calling it twice per repaint is avoidable work.
    let cached_path = server_index
        .and_then(|_| attachment.file_sha256())
        .and_then(|sha256| net.cached_file(sha256));
    let element = match attachment {
        Attachments::Photo {
            photo_sha256,
            width,
            height,
            preview,
            preview_width,
            preview_height,
        } => media_tile(
            theme,
            MediaTile {
                sha256: photo_sha256,
                name: "Фотография",
                width: *width,
                height: *height,
                preview: PreviewSource::Raw {
                    sha256: photo_sha256,
                    bytes: &preview[..],
                    width: *preview_width,
                    height: *preview_height,
                },
                video: false,
                duration_ms: 0,
            },
            max_width,
            server_index,
            cached_path.as_deref(),
            net,
            view,
            time_label,
            tile_size,
        ),
        Attachments::PhotoFile {
            file_sha256,
            name,
            width,
            height,
            preview,
            ..
        } => media_tile(
            theme,
            MediaTile {
                sha256: file_sha256,
                name,
                width: *width,
                height: *height,
                preview: PreviewSource::Jpeg {
                    sha256: file_sha256,
                    bytes: preview,
                },
                video: false,
                duration_ms: 0,
            },
            max_width,
            server_index,
            cached_path.as_deref(),
            net,
            view,
            time_label,
            tile_size,
        ),
        Attachments::Video {
            file_sha256,
            name,
            width,
            height,
            duration_ms,
            preview,
            ..
        } => media_tile(
            theme,
            MediaTile {
                sha256: file_sha256,
                name,
                width: *width,
                height: *height,
                preview: PreviewSource::Jpeg {
                    sha256: file_sha256,
                    bytes: preview,
                },
                video: true,
                duration_ms: *duration_ms,
            },
            max_width,
            server_index,
            cached_path.as_deref(),
            net,
            view,
            time_label,
            tile_size,
        ),
        Attachments::Audio {
            file_sha256,
            name,
            size,
            duration_ms,
        } => audio_tile(
            theme,
            file_sha256,
            name,
            *size,
            *duration_ms,
            max_width,
            server_index,
            audio_state,
            slider_bounds,
            net,
            view,
        ),
        Attachments::File {
            file_sha256,
            name,
            size,
        } => file_tile(
            theme,
            file_sha256,
            name,
            *size,
            max_width,
            server_index,
            net,
            view,
        ),
        Attachments::PhotoUrl { .. } => attachment_label_chip(theme, "Фотография"),
    };

    // A failed download stays visible until the user retries: the reason is
    // shown under the tile instead of only in the transient status line.
    let error = attachment
        .file_sha256()
        .zip(server_index)
        .and_then(|(sha256, server)| {
            if cached_path.is_some() {
                None
            } else {
                net.download_error(server, sha256)
            }
        });
    if let Some(error) = error {
        return div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(element)
            .child(
                div()
                    .max_w(px(360.0))
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.danger.rgba())
                    .child(format!("Не удалось скачать: {error}")),
            )
            .into_any_element();
    }

    element
}

fn attachment_label_chip(theme: &Theme, label: &str) -> gpui::AnyElement {
    div()
        .px(px(theme.metrics.small_spacing))
        .py(px(2.0))
        .rounded(px(4.0))
        .bg(theme.colors.selected.rgba())
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_secondary.rgba())
        .child(label.to_string())
        .into_any_element()
}

/// Preview image embedded in the message, drawn only until the downscaled
/// thumbnail is ready. Resolving it takes a global cache lock, so the lookup is
/// deferred until the chat thumbnail is actually missing: a cached thumbnail
/// then costs no preview work at all on repaint.
enum PreviewSource<'a> {
    Raw {
        sha256: &'a str,
        bytes: &'a [u8],
        width: u16,
        height: u16,
    },
    Jpeg {
        sha256: &'a str,
        bytes: &'a [u8],
    },
}

impl PreviewSource<'_> {
    fn resolve(&self) -> Option<Arc<Image>> {
        match self {
            Self::Raw {
                sha256,
                bytes,
                width,
                height,
            } => thumbnail::raw_preview(sha256, bytes, *width, *height),
            Self::Jpeg { sha256, bytes } => thumbnail::jpeg_preview(sha256, bytes),
        }
    }
}

struct MediaTile<'a> {
    sha256: &'a str,
    name: &'a str,
    width: u16,
    height: u16,
    preview: PreviewSource<'a>,
    video: bool,
    duration_ms: u64,
}

fn media_tile(
    theme: &Theme,
    media: MediaTile<'_>,
    max_width: f32,
    server_index: Option<usize>,
    cached_path: Option<&Path>,
    net: &NetState,
    view: &WeakEntity<MainView>,
    time_label: Option<&str>,
    tile_size: Option<(f32, f32)>,
) -> gpui::AnyElement {
    let cached = cached_path.is_some();
    let downloading = server_index.is_some_and(|server| net.is_downloading(server, media.sha256));
    // Only a running transfer has a fraction to report; querying it while idle
    // scans the same list for nothing.
    let progress = if downloading {
        server_index.and_then(|server| net.download_progress(server, media.sha256))
    } else {
        None
    };

    let (width, height) =
        tile_size.unwrap_or_else(|| media_dimensions(media.width, media.height, max_width));
    let mut tile = div()
        .id(("media-tile", attachment_id(media.sha256)))
        .relative()
        .flex_shrink_0()
        .w(px(width))
        .h(px(height))
        .rounded(px(theme.metrics.corner_radius))
        .overflow_hidden()
        .cursor_pointer();

    // The downloaded original can be many megapixels wide; sampling it straight
    // into a texture costs several milliseconds per frame once a message is on
    // screen. Use the cached 512 px thumbnail instead and keep the embedded
    // preview until the worker thread has produced it.
    let chat_image = cached_path.and_then(|path| {
        if media.video {
            thumbnail::video_chat_image(media.sha256, path)
        } else {
            thumbnail::chat_image(media.sha256, path)
        }
    });
    // The decode finishes on a worker thread that cannot wake the view; the
    // idle poll repaints once per completed thumbnail (see
    // `main::refresh_statuses`). Asking for a frame here would repaint the whole
    // window at vsync for the entire decode wave.
    let image = chat_image.or_else(|| media.preview.resolve());
    // A drawn photo covers the whole tile, so the placeholder background under
    // it would just be another blended layer of the same size. Paint it only
    // while there is no image to show.
    if image.is_none() {
        tile = tile.bg(theme.colors.input.rgba());
    }
    if let Some(image) = image {
        tile = tile.child(
            img(image)
                .object_fit(ObjectFit::Cover)
                .size_full()
                .rounded(px(theme.metrics.corner_radius)),
        );
    } else {
        tile = tile
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(theme.metrics.title_font_size))
            .text_color(theme.colors.text_secondary.rgba())
            .child(thumbnail::extension_label(media.name));
    }

    if media.video && cached {
        tile = tile.child(video_play_badge(theme));
    }

    if !cached {
        if downloading {
            tile = tile.child(download_progress_overlay(theme, progress));
        } else {
            tile = tile.child(download_badge(theme));
        }
    }

    // Per-file byte sizes are not painted on thumbnails: the only badge in the
    // free corner belongs to the message timestamp. Video duration keeps the
    // opposite corner.
    if let Some(label) = time_label {
        tile = tile.child(
            size_chip(theme, label.to_string())
                .absolute()
                .left(px(6.0))
                .bottom(px(6.0)),
        );
    }
    if media.video && media.duration_ms > 0 {
        tile = tile.child(
            size_chip(
                theme,
                audio::format_time(Duration::from_millis(media.duration_ms)),
            )
            .absolute()
            .right(px(6.0))
            .bottom(px(6.0)),
        );
    }

    let sha256 = media.sha256.to_string();
    tile.on_click(view_listener(
        view,
        move |view, _: &gpui::ClickEvent, _, cx| {
            // The viewer starts the download when the file is not cached, so a
            // click opens the photo/video instead of revealing a file-manager
            // entry.
            view.open_media_viewer(server_index, &sha256, cx);
        },
    ))
    .into_any_element()
}

/// Scales a photo or video tile to fit `max_width` while preserving its exact
/// aspect ratio. The longest side is also capped at `MEDIA_THUMBNAIL_SIZE` so a
/// large photo does not fill the whole desktop pane.
pub(super) fn media_dimensions(width: u16, height: u16, max_width: f32) -> (f32, f32) {
    let source_width = f32::from(width.max(1));
    let source_height = f32::from(height.max(1));
    let max_width = max_width.clamp(64.0, MEDIA_THUMBNAIL_SIZE);
    let scale = (max_width / source_width).min(MEDIA_THUMBNAIL_SIZE / source_height);
    (
        (source_width * scale).max(1.0),
        (source_height * scale).max(1.0),
    )
}

fn video_play_badge(theme: &Theme) -> Div {
    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(48.0))
                .rounded_full()
                .bg(with_alpha(gpui::black().into(), 0.55))
                .text_size(px(22.0))
                .text_color(theme.colors.text_primary.rgba())
                .child("▶"),
        )
}

fn file_tile(
    theme: &Theme,
    sha256: &str,
    name: &str,
    size: u64,
    max_width: f32,
    server_index: Option<usize>,
    net: &NetState,
    view: &WeakEntity<MainView>,
) -> gpui::AnyElement {
    let cached = server_index.is_some_and(|_| net.cached_file(sha256).is_some());
    let downloading = server_index.is_some_and(|server| net.is_downloading(server, sha256));
    let progress = server_index.and_then(|server| net.download_progress(server, sha256));

    let mut thumbnail_tile = div()
        .relative()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .size(px(FILE_THUMBNAIL_SIZE))
        .rounded(px(theme.metrics.corner_radius))
        .overflow_hidden()
        .bg(theme.colors.selected.rgba())
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_secondary.rgba())
        .child(
            div()
                .max_w(px(FILE_THUMBNAIL_SIZE - 8.0))
                .truncate()
                .child(thumbnail::extension_label(name)),
        );

    if !cached {
        if downloading {
            thumbnail_tile = thumbnail_tile.child(download_progress_overlay(theme, progress));
        } else {
            thumbnail_tile = thumbnail_tile.child(download_badge(theme));
        }
    }

    let display_name = if name.trim().is_empty() {
        "Файл".to_string()
    } else {
        name.to_string()
    };

    let mut row = div()
        .id(("file-tile", attachment_id(sha256)))
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        // The name column shrinks, so the tile can follow the pane on phones.
        .w(px(max_width.min(FILE_TILE_WIDTH).max(1.0)))
        .p(px(6.0))
        .rounded(px(theme.metrics.corner_radius))
        .bg(theme.colors.input.rgba())
        .cursor_pointer()
        .child(thumbnail_tile)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(1.0))
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme.metrics.font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child(display_name),
                )
                .child(
                    div()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_muted.rgba())
                        .child(format_size(size)),
                ),
        );

    if cached {
        row = row.child(
            div()
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(4.0))
                .bg(theme.colors.selected.rgba())
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child("Открыть"),
        );
    }

    let sha256 = sha256.to_string();
    row.on_click(view_listener(
        view,
        move |view, _: &gpui::ClickEvent, _, cx| {
            view.attachment_clicked(server_index, &sha256, Some(size), cx);
        },
    ))
    .into_any_element()
}

/// Width of the audio mini-player: follows a narrow pane, capped for desktop.
fn audio_tile_width(max_width: f32) -> f32 {
    max_width.min(AUDIO_TILE_WIDTH).max(1.0)
}

fn audio_tile(
    theme: &Theme,
    sha256: &str,
    name: &str,
    size: u64,
    duration_ms: u64,
    max_width: f32,
    server_index: Option<usize>,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    net: &NetState,
    view: &WeakEntity<MainView>,
) -> gpui::AnyElement {
    let cached = server_index.is_some_and(|_| net.cached_file(sha256).is_some());
    let downloading = server_index.is_some_and(|server| net.is_downloading(server, sha256));
    let progress = server_index.and_then(|server| net.download_progress(server, sha256));
    let active = audio_state
        .filter(|state| Some(state.server_index) == server_index && state.sha256 == sha256);

    let fallback = Duration::from_millis(duration_ms);
    let duration = active
        .map(|state| state.duration)
        .filter(|duration| !duration.is_zero())
        .unwrap_or(fallback);
    let position = active.map(|state| state.position).unwrap_or(Duration::ZERO);
    let playing = active.is_some_and(|state| state.playing);
    let fraction = if duration.is_zero() {
        0.0
    } else {
        (position.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0)
    };

    // The transport icon is painted, not typed. Android fonts have no "▶"/"⏸"
    // glyphs, so the old text glyphs showed up as empty boxes there.
    let transport_color = if cached {
        theme.colors.text_primary.rgba()
    } else {
        theme.colors.text_muted.rgba()
    };
    let play_sha = sha256.to_string();
    let play_name = name.to_string();
    let mut play = div()
        .id(("audio-play", attachment_id(sha256)))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(AUDIO_TRANSPORT_SIZE))
        .rounded_full()
        .bg(if cached {
            theme.colors.accent.rgba()
        } else {
            theme.colors.selected.rgba()
        })
        .cursor_pointer()
        .hover(|style| style.bg(theme.colors.accent_hover.rgba()))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    paint_transport_icon(bounds, playing, transport_color, window);
                },
            )
            .size_full(),
        );

    if downloading {
        play = play.child(download_progress_overlay(theme, progress));
    }

    play = play.on_click(view_listener(
        view,
        move |view, _: &gpui::ClickEvent, _, cx| {
            cx.stop_propagation();
            view.play_audio(server_index, &play_sha, &play_name, duration_ms, cx);
        },
    ));

    let slider = audio_slider(
        theme,
        sha256,
        fraction,
        active.is_some(),
        server_index,
        slider_bounds,
        view,
    );

    // Landscape mini-player: transport on the left, then a two-row column with
    // the file name over the timeline. It reads wide and low instead of the
    // tall stacked player the tile used to be.
    let mut header = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .w_full()
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(theme.metrics.font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(if name.trim().is_empty() {
                    "Аудио".to_string()
                } else {
                    name.to_string()
                }),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child(format_size(size)),
        );
    if !cached && !downloading {
        header = header.child(download_button(theme));
    }

    let timeline = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .w_full()
        .child(audio_time_label(theme, audio::format_time(position)))
        .child(slider)
        .child(audio_time_label(theme, audio::format_time(duration)));

    let row = div()
        .id(("audio-row", attachment_id(sha256)))
        .flex()
        .items_center()
        .gap(px(10.0))
        .w(px(audio_tile_width(max_width)))
        .p(px(8.0))
        .rounded(px(theme.metrics.corner_radius))
        .cursor_pointer()
        .child(play)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(3.0))
                .child(header)
                .child(timeline),
        );

    let sha256 = sha256.to_string();
    let upload_name = name.to_string();
    row.on_click(view_listener(
        view,
        move |view, _: &gpui::ClickEvent, _, cx| {
            view.play_audio(server_index, &sha256, &upload_name, duration_ms, cx);
        },
    ))
    .into_any_element()
}

fn audio_time_label(theme: &Theme, label: String) -> Div {
    div()
        .flex_shrink_0()
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_muted.rgba())
        .child(label)
}

fn audio_slider(
    theme: &Theme,
    sha256: &str,
    fraction: f32,
    enabled: bool,
    server_index: Option<usize>,
    _slider_bounds: &SliderBounds,
    view: &WeakEntity<MainView>,
) -> gpui::Stateful<Div> {
    let fraction = fraction.clamp(0.0, 1.0);
    let track = with_alpha(
        theme.colors.text_primary.rgba(),
        if enabled { 0.28 } else { 0.14 },
    );
    let fill_color = if enabled {
        theme.colors.accent.rgba()
    } else {
        theme.colors.text_muted.rgba()
    };

    // This slider keeps its own painted geometry. The shared `slider_bounds`
    // in the chat frame is written by every audio tile, so a press could be
    // resolved against a different player's bar.
    let bounds = Rc::new(Cell::new((0.0_f32, 0.0_f32)));
    let paint_bounds = Rc::clone(&bounds);
    let rect = Rc::new(Cell::new((0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32)));
    let paint_rect = Rc::clone(&rect);
    let paint_view = view.clone();

    let mut slider = div()
        .id(("audio-slider", attachment_id(sha256)))
        .flex()
        .items_center()
        .flex_1()
        .min_w(px(48.0))
        .h(px(AUDIO_SLIDER_HEIGHT))
        .cursor_pointer();

    if enabled {
        // A seek press must not also reach the row and toggle playback. While
        // the track is disabled there is nothing to seek, so the click is left
        // to bubble up and start the download/playback.
        slider = slider.on_click(|_, _, cx| cx.stop_propagation());
        let press_bounds = Rc::clone(&bounds);
        slider = slider.on_mouse_down(
            MouseButton::Left,
            view_listener(view, move |view, event: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let fraction = audio_fraction_at(&press_bounds, f32::from(event.position.x));
                view.seek_audio(server_index, fraction, cx);
            }),
        );
        let move_bounds = Rc::clone(&bounds);
        slider = slider.on_mouse_move(view_listener(
            view,
            move |view, event: &gpui::MouseMoveEvent, _, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                cx.stop_propagation();
                let fraction = audio_fraction_at(&move_bounds, f32::from(event.position.x));
                view.seek_audio(server_index, fraction, cx);
            },
        ));
    }

    slider.child(
        canvas(
            |_, _, _| (),
            move |element_bounds, _, window, _| {
                let left = f32::from(element_bounds.left());
                let top = f32::from(element_bounds.top());
                let width = f32::from(element_bounds.size.width);
                let height = f32::from(element_bounds.size.height);
                paint_bounds.set((left, width));
                paint_rect.set((left, top, width, height));
                if enabled {
                    register_audio_seek_drag(
                        window,
                        &paint_view,
                        &paint_bounds,
                        &paint_rect,
                        server_index,
                    );
                }
                paint_slider(element_bounds, fraction, track, fill_color, window);
            },
        )
        .size_full(),
    )
}

/// Fraction of the painted track under `x`. Uses the same inset as
/// [`paint_slider`], so a press on the thumb maps to its painted position.
fn audio_fraction(left: f32, width: f32, x: f32) -> f32 {
    let inset = AUDIO_THUMB_SIZE / 2.0;
    let track_width = width - inset * 2.0;
    if track_width <= 0.0 {
        return 0.0;
    }
    ((x - left - inset) / track_width).clamp(0.0, 1.0)
}

fn audio_fraction_at(bounds: &Rc<Cell<(f32, f32)>>, x: f32) -> f32 {
    let (left, width) = bounds.get();
    audio_fraction(left, width, x)
}

/// Follows a finger that started on the seek row. This GPUI build streams a
/// touch drag only while the gesture is claimed; an unclaimed one becomes a
/// list pan. Claiming it keeps the move samples and their absolute positions.
fn register_audio_seek_drag(
    window: &mut Window,
    view: &WeakEntity<MainView>,
    bounds: &Rc<Cell<(f32, f32)>>,
    rect: &Rc<Cell<(f32, f32, f32, f32)>>,
    server_index: Option<usize>,
) {
    let view = view.clone();
    let bounds = Rc::clone(bounds);
    let rect = Rc::clone(rect);
    window.on_mouse_event(move |event: &gpui::TouchDragEvent, phase, window, cx| {
        if phase != DispatchPhase::Bubble {
            return;
        }
        let (left, top, width, height) = rect.get();
        let start_x = f32::from(event.start_position.x);
        let start_y = f32::from(event.start_position.y);
        if start_x < left || start_x > left + width || start_y < top || start_y > top + height {
            return;
        }
        match event.phase {
            gpui::TouchPhase::Started => window.prevent_default(),
            gpui::TouchPhase::Moved | gpui::TouchPhase::Ended => {}
            gpui::TouchPhase::Cancelled => return,
        }
        let fraction = audio_fraction_at(&bounds, f32::from(event.position.x));
        let _ = view.update(cx, |view, cx| view.seek_audio(server_index, fraction, cx));
    });
}

fn paint_slider(
    bounds: Bounds<Pixels>,
    fraction: f32,
    track: Rgba,
    fill_color: Rgba,
    window: &mut Window,
) {
    let width = f32::from(bounds.size.width);
    if width <= 0.0 {
        return;
    }
    let inset = AUDIO_THUMB_SIZE / 2.0;
    let track_width = (width - inset * 2.0).max(1.0);
    let left = f32::from(bounds.left()) + inset;
    let y = f32::from(bounds.center().y);
    let height = AUDIO_TRACK_HEIGHT;

    let track_bounds = Bounds::new(
        point(px(left), px(y - height / 2.0)),
        size(px(track_width), px(height)),
    );
    window.paint_quad(fill(track_bounds, track).corner_radii(px(height / 2.0)));

    let fraction = fraction.clamp(0.0, 1.0);
    let filled = track_width * fraction;
    if filled > 0.0 {
        let filled_bounds = Bounds::new(
            point(px(left), px(y - height / 2.0)),
            size(px(filled), px(height)),
        );
        window.paint_quad(fill(filled_bounds, fill_color).corner_radii(px(height / 2.0)));
    }

    let knob_x = left + filled - AUDIO_THUMB_SIZE / 2.0;
    let knob_bounds = Bounds::new(
        point(px(knob_x), px(y - AUDIO_THUMB_SIZE / 2.0)),
        size(px(AUDIO_THUMB_SIZE), px(AUDIO_THUMB_SIZE)),
    );
    window.paint_quad(fill(knob_bounds, fill_color).corner_radii(px(AUDIO_THUMB_SIZE / 2.0)));
}

/// Filled play triangle or two rounded pause bars, drawn into the transport
/// button. Nothing here depends on a font glyph, so Android renders it.
fn paint_transport_icon(bounds: Bounds<Pixels>, playing: bool, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());
    let center_x = left + width / 2.0;
    let center_y = top + height / 2.0;
    let icon = width.min(height) * 0.44;

    if playing {
        let bar_width = (icon * 0.30).max(2.0);
        let bar_height = icon;
        let gap = (icon * 0.28).max(2.0);
        let bar_top = center_y - bar_height / 2.0;
        for side in [-1.0_f32, 1.0] {
            let bar_left = center_x + side * (bar_width + gap) / 2.0 - bar_width / 2.0;
            window.paint_quad(
                fill(
                    Bounds::new(
                        point(px(bar_left), px(bar_top)),
                        size(px(bar_width), px(bar_height)),
                    ),
                    color,
                )
                .corner_radii(px(bar_width / 2.0)),
            );
        }
    } else {
        let mut path = PathBuilder::fill();
        path.move_to(point(px(center_x - icon * 0.36), px(center_y - icon * 0.5)));
        path.line_to(point(px(center_x + icon * 0.5), px(center_y)));
        path.line_to(point(px(center_x - icon * 0.36), px(center_y + icon * 0.5)));
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
}

/// Download affordance of the audio player. The arrow is painted for the same
/// reason as the transport icon: no font glyph, no missing-box on Android.
fn download_button(theme: &Theme) -> Div {
    let color = theme.colors.text_muted.rgba();
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .size(px(24.0))
        .rounded_full()
        .bg(theme.colors.selected.rgba())
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| paint_download_icon(bounds, color, window),
            )
            .size_full(),
        )
}

fn paint_download_icon(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());
    let center_x = left + width / 2.0;
    let tip_y = top + height * 0.60;
    let thickness = px((width * 0.10).max(1.5));

    let mut path = PathBuilder::stroke(thickness);
    path.move_to(point(px(center_x), px(top + height * 0.16)));
    path.line_to(point(px(center_x), px(tip_y)));
    path.move_to(point(
        px(center_x - width * 0.20),
        px(tip_y - height * 0.20),
    ));
    path.line_to(point(px(center_x), px(tip_y)));
    path.line_to(point(
        px(center_x + width * 0.20),
        px(tip_y - height * 0.20),
    ));
    path.move_to(point(px(center_x - width * 0.24), px(top + height * 0.82)));
    path.line_to(point(px(center_x + width * 0.24), px(top + height * 0.82)));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn download_badge(theme: &Theme) -> Div {
    div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(40.0))
                .rounded_full()
                .bg(with_alpha(gpui::black().into(), 0.6))
                .text_size(px(18.0))
                .text_color(theme.colors.text_primary.rgba())
                .child("↓"),
        )
}

fn download_progress_overlay(theme: &Theme, progress: Option<f32>) -> Div {
    let progress = progress.unwrap_or(0.0).clamp(0.0, 1.0);
    let percent = (progress * 100.0).round() as u32;
    let label = if progress > 0.0 {
        format!("{percent}%")
    } else {
        "…".to_string()
    };
    let track = with_alpha(theme.colors.text_primary.rgba(), 0.28);
    let fill_color = theme.colors.accent.rgba();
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
                            paint_progress_ring(bounds, progress, track, fill_color, window);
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
                        .child(label),
                ),
        )
}

pub(super) fn size_chip(theme: &Theme, label: String) -> Div {
    div()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .bg(with_alpha(gpui::black().into(), 0.6))
        .text_size(px(10.0))
        .text_color(theme.colors.text_primary.rgba())
        .child(label)
}

fn attachment_id(sha256: &str) -> u64 {
    u64::from_str_radix(sha256.get(..16).unwrap_or(sha256), 16).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{AUDIO_TILE_WIDTH, audio_fraction, audio_tile_width};

    #[test]
    fn audio_seek_maps_positions_to_the_painted_track() {
        // The painted track is inset by half a thumb at both ends.
        let (left, width, inset) = (100.0, 200.0, 8.0);
        assert_eq!(audio_fraction(left, width, left), 0.0);
        assert_eq!(audio_fraction(left, width, left + inset), 0.0);
        assert!((audio_fraction(left, width, left + width / 2.0) - 0.5).abs() < 1e-6);
        assert!((audio_fraction(left, width, left + width - inset) - 1.0).abs() < 1e-6);
        assert_eq!(audio_fraction(left, width, left + width + 20.0), 1.0);
        // A row too narrow to hold the inset thumb cannot divide by zero.
        assert_eq!(audio_fraction(left, 0.0, left + 10.0), 0.0);
    }

    #[test]
    fn audio_tile_stays_wide_and_width_capped() {
        assert_eq!(audio_tile_width(800.0), AUDIO_TILE_WIDTH);
        assert_eq!(audio_tile_width(240.0), 240.0);
    }
}
