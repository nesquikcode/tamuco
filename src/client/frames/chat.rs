use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, Bounds, Context, Div, ElementId, Image, ListState, ObjectFit,
    PathBuilder, Pixels, Rgba, SharedString, StyledImage, WeakEntity, Window, canvas, div,
    ease_in_out, fill, img, list, point, prelude::*, px, size,
};
use sha2::Digest;
use uuid::Uuid;

use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::audio;
use crate::client::avatar;
use crate::client::display;
use crate::client::frames::chatlist;
use crate::client::frames::main::{
    EditTarget, MainView, field_activate, field_context, field_drag, view_listener,
};
use crate::client::net::{ChatHistoryStatus, NetState, PendingMessage};
use crate::client::theme::Theme;
use crate::client::thumbnail;
use crate::client::widgets::text_edit::TextCursor;
use crate::client::widgets::text_input::TextField;
use crate::protocol::chat::{Attachments, ClientChat, ClientMessage};

/// Upload progress fills towards the server-reported value smoothly instead of
/// jumping once per acknowledgement.
const UPLOAD_PROGRESS_DURATION: std::time::Duration = std::time::Duration::from_millis(420);

/// Side length of an attachment thumbnail in the message input.
const ATTACHMENT_THUMBNAIL_SIZE: f32 = 64.0;

/// Side length of a generic file thumbnail in the chat message list.
const FILE_THUMBNAIL_SIZE: f32 = 56.0;

/// Longest side of a photo or video thumbnail in the chat message list.
const MEDIA_THUMBNAIL_SIZE: f32 = 320.0;

/// Tallest a media tile may become relative to its width. A portrait photo is
/// widened to the shared bubble width (so it does not leave a gap), but very
/// tall screenshots stay narrower instead of making the bubble enormous.
const MEDIA_TILE_MAX_HEIGHT_RATIO: f32 = 2.0;

/// Fixed width of a generic file tile in the chat message list.
const FILE_TILE_WIDTH: f32 = 340.0;

/// Fixed width of an audio player tile in the chat message list.
const AUDIO_TILE_WIDTH: f32 = 360.0;

/// Shared slider geometry: `(left, width)` in window pixels, written by the
/// slider canvas during paint and read by its click handler.
pub type SliderBounds = Rc<Cell<(f32, f32)>>;

/// Snapshot of the chat audio player for the current frame.
#[derive(Clone, Debug)]
pub struct AudioUiState {
    pub server_index: usize,
    pub sha256: String,
    pub position: Duration,
    pub duration: Duration,
    pub playing: bool,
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
/// server has acknowledged. Returns `true` while any animation still needs
/// frames, so the view can request another one.
pub fn sync_upload_animations(
    attachments: &mut [PendingAttachment],
    server_index: usize,
    net: &NetState,
    now: Instant,
) {
    let spec = AnimationSpec::new(UPLOAD_PROGRESS_DURATION, Easing::Linear);

    for attachment in attachments {
        let target = if net.is_uploaded(server_index, &attachment.sha256) {
            1.0
        } else if net.upload_error(server_index, &attachment.sha256).is_some() {
            // Keep the ring where it stopped; the failure overlay replaces it.
            attachment.upload.target()
        } else {
            net.upload_progress(server_index, &attachment.sha256)
                .unwrap_or(0.0)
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

/// Active-chat frame: header, message list and the input row.
pub fn render(
    theme: &Theme,
    chat: &ClientChat,
    messages: &Arc<Vec<ClientMessage>>,
    pending: &[PendingMessage],
    history: &ChatHistoryStatus,
    list_state: &ListState,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    draft: &str,
    cursor: TextCursor,
    focused: bool,
    attachments: &[PendingAttachment],
    server_index: Option<usize>,
    own_uuid: Option<Uuid>,
    max_message_width: f32,
    media_max_width: f32,
    error: Option<&str>,
    net: &Arc<NetState>,
    mobile: bool,
    cx: &mut Context<MainView>,
) -> Div {
    let can_send = !draft.trim().is_empty() || !attachments.is_empty();
    // Android renders the default font size too large for chat bubbles, so the
    // message text is scaled down a little (but never below a readable floor).
    let message_font_size = if mobile {
        (theme.metrics.font_size * 0.85).max(14.0)
    } else {
        theme.metrics.font_size
    };

    div()
        .flex()
        .flex_col()
        .flex_1()
        .h_full()
        .min_w(px(0.0))
        .bg(theme.colors.chat.rgba())
        .child(header(theme, chat, net.as_ref(), mobile, cx))
        .child(message_list(
            theme,
            chat.uuid,
            messages,
            pending,
            history,
            list_state,
            server_index,
            own_uuid,
            max_message_width,
            media_max_width,
            message_font_size,
            audio_state,
            slider_bounds,
            net,
            cx.weak_entity(),
        ))
        .child(input_area(
            theme,
            draft,
            cursor,
            focused,
            attachments,
            server_index,
            can_send,
            error,
            net.as_ref(),
            cx,
        ))
}

/// Empty active-chat frame shown while no chat is selected.
pub fn render_empty(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .h_full()
        .min_w(px(0.0))
        .bg(theme.colors.chat.rgba())
        .child(
            div()
                .flex()
                .items_center()
                .h(px(theme.metrics.chat_header_height))
                .px(px(theme.metrics.spacing))
                .border_b_1()
                .border_color(theme.colors.divider.rgba())
                .text_color(theme.colors.text_secondary.rgba())
                .child("No chat selected"),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(theme.metrics.small_spacing))
                .child(
                    div()
                        .text_size(px(theme.metrics.title_font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child("Welcome to Tamuco"),
                )
                .child(
                    div()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_muted.rgba())
                        .child("Select a chat to start messaging"),
                ),
        )
}

fn header(
    theme: &Theme,
    chat: &ClientChat,
    net: &NetState,
    mobile: bool,
    cx: &mut Context<MainView>,
) -> Div {
    let header_height = (theme.metrics.chat_header_height - 3.0).max(24.0);
    let avatar_size = (header_height - 19.0).max(24.0);
    let members = chat.members.len();

    let mut header = div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(theme.metrics.spacing))
        .h(px(header_height))
        .px(px(theme.metrics.spacing))
        .border_b_1()
        .border_color(theme.colors.divider.rgba());

    if mobile {
        header = header.child(
            div()
                .id("chat-back")
                .flex()
                .items_center()
                .justify_center()
                .size(px(32.0))
                .flex_shrink_0()
                .rounded_full()
                .text_size(px(theme.metrics.title_font_size))
                .text_color(theme.colors.text_secondary.rgba())
                .cursor_pointer()
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .on_click(cx.listener(MainView::back_to_chat_list))
                .child("←"),
        );
    }

    header
        .child(chatlist::chat_avatar(chat, net, theme, avatar_size))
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
                        .text_size(px(theme.metrics.title_font_size))
                        .text_color(theme.colors.text_primary.rgba())
                        .child(chat.name.clone()),
                )
                .child(
                    div()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_muted.rgba())
                        .child(members_label(members)),
                ),
        )
}

fn message_list(
    theme: &Theme,
    chat_uuid: Uuid,
    messages: &Arc<Vec<ClientMessage>>,
    pending: &[PendingMessage],
    history: &ChatHistoryStatus,
    list_state: &ListState,
    server_index: Option<usize>,
    own_uuid: Option<Uuid>,
    max_message_width: f32,
    media_max_width: f32,
    message_font_size: f32,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    net: &Arc<NetState>,
    view: WeakEntity<MainView>,
) -> gpui::AnyElement {
    // The list owns the scroll container: only rows inside the viewport (plus
    // a small overdraw) are built and laid out, so a long history costs the
    // same per frame as a short one.
    let theme = theme.clone();
    let messages = messages.clone();
    let pending = pending.to_vec();
    let history = history.clone();
    let audio_state = audio_state.cloned();
    let slider_bounds = slider_bounds.clone();
    let net = net.clone();
    let gap = theme.metrics.small_spacing;
    let horizontal_padding = theme.metrics.spacing;
    let vertical_padding = theme.metrics.small_spacing;

    // Nothing to show yet: keep the plain centered hint (with the history
    // control, so a retry stays reachable) instead of an empty virtual list.
    if messages.is_empty() && pending.is_empty() {
        let text = if history.loading {
            "Загрузка истории…"
        } else if history.error.is_some() {
            "Не удалось загрузить историю"
        } else {
            "Пока нет сообщений"
        };
        return div()
            .id("message-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(vertical_padding))
            .px(px(horizontal_padding))
            .py(px(vertical_padding))
            .child(history_control(&theme, &history, &view))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_muted.rgba())
                    .child(text),
            )
            .into_any_element();
    }

    // Item 0 is the history control; the view's sync keeps that offset in
    // step with prepended pages.
    let last_index = messages.len().saturating_sub(1);
    let view = view.clone();
    list(list_state.clone(), move |ix, window, _cx| {
        let row = if ix == 0 {
            history_control(&theme, &history, &view).into_any_element()
        } else if ix <= messages.len() {
            let index = ix - 1;
            let message = &messages[index];
            let row = message_row(
                &theme,
                message,
                server_index,
                own_uuid,
                max_message_width,
                media_max_width,
                message_font_size,
                audio_state.as_ref(),
                &slider_bounds,
                net.as_ref(),
                &view,
                window,
            );
            // Only the newest received message fades in. Older rows keep their
            // plain element, so loading a page or opening a chat does not
            // animate the whole history at once. Own messages are skipped
            // while the outbox row is on screen to avoid a blink on echo.
            if index == last_index && own_uuid != Some(message.uuid) {
                fade_in_row(row, format!("message-{}-{}", chat_uuid, message.uuid))
                    .into_any_element()
            } else {
                row.into_any_element()
            }
        } else {
            let message = &pending[ix - 1 - messages.len()];
            fade_in_row(
                pending_row(
                    &theme,
                    message,
                    server_index,
                    max_message_width,
                    media_max_width,
                    message_font_size,
                    audio_state.as_ref(),
                    &slider_bounds,
                    net.as_ref(),
                    &view,
                    window,
                ),
                format!("pending-{}-{}", chat_uuid, message.client_msg_id),
            )
            .into_any_element()
        };

        // The list lays items out back to back; spacing lives on the wrapper
        // instead of a flex gap. `w_full` keeps the list row as wide as the
        // viewport so own messages still align to the right edge.
        div().w_full().pb(px(gap)).child(row).into_any_element()
    })
    .flex_1()
    .min_h(px(0.0))
    .px(px(horizontal_padding))
    .py(px(vertical_padding))
    .into_any_element()
}

/// Applies the shared message entrance animation: fade in and rise a few
/// pixels. The element ID keeps the animation from replaying on every frame.
fn fade_in_row(row: Div, id: String) -> impl IntoElement {
    row.with_animation(
        ElementId::Name(id.into()),
        Animation::new(Duration::from_millis(180)).with_easing(ease_in_out),
        |row, progress| row.opacity(progress).mt(px((1.0 - progress) * 8.0)),
    )
}

fn pending_row(
    theme: &Theme,
    message: &PendingMessage,
    server_index: Option<usize>,
    max_message_width: f32,
    media_max_width: f32,
    message_font_size: f32,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    net: &NetState,
    view: &WeakEntity<MainView>,
    window: &Window,
) -> Div {
    let mut bubble = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .max_w(px(max_message_width))
        .rounded(px(theme.metrics.corner_radius))
        .bg(theme.colors.message_own.rgba());

    let attachment_width = attachment_content_width(&message.attachments, media_max_width);
    let text_padding = (theme.metrics.spacing - 2.0).max(4.0);
    let text = message.content.text.trim();
    let text_width = if text.is_empty() {
        0.0
    } else {
        wrapped_text_width(
            window,
            text,
            message_font_size,
            (max_message_width - text_padding * 2.0).max(32.0),
        )
    };
    let bubble_width = (text_width + text_padding * 2.0).max(attachment_width + 4.0);
    if bubble_width > 1.0 {
        bubble = bubble.w(px((bubble_width + 1.0).ceil()));
    }

    if !text.is_empty() {
        bubble = bubble.child(
            div()
                .px(px(text_padding))
                .py(px((theme.metrics.small_spacing - 2.0).max(3.0)))
                .min_w(px(0.0))
                .text_size(px(message_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(text.to_string()),
        );
    }

    if !message.attachments.is_empty() {
        bubble = bubble.child(attachments_container(
            theme,
            &message.attachments,
            server_index,
            attachment_width,
            audio_state,
            slider_bounds,
            net,
            view,
        ));
    }

    bubble = bubble.child(
        div()
            .p(px(2.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(pending_spinner(
                theme,
                12.0,
                format!("pending-spinner-{}", message.client_msg_id),
            ))
            .child(
                div()
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_secondary.rgba())
                    .child("Отправка…"),
            ),
    );

    div()
        .flex()
        .flex_col()
        .w_full()
        .items_end()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child("Вы"),
        )
        .child(bubble)
}

/// Small rotating arc shown while a message waits for the server echo.
///
/// The rotation is driven by an animation with an fps cap rather than by
/// `request_animation_frame` on every paint: an unconfirmed message can stay in
/// the outbox for as long as the server is unreachable, and an uncapped
/// spinner would then repaint the whole view at the display refresh rate
/// forever.
fn pending_spinner(theme: &Theme, size: f32, id: String) -> impl IntoElement {
    let track = theme.colors.text_secondary.rgba();
    let spinner = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let phase = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| (elapsed.as_millis() % 800) as f32 / 800.0)
                .unwrap_or(0.0);
            paint_spinner(bounds, phase, track, window);
        },
    )
    .size(px(size));

    spinner.with_animation(
        ElementId::Name(id.into()),
        Animation::new(Duration::from_millis(800))
            .repeat()
            .with_max_fps(20.0),
        |spinner, _| spinner,
    )
}

fn paint_spinner(bounds: Bounds<Pixels>, phase: f32, color: Rgba, window: &mut Window) {
    let diameter = f32::from(bounds.size.width).min(f32::from(bounds.size.height));
    let thickness = 2.0;
    let radius = (diameter - thickness) / 2.0 - 1.0;
    if radius <= 0.0 {
        return;
    }

    let center = bounds.center();
    let center_x = f32::from(center.x);
    let center_y = f32::from(center.y);
    let radii = point(px(radius), px(radius));
    let start_angle = -std::f32::consts::FRAC_PI_2 + phase * std::f32::consts::TAU;
    let sweep = std::f32::consts::TAU * 0.35;
    let end_angle = start_angle + sweep;

    let mut builder = PathBuilder::stroke(px(thickness));
    builder.move_to(point(
        px(center_x + radius * start_angle.cos()),
        px(center_y + radius * start_angle.sin()),
    ));
    builder.arc_to(
        radii,
        px(0.0),
        false,
        true,
        point(
            px(center_x + radius * end_angle.cos()),
            px(center_y + radius * end_angle.sin()),
        ),
    );
    if let Ok(path) = builder.build() {
        window.paint_path(path, with_alpha(color, 0.9));
    }
}

fn history_control(theme: &Theme, history: &ChatHistoryStatus, view: &WeakEntity<MainView>) -> Div {
    let row = div()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(theme.metrics.small_spacing))
        .min_h(px(24.0))
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_muted.rgba());

    if history.loading {
        return row.child("Загрузка истории…");
    }
    if history.error.is_some() {
        return row.child("История не загрузилась").child(
            div()
                .id("history-retry")
                .px(px(8.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(theme.colors.input.rgba())
                .text_color(theme.colors.text_secondary.rgba())
                .cursor_pointer()
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .on_click(view_listener(view, |view, _: &gpui::ClickEvent, _, cx| {
                    view.retry_history(cx);
                }))
                .child("Повторить"),
        );
    }
    if history.has_more {
        return row.child(
            div()
                .id("history-older")
                .px(px(10.0))
                .py(px(3.0))
                .rounded(px(theme.metrics.corner_radius))
                .bg(theme.colors.input.rgba())
                .text_color(theme.colors.text_secondary.rgba())
                .cursor_pointer()
                .hover(|style| style.bg(theme.colors.hover.rgba()))
                .on_click(view_listener(view, |view, _: &gpui::ClickEvent, _, cx| {
                    view.load_older_history(cx);
                }))
                .child("Загрузить ещё"),
        );
    }
    if history.loaded {
        return row.child("Начало истории");
    }

    div().h(px(0.0))
}

fn message_row(
    theme: &Theme,
    message: &ClientMessage,
    server_index: Option<usize>,
    own_uuid: Option<Uuid>,
    max_message_width: f32,
    media_max_width: f32,
    message_font_size: f32,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    net: &NetState,
    view: &WeakEntity<MainView>,
    window: &Window,
) -> Div {
    let author = display::user_name(Some(&message.author.text), message.uuid);
    let own = own_uuid == Some(message.uuid);

    let mut bubble = div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .max_w(px(max_message_width))
        .rounded(px(theme.metrics.corner_radius))
        .bg(if own {
            theme.colors.message_own.rgba()
        } else {
            theme.colors.message_other.rgba()
        });

    // A wrapped paragraph always reports its wrap width, so laying the bubble
    // out from the text's intrinsic width gives every long message the full
    // bubble width and leaves a gap after the last short row. Measure the real
    // row widths instead and give the bubble exactly that width. Media tiles
    // share one content width and must not be squeezed by the text cap.
    let attachment_width = attachment_content_width(&message.attachments, media_max_width);
    let text_padding = (theme.metrics.spacing - 2.0).max(4.0);
    let text = message.content.text.trim();
    let text_width = if text.is_empty() {
        0.0
    } else {
        wrapped_text_width(
            window,
            text,
            message_font_size,
            (max_message_width - text_padding * 2.0).max(32.0),
        )
    };
    let bubble_width = (text_width + text_padding * 2.0).max(attachment_width + 4.0);
    if bubble_width > 1.0 {
        bubble = bubble.w(px((bubble_width + 1.0).ceil()));
    }

    if !text.is_empty() {
        bubble = bubble.child(
            div()
                .px(px(text_padding))
                .py(px((theme.metrics.small_spacing - 2.0).max(3.0)))
                .min_w(px(0.0))
                .text_size(px(message_font_size))
                .text_color(theme.colors.text_primary.rgba())
                .child(text.to_string()),
        );
    }

    if !message.attachments.is_empty() {
        bubble = bubble.child(attachments_container(
            theme,
            &message.attachments,
            server_index,
            attachment_width,
            audio_state,
            slider_bounds,
            net,
            view,
        ));
    }

    div()
        .flex()
        .flex_col()
        .w_full()
        .gap(px(2.0))
        .when(own, |row| row.items_end())
        .when(!own, |row| row.items_start())
        .child(
            div()
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child(author),
        )
        .child(bubble)
}

/// One 2 px inset around every attachment of a message. The inset and the gap
/// between tiles are the same size, so stacked images look evenly spaced and
/// match the distance to the bubble edge.
fn attachments_container(
    theme: &Theme,
    attachments: &[Attachments],
    server_index: Option<usize>,
    content_width: f32,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    net: &NetState,
    view: &WeakEntity<MainView>,
) -> Div {
    let mut container = div()
        .flex()
        .flex_col()
        .items_start()
        .p(px(2.0))
        .gap(px(2.0));

    for attachment in attachments {
        container = container.child(attachment_view(
            theme,
            attachment,
            server_index,
            content_width,
            audio_state,
            slider_bounds,
            net,
            view,
        ));
    }

    container
}

/// Width shared by every media tile of one message. The widest tile sets it,
/// narrower photos are scaled up to it instead of leaving a gap on the right.
fn attachment_content_width(attachments: &[Attachments], media_max_width: f32) -> f32 {
    attachments
        .iter()
        .map(|attachment| attachment_min_width(attachment, media_max_width))
        .fold(0.0_f32, f32::max)
}

/// Width of the widest visual row of `text` when wrapped to `max_width`.
///
/// `WrappedLineLayout` reports the wrap width for a wrapped paragraph, which
/// makes the bubble as wide as the available space even when every row is
/// short. The row ends are the glyph positions recorded at each wrap boundary,
/// the same values gpui uses for painting and hit testing.
fn wrapped_text_width(window: &Window, text: &str, font_size: f32, max_width: f32) -> f32 {
    if text.is_empty() || max_width <= 0.0 {
        return 0.0;
    }

    let font_size = px(font_size.max(1.0));
    let style = window.text_style();
    let run = style.to_run(text.len());
    let mut width = max_width;

    // Re-shaping at the measured width can break a row differently, so shrink
    // until the widest row stops moving. Widths never grow, so this converges.
    for _ in 0..4 {
        let Ok(lines) = window.text_system().shape_text(
            SharedString::from(text.to_string()),
            font_size,
            std::slice::from_ref(&run),
            Some(px(width)),
            None,
        ) else {
            return width;
        };

        let mut widest = 0.0_f32;
        for line in &lines {
            let runs = line.runs();
            let mut row_start = 0.0_f32;
            for boundary in line.wrap_boundaries() {
                let Some(run) = runs.get(boundary.run_ix) else {
                    continue;
                };
                let Some(glyph) = run.glyphs.get(boundary.glyph_ix) else {
                    continue;
                };
                let row_end = f32::from(glyph.position.x);
                widest = widest.max(row_end - row_start);
                row_start = row_end;
            }
            widest = widest.max(f32::from(line.unwrapped_layout.width) - row_start);
        }

        if widest <= 0.0 {
            return width;
        }
        if widest >= width - 0.5 {
            return width;
        }
        width = widest;
    }

    width
}

fn attachment_min_width(attachment: &Attachments, max_media_width: f32) -> f32 {
    match attachment {
        Attachments::Photo { width, height, .. }
        | Attachments::PhotoFile { width, height, .. }
        | Attachments::Video { width, height, .. } => {
            media_dimensions(*width, *height, max_media_width).0
        }
        Attachments::Audio { .. } => AUDIO_TILE_WIDTH.min(max_media_width),
        Attachments::File { .. } => FILE_TILE_WIDTH.min(max_media_width),
        Attachments::PhotoUrl { .. } => 0.0,
    }
}

fn attachment_view(
    theme: &Theme,
    attachment: &Attachments,
    server_index: Option<usize>,
    content_width: f32,
    audio_state: Option<&AudioUiState>,
    slider_bounds: &SliderBounds,
    net: &NetState,
    view: &WeakEntity<MainView>,
) -> gpui::AnyElement {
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
                size: None,
                width: *width,
                height: *height,
                image: thumbnail::raw_preview(
                    photo_sha256,
                    &preview[..],
                    *preview_width,
                    *preview_height,
                ),
                video: false,
                duration_ms: 0,
            },
            content_width,
            server_index,
            net,
            view,
        ),
        Attachments::PhotoFile {
            file_sha256,
            name,
            size,
            width,
            height,
            preview,
            ..
        } => media_tile(
            theme,
            MediaTile {
                sha256: file_sha256,
                name,
                size: Some(*size),
                width: *width,
                height: *height,
                image: thumbnail::jpeg_preview(file_sha256, preview),
                video: false,
                duration_ms: 0,
            },
            content_width,
            server_index,
            net,
            view,
        ),
        Attachments::Video {
            file_sha256,
            name,
            size,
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
                size: Some(*size),
                width: *width,
                height: *height,
                image: if preview.is_empty() {
                    None
                } else {
                    thumbnail::jpeg_preview(file_sha256, preview)
                },
                video: true,
                duration_ms: *duration_ms,
            },
            content_width,
            server_index,
            net,
            view,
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
            content_width,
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
            content_width,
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
            if net.cached_file(sha256).is_some() {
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

struct MediaTile<'a> {
    sha256: &'a str,
    name: &'a str,
    size: Option<u64>,
    width: u16,
    height: u16,
    image: Option<Arc<Image>>,
    video: bool,
    duration_ms: u64,
}

fn media_tile(
    theme: &Theme,
    media: MediaTile<'_>,
    target_width: f32,
    server_index: Option<usize>,
    net: &NetState,
    view: &WeakEntity<MainView>,
) -> gpui::AnyElement {
    let cached = server_index.is_some_and(|_| net.cached_file(media.sha256).is_some());
    let downloading = server_index.is_some_and(|server| net.is_downloading(server, media.sha256));
    let progress = server_index.and_then(|server| net.download_progress(server, media.sha256));

    let (width, height) = media_dimensions_at(media.width, media.height, target_width);
    let mut tile = div()
        .id(("media-tile", attachment_id(media.sha256)))
        .relative()
        .w(px(width))
        .h(px(height))
        .rounded(px(theme.metrics.corner_radius))
        .overflow_hidden()
        .bg(theme.colors.input.rgba())
        .cursor_pointer();

    let cached_path = server_index.and_then(|_| net.cached_file(media.sha256));
    // The downloaded original can be many megapixels wide; sampling it straight
    // into a texture costs several milliseconds per frame once a message is on
    // screen. Use the cached 512 px thumbnail instead and keep the embedded
    // preview until the worker thread has produced it.
    let chat_image = cached_path
        .as_deref()
        .and_then(|path| thumbnail::chat_image(media.sha256, path));
    if let Some(image) = chat_image {
        tile = tile.child(
            img(image)
                .object_fit(ObjectFit::Cover)
                .size_full()
                .rounded(px(theme.metrics.corner_radius)),
        );
    } else if let Some(image) = media.image.as_ref() {
        tile = tile.child(
            img(Arc::clone(image))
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

    if let Some(size) = media.size {
        tile = tile.child(
            size_chip(theme, format_size(size))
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
    let size = media.size;
    tile.on_click(view_listener(
        view,
        move |view, _: &gpui::ClickEvent, _, cx| {
            view.attachment_clicked(server_index, &sha256, size, cx);
        },
    ))
    .into_any_element()
}

/// Scales a photo or video tile to fit `max_width` while preserving its exact
/// aspect ratio. The longest side is also capped at `MEDIA_THUMBNAIL_SIZE` so a
/// large photo does not fill the whole desktop pane.
fn media_dimensions(width: u16, height: u16, max_width: f32) -> (f32, f32) {
    let source_width = f32::from(width.max(1));
    let source_height = f32::from(height.max(1));
    let max_width = max_width.clamp(64.0, MEDIA_THUMBNAIL_SIZE);
    let scale = (max_width / source_width).min(MEDIA_THUMBNAIL_SIZE / source_height);
    (
        (source_width * scale).max(1.0),
        (source_height * scale).max(1.0),
    )
}

/// Fits a photo or video to the width shared by all attachments of one message.
/// Unlike [`media_dimensions`] the width is not capped at the thumbnail size:
/// a narrow tile is scaled up so every tile in the message ends on the same
/// right edge, with the aspect ratio preserved.
fn media_dimensions_at(width: u16, height: u16, target_width: f32) -> (f32, f32) {
    let source_width = f32::from(width.max(1));
    let source_height = f32::from(height.max(1));
    // The tile never gets narrower than it would be when fitted alone into the
    // thumbnail box, so widening a narrow image in a mixed message never
    // shrinks a portrait below its previous size.
    let natural_scale =
        (MEDIA_THUMBNAIL_SIZE / source_width).min(MEDIA_THUMBNAIL_SIZE / source_height);
    let natural_width = (source_width * natural_scale).max(1.0);
    let mut tile_width = target_width.max(natural_width).max(32.0);
    let mut tile_height = tile_width * source_height / source_width;
    let max_height = tile_width * MEDIA_TILE_MAX_HEIGHT_RATIO;
    if tile_height > max_height {
        tile_width = (max_height * source_width / source_height).max(natural_width);
        tile_height = tile_width * source_height / source_width;
    }
    (tile_width.max(1.0), tile_height.max(1.0))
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
    content_width: f32,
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
        .w(px(content_width.max(1.0)))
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

fn audio_tile(
    theme: &Theme,
    sha256: &str,
    name: &str,
    size: u64,
    duration_ms: u64,
    content_width: f32,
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

    let upload_name = name.to_string();
    let mut play = div()
        .id(("audio-play", attachment_id(sha256)))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .size(px(36.0))
        .rounded_full()
        .bg(if cached {
            theme.colors.accent.rgba()
        } else {
            theme.colors.selected.rgba()
        })
        .text_size(px(16.0))
        .text_color(if cached {
            theme.colors.text_primary.rgba()
        } else {
            theme.colors.text_muted.rgba()
        })
        .cursor_pointer()
        .hover(|style| style.bg(theme.colors.accent_hover.rgba()))
        .child(if playing { "⏸" } else { "▶" });

    if downloading {
        play = play.child(download_progress_overlay(theme, progress));
    }

    let play_sha = sha256.to_string();
    play = play.on_click(view_listener(
        view,
        move |view, _: &gpui::ClickEvent, _, cx| {
            cx.stop_propagation();
            view.play_audio(server_index, &play_sha, &upload_name, duration_ms, cx);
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

    let mut row = div()
        .id(("audio-row", attachment_id(sha256)))
        .flex()
        .items_center()
        .gap(px(theme.metrics.small_spacing))
        // The metadata column shrinks, so the player can follow the pane.
        .w(px(content_width.max(1.0)))
        .p(px(8.0))
        .rounded(px(theme.metrics.corner_radius))
        .bg(theme.colors.input.rgba())
        .cursor_pointer()
        .child(play)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .child(slider)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_size(px(theme.metrics.small_font_size))
                        .text_color(theme.colors.text_muted.rgba())
                        .child(audio::format_time(position))
                        .child(audio::format_time(duration)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_shrink(1.0)
                .min_w(px(0.0))
                .items_end()
                .gap(px(1.0))
                .text_size(px(theme.metrics.small_font_size))
                .text_color(theme.colors.text_muted.rgba())
                .child(format_size(size))
                .child(div().max_w(px(100.0)).truncate().child(name.to_string())),
        );

    if !cached && !downloading {
        row = row.child(download_button(theme));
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

fn audio_slider(
    theme: &Theme,
    sha256: &str,
    fraction: f32,
    enabled: bool,
    server_index: Option<usize>,
    slider_bounds: &SliderBounds,
    view: &WeakEntity<MainView>,
) -> gpui::Stateful<Div> {
    let fraction = fraction.clamp(0.0, 1.0);
    let bounds = Rc::clone(slider_bounds);
    let paint_bounds = Rc::clone(slider_bounds);
    let track = with_alpha(
        theme.colors.text_primary.rgba(),
        if enabled { 0.28 } else { 0.14 },
    );
    let fill_color = if enabled {
        theme.colors.accent.rgba()
    } else {
        theme.colors.text_muted.rgba()
    };

    div()
        .id(("audio-slider", attachment_id(sha256)))
        .h(px(18.0))
        .w_full()
        .cursor_pointer()
        .on_click(view_listener(
            view,
            move |view, event: &gpui::ClickEvent, _, cx| {
                cx.stop_propagation();
                let (left, width) = bounds.get();
                if enabled && width > 0.0 {
                    let fraction = ((f32::from(event.position().x) - left) / width).clamp(0.0, 1.0);
                    view.seek_audio(server_index, fraction, cx);
                }
            },
        ))
        .child(
            canvas(
                |_, _, _| (),
                move |element_bounds, _, window, _| {
                    paint_bounds.set((
                        f32::from(element_bounds.left()),
                        f32::from(element_bounds.size.width),
                    ));
                    paint_slider(element_bounds, fraction, track, fill_color, window);
                },
            )
            .size_full(),
        )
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

    let filled = (width * fraction).max(0.0);
    if filled > 0.0 {
        let filled_bounds = Bounds::new(
            point(px(f32::from(bounds.left())), px(y - height / 2.0)),
            size(px(filled), px(height)),
        );
        window.paint_quad(fill(filled_bounds, fill_color).corner_radii(px(height / 2.0)));
    }

    let knob = 10.0;
    let knob_x = f32::from(bounds.left()) + width * fraction - knob / 2.0;
    let knob_bounds = Bounds::new(
        point(px(knob_x), px(y - knob / 2.0)),
        size(px(knob), px(knob)),
    );
    window.paint_quad(fill(knob_bounds, fill_color).corner_radii(px(knob / 2.0)));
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

fn download_button(theme: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .justify_center()
        .size(px(32.0))
        .rounded_full()
        .bg(theme.colors.selected.rgba())
        .text_size(px(16.0))
        .text_color(theme.colors.text_primary.rgba())
        .child("↓")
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

fn size_chip(theme: &Theme, label: String) -> Div {
    div()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(3.0))
        .bg(with_alpha(gpui::black().into(), 0.6))
        .text_size(px(10.0))
        .text_color(theme.colors.text_primary.rgba())
        .child(label)
}

fn input_area(
    theme: &Theme,
    draft: &str,
    cursor: TextCursor,
    focused: bool,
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
                    .h(px(theme.metrics.message_input_height))
                    .px(px(theme.metrics.small_spacing + 2.0))
                    .rounded(px(theme.metrics.corner_radius))
                    .bg(theme.colors.input.rgba())
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_secondary.rgba())
                    .cursor_pointer()
                    .hover(|style| style.bg(theme.colors.hover.rgba()))
                    .on_click(cx.listener(MainView::attach_message_file))
                    .child("FILE"),
            )
            .child(
                TextField::new("message-input", theme, draft.to_string(), "Сообщение...")
                    .focused(focused)
                    .editing(cursor)
                    .content_types(EditTarget::Message.content_types())
                    .grow()
                    .multiline()
                    .height(theme.metrics.message_input_height)
                    .max_height(theme.metrics.message_input_height * 4.5)
                    .padding(theme.metrics.small_spacing + 2.0)
                    .radius(theme.metrics.corner_radius)
                    .on_activate(field_activate(cx, EditTarget::Message))
                    .on_drag(field_drag(cx, EditTarget::Message))
                    .on_context(field_context(cx, EditTarget::Message)),
            )
            .child(
                div()
                    .id("sticker-menu")
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(px(theme.metrics.message_input_height))
                    .px(px(theme.metrics.small_spacing + 2.0))
                    .rounded(px(theme.metrics.corner_radius))
                    .bg(theme.colors.input.rgba())
                    .text_size(px(theme.metrics.small_font_size))
                    .text_color(theme.colors.text_secondary.rgba())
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
                    .size(px(theme.metrics.message_input_height))
                    .rounded(px(theme.metrics.corner_radius))
                    .bg(if can_send {
                        theme.colors.accent.rgba()
                    } else {
                        theme.colors.input.rgba()
                    })
                    .text_size(px(theme.metrics.title_font_size))
                    .text_color(if can_send {
                        theme.colors.text_primary.rgba()
                    } else {
                        theme.colors.text_muted.rgba()
                    })
                    .cursor_pointer()
                    .when(can_send, |this| {
                        this.hover(|style| style.bg(theme.colors.accent_hover.rgba()))
                    })
                    .on_click(cx.listener(MainView::send_message))
                    .child("→"),
            ),
    )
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

fn paint_progress_ring(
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

fn with_alpha(mut color: Rgba, alpha: f32) -> Rgba {
    color.a = alpha;
    color
}

fn attachment_id(sha256: &str) -> u64 {
    u64::from_str_radix(sha256.get(..16).unwrap_or(sha256), 16).unwrap_or(0)
}

fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    if bytes >= GB {
        format!("{:.1} ГБ", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} МБ", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} КБ", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} Б")
    }
}

fn members_label(count: usize) -> String {
    let word = match (count % 10, count % 100) {
        (1, n) if n != 11 => "участник",
        (2..=4, n) if !(12..=14).contains(&n) => "участника",
        _ => "участников",
    };
    format!("{count} {word}")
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

    #[test]
    fn member_label_uses_russian_plurals() {
        assert_eq!(members_label(1), "1 участник");
        assert_eq!(members_label(2), "2 участника");
        assert_eq!(members_label(5), "5 участников");
        assert_eq!(members_label(11), "11 участников");
        assert_eq!(members_label(21), "21 участник");
    }

    #[test]
    fn image_files_become_photo_attachments_with_a_preview() {
        let path =
            std::env::temp_dir().join(format!("tamuco-attachment-{}.png", uuid::Uuid::new_v4()));
        image::RgbaImage::from_pixel(64, 32, image::Rgba([1, 2, 3, 255]))
            .save(&path)
            .unwrap();

        let attachment = pending_attachment(&path).expect("image should be attached");
        let file_size = std::fs::metadata(&path).unwrap().len();
        match attachment.attachment {
            Attachments::PhotoFile {
                width,
                height,
                preview,
                name,
                size,
                ..
            } => {
                assert_eq!((width, height), (64, 32));
                assert!(name.ends_with(".png"));
                assert_eq!(size, file_size);
                assert!(!preview.is_empty());
                assert!(preview.len() <= 4096);
            }
            other => panic!("unexpected attachment: {other:?}"),
        }
        assert!(matches!(
            attachment.thumbnail,
            AttachmentThumbnail::Image(_)
        ));

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn other_files_become_generic_file_attachments() {
        let path =
            std::env::temp_dir().join(format!("tamuco-attachment-{}.bin", uuid::Uuid::new_v4()));
        std::fs::write(&path, b"not an image").unwrap();

        let attachment = pending_attachment(&path).expect("file should be attached");
        match attachment.attachment {
            Attachments::File { name, size, .. } => {
                assert!(name.ends_with(".bin"));
                assert_eq!(size, 12);
            }
            other => panic!("unexpected attachment: {other:?}"),
        }
        assert!(matches!(
            attachment.thumbnail,
            AttachmentThumbnail::Extension(label) if label == ".BIN"
        ));

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn media_dimensions_preserves_aspect_ratio() {
        // Landscape photo is limited by the bubble width.
        let (width, height) = media_dimensions(4000, 3000, 240.0);
        assert!((width - 240.0).abs() < 0.01, "width was {width}");
        assert!((height - 180.0).abs() < 0.01, "height was {height}");

        // Tall portrait is limited by the thumbnail height cap and still keeps
        // its 1:2 ratio.
        let (width, height) = media_dimensions(2000, 4000, 240.0);
        assert!((width - 160.0).abs() < 0.01, "width was {width}");
        assert!(
            (height - MEDIA_THUMBNAIL_SIZE).abs() < 0.01,
            "height was {height}"
        );
    }

    #[test]
    fn media_dimensions_caps_wide_panes_at_thumbnail_size() {
        // A desktop pane offers far more width than a thumbnail should use.
        let (width, height) = media_dimensions(1920, 1080, 900.0);
        assert!(
            (width - MEDIA_THUMBNAIL_SIZE).abs() < 0.01,
            "width was {width}"
        );
        assert!((height - 180.0).abs() < 0.01, "height was {height}");
    }
}
