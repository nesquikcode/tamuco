//! Memory page: automatic attachment download threshold presets and the
//! cached-file browser with its delete action.
//!
//! The cache browser is a server dropdown followed by a grid of thumbnails, so
//! a blob is recognised by its picture instead of its SHA-256. A tap opens a
//! large preview; the checkbox in the corner selects the blob for deletion.

use std::collections::HashSet;
use std::sync::Arc;

use gpui::{
    Context, Div, ElementId, Image, ObjectFit, PathBuilder, Rgba, Stateful, StyledImage, canvas,
    div, img, point, prelude::*, px,
};

use crate::client::config::ClientConfig;
use crate::client::display::format_size;
use crate::client::frames::main::MainView;
use crate::client::net::{CacheAnalysis, CacheGroup, CacheKind, CachedBlob, NetGlobal, NetState};
use crate::client::theme::Theme;
use crate::client::thumbnail;

/// Read-only view of the cache browser state owned by [`MainView`].
#[derive(Clone, Copy)]
pub struct CacheView<'a> {
    /// Selected server, by [`CacheGroup::key`]; `None` picks the first group.
    pub server: Option<&'a str>,
    /// Kind filter; `None` shows every kind.
    pub kind: Option<CacheKind>,
    /// True while the server dropdown list is expanded.
    pub menu_open: bool,
    /// Digest shown in the large preview.
    pub preview: Option<&'a str>,
    pub selected: &'a HashSet<String>,
    /// Number of tiles the current page may show.
    pub limit: usize,
}

/// Edge of one square tile in the cache grid.
const TILE: f32 = 88.0;

/// Tiles rendered per page. The shared thumbnail cache holds 64 entries, so a
/// page smaller than that is painted from the cache without evicting itself.
pub const CACHE_PAGE: usize = 48;

/// Missing thumbnails requested per frame. Decoding is spread over the poll
/// ticks instead of queueing the whole page at once.
const DECODE_BUDGET: usize = 6;

pub(super) fn memory_body(
    config: &ClientConfig,
    theme: &Theme,
    error: Option<&str>,
    cache: CacheView<'_>,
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
        .child(cache_section(theme, analysis, cache, cx));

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
    cache: CacheView<'_>,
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

    let summary = if cache.selected.is_empty() {
        format!("{} on disk", format_size(analysis.total_size))
    } else {
        let total_files = analysis.hashes().len();
        format!(
            "{} on disk · {} of {} files selected ({})",
            format_size(analysis.total_size),
            cache.selected.len().min(total_files),
            total_files,
            format_size(analysis.selected_size(cache.selected))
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
                !cache.selected.is_empty(),
                cache.selected.len(),
                cx,
            )),
    );

    // The remembered server may have disappeared with its last blob; falling
    // back to the first group keeps the browser usable after a delete.
    let group = cache
        .server
        .and_then(|key| analysis.groups.iter().find(|group| group.key() == key))
        .unwrap_or(&analysis.groups[0]);

    section = section
        .child(server_selector(theme, &analysis, group, cache, cx))
        .child(kind_filter(theme, group, cache, cx));

    let visible = group
        .blobs
        .iter()
        .filter(|blob| cache.kind.is_none_or(|kind| blob.kind == kind))
        .collect::<Vec<_>>();

    if visible.is_empty() {
        return section.child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("No files of this type."),
        );
    }

    let net = cx.global::<NetGlobal>().net.clone();
    let visible_hashes = visible
        .iter()
        .map(|blob| blob.sha256.clone())
        .collect::<Vec<_>>();
    let state = check_state(&visible_hashes, cache.selected);
    let hashes_for_check = visible_hashes.clone();

    section = section.child(
        div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .id("cache-select-visible")
                    .p(px(2.0))
                    .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                        view.toggle_cache_selection(hashes_for_check.clone(), cx);
                    }))
                    .child(checkbox(theme, state)),
            )
            .child(
                div()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_muted.rgba())
                    .child(format!(
                        "Select all · {} files · {}",
                        visible.len(),
                        format_size(visible.iter().map(|blob| blob.size).sum())
                    )),
            ),
    );

    if let Some(blob) = cache
        .preview
        .and_then(|sha256| visible.iter().copied().find(|blob| blob.sha256 == sha256))
    {
        section = section.child(preview_card(theme, &net, blob, cx));
    }

    let page_end = visible.len().min(cache.limit.max(1));
    let mut grid = div().flex().flex_wrap().gap(px(6.0));
    let mut budget = DECODE_BUDGET;
    for blob in &visible[..page_end] {
        // Request only a few missing thumbnails per frame; the poll repaint
        // advances the window as decodes finish.
        let image = if thumbnail::has_chat_image(&blob.sha256) {
            blob_image(&net, blob)
        } else if budget > 0 {
            budget -= 1;
            blob_image(&net, blob)
        } else {
            None
        };
        grid = grid.child(tile(theme, blob, image, cache, cx));
    }
    section = section.child(grid);

    if page_end < visible.len() {
        let remaining = visible.len() - page_end;
        section = section.child(
            div()
                .flex()
                .items_center()
                .gap(px(theme.metrics.small_spacing))
                .child(
                    div()
                        .id("cache-show-more")
                        .px(px(theme.metrics.small_spacing))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(theme.colors.input.rgba())
                        .hover(|style| style.bg(theme.colors.hover.rgba()))
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _: &gpui::ClickEvent, _window, cx| {
                            view.show_more_cache(cx);
                        }))
                        .child(
                            div()
                                .text_size(px(theme.metrics.small_font_size))
                                .text_color(theme.colors.text_primary.rgba())
                                .child("Show more"),
                        ),
                )
                .child(
                    div()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_muted.rgba())
                        .child(format!(
                            "{page_end} of {} shown · {remaining} more",
                            visible.len()
                        )),
                ),
        );
    }

    section
}

fn server_selector(
    theme: &Theme,
    analysis: &CacheAnalysis,
    group: &CacheGroup,
    cache: CacheView<'_>,
    cx: &mut Context<MainView>,
) -> Div {
    let header = div()
        .id("cache-server-selector")
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        .px(px(theme.metrics.small_spacing))
        .py(px(6.0))
        .rounded(px(6.0))
        .bg(theme.colors.input.rgba())
        .hover(|style| style.bg(theme.colors.hover.rgba()))
        .cursor_pointer()
        .on_click(cx.listener(|view, _: &gpui::ClickEvent, _window, cx| {
            view.toggle_cache_menu(cx);
        }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(theme.metrics.font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(group.label.clone()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child(format!(
                    "{} files · {}",
                    group.blobs.len(),
                    format_size(group.total_size())
                )),
        )
        .child(chevron(theme, cache.menu_open));

    let mut block = div().flex().flex_col().gap(px(4.0)).child(header);
    if cache.menu_open {
        let current = group.key();
        let mut list = div()
            .flex()
            .flex_col()
            .rounded(px(6.0))
            .border_1()
            .border_color(theme.colors.divider.rgba())
            .bg(theme.colors.input.rgba())
            .overflow_hidden();
        for entry in &analysis.groups {
            let key = entry.key();
            let chosen = key == current;
            let listener_key = key.clone();
            let row = div()
                .id(ElementId::Name(format!("cache-server-{key}").into()))
                .flex()
                .items_center()
                .gap(px(6.0))
                .px(px(theme.metrics.small_spacing))
                .py(px(6.0))
                .when(chosen, |row| row.bg(theme.colors.selected.rgba()))
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .cursor_pointer()
                .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                    view.select_cache_server(listener_key.clone(), cx);
                }))
                .child(div().w(px(12.0)).child(if chosen {
                    mark(theme.colors.accent.rgba(), true).into_any_element()
                } else {
                    div().into_any_element()
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child(entry.label.clone()),
                )
                .child(size_label(theme, entry.total_size()));
            list = list.child(row);
        }
        block = block.child(list);
    }
    block
}

fn kind_filter(
    theme: &Theme,
    group: &CacheGroup,
    cache: CacheView<'_>,
    cx: &mut Context<MainView>,
) -> Div {
    let mut row = div().flex().flex_wrap().gap(px(4.0));
    let filters = std::iter::once(None).chain(CacheKind::ALL.map(Some));
    for filter in filters {
        let letfilter = filter;
        let active = cache.kind == filter;
        let count = match filter {
            None => group.blobs.len(),
            Some(kind) => group.blobs_of(kind).count(),
        };
        if count == 0 {
            continue;
        }
        let label = match filter {
            None => "All".to_string(),
            Some(kind) => kind.label().to_string(),
        };
        let bg = if active {
            theme.colors.accent.rgba()
        } else {
            theme.colors.input.rgba()
        };
        let hover = if active {
            theme.colors.accent_hover.rgba()
        } else {
            theme.colors.hover.rgba()
        };
        row = row.child(
            div()
                .id(ElementId::Name(
                    format!(
                        "cache-filter-{}",
                        filter.map(CacheKind::label).unwrap_or("all")
                    )
                    .into(),
                ))
                .flex()
                .items_center()
                .gap(px(4.0))
                .px(px(theme.metrics.small_spacing))
                .py(px(3.0))
                .rounded(px(5.0))
                .bg(bg)
                .hover(move |style| style.bg(hover))
                .cursor_pointer()
                .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                    view.set_cache_kind(letfilter, cx);
                }))
                .child(
                    div()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_muted.rgba())
                        .child(count.to_string()),
                ),
        );
    }
    row
}

fn preview_card(
    theme: &Theme,
    net: &NetState,
    blob: &CachedBlob,
    cx: &mut Context<MainView>,
) -> Div {
    let image = blob_image(net, blob);
    let mut body = div()
        .h(px(240.0))
        .w_full()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .overflow_hidden()
        .bg(gpui::black());
    if let Some(image) = image {
        body = body.child(img(image).object_fit(ObjectFit::Contain).size_full());
    } else {
        body = body
            .text_size(px(theme.metrics.title_font_size))
            .text_color(theme.colors.text_secondary.rgba())
            .child(thumbnail::extension_label(&blob.name));
    }

    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child(blob.name.clone()),
                )
                .child(size_label(theme, blob.size))
                .child(
                    div()
                        .id("cache-preview-close")
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .bg(theme.colors.input.rgba())
                        .hover(|style| style.bg(theme.colors.hover.rgba()))
                        .cursor_pointer()
                        .on_click(cx.listener(|view, _: &gpui::ClickEvent, _window, cx| {
                            view.close_cache_preview(cx);
                        }))
                        .child(
                            div()
                                .text_size(px(theme.metrics.small_font_size))
                                .text_color(theme.colors.text_secondary.rgba())
                                .child("Close"),
                        ),
                ),
        )
        .child(body)
}

fn tile(
    theme: &Theme,
    blob: &CachedBlob,
    image: Option<Arc<Image>>,
    cache: CacheView<'_>,
    cx: &mut Context<MainView>,
) -> Stateful<Div> {
    let checked = cache.selected.contains(&blob.sha256);
    let previewed = cache.preview == Some(blob.sha256.as_str());
    let sha_for_open = blob.sha256.clone();
    let sha_for_check = blob.sha256.clone();
    let id = ElementId::Name(format!("cache-tile-{}", blob.sha256).into());
    let border = if checked || previewed {
        theme.colors.accent.rgba()
    } else {
        theme.colors.divider.rgba()
    };

    let mut tile = div()
        .id(id)
        .relative()
        .size(px(TILE))
        .rounded(px(6.0))
        .border_2()
        .border_color(border)
        .overflow_hidden()
        .bg(theme.colors.input.rgba())
        .cursor_pointer()
        .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
            view.open_cache_preview(sha_for_open.clone(), cx);
        }));

    if let Some(image) = image {
        tile = tile.child(img(image).object_fit(ObjectFit::Cover).size_full());
    } else {
        tile = tile.flex().items_center().justify_center().child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .child(thumbnail::extension_label(&blob.name)),
        );
    }

    let state = if checked {
        CheckState::On
    } else {
        CheckState::Off
    };
    tile.child(
        div()
            .id(ElementId::Name(
                format!("cache-check-{}", blob.sha256).into(),
            ))
            .absolute()
            .top(px(5.0))
            .left(px(5.0))
            .p(px(2.0))
            .rounded(px(5.0))
            .bg(with_alpha(gpui::black().into(), 0.45))
            .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                cx.stop_propagation();
                view.toggle_cache_selection(vec![sha_for_check.clone()], cx);
            }))
            .child(checkbox(theme, state)),
    )
    .child(
        div()
            .absolute()
            .right(px(4.0))
            .bottom(px(4.0))
            .px(px(3.0))
            .py(px(1.0))
            .rounded(px(3.0))
            .bg(with_alpha(gpui::black().into(), 0.62))
            .text_size(px(9.0))
            .text_color(gpui::white())
            .child(format_size(blob.size)),
    )
}

/// Cached thumbnail of a blob, shared with the chat viewer's decode pool.
fn blob_image(net: &NetState, blob: &CachedBlob) -> Option<Arc<Image>> {
    let path = net.cached_file(&blob.sha256)?;
    match blob.kind {
        CacheKind::Image => thumbnail::chat_image(&blob.sha256, &path),
        CacheKind::Video => thumbnail::video_chat_image(&blob.sha256, &path),
        CacheKind::Audio | CacheKind::File => None,
    }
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
        .rounded(px(6.0))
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

/// Checkbox state of one selection group: all, some or none checked.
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
        .size(px(20.0))
        .flex_shrink_0()
        .rounded(px(5.0))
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

/// Hand-drawn tick (or a dash for a partially selected group).
fn mark(color: Rgba, tick: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            let left = f32::from(bounds.left());
            let top = f32::from(bounds.top());
            let thickness = px((width * 0.20).max(1.2));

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
    .size(px(12.0))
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

fn with_alpha(mut color: Rgba, alpha: f32) -> Rgba {
    color.a = alpha;
    color
}
