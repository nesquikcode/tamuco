//! Viewer chrome: navigation arrows, counter, close button, video controls and
//! the canvas-painted icons they use.

use super::*;

use gpui::{
    Bounds, ClickEvent, Context, PathBuilder, Pixels, Rgba, Window, canvas, div, fill, point,
    prelude::*, px, size,
};

use crate::client::audio;
use crate::client::frames::main::MainView;
use crate::client::theme::Theme;

pub(super) fn arrow_button(
    theme: &Theme,
    left: bool,
    media_top: f32,
    media_height: f32,
    margin: f32,
    size_px: f32,
    cx: &mut Context<MainView>,
) -> gpui::AnyElement {
    let color = theme.colors.text_primary.rgba();
    let id = if left { "media-prev" } else { "media-next" };
    let top = media_top + (media_height - size_px) * 0.5;
    let base = div()
        .id(id)
        .absolute()
        .top(px(top))
        .w(px(size_px))
        .h(px(size_px))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(with_alpha(gpui::black().into(), 0.55))
        .cursor_pointer()
        .hover(|style| style.bg(with_alpha(gpui::black().into(), 0.75)))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| paint_chevron(bounds, left, color, window),
            )
            .size(px(size_px * 0.45)),
        );
    // The two navigation handlers have different closure types, so the branch
    // has to pick the whole element rather than an `if` expression argument.
    let button = if left {
        base.left(px(margin))
            .on_click(cx.listener(MainView::media_prev))
    } else {
        base.right(px(margin))
            .on_click(cx.listener(MainView::media_next))
    };
    button.into_any_element()
}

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

pub(super) fn close_button(theme: &Theme, margin: f32, cx: &mut Context<MainView>) -> gpui::AnyElement {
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

pub(super) fn video_controls(
    theme: &Theme,
    viewer: &MediaViewer,
    enabled: bool,
    left: f32,
    top: f32,
    width: f32,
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
        .text_color(theme.colors.text_secondary.rgba())
        .child(format!(
            "{} / {}",
            audio::format_time(position),
            audio::format_time(duration)
        ));
    let mut play = icon_button(theme, "media-play", enabled, move |bounds, color, window| {
        paint_play_pause(bounds, playing, color, window)
    });
    let mut mute = icon_button(theme, "media-mute", enabled, move |bounds, color, window| {
        paint_speaker(bounds, muted, color, window)
    });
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

    div()
        .id("media-controls")
        .absolute()
        .left(px(left))
        .top(px(top))
        .w(px(width))
        .flex()
        .flex_col()
        .gap(px(2.0))
        .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.stop_propagation()))
        .child(timeline)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(theme.metrics.small_spacing))
                .child(play)
                .child(time_label)
                .child(div().flex_1())
                .child(mute),
        )
        .into_any_element()
}

fn icon_button(
    theme: &Theme,
    id: &'static str,
    enabled: bool,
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
        .size(px(32.0))
        .rounded_full()
        .bg(if enabled {
            theme.colors.selected.rgba()
        } else {
            with_alpha(theme.colors.selected.rgba(), 0.4)
        })
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| paint(bounds, color, window),
            )
            .size(px(16.0)),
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
    let track = with_alpha(theme.colors.text_primary.rgba(), if enabled { 0.3 } else { 0.14 });
    let fill_color = if enabled {
        theme.colors.accent.rgba()
    } else {
        theme.colors.text_muted.rgba()
    };
    let paint_bounds = Rc::clone(&bounds);
    let mut slider = div()
        .id("media-timeline")
        .h(px(20.0))
        .w_full()
        .child(
            canvas(
                |_, _, _| (),
                move |element_bounds, _, window, _| {
                    paint_bounds
                        .set((f32::from(element_bounds.left()), f32::from(element_bounds.size.width)));
                    paint_slider(element_bounds, fraction, track, fill_color, window);
                },
            )
            .size_full(),
        );
    if enabled {
        slider = slider
            .cursor_pointer()
            .on_click(cx.listener(move |view, event: &ClickEvent, _, cx| {
                cx.stop_propagation();
                let (left, width) = bounds.get();
                if width > 0.0 {
                    let fraction =
                        ((f32::from(event.position().x) - left) / width).clamp(0.0, 1.0);
                    view.media_seek_fraction(fraction, cx);
                }
            }));
    }
    slider.into_any_element()
}

fn paint_chevron(bounds: Bounds<Pixels>, left: bool, color: Rgba, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let left_px = f32::from(bounds.left());
    let top = f32::from(bounds.top());
    let thickness = px((width * 0.11).max(1.5));
    let (start_x, point_x) = if left {
        (left_px + width * 0.64, left_px + width * 0.34)
    } else {
        (left_px + width * 0.36, left_px + width * 0.66)
    };

    let mut path = PathBuilder::stroke(thickness);
    path.move_to(point(px(start_x), px(top + height * 0.22)));
    path.line_to(point(px(point_x), px(top + height * 0.5)));
    path.line_to(point(px(start_x), px(top + height * 0.78)));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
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

fn paint_play_pause(
    bounds: Bounds<Pixels>,
    playing: bool,
    color: Rgba,
    window: &mut Window,
) {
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
                    Bounds::new(point(px(x), px(bar_top)), size(px(bar_width), px(bar_height))),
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
    let height = 4.0;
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

    let knob = 10.0;
    let knob_x = f32::from(bounds.left()) + width * fraction.clamp(0.0, 1.0) - knob / 2.0;
    let knob_bounds = Bounds::new(
        point(px(knob_x), px(y - knob / 2.0)),
        size(px(knob), px(knob)),
    );
    window.paint_quad(fill(knob_bounds, fill_color).corner_radii(px(knob / 2.0)));
}
