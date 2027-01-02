//! Memory page: automatic attachment download threshold presets and the
//! cached-file browser with its delete action.
//!
//! The cache browser is a server dropdown followed by a grid of thumbnails, so
//! a blob is recognised by its picture instead of its SHA-256. A tap opens a
//! large preview; the checkbox in the corner selects the blob for deletion.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Context, Div, ElementId, Image, IntoElement, ObjectFit, Stateful, StyledImage, div, img,
    prelude::*, px,
};

use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::config::ClientConfig;
use crate::client::display::format_size;
use crate::client::frames::main::MainView;
use crate::client::net::{CacheAnalysis, CacheGroup, CacheKind, CachedBlob, NetGlobal, NetState};
use crate::client::theme::Theme;
use crate::client::thumbnail;
use crate::client::widgets::icons::{Icon, icon};
use crate::client::widgets::kit::{Button, ButtonSize, ButtonVariant, Chip, KitStyle, ListRow};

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

/// Reveal of the cache-server dropdown: a short fade with a small slide,
/// matching the modal appear curve.
const CACHE_MENU_ANIM: AnimationSpec =
    AnimationSpec::new(Duration::from_millis(140), Easing::EaseOutCubic);
/// Vertical offset of the dropdown while it opens or closes.
const CACHE_MENU_SLIDE: f32 = 6.0;

thread_local! {
    /// Open/close progress of the cache-server dropdown (`0` collapsed, `1`
    /// expanded). The tween lives beside the widget that paints it because the
    /// `cache_menu_open` flag is owned by `MainView` but reaches this module
    /// only as a `CacheView` snapshot, and the settings page shell has no
    /// progress parameter. `MainView::render` retargets it once per frame via
    /// [`sync_cache_menu_anim`] and samples it through [`cache_menu_progress`].
    static CACHE_MENU_TWEEN: RefCell<Tween> = RefCell::new(Tween::new(0.0));
}

/// Retargets the dropdown reveal tween for this frame. `open` is the requested
/// state (`cache_menu_open` while the Memory page is on screen); callers pass
/// `false` once the page is hidden so the next open starts from rest.
pub fn sync_cache_menu_anim(open: bool, now: Instant) {
    CACHE_MENU_TWEEN.with(|slot| {
        let target = if open { 1.0 } else { 0.0 };
        let mut tween = slot.borrow_mut();
        if (tween.target() - target).abs() > f32::EPSILON {
            tween.animate_to_with(target, now, CACHE_MENU_ANIM);
        }
    });
}

/// Whether the dropdown reveal tween is still moving.
pub fn cache_menu_animating(now: Instant) -> bool {
    CACHE_MENU_TWEEN.with(|slot| slot.borrow().is_animating(now))
}

/// Current reveal progress of the dropdown (`0..=1`).
fn cache_menu_progress(now: Instant) -> f32 {
    CACHE_MENU_TWEEN.with(|slot| slot.borrow().value(now).clamp(0.0, 1.0))
}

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
    let kit = KitStyle::from_theme(theme);

    let mut presets = div().flex().flex_wrap().gap(px(kit.small_spacing));

    for mb in PRESETS {
        let selected_preset = current == mb;
        presets = presets.child(
            Chip::with_kit(
                ("auto-download-preset", mb as usize),
                kit,
                if mb == 0 {
                    "Off".to_string()
                } else {
                    format!("{mb} MB")
                },
            )
            .selected(selected_preset)
            .on_click(cx.listener(move |view, _: &gpui::ClickEvent, window, cx| {
                view.set_auto_download_max_mb(mb, window, cx);
            })),
        );
    }

    let analysis = cx.global::<NetGlobal>().net.cache_analysis();
    let body = div()
        .flex()
        .flex_col()
        .gap(px(kit.small_spacing))
        .child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_secondary)
                .child("Automatic downloads"),
        )
        .child(presets)
        .child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_muted)
                .child(
                    "Attachments up to this size download in the background. \
                     Off downloads nothing until you tap it.",
                ),
        )
        .child(cache_section(kit, analysis, cache, cx));

    match error {
        Some(error) => body.child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.danger)
                .child(error.to_string()),
        ),
        None => body,
    }
}

fn cache_section(
    kit: KitStyle,
    analysis: Option<Arc<CacheAnalysis>>,
    cache: CacheView<'_>,
    cx: &mut Context<MainView>,
) -> Div {
    let mut section = div().flex().flex_col().gap(px(kit.small_spacing)).child(
        div()
            .text_size(px(kit.small_font_size))
            .text_color(kit.text_secondary)
            .child("Cached files"),
    );

    let Some(analysis) = analysis else {
        return section.child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_muted)
                .child("Scanning the cache…"),
        );
    };
    if analysis.is_empty() {
        return section.child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_muted)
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
            .gap(px(kit.small_spacing))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(kit.small_font_size))
                    .text_color(kit.text_muted)
                    .child(summary),
            )
            .child(delete_button(
                kit,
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
        .child(server_selector(kit, &analysis, group, cache, cx))
        .child(kind_filter(kit, group, cache, cx));

    let visible = group
        .blobs
        .iter()
        .filter(|blob| cache.kind.is_none_or(|kind| blob.kind == kind))
        .collect::<Vec<_>>();

    if visible.is_empty() {
        return section.child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_muted)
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
                    .child(checkbox(kit, state)),
            )
            .child(
                div()
                    .text_size(px(kit.small_font_size))
                    .text_color(kit.text_muted)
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
        section = section.child(preview_card(kit, &net, blob, cx));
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
        grid = grid.child(tile(kit, blob, image, cache, cx));
    }
    section = section.child(grid);

    if page_end < visible.len() {
        let remaining = visible.len() - page_end;
        section = section.child(
            div()
                .flex()
                .items_center()
                .gap(px(kit.small_spacing))
                .child(
                    Button::from_kit_variant(
                        "cache-show-more",
                        kit,
                        "Show more",
                        ButtonVariant::Secondary,
                    )
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(
                        |view, _: &gpui::ClickEvent, _window, cx| {
                            view.show_more_cache(cx);
                        },
                    )),
                )
                .child(
                    div()
                        .text_size(px(kit.small_font_size))
                        .text_color(kit.text_muted)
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
    kit: KitStyle,
    analysis: &CacheAnalysis,
    group: &CacheGroup,
    cache: CacheView<'_>,
    cx: &mut Context<MainView>,
) -> Div {
    let header = div()
        .id("cache-server-selector")
        .flex()
        .items_center()
        .gap(px(kit.small_spacing))
        .px(px(kit.small_spacing))
        .py(px(6.0))
        .rounded(px(kit.radius))
        .bg(kit.input)
        .hover(move |style| style.bg(kit.hover))
        .cursor_pointer()
        .on_click(cx.listener(|view, _: &gpui::ClickEvent, _window, cx| {
            view.toggle_cache_menu(cx);
        }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(kit.font_size))
                .text_color(kit.text_primary)
                .child(group.label.clone()),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_muted)
                .child(format!(
                    "{} files · {}",
                    group.blobs.len(),
                    format_size(group.total_size())
                )),
        )
        .child(chevron(kit, cache.menu_open));

    let mut block = div().flex().flex_col().gap(px(4.0)).child(header);
    // The dropdown stays mounted while its reveal tween fades out, so closing
    // it is a fade + slide instead of a jump. Opacity and a few px offset
    // only; the rows keep their layout (no size tween).
    let progress = cache_menu_progress(Instant::now());
    if cache.menu_open || progress > 0.001 {
        let current = group.key();
        let mut list = div()
            .flex()
            .flex_col()
            .p(px(2.0))
            .rounded(px(kit.radius))
            .border_1()
            .border_color(kit.border)
            .bg(kit.input)
            .opacity(progress)
            .mt(px((1.0 - progress) * CACHE_MENU_SLIDE))
            .overflow_hidden();
        for entry in &analysis.groups {
            let key = entry.key();
            let chosen = key == current;
            let listener_key = key.clone();
            let list_row = ListRow::with_kit(
                ElementId::Name(format!("cache-server-{key}").into()),
                kit,
                entry.label.clone(),
            )
            .leading(div().w(px(12.0)).child(if chosen {
                mark(kit.on_accent, true).into_any_element()
            } else {
                div().into_any_element()
            }))
            .trailing(size_label(kit, entry.total_size()))
            .selected(chosen)
            .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                view.select_cache_server(listener_key.clone(), cx);
            }));
            list = list.child(list_row);
        }
        block = block.child(list);
    }
    block
}

fn kind_filter(
    kit: KitStyle,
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
        row = row.child(
            Chip::with_kit(
                ElementId::Name(
                    format!(
                        "cache-filter-{}",
                        filter.map(CacheKind::label).unwrap_or("all")
                    )
                    .into(),
                ),
                kit,
                format!("{label} {count}"),
            )
            .selected(active)
            .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                view.set_cache_kind(letfilter, cx);
            })),
        );
    }
    row
}

fn preview_card(
    kit: KitStyle,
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
        .rounded(px(kit.radius))
        .overflow_hidden()
        .bg(kit.overlay);
    if let Some(image) = image {
        body = body.child(img(image).object_fit(ObjectFit::Contain).size_full());
    } else {
        body = body
            .text_size(px(kit.title_font_size))
            .text_color(kit.text_secondary)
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
                        .text_size(px(kit.small_font_size))
                        .text_color(kit.text_primary)
                        .child(blob.name.clone()),
                )
                .child(size_label(kit, blob.size))
                .child(
                    Button::from_kit_variant(
                        "cache-preview-close",
                        kit,
                        "Close",
                        ButtonVariant::Secondary,
                    )
                    .size(ButtonSize::Sm)
                    .on_click(cx.listener(
                        |view, _: &gpui::ClickEvent, _window, cx| {
                            view.close_cache_preview(cx);
                        },
                    )),
                ),
        )
        .child(body)
}

fn tile(
    kit: KitStyle,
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
        kit.accent
    } else {
        kit.border
    };

    let mut tile = div()
        .id(id)
        .relative()
        .size(px(TILE))
        .rounded(px(kit.radius))
        .border_2()
        .border_color(border)
        .overflow_hidden()
        .bg(kit.input)
        .cursor_pointer()
        .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
            view.open_cache_preview(sha_for_open.clone(), cx);
        }));

    if let Some(image) = image {
        tile = tile.child(img(image).object_fit(ObjectFit::Cover).size_full());
    } else {
        tile = tile.flex().items_center().justify_center().child(
            div()
                .text_size(px(kit.small_font_size))
                .text_color(kit.text_secondary)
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
            .rounded(px(kit.control_radius))
            .bg(kit.overlay)
            .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _window, cx| {
                cx.stop_propagation();
                view.toggle_cache_selection(vec![sha_for_check.clone()], cx);
            }))
            .child(checkbox(kit, state)),
    )
    .child(
        div()
            .absolute()
            .right(px(4.0))
            .bottom(px(4.0))
            .px(px(3.0))
            .py(px(1.0))
            .rounded(px(3.0))
            .bg(kit.overlay)
            .text_size(px(9.0))
            .text_color(kit.text_primary)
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

fn size_label(kit: KitStyle, bytes: u64) -> Div {
    div()
        .flex_shrink_0()
        .text_size(px(kit.small_font_size))
        .text_color(kit.text_muted)
        .child(format_size(bytes))
}

fn delete_button(kit: KitStyle, enabled: bool, count: usize, cx: &mut Context<MainView>) -> Button {
    Button::from_kit_variant(
        "cache-delete",
        kit,
        if count == 0 {
            "Delete".to_string()
        } else {
            format!("Delete ({count})")
        },
        ButtonVariant::Danger,
    )
    .size(ButtonSize::Sm)
    .disabled(!enabled)
    .on_click(cx.listener(MainView::delete_cache_selection))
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

fn checkbox(kit: KitStyle, state: CheckState) -> Div {
    let border = if state == CheckState::Off {
        kit.border
    } else {
        kit.accent
    };
    let background = if state == CheckState::Off {
        kit.input
    } else {
        kit.accent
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
    checkbox = match state {
        CheckState::Off => checkbox,
        CheckState::On => checkbox.child(mark(kit.on_accent, true)),
        CheckState::Partial => checkbox.child(mark(kit.on_accent, false)),
    };
    checkbox
}

/// Selection mark: a tick, or a dash for a partially selected group.
fn mark(color: gpui::Rgba, tick: bool) -> impl IntoElement {
    icon(if tick { Icon::Check } else { Icon::Minus }, color, 12.0)
}

fn chevron(kit: KitStyle, open: bool) -> impl IntoElement {
    icon(
        if open {
            Icon::ChevronDown
        } else {
            Icon::ChevronRight
        },
        kit.text_muted,
        10.0,
    )
}
