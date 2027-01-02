//! Frame rendering for the root view plus the status bar, hex helper and
//! background status-refresh poll it uses.
use gpui::{AsyncApp, Context, IntoElement, Render, WeakEntity, Window, div, prelude::*, px, rgba};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::client::config::ClientConfig;
use crate::client::formatting;
use crate::client::frames::account_dialog;
use crate::client::frames::account_transfer;
use crate::client::frames::chat::{self, AudioUiState};
use crate::client::frames::chat_dialog;
use crate::client::frames::chat_info;
use crate::client::frames::chatlist;
use crate::client::frames::media_viewer;
use crate::client::frames::menu;
use crate::client::frames::recovery_dialog;
use crate::client::frames::server_dialog;
use crate::client::frames::servers;
use crate::client::frames::settings;
use crate::client::layout::{Layout, ShellMode};
use crate::client::media_library;
use crate::client::net::{NetGlobal, PendingMessage};
use crate::client::theme::Theme;
use crate::client::thumbnail;
use crate::client::update;
use crate::client::widgets::kit::KitStyle;
use crate::client::widgets::text_edit::TextCursor;
use crate::client::widgets::topbar;

use super::*;

/// Preset author colours offered by the message context menu. The values stay
/// readable on both the composer input background and the menu panel.
const FORMAT_COLORS: [formatting::Rgba8; 5] = [
    formatting::Rgba8 {
        r: 0xf2,
        g: 0x7d,
        b: 0x7d,
        a: 0xff,
    },
    formatting::Rgba8 {
        r: 0xf0,
        g: 0xb2,
        b: 0x32,
        a: 0xff,
    },
    formatting::Rgba8 {
        r: 0x7e,
        g: 0xd3,
        b: 0x8a,
        a: 0xff,
    },
    formatting::Rgba8 {
        r: 0x79,
        g: 0xc0,
        b: 0xff,
        a: 0xff,
    },
    formatting::Rgba8 {
        r: 0xd2,
        g: 0xa8,
        b: 0xff,
        a: 0xff,
    },
];

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Android: the software keyboard delivers text asynchronously through
        // a global queue (see mobile::take_ime_text); route it through the
        // same key handling as a hardware keyboard.
        #[cfg(target_os = "android")]
        self.drain_android_text_input(window, cx);
        self.sync_edit_target();

        // Deliver server plugin packets before this frame reads the chats and
        // composer they can change.
        self.sync_plugins(window, cx);
        // OS notifications for messages that arrived since the last frame.
        self.sync_notifications(window, cx);
        // Free the atlas tiles and decoded buffers of thumbnails that the
        // bounded chat cache and the media-library cache evicted on a decode
        // worker.
        thumbnail::release_evicted_chat_images(window, cx);
        media_library::release_evicted_thumbnails(window, cx);

        self.adopt_server_metadata(cx);
        let config = cx.global::<ClientConfig>().clone();
        let theme = cx.global::<Theme>().clone();
        let net = cx.global::<NetGlobal>().net.clone();
        let now = Instant::now();
        // The cache browser's server dropdown retargets its reveal tween from
        // the live `cache_menu_open` flag while the Memory page is on screen.
        settings::memory::sync_cache_menu_anim(
            self.settings_page == Some(SettingsPage::Memory) && self.cache_menu_open,
            now,
        );

        // Route the arrow/Escape shortcuts to the root while the fullscreen
        // viewer is open, even if a text field still owned focus when it
        // opened. Only the first viewer frame needs to claim focus.
        if self.media_viewer.is_some() {
            if !self.media_viewer_focus {
                self.media_viewer_focus = true;
                window.focus(&self.key_focus, cx);
            }
        } else {
            self.media_viewer_focus = false;
        }

        // Finish deferred transitions before deciding what to render.
        if self.chat_closing && !self.chat_slide.is_animating(now) {
            self.chat_closing = false;
            self.selected_chat = None;
        }
        if self.closing_anim.target() <= f32::EPSILON && !self.closing_anim.is_animating(now) {
            self.closing_overlay = None;
        }

        if self.sync_recovery(&net) {
            window.focus(&self.key_focus, cx);
            // First-connection password popup appeared: bring up the IME so
            // the user can type without an extra tap.
            crate::client::keyboard::show_keyboard();
        }

        let server_index = self.active_server_index(&config);
        if let Some(index) = server_index {
            self.sync_chat_dialog(&net, index);
            self.sync_chat_info(&net, index);
        }
        // The panel belongs to the selected chat; switching or losing it
        // closes the panel immediately, as does the end of its fade-out.
        if self
            .chat_info
            .as_ref()
            .is_some_and(|draft| Some(draft.chat) != self.selected_chat)
        {
            self.chat_info = None;
            self.chat_info_anim.set(0.0);
        }
        if self.chat_info.is_some()
            && self.chat_info_anim.target() <= f32::EPSILON
            && !self.chat_info_anim.is_animating(now)
        {
            self.chat_info = None;
        }
        let chats = server_index
            .map(|index| net.chats(index))
            .unwrap_or_default();
        if let Some(uuid) = self.selected_chat {
            if !chats.iter().any(|chat| chat.uuid == uuid) {
                self.selected_chat = None;
                self.chat_slide.set(0.0);
                self.chat_closing = false;
                self.attach_sheet = None;
                self.attach_sheet_anim.set(0.0);
                self.attach_sheet_drag = SheetDrag::default();
                self.message_auto_submit = false;
                self.media_viewer = None;
                self.stop_audio();
            }
        }
        // The attachment sheet unmounts once its closing slide settles (or
        // immediately when its chat is gone).
        if self.attach_sheet.is_some()
            && (self.selected_chat.is_none()
                || (self.attach_sheet_anim.target() <= f32::EPSILON
                    && !self.attach_sheet_anim.is_animating(now)))
        {
            self.attach_sheet = None;
            self.attach_sheet_anim.set(0.0);
            self.attach_sheet_drag = SheetDrag::default();
        }

        let selected_chat_data = self
            .selected_chat
            .and_then(|uuid| chats.iter().find(|chat| chat.uuid == uuid));
        if let Some(index) = server_index {
            let rejected = self
                .selected_chat
                .and_then(|chat| net.take_rejected_message(index, chat));
            if let Some(rejected) = rejected {
                self.message_error = Some(format!("сообщение не отправлено: {}", rejected.reason));
            }
        }
        let (messages, history) = match (server_index, selected_chat_data) {
            (Some(index), Some(chat)) => (
                net.messages(index, chat.uuid),
                net.history_status(index, chat.uuid),
            ),
            _ => (Arc::new(Vec::new()), Default::default()),
        };

        // Outbox rows belong to the selected chat and sit after the confirmed
        // messages in the virtualized list. `pending_messages` returns an owned
        // copy, so the filtered snapshot is built once per frame and shared as
        // an `Arc`: the row closure of the virtualized list outlives the frame,
        // and capturing (cloning) the `Arc` costs a handle bump instead of
        // copying the filtered vector again.
        let pending: Arc<Vec<PendingMessage>> =
            Arc::new(match (server_index, selected_chat_data) {
                (Some(index), Some(chat)) => net
                    .pending_messages(index)
                    .into_iter()
                    .filter(|message| message.chat == chat.uuid)
                    .collect(),
                _ => Vec::new(),
            });

        // Keep the message list's cached row count in sync and load an older
        // page when the scroll handler reported that the history control is
        // visible. Tail following handles new messages; prepends keep the
        // reader's position.
        if let (Some(index), Some(chat)) = (server_index, selected_chat_data) {
            net.ensure_history(index, chat.uuid);
            self.sync_message_list(chat.uuid, messages.as_slice(), pending.as_slice());
        } else {
            self.message_list_chat = None;
        }
        if self.message_at_top.replace(false) && self.load_older_history(cx) {
            cx.notify();
        }

        if let Some(index) = server_index {
            chat::sync_upload_animations(
                &mut self.message_attachments,
                index,
                &net,
                std::time::Instant::now(),
            );
        }
        // The attachment sheet sends the message automatically once its
        // uploads are stored (the user already pressed Send).
        self.maybe_auto_submit(window, cx);
        if let Some(player) = self.audio_player.as_mut() {
            player.sync();
        }
        // Shared with the message list's row closure so the frame does not
        // copy the player state (and its file hash) per row snapshot.
        let audio_state = self.audio_key.as_ref().and_then(|(server_index, sha256)| {
            let player = self.audio_player.as_ref()?;
            Some(Arc::new(AudioUiState {
                server_index: *server_index,
                sha256: sha256.clone(),
                position: player.position(),
                duration: player.duration(),
                playing: player.is_playing(),
            }))
        });
        self.sync_media_viewer(&net, now);

        let viewport = window.viewport_size();
        // On Android the window itself is not resized (the manifest uses
        // `adjustNothing`, because a fullscreen theme defeats `adjustResize` and
        // the system would pan the whole surface). Shrink the root instead: it
        // is top-aligned, so the top bar and chat header stay put while the
        // message list gets shorter and the input row rises above the IME.
        let keyboard_height = crate::client::keyboard::keyboard_height();
        let content_height = (f32::from(viewport.height) - keyboard_height).max(0.0);
        let layout = Layout::compute(f32::from(viewport.width), content_height, &config.layout);
        let mobile = layout.mode == ShellMode::Mobile;
        // One sample of the slide tween drives the chat pane's position and the
        // app top bar's exit; both keep constant geometry (only offsets move).
        let chat_slide = self.chat_slide.value(now);
        let menu_progress = self.menu_anim.value(now);
        // On mobile only the pane that is actually on screen is mounted. A
        // hidden pane would still be laid out and painted on every frame,
        // which means the whole message history (images included) would be
        // rasterized behind the chat list, and vice versa. Both panes stay
        // mounted while the slide transition is running to avoid a blank
        // frame in the middle of the animation.
        let chat_transitioning = self.chat_slide.is_animating(now);
        let chat_open = self.selected_chat.is_some();
        let mount_chat = !mobile || chat_open;
        let mount_list = !mobile || !chat_open || chat_transitioning;
        let own_uuid = server_index
            .and_then(|index| config.servers.get(index))
            .and_then(|server| server.client_uuid);
        // Keep text and attachments inside the configured share of the chat
        // pane. The message list adds horizontal padding, so remove it here.
        // Mobile bubbles get a wider floor: with the Android UI scale applied
        // the default ratio leaves only a couple of words per line.
        let message_ratio = if mobile {
            config.layout.message_width_ratio.max(0.8)
        } else {
            config.layout.message_width_ratio
        };
        let message_max_width =
            ((layout.chat_width() - theme.metrics.spacing * 2.0) * message_ratio).max(120.0);
        // Photos and videos must stay inside 75% of the pane, including the
        // 2 px inset the tile has on each side of the bubble and the message
        // list's horizontal padding.
        let media_max_width =
            (layout.chat_width() * 0.75 - theme.metrics.spacing * 2.0 - 4.0).max(96.0);

        self.sync_chat_list(server_index, &chats);
        let view = cx.weak_entity();

        let active_chat = if mount_chat {
            Some(match selected_chat_data {
                Some(chat) => chat::render(
                    &theme,
                    chat,
                    &chats,
                    &messages,
                    &pending,
                    &history,
                    &self.message_list,
                    audio_state.as_ref(),
                    &self.audio_slider_bounds,
                    &self.message_draft,
                    &self.message_formatting,
                    self.message_cursor,
                    self.message_focused,
                    &self.message_scroll,
                    &self.message_attachments,
                    server_index,
                    own_uuid,
                    message_max_width,
                    media_max_width,
                    self.message_error.as_deref(),
                    &net,
                    mobile,
                    cx,
                ),
                None => chat::render_empty(&theme),
            })
        } else {
            None
        };

        let slide = chat_slide.clamp(0.0, 1.0);
        let (body, chat_pane) = match layout.mode {
            ShellMode::Desktop => (
                div()
                    .flex()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(chatlist::render(
                        &config,
                        &theme,
                        layout,
                        server_index,
                        &chats,
                        self.selected_chat,
                        &net,
                        &self.chat_list,
                        &view,
                    ))
                    .child(active_chat.expect("desktop always mounts the active chat pane")),
                None,
            ),
            ShellMode::Mobile => {
                let mut container = div().relative().flex().flex_1().min_h(px(0.0));

                if mount_list {
                    container = container.child(chatlist::render_mobile(
                        &config,
                        &theme,
                        layout,
                        server_index,
                        &chats,
                        self.selected_chat,
                        &net,
                        &self.chat_list,
                        &view,
                    ));
                }

                // The active chat slides in from the right and up from under
                // the app top bar, then back out over the list, which is
                // mounted only while the transition runs. The pane is placed
                // against the root (not the body below the bar) with the full
                // window height: only its `top`/`left` move with the slide, so
                // the message list keeps its size and is not re-laid out on
                // the animation frames (the old shrinking top bar re-laid out
                // both panes every frame, see docs/PERFORMANCE.md §7.22 C6).
                // The wrapper clips the pane's bottom overhang (`top` starts
                // one bar height lower) to the root area.
                let pane = active_chat.map(|active_chat| {
                    div()
                        .absolute()
                        .top(px(0.0))
                        .left(px(0.0))
                        .w_full()
                        .h(px(content_height))
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .top(px(chat_pane_top(theme.metrics.top_bar_height, slide)))
                                .left(px(chat_pane_left(layout.width, slide)))
                                .w_full()
                                .h(px(content_height))
                                .occlude()
                                // The pane no longer sits inside `body`, so it
                                // carries the tap-outside-a-field handler that
                                // `body` used to catch for it.
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(MainView::dismiss_text_input),
                                )
                                .child(active_chat),
                        )
                });

                (container, pane)
            }
        };

        // A tap anywhere outside a field drops keyboard focus and closes the
        // IME. Text fields stop propagation on their own mouse-down handler.
        let body = body.on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(MainView::dismiss_text_input),
        );

        // The root fill exists for the desktop window-background mode, where
        // the shell does not cover the whole client area and the theme's
        // `window_background` alpha is meaningful. Android's surface is opaque
        // and the top bar plus whichever pane is mounted already paint every
        // pixel, so on Android the fill was a full-screen quad (2.5M device
        // pixels) that the next layer always covered: pure overdraw per frame.
        let root = div()
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .h(px(content_height));
        #[cfg(not(target_os = "android"))]
        let root = root.bg(theme.colors.window_background.rgba());
        let mut root = root
            .text_color(theme.colors.text_primary.rgba())
            .text_size(px(theme.metrics.font_size))
            .on_key_down(cx.listener(MainView::root_key))
            // Any press outside an open menu drops a message selection. A long
            // press does not synthesize a mouse down, so starting a new
            // selection is unaffected; attachment taps stop propagation but
            // still bubble through this window listener.
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|view, _: &gpui::MouseDownEvent, _, cx| {
                    if view.context_menu.is_none() && chat::message_selection::clear() {
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(0.0))
                    .right(px(0.0))
                    .w(px(0.0))
                    .h(px(0.0))
                    .track_focus(&self.key_focus),
            );

        // Desktop always keeps the title bar. Vertically laid out screens give
        // the active chat the full height and drop the bar once the chat fills
        // the screen. The bar keeps a constant slot height for the whole slide
        // (shrinking it with the tween changed the body's height and re-laid
        // out both panes every frame, see docs/PERFORMANCE.md §7.22 C6);
        // instead its content slides up by one bar height and is clipped by the
        // slot, so the visible strip shrinks from the bottom exactly as the
        // chat header glides up over it. At `chat_slide == 1.0` the strip has
        // zero height, so dropping the bar then is not a pop.
        if !mobile {
            root = root.child(topbar::render(&theme, window.is_maximized(), false, cx));
        } else if chat_slide < 1.0 || self.chat_closing {
            let bar_height = theme.metrics.top_bar_height;
            root = root.child(
                div()
                    .relative()
                    .w_full()
                    .h(px(bar_height))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .top(px(topbar_exit_offset(bar_height, slide)))
                            .left(px(0.0))
                            .right(px(0.0))
                            .h(px(bar_height))
                            .child(topbar::render(&theme, false, true, cx)),
                    ),
            );
        }

        let mut root = root
            .child(body)
            // The mobile chat pane rides above the body and the app top bar:
            // its header swaps places with the bar while it slides in.
            .when_some(chat_pane, |root, pane| root.child(pane))
            .when(!mobile, |root| root.child(status_bar(&config, &theme)));

        #[cfg(feature = "debug-overlay")]
        let debug_overlay_open = self.debug_overlay_open;
        #[cfg(not(feature = "debug-overlay"))]
        let debug_overlay_open = false;
        if self.menu_open || menu_progress > 0.001 {
            root = root.child(menu::render(
                &config,
                &theme,
                layout,
                server_index,
                menu_progress,
                debug_overlay_open,
                cx,
            ));
        }

        let appear = self.overlay_anim.value(now);
        let closing_appear = self.closing_anim.value(now);
        // One cached status snapshot per frame, shared by both server-list
        // overlays (the live one and the one animating out).
        let statuses = net.statuses();

        if self.server_settings_open {
            root = root.child(servers::settings_overlay(
                &config,
                &theme,
                layout,
                &statuses,
                server_index,
                appear,
                cx,
            ));
        }

        if let Some(draft) = self.account_transfer.as_ref() {
            root = root.child(account_transfer::overlay(&theme, layout, draft, appear, cx));
        }

        if let Some(page) = self.settings_page {
            root = root.child(settings::overlay(
                &config,
                &theme,
                layout,
                page,
                self.theme_edit.as_ref(),
                self.settings_error.as_deref(),
                self.cache_view(),
                &self.plugins,
                appear,
                cx,
            ));
        }

        if let Some(draft) = self.account_dialog.as_ref() {
            root = root.child(account_dialog::overlay(&theme, layout, draft, appear, cx));
        }

        if let Some(draft) = self.server_dialog.as_ref() {
            root = root.child(server_dialog::overlay(
                &config, &theme, layout, draft, appear, now, cx,
            ));
        }

        if let Some(draft) = self.chat_dialog.as_ref() {
            root = root.child(chat_dialog::overlay(&theme, layout, draft, appear, cx));
        }

        if let (Some(draft), Some(chat)) = (self.chat_info.as_ref(), selected_chat_data) {
            let server_address = server_index
                .and_then(|index| config.servers.get(index))
                .map(|server| server.address())
                .unwrap_or_default();
            root = root.child(chat_info::render(
                &theme,
                layout,
                chat,
                draft,
                own_uuid,
                &server_address,
                &net,
                self.chat_info_anim.value(now),
                now,
                cx,
            ));
        }

        if let Some(request) = self.recovery_request.as_ref() {
            let error = self.recovery_error.as_deref().or(request.error.as_deref());
            root = root.child(recovery_dialog::overlay(
                &theme,
                layout,
                request,
                &self.recovery_password,
                self.recovery_cursor,
                error,
                self.recovery_pending,
                self.recovery_focused,
                appear,
                cx,
            ));
        }

        // Dialogs that are animating out keep their last state for one short
        // transition. They are read-only copies; the live dialog is cleared.
        if let Some(overlay) = self.closing_overlay.as_ref() {
            match overlay {
                ClosingOverlay::Account(draft) => {
                    root = root.child(account_dialog::overlay(
                        &theme,
                        layout,
                        draft,
                        closing_appear,
                        cx,
                    ));
                }
                ClosingOverlay::Server(draft) => {
                    root = root.child(server_dialog::overlay(
                        &config,
                        &theme,
                        layout,
                        draft,
                        closing_appear,
                        now,
                        cx,
                    ));
                }
                ClosingOverlay::Transfer(draft) => {
                    root = root.child(account_transfer::overlay(
                        &theme,
                        layout,
                        draft,
                        closing_appear,
                        cx,
                    ));
                }
                ClosingOverlay::Servers => {
                    root = root.child(servers::settings_overlay(
                        &config,
                        &theme,
                        layout,
                        &statuses,
                        server_index,
                        closing_appear,
                        cx,
                    ));
                }
                ClosingOverlay::Settings(page) => {
                    root = root.child(settings::overlay(
                        &config,
                        &theme,
                        layout,
                        *page,
                        self.theme_edit.as_ref(),
                        self.settings_error.as_deref(),
                        self.cache_view(),
                        &self.plugins,
                        closing_appear,
                        cx,
                    ));
                }
                ClosingOverlay::Chat(draft) => {
                    root = root.child(chat_dialog::overlay(
                        &theme,
                        layout,
                        draft,
                        closing_appear,
                        cx,
                    ));
                }
                ClosingOverlay::Recovery {
                    request,
                    password,
                    error,
                    pending,
                } => {
                    let error = error.as_deref().or(request.error.as_deref());
                    root = root.child(recovery_dialog::overlay(
                        &theme,
                        layout,
                        request,
                        password,
                        TextCursor::default(),
                        error,
                        *pending,
                        false,
                        closing_appear,
                        cx,
                    ));
                }
            }
        }

        if let Some(viewer) = self.media_viewer.as_ref() {
            root = root.child(media_viewer::render(viewer, &theme, layout, now, &net, cx));
        }

        // Device media attachment sheet: docked at the bottom above the chat
        // and composer, under the context menu (so a long press on the caption
        // still opens its clipboard menu on top).
        if let Some(draft) = self.attach_sheet.as_ref() {
            let session_ready = selected_chat_data.is_some() && server_index.is_some();
            root = root.child(chat::attach_sheet::render(
                &theme,
                layout,
                content_height,
                mobile,
                draft,
                self.attach_sheet_anim.value(now),
                session_ready,
                cx,
            ));
        }

        if self.context_menu.is_none() {
            // No panel to animate: a fresh open seeds the tweens again.
            self.menu_fresh = false;
        }
        if let Some(menu) = self.context_menu.clone() {
            let menu_width = 168.0;
            let (items, can_format, current_color): (
                Vec<(&'static str, &'static str, EditCommand, bool)>,
                bool,
                Option<formatting::Rgba8>,
            ) = match &menu.target {
                MenuTarget::Field(target) => {
                    let (has_selection, has_text, selection) = self
                        .with_edit(*target, |text, cursor, _, _| {
                            let range = cursor.range();
                            (
                                cursor.has_selection(),
                                !text.is_empty(),
                                crate::client::widgets::text_edit::byte_index(text, range.start)
                                    ..crate::client::widgets::text_edit::byte_index(
                                        text, range.end,
                                    ),
                            )
                        })
                        .unwrap_or((false, false, 0..0));
                    let can_format = *target == EditTarget::Message && has_selection;
                    let current_color = formatting::color_of(&self.message_formatting, selection);

                    let mut items: Vec<(&'static str, &'static str, EditCommand, bool)> = vec![
                        ("ctx-cut", "Вырезать", EditCommand::Cut, has_selection),
                        ("ctx-copy", "Копировать", EditCommand::Copy, has_selection),
                        ("ctx-paste", "Вставить", EditCommand::Paste, true),
                        (
                            "ctx-select-all",
                            "Выделить всё",
                            EditCommand::SelectAll,
                            has_text,
                        ),
                    ];
                    if can_format {
                        items.push((
                            "ctx-bold",
                            "Жирный",
                            EditCommand::Format(formatting::Toggle::Bold),
                            true,
                        ));
                        items.push((
                            "ctx-italic",
                            "Курсив",
                            EditCommand::Format(formatting::Toggle::Italic),
                            true,
                        ));
                        items.push((
                            "ctx-mono",
                            "Моноширинный",
                            EditCommand::Format(formatting::Toggle::Mono),
                            true,
                        ));
                        items.push((
                            "ctx-clear",
                            "Очистить",
                            EditCommand::Format(formatting::Toggle::Clear),
                            true,
                        ));
                    }
                    (items, can_format, current_color)
                }
                // A bubble has no editable text field: the menu copies the
                // selected word (or the whole message) when it is closed.
                MenuTarget::Message(_) => (
                    vec![("ctx-copy", "Копировать", EditCommand::Copy, true)],
                    false,
                    None,
                ),
            };
            // Each row is 30 px in the clamp calculation; the separator and the
            // swatch strip add the same fixed height they paint.
            let menu_height = items.len() as f32 * 30.0 + 8.0 + if can_format { 39.0 } else { 0.0 };
            // Center over the selected text (or the press point for a field),
            // prefer above, and keep the panel inside the window.
            let (placed_x, placed_y) = place_context_menu(
                menu.anchor,
                (menu.x, menu.y),
                menu_width,
                menu_height,
                layout.width,
                content_height,
            );
            if self.menu_fresh {
                self.menu_fresh = false;
                self.menu_x.set(placed_x);
                self.menu_y.set(placed_y);
            } else {
                // A retarget glides from the painted position instead of
                // closing and reopening the panel.
                self.menu_x.animate_to_with(placed_x, now, MENU_MOVE);
                self.menu_y.animate_to_with(placed_y, now, MENU_MOVE);
            }
            let appear = self.menu_appear.value(now);
            let x = self.menu_x.value(now);
            let y = self.menu_y.value(now);
            // Fade in with a few pixels of upward slide.
            let slide = (1.0 - appear) * 6.0;

            root = root.child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .size_full()
                    .occlude()
                    .on_mouse_down(
                        gpui::MouseButton::Left,
                        cx.listener(MainView::close_context_menu),
                    )
                    // A right click outside the panel re-anchors it: the panel
                    // glides to the pointer without losing its target.
                    .on_mouse_down(
                        gpui::MouseButton::Right,
                        cx.listener(MainView::move_context_menu),
                    ),
            );

            let kit = KitStyle::from_theme(&theme);
            let mut panel = div()
                .id("edit-context-menu")
                .absolute()
                .top(px(y + slide))
                .left(px(x))
                .w(px(menu_width))
                .py(px(4.0))
                .opacity(appear)
                .flex()
                .flex_col()
                .rounded(px(kit.radius))
                .bg(kit.panel)
                .border_1()
                .border_color(kit.border)
                .occlude();

            for (id, label, command, enabled) in items {
                let mut item = div()
                    .id(id)
                    .flex()
                    .items_center()
                    .h(px(28.0))
                    .px(px(10.0))
                    .text_size(px(kit.small_font_size))
                    .text_color(if enabled {
                        kit.text_primary
                    } else {
                        kit.text_muted
                    });
                if enabled {
                    item = item
                        .cursor_pointer()
                        .hover(move |style| style.bg(kit.hover))
                        .on_click(cx.listener(
                            move |view, _event: &gpui::ClickEvent, _window, cx| {
                                view.context_menu_action(command, cx)
                            },
                        ));
                }
                panel = panel.child(item.child(label));
            }

            if can_format {
                panel = panel.child(div().h(px(1.0)).mx(px(8.0)).my(px(4.0)).bg(kit.divider));
                let mut palette = div()
                    .id("ctx-palette")
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .h(px(30.0))
                    .px(px(10.0));
                for (index, color) in FORMAT_COLORS.into_iter().enumerate() {
                    let selected = current_color == Some(color);
                    palette = palette.child(
                        div()
                            .id(format!("ctx-color-{index}"))
                            .size(px(18.0))
                            .rounded(px(kit.control_radius))
                            .border_2()
                            .border_color(if selected {
                                kit.text_primary
                            } else {
                                kit.panel
                            })
                            .bg(rgba(color.to_packed()))
                            .cursor_pointer()
                            .hover(move |style| style.border_color(kit.text_secondary))
                            .on_click(cx.listener(
                                move |view, _event: &gpui::ClickEvent, _window, cx| {
                                    view.context_menu_action(
                                        EditCommand::Format(formatting::Toggle::Color(color)),
                                        cx,
                                    )
                                },
                            )),
                    );
                }
                panel = panel.child(palette);
            }
            root = root.child(panel);
        }

        // Dev-only renderer metrics. Added last so it covers dialogs too; it has
        // no hitbox, hitbox-dependent state or focus handle, so it changes
        // nothing else about the frame.
        #[cfg(feature = "debug-overlay")]
        if self.debug_overlay_open {
            root = root.child(crate::client::debug_overlay::overlay(&theme, layout));
        }

        // Keep the animation clock running while any transition is active.
        if self.is_animating(now) {
            window.request_animation_frame();
        }

        root
    }
}

fn status_bar(config: &ClientConfig, theme: &Theme) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .h(px(theme.metrics.status_bar_height))
        .px(px(theme.metrics.spacing))
        .bg(theme.colors.top_bar.rgba())
        .border_t_1()
        .border_color(theme.colors.divider.rgba())
        .text_size(px(theme.metrics.small_font_size))
        .text_color(theme.colors.text_muted.rgba())
        .child(format!(
            "theme {} | {}",
            config.appearance.theme,
            config.config_path().display()
        ))
}

/// Encodes a byte slice as a lowercase hex string. Used to name avatar files
/// by their sha256 digest (hex only; the byte upload layer is a later task).
pub(super) fn hex_bytes(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Horizontal offset of the mobile chat pane, in logical px: `layout_width`
/// (parked off the right edge) at `slide == 0`, `0` (filling the screen) at
/// `slide == 1`.
fn chat_pane_left(layout_width: f32, slide: f32) -> f32 {
    (1.0 - slide.clamp(0.0, 1.0)) * layout_width
}

/// Vertical offset of the mobile chat pane: one top-bar height below the
/// window top at `slide == 0`, `0` at `slide == 1`. The pane keeps its full
/// window height the whole time, so only its position moves — the message
/// list is never re-laid out.
fn chat_pane_top(top_bar_height: f32, slide: f32) -> f32 {
    (1.0 - slide.clamp(0.0, 1.0)) * top_bar_height
}

/// Vertical offset of the mobile app top bar inside its constant-height slot:
/// the content slides up by one bar height while it is clipped by the slot,
/// so the visible strip shrinks from the bottom in step with the chat pane
/// rising to meet it.
fn topbar_exit_offset(top_bar_height: f32, slide: f32) -> f32 {
    -top_bar_height * slide.clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BAR: f32 = 75.0;
    const WIDTH: f32 = 411.0;

    #[test]
    fn mobile_chat_pane_glides_up_in_step_with_the_top_bar() {
        // At rest on the list the pane is parked off the right edge, one bar
        // height down; the bar is untouched.
        assert_eq!(chat_pane_left(WIDTH, 0.0), WIDTH);
        assert_eq!(chat_pane_top(BAR, 0.0), BAR);
        assert_eq!(topbar_exit_offset(BAR, 0.0), 0.0);

        // At rest on the chat the pane fills the screen and the bar strip has
        // zero visible height.
        assert_eq!(chat_pane_left(WIDTH, 1.0), 0.0);
        assert_eq!(chat_pane_top(BAR, 1.0), 0.0);
        assert_eq!(topbar_exit_offset(BAR, 1.0), -BAR);
        let visible_strip = BAR + topbar_exit_offset(BAR, 1.0);
        assert_eq!(visible_strip, 0.0);

        // Mid-slide the pane's top edge meets the bar's visible bottom edge:
        // no gap and no overlap between the two.
        for step in 0..=10 {
            let slide = step as f32 / 10.0;
            let strip = BAR + topbar_exit_offset(BAR, slide);
            assert!((strip - chat_pane_top(BAR, slide)).abs() < 1e-3);
            assert!(strip >= 0.0 && strip <= BAR);
        }
    }

    #[test]
    fn mobile_chat_pane_offsets_clamp_out_of_range_slides() {
        // The tween overshooting (or an un-initialised value) must not push
        // the pane past its resting positions.
        assert_eq!(chat_pane_left(WIDTH, -0.5), WIDTH);
        assert_eq!(chat_pane_left(WIDTH, 1.5), 0.0);
        assert_eq!(chat_pane_top(BAR, 1.5), 0.0);
        assert_eq!(topbar_exit_offset(BAR, 1.5), -BAR);
    }
}

/// Keeps the UI fresh while background workers change statuses.
///
/// Background workers mutate [`NetState`] without notifying any view, so the
/// client needs a poll. `cx.refresh()` forces an uncached repaint of every
/// window, which is the right hammer when the screen is idle but a wasted
/// full-frame hitch while a transition is already painting every vsync: those
/// frames read the net state anyway, so they pick the change up within one
/// frame. Skip the forced refresh while a tween is running.
///
/// Thumbnail decodes are polled through the same tick. A detached worker bumps
/// a counter when it finishes, so one repaint per completed thumbnail replaces
/// the old per-paint `request_animation_frame` loop. While a decode is queued
/// the tick shortens so the swap appears quickly, but repaints still happen only
/// when a counter moved.
pub(super) fn refresh_statuses(cx: &mut Context<MainView>) {
    let net = cx.global::<NetGlobal>().net.clone();
    cx.spawn(async move |this: WeakEntity<MainView>, cx: &mut AsyncApp| {
        let mut seen = net.revision();
        let mut seen_thumbnails = thumbnail::chat_image_revision();
        let mut seen_media = media_library::revision();
        let mut seen_media_thumbnails = media_library::thumbnail_revision();
        let mut seen_updates = update::revision();
        loop {
            let tick = if thumbnail::chat_decode_active()
                || media_library::is_active()
                || update::is_downloading()
            {
                // A decode, a media-library listing/permission request or an
                // installer download is running: look for its completion soon,
                // but do not repaint on the tick itself.
                Duration::from_millis(100)
            } else {
                Duration::from_millis(500)
            };
            cx.background_executor().timer(tick).await;
            let Ok(animating) = this.read_with(cx, |view, _| view.is_animating(Instant::now()))
            else {
                // The view is gone; there is nothing left to refresh.
                return;
            };
            if animating {
                // A tween already repaints every vsync and reads the net state
                // itself, so it picks any change up within one frame. Keep the
                // poll alive without forcing a second, uncached repaint.
                seen = net.revision();
                seen_thumbnails = thumbnail::chat_image_revision();
                seen_media = media_library::revision();
                seen_media_thumbnails = media_library::thumbnail_revision();
                seen_updates = update::revision();
                continue;
            }
            // Background workers mutate `NetState` without notifying any view,
            // so the client polls. Repaint only when the state actually moved;
            // an idle screen with no changes stays silent instead of redrawing
            // every 500 ms (which would also defeat the element cache in
            // gpui-pre's `view.rs`).
            let revision = net.revision();
            let thumbnails = thumbnail::chat_image_revision();
            let media = media_library::revision();
            let media_thumbnails = media_library::thumbnail_revision();
            let updates = update::revision();
            if revision != seen
                || thumbnails != seen_thumbnails
                || media != seen_media
                || media_thumbnails != seen_media_thumbnails
                || updates != seen_updates
            {
                seen = revision;
                seen_thumbnails = thumbnails;
                seen_media = media;
                seen_media_thumbnails = media_thumbnails;
                seen_updates = updates;
                cx.refresh();
            }
        }
    })
    .detach();
}
