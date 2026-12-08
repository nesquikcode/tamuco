//! Memory page: automatic attachment download threshold presets and the
//! cached-file hierarchy with its delete action.

use std::collections::HashSet;
use std::sync::Arc;

use gpui::{
    Context, Div, ElementId, PathBuilder, Rgba, Stateful, canvas, div, point, prelude::*, px,
};

use crate::client::config::ClientConfig;
use crate::client::display::format_size;
use crate::client::frames::main::MainView;
use crate::client::net::{CacheAnalysis, CacheGroup, CacheKind, CachedBlob, NetGlobal};
use crate::client::theme::Theme;

pub(super) fn memory_body(
    config: &ClientConfig,
    theme: &Theme,
    error: Option<&str>,
    expanded: &HashSet<String>,
    selected: &HashSet<String>,
    cx: &mut Context<MainView>,
) -> Div {
    const PRESETS: [u32; 7] = [0, 1, 5, 10, 25, 50, 100];
    let current = config.memory.auto_download_max_mb;

    let mut presets = div()
        .flex()
        .flex_wrap()
        .gap(px(theme.metrics.small_spacing));

    for mb in PRESETS {
        let selected_preset = current == mb;
        let bg = if selected_preset {
            theme.colors.accent.rgba()
        } else {
            theme.colors.input.rgba()
        };
        let hover = if selected_preset {
            theme.colors.accent_hover.rgba()
        } else {
            theme.colors.hover.rgba()
        };
        presets = presets.child(
            div()
                .id(("auto-download-preset", mb as usize))
                .px(px(theme.metrics.spacing))
                .py(px(5.0))
                .rounded(px(4.0))
                .bg(bg)
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .hover(move |style| style.bg(hover))
                .on_click(cx.listener(move |view, _: &gpui::ClickEvent, window, cx| {
                    view.set_auto_download_max_mb(mb, window, cx);
                }))
                .child(if mb == 0 {
                    "Off".to_string()
                } else {
                    format!("{mb} MB")
                }),
        );
    }

    let analysis = cx.global::<NetGlobal>().net.cache_analysis();
    let body = div()
        .flex()
        .flex_col()
        .gap(px(theme.metrics.small_spacing))
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child("Automatic downloads"),
        )
        .child(presets)
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child(
                    "Attachments up to this size download in the background. \
                     Off downloads nothing until you tap it.",
                ),
        )
        .child(cache_section(theme, analysis, expanded, selected, cx));

    match error {
        Some(error) => body.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.danger.rgba())
                .child(error.to_string()),
        ),
        None => body,
    }
}

fn cache_section(
    theme: &Theme,
    analysis: Option<Arc<CacheAnalysis>>,
    expanded: &HashSet<String>,
    selected: &HashSet<String>,
    cx: &mut Context<MainView>,
) -> Div {
    let mut section = div()
        .flex()
        .flex_col()
        .gap(px(theme.metrics.small_spacing))
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child("Cached files"),
        );

    let Some(analysis) = analysis else {
        return section.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("Scanning the cache…"),
        );
    };
    if analysis.is_empty() {
        return section.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("No cached files."),
        );
    }

    let summary = if selected.is_empty() {
        format!("{} on disk", format_size(analysis.total_size))
    } else {
        let total_files = analysis.hashes().len();
        format!(
            "{} on disk · {} of {} files selected ({})",
            format_size(analysis.total_size),
            selected.len().min(total_files),
            total_files,
            format_size(analysis.selected_size(selected))
        )
    };
    section = section.child(
        div()
            .flex()
            .items_center()
            .gap(px(theme.metrics.small_spacing))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_muted.rgba())
                    .child(summary),
            )
            .child(delete_button(
                theme,
                !selected.is_empty(),
                selected.len(),
                cx,
            )),
    );

    for group in &analysis.groups {
        section = section.child(server_node(theme, group, expanded, selected, cx));
    }
    section
}

fn server_node(
    theme: &Theme,
    group: &CacheGroup,
    expanded: &HashSet<String>,
    selected: &HashSet<String>,
    cx: &mut Context<MainView>,
) -> Div {
    let group_key = group.key();
    let open = expanded.contains(&group_key);
    let hashes = group_hashes(group);
    let hashes_for_check = hashes.clone();
    let key_for_toggle = group_key.clone();
    let row_id = ElementId::Name(format!("cache-toggle-{group_key}").into());
    let checkbox_id = ElementId::Name(format!("cache-check-{group_key}").into());

    let row = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .py(px(3.0))
        .child(
            div()
                .id(checkbox_id)
                .flex_shrink_0()
                .p(px(3.0))
                .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                    view.toggle_cache_selection(hashes_for_check.clone(), cx);
                }))
                .child(checkbox(theme, check_state(&hashes, selected))),
        )
        .child(
            div()
                .id(row_id)
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .items_center()
                .gap(px(4.0))
                .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                    view.toggle_cache_node(key_for_toggle.clone(), cx);
                }))
                .child(chevron(theme, open))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child(group.label.clone()),
                )
                .child(size_label(theme, group.total_size())),
        );

    let mut node = div().flex().flex_col().child(row);
    if open {
        for kind in CacheKind::ALL {
            let blobs = group.blobs_of(kind).collect::<Vec<_>>();
            if blobs.is_empty() {
                continue;
            }
            node = node.child(kind_node(
                theme, group, kind, &blobs, expanded, selected, cx,
            ));
        }
    }
    node
}

fn kind_node(
    theme: &Theme,
    group: &CacheGroup,
    kind: CacheKind,
    blobs: &[&CachedBlob],
    expanded: &HashSet<String>,
    selected: &HashSet<String>,
    cx: &mut Context<MainView>,
) -> Div {
    let group_key = group.key();
    let key = format!("{group_key}:{}", kind.label());
    let open = expanded.contains(&key);
    let hashes = blobs
        .iter()
        .map(|blob| blob.sha256.clone())
        .collect::<Vec<_>>();
    let hashes_for_check = hashes.clone();
    let key_for_toggle = key.clone();
    let row_id = ElementId::Name(format!("cache-toggle-{key}").into());
    let checkbox_id = ElementId::Name(format!("cache-check-{key}").into());
    let total = blobs.iter().map(|blob| blob.size).sum::<u64>();

    let row = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .py(px(2.0))
        .pl(px(18.0))
        .child(
            div()
                .id(checkbox_id)
                .flex_shrink_0()
                .p(px(3.0))
                .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                    view.toggle_cache_selection(hashes_for_check.clone(), cx);
                }))
                .child(checkbox(theme, check_state(&hashes, selected))),
        )
        .child(
            div()
                .id(row_id)
                .flex()
                .flex_1()
                .min_w(px(0.0))
                .items_center()
                .gap(px(4.0))
                .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                    view.toggle_cache_node(key_for_toggle.clone(), cx);
                }))
                .child(chevron(theme, open))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child(format!("{} ({})", kind.label(), blobs.len())),
                )
                .child(size_label(theme, total)),
        );

    let mut node = div().flex().flex_col().child(row);
    if open {
        for blob in blobs {
            node = node.child(file_node(theme, blob, selected, cx));
        }
    }
    node
}

fn file_node(
    theme: &Theme,
    blob: &CachedBlob,
    selected: &HashSet<String>,
    cx: &mut Context<MainView>,
) -> Stateful<Div> {
    let checked = selected.contains(&blob.sha256);
    let state = if checked {
        CheckState::On
    } else {
        CheckState::Off
    };
    let sha256 = blob.sha256.clone();
    let id = ElementId::Name(format!("cache-file-{}", blob.sha256).into());
    div()
        .id(id)
        .flex()
        .items_center()
        .gap(px(6.0))
        .py(px(2.0))
        .pl(px(38.0))
        .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
            view.toggle_cache_selection(vec![sha256.clone()], cx);
        }))
        .child(checkbox(theme, state))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child(blob.name.clone()),
        )
        .child(size_label(theme, blob.size))
}

fn group_hashes(group: &CacheGroup) -> Vec<String> {
    group.blobs.iter().map(|blob| blob.sha256.clone()).collect()
}

fn size_label(theme: &Theme, bytes: u64) -> Div {
    div()
        .flex_shrink_0()
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_muted.rgba())
        .child(format_size(bytes))
}

fn delete_button(
    theme: &Theme,
    enabled: bool,
    count: usize,
    cx: &mut Context<MainView>,
) -> Stateful<Div> {
    let bg = if enabled {
        theme.colors.danger.rgba()
    } else {
        theme.colors.input.rgba()
    };
    let hover = if enabled {
        theme.colors.danger.rgba()
    } else {
        theme.colors.input.rgba()
    };
    let color = if enabled {
        theme.colors.text_primary.rgba()
    } else {
        theme.colors.text_muted.rgba()
    };

    div()
        .id("cache-delete")
        .px(px(theme.metrics.spacing))
        .py(px(5.0))
        .rounded(px(4.0))
        .bg(bg)
        .text_size(px(theme.metrics.small_font_size))
        .text_color(color)
        .hover(move |style| style.bg(hover))
        .on_click(cx.listener(MainView::delete_cache_selection))
        .child(if count == 0 {
            "Delete".to_string()
        } else {
            format!("Delete ({count})")
        })
}

/// Checkbox state of one tree node: all, some or none of its files checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckState {
    Off,
    Partial,
    On,
}

fn check_state(hashes: &[String], selected: &HashSet<String>) -> CheckState {
    let checked = hashes
        .iter()
        .filter(|hash| selected.contains(*hash))
        .count();
    if checked == 0 {
        CheckState::Off
    } else if checked == hashes.len() {
        CheckState::On
    } else {
        CheckState::Partial
    }
}

fn checkbox(theme: &Theme, state: CheckState) -> Div {
    let border = if state == CheckState::Off {
        theme.colors.divider.rgba()
    } else {
        theme.colors.accent.rgba()
    };
    let background = if state == CheckState::Off {
        theme.colors.input.rgba()
    } else {
        theme.colors.accent.rgba()
    };
    let mut checkbox = div()
        .size(px(14.0))
        .flex_shrink_0()
        .rounded(px(3.0))
        .border_1()
        .border_color(border)
        .bg(background)
        .flex()
        .items_center()
        .justify_center();
    let color = theme.colors.text_primary.rgba();
    checkbox = match state {
        CheckState::Off => checkbox,
        CheckState::On => checkbox.child(mark(color, true)),
        CheckState::Partial => checkbox.child(mark(color, false)),
    };
    checkbox
}

/// Hand-drawn tick (or a dash for a partially selected node).
fn mark(color: Rgba, tick: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let left = f32::from(bounds.left());
            let top = f32::from(bounds.top());
            let thickness = px((width * 0.20).max(1.1));

            let mut path = PathBuilder::stroke(thickness);
            if tick {
                path.move_to(point(px(left + width * 0.18), px(top + height * 0.52)));
                path.line_to(point(px(left + width * 0.42), px(top + height * 0.78)));
                path.line_to(point(px(left + width * 0.84), px(top + height * 0.22)));
            } else {
                path.move_to(point(px(left + width * 0.22), px(top + height * 0.50)));
                path.line_to(point(px(left + width * 0.78), px(top + height * 0.50)));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(9.0))
}

fn chevron(theme: &Theme, open: bool) -> impl IntoElement {
    let color = theme.colors.text_muted.rgba();
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let left = f32::from(bounds.left());
            let top = f32::from(bounds.top());
            let thickness = px((width * 0.16).max(1.2));

            let mut path = PathBuilder::stroke(thickness);
            if open {
                path.move_to(point(px(left + width * 0.18), px(top + height * 0.36)));
                path.line_to(point(px(left + width * 0.50), px(top + height * 0.68)));
                path.line_to(point(px(left + width * 0.82), px(top + height * 0.36)));
            } else {
                path.move_to(point(px(left + width * 0.36), px(top + height * 0.18)));
                path.line_to(point(px(left + width * 0.68), px(top + height * 0.50)));
                path.line_to(point(px(left + width * 0.36), px(top + height * 0.82)));
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        },
    )
    .size(px(10.0))
}
