//! Viewer chrome: counter, close button, video controls and the canvas-painted
//! icons they use. Photos navigate through the invisible edge strips painted by
//! `render`; videos also get explicit arrows in their control bar, because the
//! Android platform view swallows touches over the picture.

use super::*;

use gpui::{
    Bounds, ClickEvent, Context, MouseButton, PathBuilder, Pixels, Rgba, Window, canvas, div, fill,
    linear_color_stop, linear_gradient, point, prelude::*, px, size,
};

use crate::client::audio;
use crate::client::frames::main::MainView;
use crate::client::theme::Theme;

/// Height of the overlaid video control bar. Render reserves nothing extra for
/// it on desktop: it sits on top of the bottom of the picture.
pub(super) const VIDEO_BAR_HEIGHT: f32 = 84.0;

pub(super) fn counter_chip(theme: &Theme, index: usize, len: usize) -> gpui::AnyElement {
    div()
        .absolute()
        .top(px(theme.metrics.spacing))
        .left(px(0.0))
        .w_full()
        .flex()
        .justify_center()
        .child(
            div()
                .px(px(theme.metrics.small_spacing + 2.0))
                .py(px(3.0))
                .rounded_full()
                .bg(with_alpha(gpui::black().into(), 0.55))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(format!("{index} / {len}")),
        )
        .into_any_element()
}

pub(super) fn close_button(
    theme: &Theme,
    margin: f32,
    cx: &mut Context<MainView>,
) -> gpui::AnyElement {
    let color = theme.colors.text_primary.rgba();
    div()
        .id("media-close")
        .absolute()
        .top(px(margin))
        .right(px(margin))
        .size(px(34.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(with_alpha(gpui::black().into(), 0.55))
        .cursor_pointer()
        .hover(|style| style.bg(with_alpha(gpui::black().into(), 0.75)))
        .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
            cx.stop_propagation();
            view.close_media_viewer(window, cx);
        }))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| paint_close(bounds, color, window),
            )
            .size(px(15.0)),
        )
        .into_any_element()
}

/// Quarter-turn buttons for a photo, in the bottom corner opposite the video
/// timeline. Their icons are hand-drawn arcs with an arrow head.
pub(super) fn rotate_controls(
    theme: &Theme,
    margin: f32,
    cx: &mut Context<MainView>,
) -> gpui::AnyElement {
    let counter_clockwise = icon_button(
        theme,
        "media-rotate-ccw",
        true,
        32.0,
        |bounds, color, window| {
            paint_rotate(bounds, false, color, window);
        },
    )
    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
        cx.stop_propagation();
        view.media_rotate(-1, cx);
    }));
    let clockwise = icon_button(
        theme,
        "media-rotate-cw",
        true,
        32.0,
        |bounds, color, window| {
            paint_rotate(bounds, true, color, window);
        },
    )
    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
        cx.stop_propagation();
        view.media_rotate(1, cx);
    }));
    div()
        .id("media-rotate-controls")
        .absolute()
        .bottom(px(margin))
        .right(px(margin))
        .flex()
        .gap(px(theme.metrics.small_spacing))
        .child(counter_clockwise)
        .child(clockwise)
        .into_any_element()
}

pub(super) fn video_controls(
    theme: &Theme,
    viewer: &MediaViewer,
    enabled: bool,
    left: f32,
    top: f32,
    width: f32,
    overlay: bool,
    cx: &mut Context<MainView>,
) -> gpui::AnyElement {
    let video = viewer.video();
    let playing = video.is_some_and(MediaVideo::is_playing);
    let muted = video.is_some_and(MediaVideo::is_muted);
    let duration = video.map(MediaVideo::duration).unwrap_or_default();
    let position = video.map(MediaVideo::position).unwrap_or_default();
    let fraction = if duration.is_zero() {
        0.0
    } else {
        (position.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0)
    };

    let timeline = timeline_slider(
        theme,
        fraction,
        enabled,
        Rc::clone(&viewer.timeline_bounds),
        cx,
    );
    let time_label = div()
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_primary.rgba())
        .child(format!(
            "{} / {}",
            audio::format_time(position),
            audio::format_time(duration)
        ));
    let mut play = icon_button(
        theme,
        "media-play",
        enabled,
        40.0,
        move |bounds, color, window| paint_play_pause(bounds, playing, color, window),
    );
    let mut mute = icon_button(
        theme,
        "media-mute",
        enabled,
        40.0,
        move |bounds, color, window| paint_speaker(bounds, muted, color, window),
    );
    // Side arrows mirror the edge strips: the Android native surface swallows
    // touches over the picture, so the control bar is the reliable path there.
    let mut prev = icon_button(
        theme,
        "media-prev",
        enabled && viewer.index() > 0,
        40.0,
        |bounds, color, window| paint_chevron(bounds, true, color, window),
    );
    let mut next = icon_button(
        theme,
        "media-next",
        enabled && viewer.index() + 1 < viewer.len(),
        40.0,
        |bounds, color, window| paint_chevron(bounds, false, color, window),
    );
    if enabled {
        play = play.on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            view.media_toggle_playback(cx);
        }));
        mute = mute.on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            view.media_toggle_mute(cx);
        }));
    }
    if enabled && viewer.index() > 0 {
        prev = prev.on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            view.media_navigate(-1, cx);
        }));
    }
    if enabled && viewer.index() + 1 < viewer.len() {
        next = next.on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            view.media_navigate(1, cx);
        }));
    }

    div()
        .id("media-controls")
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(width))
        .flex()
        .flex_col()
        .gap(px(4.0))
        // On desktop the bar is an overlay on the video, so it carries a dark
        // gradient that fades into the picture instead of a hard panel edge.
        .when(overlay, |bar| {
            bar.h(px(VIDEO_BAR_HEIGHT))
                .justify_end()
                .px(px(theme.metrics.small_spacing + 4.0))
                .pb(px(8.0))
                .bg(linear_gradient(
                    0.0,
                    linear_color_stop(with_alpha(gpui::black().into(), 0.0), 0.0),
                    linear_color_stop(with_alpha(gpui::black().into(), 0.76), 1.0),
                ))
        })
        .when(!overlay, |bar| bar.px(px(2.0)))
        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.stop_propagation()))
        .child(timeline)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme.metrics.small_spacing))
                .child(prev)
                .child(play)
                .child(time_label)
                .child(div().flex_1())
                .child(next)
                .child(mute),
        )
        .into_any_element()
}

fn icon_button(
    theme: &Theme,
    id: &'static str,
    enabled: bool,
    size: f32,
    paint: impl Fn(Bounds<Pixels>, Rgba, &mut Window) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let color = if enabled {
        theme.colors.text_primary.rgba()
    } else {
        theme.colors.text_muted.rgba()
    };
    let mut button = div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded_full()
        .bg(if enabled {
            with_alpha(theme.colors.selected.rgba(), 0.9)
        } else {
            with_alpha(theme.colors.selected.rgba(), 0.4)
        })
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| paint(bounds, color, window),
            )
            .size(px(size * 0.45)),
        );
    if enabled {
        button = button.cursor_pointer();
    }
    button
}

fn timeline_slider(
    theme: &Theme,
    fraction: f32,
    enabled: bool,
    bounds: Rc<Cell<(f32, f32)>>,
    cx: &mut Context<MainView>,
) -> gpui::AnyElement {
    let track = with_alpha(
        theme.colors.text_primary.rgba(),
        if enabled { 0.3 } else { 0.14 },
    );
    let fill_color = if enabled {
        theme.colors.accent.rgba()
    } else {
        theme.colors.text_muted.rgba()
    };
    let paint_bounds = Rc::clone(&bounds);
    // Full element rectangle captured during paint. The drag listeners use it
    // to tell whether a gesture started on the timeline.
    let rect = Rc::new(Cell::new((0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32)));
    let paint_rect = Rc::clone(&rect);
    // True between a press on the timeline and the pointer release, so a drag
    // that merely passes over the slider does not seek.
    let dragging = Rc::new(Cell::new(false));
    let paint_dragging = Rc::clone(&dragging);
    let view = cx.weak_entity();
    let mut slider = div().id("media-timeline").h(px(32.0)).w_full().child(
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
                    register_timeline_drag(
                        window,
                        &view,
                        &paint_bounds,
                        &paint_rect,
                        &paint_dragging,
                    );
                }
                paint_slider(element_bounds, fraction, track, fill_color, window);
            },
        )
        .size_full(),
    );
    if enabled {
        let press_bounds = Rc::clone(&bounds);
        let press_dragging = Rc::clone(&dragging);
        slider = slider.cursor_pointer().on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                cx.stop_propagation();
                press_dragging.set(true);
                view.media_seek_fraction(
                    fraction_at(&press_bounds, f32::from(event.position.x)),
                    cx,
                );
            }),
        );
    }
    slider.into_any_element()
}

/// Registers per-frame window listeners that keep seeking while the pointer or
/// a finger is dragged along the timeline. A plain `on_click` only fired on
/// release, and touch drags never become clicks at all, so the slider ignored
/// drags; these listeners see every move, including moves outside the element
/// after the press.
fn register_timeline_drag(
    window: &mut Window,
    view: &gpui::WeakEntity<MainView>,
    bounds: &Rc<Cell<(f32, f32)>>,
    rect: &Rc<Cell<(f32, f32, f32, f32)>>,
    dragging: &Rc<Cell<bool>>,
) {
    let view_mouse = view.clone();
    let bounds_mouse = Rc::clone(bounds);
    let dragging_mouse = Rc::clone(dragging);
    window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _, cx| {
        if phase != gpui::DispatchPhase::Bubble
            || !dragging_mouse.get()
            || event.pressed_button != Some(MouseButton::Left)
        {
            return;
        }
        let x = f32::from(event.position.x);
        let _ = view_mouse.update(cx, |view, cx| {
            view.media_seek_fraction(fraction_at(&bounds_mouse, x), cx)
        });
    });

    let dragging_up = Rc::clone(dragging);
    window.on_mouse_event(move |_: &gpui::MouseUpEvent, _, _, _| {
        dragging_up.set(false);
    });

    let view_touch = view.clone();
    let bounds_touch = Rc::clone(bounds);
    let rect_touch = Rc::clone(rect);
    window.on_mouse_event(move |event: &gpui::TouchDragEvent, phase, window, cx| {
        if phase != gpui::DispatchPhase::Bubble {
            return;
        }
        // The recognizer delivers every phase at the start position, so a
        // gesture that began on the timeline stays ours for its whole life.
        let (left, top, width, height) = rect_touch.get();
        let x = f32::from(event.start_position.x);
        let y = f32::from(event.start_position.y);
        if x < left || x > left + width || y < top || y > top + height {
            return;
        }
        match event.phase {
            gpui::TouchPhase::Started => {
                // Claim the touch drag so it does not turn into a pane scroll.
                window.prevent_default();
            }
            gpui::TouchPhase::Moved => {
                let x = f32::from(event.position.x);
                let _ = view_touch.update(cx, |view, cx| {
                    view.media_seek_fraction(fraction_at(&bounds_touch, x), cx)
                });
            }
            gpui::TouchPhase::Ended | gpui::TouchPhase::Cancelled => {}
        }
    });
}

fn fraction_at(bounds: &Rc<Cell<(f32, f32)>>, x: f32) -> f32 {
    let (left, width) = bounds.get();
    if width <= 0.0 {
        0.0
    } else {
        ((x - left) / width).clamp(0.0, 1.0)
    }
}

fn paint_close(bounds: Bounds<Pixels>, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());
    let thickness = px((width * 0.12).max(1.5));

    let mut path = PathBuilder::stroke(thickness);
    path.move_to(point(px(left + width * 0.2), px(top + height * 0.2)));
    path.line_to(point(px(left + width * 0.8), px(top + height * 0.8)));
    path.move_to(point(px(left + width * 0.8), px(top + height * 0.2)));
    path.line_to(point(px(left + width * 0.2), px(top + height * 0.8)));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn paint_play_pause(bounds: Bounds<Pixels>, playing: bool, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());

    if playing {
        let bar_width = (width * 0.16).max(2.0);
        let bar_height = height * 0.56;
        let bar_top = top + height * 0.22;
        for x in [left + width * 0.30, left + width * 0.54] {
            window.paint_quad(
                fill(
                    Bounds::new(
                        point(px(x), px(bar_top)),
                        size(px(bar_width), px(bar_height)),
                    ),
                    color,
                )
                .corner_radii(px(1.5)),
            );
        }
    } else {
        let mut path = PathBuilder::fill();
        path.move_to(point(px(left + width * 0.32), px(top + height * 0.20)));
        path.line_to(point(px(left + width * 0.76), px(top + height * 0.50)));
        path.line_to(point(px(left + width * 0.32), px(top + height * 0.80)));
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
}

fn paint_speaker(bounds: Bounds<Pixels>, muted: bool, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());

    window.paint_quad(fill(
        Bounds::new(
            point(px(left + width * 0.16), px(top + height * 0.40)),
            size(px(width * 0.14), px(height * 0.20)),
        ),
        color,
    ));

    let mut cone = PathBuilder::fill();
    cone.move_to(point(px(left + width * 0.30), px(top + height * 0.36)));
    cone.line_to(point(px(left + width * 0.54), px(top + height * 0.18)));
    cone.line_to(point(px(left + width * 0.54), px(top + height * 0.82)));
    cone.line_to(point(px(left + width * 0.30), px(top + height * 0.64)));
    cone.close();
    if let Ok(path) = cone.build() {
        window.paint_path(path, color);
    }

    let thickness = px((width * 0.09).max(1.4));
    if muted {
        let mut slash = PathBuilder::stroke(thickness);
        slash.move_to(point(px(left + width * 0.62), px(top + height * 0.30)));
        slash.line_to(point(px(left + width * 0.88), px(top + height * 0.70)));
        if let Ok(path) = slash.build() {
            window.paint_path(path, color);
        }
    } else {
        let mut wave = PathBuilder::stroke(thickness);
        wave.move_to(point(px(left + width * 0.64), px(top + height * 0.38)));
        wave.line_to(point(px(left + width * 0.72), px(top + height * 0.50)));
        wave.line_to(point(px(left + width * 0.64), px(top + height * 0.62)));
        wave.move_to(point(px(left + width * 0.76), px(top + height * 0.30)));
        wave.line_to(point(px(left + width * 0.86), px(top + height * 0.50)));
        wave.line_to(point(px(left + width * 0.76), px(top + height * 0.70)));
        if let Ok(path) = wave.build() {
            window.paint_path(path, color);
        }
    }
}

/// Circular arrow: three quarters of a circle plus an arrow head at the open
/// end, pointing the way the picture will turn.
fn paint_rotate(bounds: Bounds<Pixels>, clockwise: bool, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());
    let center_x = left + width * 0.5;
    let center_y = top + height * 0.5;
    let radius = width * 0.30;
    let thickness = px((width * 0.10).max(1.4));
    let at = |degrees: f32| {
        let (sin, cos) = degrees.to_radians().sin_cos();
        point(px(center_x + radius * cos), px(center_y + radius * sin))
    };

    let (start, end) = if clockwise {
        (135.0, 45.0)
    } else {
        (45.0, 135.0)
    };
    let mut arc = PathBuilder::stroke(thickness);
    arc.move_to(at(start));
    arc.arc_to(
        point(px(radius), px(radius)),
        px(0.0),
        true,
        clockwise,
        at(end),
    );
    if let Ok(path) = arc.build() {
        window.paint_path(path, color);
    }

    // Tangent of the arc at its open end, pointing in the rotation direction.
    let (sin, cos) = end.to_radians().sin_cos();
    let (dir_x, dir_y) = if clockwise { (-sin, cos) } else { (sin, -cos) };
    let tip = (center_x + radius * cos, center_y + radius * sin);
    let length = width * 0.16;
    let back = (tip.0 - dir_x * length, tip.1 - dir_y * length);
    let half = width * 0.09;
    let mut head = PathBuilder::stroke(thickness);
    head.move_to(point(px(back.0 - dir_y * half), px(back.1 + dir_x * half)));
    head.line_to(point(px(tip.0), px(tip.1)));
    head.line_to(point(px(back.0 + dir_y * half), px(back.1 - dir_x * half)));
    if let Ok(path) = head.build() {
        window.paint_path(path, color);
    }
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
    let y = f32::from(bounds.center().y);
    // A wider track and thumb than the old 4/10 px slider: it is the main
    // scrub target and has to be comfortable under a finger.
    let height = 6.0;
    let track_bounds = Bounds::new(
        point(px(f32::from(bounds.left())), px(y - height / 2.0)),
        size(px(width), px(height)),
    );
    window.paint_quad(fill(track_bounds, track).corner_radii(px(height / 2.0)));

    let filled = (width * fraction.clamp(0.0, 1.0)).max(0.0);
    if filled > 0.0 {
        let filled_bounds = Bounds::new(
            point(px(f32::from(bounds.left())), px(y - height / 2.0)),
            size(px(filled), px(height)),
        );
        window.paint_quad(fill(filled_bounds, fill_color).corner_radii(px(height / 2.0)));
    }

    let knob = 16.0;
    let knob_x = f32::from(bounds.left()) + width * fraction.clamp(0.0, 1.0) - knob / 2.0;
    let knob_bounds = Bounds::new(
        point(px(knob_x), px(y - knob / 2.0)),
        size(px(knob), px(knob)),
    );
    window.paint_quad(fill(knob_bounds, fill_color).corner_radii(px(knob / 2.0)));
}

/// Chevron for the video side arrows. `back` points left, otherwise right.
fn paint_chevron(bounds: Bounds<Pixels>, back: bool, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let left = f32::from(bounds.left());
    let top = f32::from(bounds.top());
    let thickness = px((width * 0.16).max(1.6));
    let inset_x = width * 0.24;
    let tip_x = if back {
        left + inset_x
    } else {
        left + width - inset_x
    };
    let tail_x = if back {
        left + width - inset_x
    } else {
        left + inset_x
    };

    let mut path = PathBuilder::stroke(thickness);
    path.move_to(point(px(tail_x), px(top + height * 0.18)));
    path.line_to(point(px(tip_x), px(top + height * 0.5)));
    path.line_to(point(px(tail_x), px(top + height * 0.82)));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeline_fraction_clamps_to_the_track() {
        let bounds = Rc::new(Cell::new((100.0, 200.0)));
        assert_eq!(fraction_at(&bounds, 100.0), 0.0);
        assert_eq!(fraction_at(&bounds, 200.0), 0.5);
        assert_eq!(fraction_at(&bounds, 300.0), 1.0);
        assert_eq!(fraction_at(&bounds, -50.0), 0.0);
        assert_eq!(fraction_at(&bounds, 800.0), 1.0);
    }

    #[test]
    fn unmeasured_timeline_reports_zero() {
        let bounds = Rc::new(Cell::new((0.0, 0.0)));
        assert_eq!(fraction_at(&bounds, 50.0), 0.0);
    }
}
