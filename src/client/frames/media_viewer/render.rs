//! The fullscreen paint pass: media rectangle, download overlay, backdrop and
//! the chrome layered on top of it.

use super::*;

use gpui::{
    ClickEvent, Context, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit,
    PinchEvent, ScrollEvent, StyledImage, TouchDragEvent, WeakEntity, Window, canvas, div, img,
    prelude::*, px,
};

use crate::client::frames::main::MainView;
use crate::client::layout::Layout;
use crate::client::net::NetState;
use crate::client::theme::Theme;
use crate::client::thumbnail;

#[cfg(target_os = "android")]
use gpui_mobile::components::platform_view_element::platform_view_element;

use super::controls::{
    VIDEO_BAR_HEIGHT, close_button, counter_chip, rotate_controls, video_controls,
};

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
    // The backdrop scrim fades with `appear`; the media block and the chrome
    // fade with it too, and the media block rises the last few pixels into
    // place (opacity + a small offset only, no size tween, so the fitted media
    // rectangle the gestures and the Android platform view use never moves).
    let appear_dy = viewer_appear_offset(appear);
    let controls_opacity = viewer.controls_anim_value(now);

    let width = layout.width.max(1.0);
    let height = layout.height.max(1.0);
    let margin = theme.metrics.spacing.max(12.0);
    let top_reserved = theme.metrics.small_font_size * 3.0 + margin;
    // On the desktop the video controls overlay the bottom of the picture, so
    // the player keeps the space its own timeline used to reserve. Android
    // paints the native surface over the media rect and needs a real strip
    // below it, so that space stays reserved there.
    let android = cfg!(target_os = "android");
    let bottom_reserved = if item.video && android { 92.0 } else { margin };
    // The navigation strips sit inside the picture, so the media may use the
    // whole pane width. The height budget starts below the close/counter row and
    // ends above the video controls. `min` keeps the source aspect ratio: the
    // tile is full width for wide media and full height for tall media, never
    // stretched.
    let available_width = (width - margin * 2.0).max(80.0);
    let available_height = (height - top_reserved - bottom_reserved).max(80.0);

    // A fractional twist rotates the picture's bounding box; the fitted
    // rectangle is derived from that box so the photo always stays on screen.
    // At a settled quarter turn the box is just the swapped aspect, and at 0°
    // it is the source aspect.
    let photo = !item.video;
    let angle = if photo {
        viewer.rotation_angle(now)
    } else {
        0.0
    };
    let rotating = photo && viewer.is_rotating();
    let (sin, cos) = angle.sin_cos();
    let aspect_width = f32::from(item.width.max(1));
    let aspect_height = f32::from(item.height.max(1));
    let box_width = aspect_width * cos.abs() + aspect_height * sin.abs();
    let box_height = aspect_height * cos.abs() + aspect_width * sin.abs();
    let scale = (available_width / box_width).min(available_height / box_height);
    let media_width = (box_width * scale).max(1.0);
    let media_height = (box_height * scale).max(1.0);
    let media_left = (width - media_width) * 0.5;
    let media_top = top_reserved + (available_height - media_height) * 0.5;

    viewer.set_media_rect(media_left, media_top, media_width, media_height);
    // A zoomed photo may cover the whole screen area between the top chrome and
    // the bottom controls. Panning clamps to this frame, not to the smaller
    // fitted rectangle, so an image edge stops at the screen edge.
    viewer.set_viewport(width, available_height);

    let cached = net.cached_file(&item.sha256);
    let video = viewer.video();
    let video_ready = item.video && video.is_some();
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
    // Videos decode their first frame, photos are decoded as stills. A rotated
    // photo comes from the turn cache so the quarter turn is not re-applied on
    // every frame; while a twist runs, the small fractional raster replaces it.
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
        viewer.rotation_preview().or_else(|| {
            viewer.rotated_image().or_else(|| {
                cached
                    .as_deref()
                    .and_then(|path| thumbnail::chat_image(&item.sha256, path))
                    .or_else(|| item.preview.clone())
            })
        })
    };

    // Zoom is photo-only: video keeps its fitted rectangle so the timeline and
    // the native surface stay where the player expects them.
    let zoom = if item.video { 1.0 } else { viewer.zoom() };
    let pan = if item.video { (0.0, 0.0) } else { viewer.pan() };
    let draw_width = media_width * zoom;
    let draw_height = media_height * zoom;

    // A photo interacts over the whole screen frame so a zoomed picture can be
    // panned from any visible part of it and clipped at the frame, not at the
    // fitted rectangle. Video keeps the fitted rectangle for the player.
    let (frame_left, frame_top, frame_width, frame_height) = if photo {
        (0.0, top_reserved, width, available_height)
    } else {
        (media_left, media_top, media_width, media_height)
    };
    let draw_left = pan.0 + (frame_width - draw_width) * 0.5;
    let draw_top = pan.1 + (frame_height - draw_height) * 0.5;

    let mut media = div()
        .id("media-viewer-media")
        .absolute()
        .left(px(frame_left))
        .top(px(frame_top + appear_dy))
        .w(px(frame_width))
        .h(px(frame_height))
        .opacity(appear)
        .flex()
        .items_center()
        .justify_center()
        .overflow_hidden()
        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
            // A tap on the video brings its controls back on screen; the tap
            // does not reach the backdrop, so it must not close the viewer.
            view.media_poke_controls(cx);
            cx.stop_propagation();
        }))
        .on_pinch(cx.listener(|view, event: &PinchEvent, _, cx| {
            view.media_pinch(event, cx);
        }))
        // The fitted picture frame stays visible as a rounded backdrop while a
        // photo is not zoomed and the viewer letterboxes it.
        .child(
            div()
                .absolute()
                .left(px(media_left - frame_left))
                .top(px(media_top - frame_top))
                .w(px(media_width))
                .h(px(media_height))
                .rounded(px(theme.radius()))
                .bg(scrim(theme, 1.0)),
        );

    if let Some(image) = image {
        media = media.child(
            div()
                .absolute()
                .left(px(draw_left))
                .top(px(draw_top))
                .w(px(draw_width))
                .h(px(draw_height))
                // At the fitted size the picture keeps the rounded corners of
                // the frame; once it is larger than the screen its corners are
                // outside the clip and no longer matter. A twist preview has
                // black corners, so it is never rounded.
                .when(zoom <= 1.001 && !rotating, |element| {
                    element.rounded(px(theme.radius())).overflow_hidden()
                })
                .child(img(image).object_fit(ObjectFit::Contain).size_full()),
        );
    } else if !surface_owned {
        media = media
            .text_size(px(theme.metrics.title_font_size))
            .text_color(theme.colors.text_secondary.rgba())
            .child(thumbnail::extension_label(&item.name));
    }

    if !item.video {
        // Dragging a zoomed picture. The listeners live on the window so the
        // pan keeps following the pointer after it leaves the media rect.
        let pan_view = cx.weak_entity();
        let pan_rect = (frame_left, frame_top, frame_width, frame_height);
        media = media
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, _, cx| {
                    let started = view
                        .media_viewer_mut()
                        .is_some_and(|viewer| viewer.begin_pan(event.position));
                    if started {
                        cx.stop_propagation();
                    }
                }),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        register_pan_gestures(window, &pan_view, pan_rect);
                    },
                )
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full(),
            );
    }

    #[cfg(target_os = "android")]
    if let Some(handle) = native_surface {
        media = media.child(platform_view_element(handle).size_full());
    }

    // Progress while the file downloads. A container whose index sits at the
    // end cannot play progressively; say so instead of spinning forever.
    let download_label = if item.video {
        if let Some(error) = video_error.clone() {
            Some(format!("Видео недоступно: {error}"))
        } else if !video_ready {
            let progress = net
                .download_progress(item.server_index, &item.sha256)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            let percent = (progress * 100.0).round() as u32;
            if viewer.streamable() == Some(false) {
                Some(format!(
                    "Видео не поддерживает потоковое воспроизведение · {percent}%"
                ))
            } else if progress > 0.0 {
                Some(format!("Загрузка видео… {percent}%"))
            } else {
                Some("Загрузка видео…".to_string())
            }
        } else {
            None
        }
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
                .bg(scrim(theme, 0.6))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(scrim_ink(theme, 0.6))
                .child(label),
        );
    }

    // Edge taps replace the arrow buttons: the left strip of the picture goes
    // back, the right strip advances. For a photo the invisible strips live
    // inside the media rectangle; for a video the Android platform view covers
    // that rectangle and swallows GPUI touches, so they move into the gutters
    // beside the player instead.
    let strip = (media_width * 0.18).clamp(44.0, 110.0);
    let has_prev = viewer.index() > 0;
    let has_next = viewer.index() + 1 < viewer.len();
    if !item.video {
        if has_prev {
            media = media.child(
                div()
                    .id("media-prev-zone")
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .w(px(strip))
                    .h_full()
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        view.media_navigate(-1, cx);
                    })),
            );
        }
        if has_next {
            media = media.child(
                div()
                    .id("media-next-zone")
                    .absolute()
                    .top(px(0.0))
                    .right(px(0.0))
                    .w(px(strip))
                    .h_full()
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        view.media_navigate(1, cx);
                    })),
            );
        }
    }

    let mut backdrop = div()
        .id("media-viewer-backdrop")
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .occlude()
        .bg(scrim(theme, 0.90 * appear))
        .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
            view.close_media_viewer(window, cx);
        }))
        .on_mouse_move(cx.listener(|view, _: &MouseMoveEvent, _, cx| {
            // Any pointer activity revives the auto-hiding video controls.
            view.media_poke_controls(cx);
        }))
        .on_scroll(cx.listener(|view, event: &ScrollEvent, _, cx| {
            view.media_scroll(event, cx);
        }))
        .child(media);

    if item.video {
        // The strips stay beside the video rectangle, from the picture's top to
        // its bottom, so the close-on-tap area above and below still works.
        let gutter = media_left.max(0.0).min(96.0);
        if gutter >= 44.0 {
            if has_prev {
                backdrop = backdrop.child(
                    div()
                        .id("media-video-prev-zone")
                        .absolute()
                        .top(px(media_top))
                        .left(px(0.0))
                        .w(px(gutter))
                        .h(px(media_height))
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            view.media_navigate(-1, cx);
                        })),
                );
            }
            if has_next {
                backdrop = backdrop.child(
                    div()
                        .id("media-video-next-zone")
                        .absolute()
                        .top(px(media_top))
                        .right(px(0.0))
                        .w(px(gutter))
                        .h(px(media_height))
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            view.media_navigate(1, cx);
                        })),
                );
            }
        }
    }

    backdrop = backdrop.child(counter_chip(
        theme,
        viewer.index() + 1,
        viewer.len(),
        appear,
    ));
    backdrop = backdrop.child(close_button(theme, margin, appear, cx));

    if item.video {
        // Desktop overlays the controls on the video; the Android native
        // surface sits above this layer, so its controls stay in a strip below
        // the picture (where the reserved space is) and never auto-hide out of
        // reach. The bar fades with the viewer entrance and with its own
        // auto-hide progress (`controls_opacity`). Styling keeps
        // `controls_enabled` while the bar fades in or out; click/drag
        // handlers follow the visible state so a fading-in bar already accepts
        // input and a fading-out one stops taking it immediately.
        let overlay = !android;
        let controls_interactive =
            controls_enabled && (android || viewer.video_controls_visible(now));
        if controls_opacity > 0.001 {
            let controls_top = if overlay {
                media_top + (media_height - VIDEO_BAR_HEIGHT).max(0.0)
            } else {
                media_top + media_height + theme.metrics.small_spacing
            };
            backdrop = backdrop.child(video_controls(
                theme,
                viewer,
                controls_enabled,
                controls_interactive,
                media_left,
                controls_top,
                media_width,
                overlay,
                appear * controls_opacity,
                cx,
            ));
        }
    } else {
        backdrop = backdrop.child(rotate_controls(theme, margin, appear, cx));
    }

    backdrop.into_any_element()
}

/// Vertical entrance offset of the media block: `VIEWER_APPEAR_SLIDE` px at
/// `appear == 0`, `0` at `appear == 1`, so the picture rises into place while
/// it fades in with the scrim.
const VIEWER_APPEAR_SLIDE: f32 = 12.0;

fn viewer_appear_offset(appear: f32) -> f32 {
    (1.0 - appear.clamp(0.0, 1.0)) * VIEWER_APPEAR_SLIDE
}

/// Registers the window listeners that keep a zoomed photo under the pointer.
/// A plain `on_mouse_move` on the element stops firing once the pointer leaves
/// it, and touch drags are only delivered through these listeners at all.
fn register_pan_gestures(
    window: &mut Window,
    view: &WeakEntity<MainView>,
    rect: (f32, f32, f32, f32),
) {
    let view_mouse = view.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
        if phase != gpui::DispatchPhase::Bubble || event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let _ = view_mouse.update(cx, |view, cx| {
            let Some(viewer) = view.media_viewer_mut() else {
                return;
            };
            if viewer.is_panning() {
                viewer.pan_to(event.position);
                cx.notify();
            }
        });
    });

    let view_mouse_up = view.clone();
    window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
        let _ = view_mouse_up.update(cx, |view, _| {
            if let Some(viewer) = view.media_viewer_mut() {
                viewer.end_pan();
            }
        });
    });

    let view_touch = view.clone();
    window.on_mouse_event(move |event: &TouchDragEvent, phase, window, cx| {
        if phase != gpui::DispatchPhase::Bubble {
            return;
        }
        match event.phase {
            gpui::TouchPhase::Started => {
                let (left, top, width, height) = rect;
                let x = f32::from(event.start_position.x);
                let y = f32::from(event.start_position.y);
                if x < left || x > left + width || y < top || y > top + height {
                    return;
                }
                let started = view_touch
                    .update(cx, |view, _| {
                        view.media_viewer_mut()
                            .is_some_and(|viewer| viewer.begin_pan(event.start_position))
                    })
                    .unwrap_or(false);
                if started {
                    // Claim the drag so it does not turn into a pane scroll.
                    window.prevent_default();
                }
            }
            gpui::TouchPhase::Moved => {
                let _ = view_touch.update(cx, |view, cx| {
                    let Some(viewer) = view.media_viewer_mut() else {
                        return;
                    };
                    if viewer.is_panning() {
                        viewer.pan_to(event.position);
                        cx.notify();
                    }
                });
            }
            gpui::TouchPhase::Ended | gpui::TouchPhase::Cancelled => {
                let _ = view_touch.update(cx, |view, _| {
                    if let Some(viewer) = view.media_viewer_mut() {
                        viewer.end_pan();
                    }
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_entrance_rises_the_last_pixels_and_clamps() {
        // Fully hidden: the block sits one slide length below its resting spot.
        assert_eq!(viewer_appear_offset(0.0), VIEWER_APPEAR_SLIDE);
        // Fully shown: no offset, so the resting frame matches the old layout.
        assert_eq!(viewer_appear_offset(1.0), 0.0);
        // Monotonic in between, and out-of-range samples clamp to the ends.
        assert!(viewer_appear_offset(0.5) > 0.0 && viewer_appear_offset(0.5) < VIEWER_APPEAR_SLIDE);
        assert_eq!(viewer_appear_offset(-1.0), VIEWER_APPEAR_SLIDE);
        assert_eq!(viewer_appear_offset(2.0), 0.0);
    }
}
