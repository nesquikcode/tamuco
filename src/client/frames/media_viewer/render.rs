//! The fullscreen paint pass: media rectangle, download overlay, backdrop and
//! the chrome layered on top of it.

use super::*;

use gpui::{
    ClickEvent, Context, ObjectFit, Rgba, StyledImage, div, img, prelude::*, px,
};

use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::net::NetState;
use crate::client::theme::Theme;
use crate::client::thumbnail;

#[cfg(target_os = "android")]
use gpui_mobile::components::platform_view_element::platform_view_element;

use super::controls::{arrow_button, close_button, counter_chip, video_controls};

/// Paints the fullscreen viewer over the whole application root.
pub fn render(
    viewer: &MediaViewer,
    theme: &Theme,
    layout: Layout,
    now: Instant,
    net: &NetState,
    cx: &mut Context<MainView>,
) -> gpui::AnyElement {
    let appear = viewer.anim_value(now);
    let Some(item) = viewer.current().cloned() else {
        return div().into_any_element();
    };

    let width = layout.width.max(1.0);
    let height = layout.height.max(1.0);
    let margin = theme.metrics.spacing.max(12.0);
    let arrow = if width < 520.0 { 38.0 } else { 46.0 };
    let side = arrow + margin;
    let top_reserved = theme.metrics.small_font_size * 3.0 + margin;
    let bottom_reserved = if item.video { 92.0 } else { margin };
    let available_width = (width - side * 2.0).max(80.0);
    let available_height = (height - top_reserved - bottom_reserved).max(80.0);

    let aspect_width = f32::from(item.width.max(1));
    let aspect_height = f32::from(item.height.max(1));
    let scale = (available_width / aspect_width).min(available_height / aspect_height);
    let media_width = (aspect_width * scale).max(1.0);
    let media_height = (aspect_height * scale).max(1.0);
    let media_left = (width - media_width) * 0.5;
    let media_top = top_reserved + (available_height - media_height) * 0.5;

    #[cfg(target_os = "android")]
    viewer
        .video_bounds
        .set((media_left, media_top, media_width, media_height));

    let cached = net.cached_file(&item.sha256);
    let video = viewer.video();
    let video_ready = item.video && cached.is_some() && video.is_some();
    let video_error = video.and_then(|video| video.error());
    let controls_enabled = video_ready && video_error.is_none();

    // The Android player renders into its own native view above this layer.
    // Once that view exists it owns the whole rectangle, so the GPUI layer must
    // stay a plain black backdrop: drawing the thumbnail underneath and the
    // surface on top makes the two flicker against each other, and the
    // extension label can leak out from under the playing first frame.
    #[cfg(target_os = "android")]
    let native_surface = video.and_then(|video| video.surface());
    #[cfg(target_os = "android")]
    let surface_owned = native_surface.is_some();
    #[cfg(not(target_os = "android"))]
    let surface_owned = false;

    // Only the thumbnail cache or the embedded preview: never the original.
    // Videos decode their first frame, photos are decoded as stills.
    let image = if surface_owned {
        None
    } else if item.video {
        video
            .and_then(|video| video.frame())
            .or_else(|| {
                cached
                    .as_deref()
                    .and_then(|path| thumbnail::video_chat_image(&item.sha256, path))
            })
            .or_else(|| item.preview.clone())
    } else {
        cached
            .as_deref()
            .and_then(|path| thumbnail::chat_image(&item.sha256, path))
            .or_else(|| item.preview.clone())
    };

    let mut media = div()
        .id("media-viewer-media")
        .absolute()
        .left(px(media_left))
        .top(px(media_top))
        .w(px(media_width))
        .h(px(media_height))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(theme.metrics.corner_radius))
        .overflow_hidden()
        .bg(gpui::black())
        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.stop_propagation()));

    if let Some(image) = image {
        media = media.child(img(image).object_fit(ObjectFit::Contain).size_full());
    } else if !surface_owned {
        media = media
            .text_size(px(theme.metrics.title_font_size))
            .text_color(theme.colors.text_secondary.rgba())
            .child(thumbnail::extension_label(&item.name));
    }

    #[cfg(target_os = "android")]
    if let Some(handle) = native_surface {
        media = media.child(platform_view_element(handle).size_full());
    }

    // The overlay disappears as soon as the file is cached and the backend has
    // a video for it (on Android the native surface is created by then too).
    let download_label = if item.video && !video_ready {
        let progress = net
            .download_progress(item.server_index, &item.sha256)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0);
        Some(if progress > 0.0 {
            format!("Загрузка видео… {}%", (progress * 100.0).round() as u32)
        } else {
            "Загрузка видео…".to_string()
        })
    } else if let Some(error) = video_error.clone() {
        Some(format!("Видео недоступно: {error}"))
    } else {
        None
    };
    if let Some(label) = download_label {
        media = media.child(
            div()
                .absolute()
                .left(px(0.0))
                .right(px(0.0))
                .bottom(px(0.0))
                .px(px(theme.metrics.small_spacing))
                .py(px(theme.metrics.small_spacing))
                .bg(with_alpha(gpui::black().into(), 0.6))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(label),
        );
    }

    let mut backdrop = div()
        .id("media-viewer-backdrop")
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .occlude()
        .bg(Rgba {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.90 * appear,
        })
        .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
            view.close_media_viewer(window, cx);
        }))
        .child(media);

    if viewer.index() > 0 {
        backdrop = backdrop.child(arrow_button(
            theme,
            true,
            media_top,
            media_height,
            margin,
            arrow,
            cx,
        ));
    }
    if viewer.index() + 1 < viewer.len() {
        backdrop = backdrop.child(arrow_button(
            theme,
            false,
            media_top,
            media_height,
            margin,
            arrow,
            cx,
        ));
    }

    backdrop = backdrop.child(counter_chip(theme, viewer.index() + 1, viewer.len()));
    backdrop = backdrop.child(close_button(theme, margin, cx));

    if item.video {
        let controls_width = available_width.min(560.0).max(media_width);
        let controls_left = (width - controls_width) * 0.5;
        let controls_top = media_top + media_height + theme.metrics.small_spacing;
        backdrop = backdrop.child(video_controls(
            theme,
            viewer,
            controls_enabled,
            controls_left,
            controls_top,
            controls_width,
            cx,
        ));
    }

    backdrop.into_any_element()
}
