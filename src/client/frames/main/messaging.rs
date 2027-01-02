//! Message composition: attachment queueing and sending the draft.
use gpui::{AppContext, ClickEvent, Context, FollowMode, TouchPhase, Window};
use std::path::PathBuf;
use std::time::Instant;

use crate::client::config::ClientConfig;
use crate::client::formatting;
use crate::client::frames::chat::attach_sheet::{
    self, SheetSelection, ToggleOutcome, add_external_paths, send_enabled, toggle_selection,
};
use crate::client::media_library::{self, MediaTab};
use crate::client::net::NetGlobal;
use crate::client::widgets::text_edit::TextCursor;
use crate::protocol::chat::SizedContent;

use super::*;

impl MainView {
    pub fn remove_message_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.message_attachments.len() {
            self.message_attachments.remove(index);
            self.message_error = None;
        }
        cx.notify();
    }

    /// Opens the attachment bottom sheet for the active chat. Other
    /// `prompt_for_paths` users (avatar, theme, server) keep the system picker;
    /// «Обзор…» inside the sheet still reaches it for files the device library
    /// does not list.
    pub fn attach_message_file(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_attach_sheet(window, cx);
    }

    pub(crate) fn open_attach_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let can_attach = {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config).is_some() && self.selected_chat.is_some()
        };
        if !can_attach || self.attach_sheet.is_some() {
            return;
        }
        self.attach_sheet_serial = self.attach_sheet_serial.wrapping_add(1);
        let draft = AttachSheetDraft::new(self.attach_sheet_serial);
        media_library::open_tab(draft.tab);
        self.attach_sheet = Some(draft);
        self.attach_sheet_drag = SheetDrag::default();
        // The guard above ignores taps while a draft exists, and the draft
        // stays mounted during the close slide, so this always starts from the
        // hidden position (the tween was retargeted to 0 by the close).
        self.attach_sheet_anim
            .animate_to_with(1.0, Instant::now(), attach_sheet::SHEET_OPEN);
        self.message_focused = false;
        self.context_menu = None;
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    /// Switches the file-type tab. The selection and caption are kept across
    /// tabs; the grid scroll starts at the top of the new tab.
    pub(crate) fn attach_sheet_select_tab(
        &mut self,
        tab: MediaTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self.attach_sheet_anim.target() > f32::EPSILON;
        let Some(draft) = self.attach_sheet.as_mut() else {
            return;
        };
        if !open || draft.importing {
            return;
        }
        if draft.tab != tab {
            draft.tab = tab;
            draft.grid_scroll = gpui::ScrollHandle::new();
            draft.error = None;
            media_library::open_tab(tab);
        }
        draft.caption_focused = false;
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    /// Toggles the grid tile at `index` of `snapshot` (the frame snapshot the
    /// tile was built from, so a stale tile still selects its own item).
    pub(crate) fn attach_sheet_toggle(
        &mut self,
        snapshot: &media_library::LibrarySnapshot,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        if self.attach_sheet_anim.target() <= f32::EPSILON {
            return;
        }
        let Some(item) = snapshot.items.get(index).cloned() else {
            return;
        };
        let Some(draft) = self.attach_sheet.as_mut() else {
            return;
        };
        if draft.importing {
            return;
        }
        match toggle_selection(&mut draft.selection, SheetSelection::Library(item)) {
            ToggleOutcome::Selected | ToggleOutcome::Removed => draft.error = None,
            ToggleOutcome::LimitReached => {
                draft.error = Some(format!(
                    "Не больше {} файлов",
                    crate::protocol::MAX_MESSAGE_ATTACHMENTS
                ));
            }
        }
        cx.notify();
    }

    /// Removes one selected entry by its position in the selection list (the
    /// remove button of an external chip).
    pub(crate) fn attach_sheet_remove(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(draft) = self.attach_sheet.as_mut() else {
            return;
        };
        if index < draft.selection.len() {
            draft.selection.remove(index);
            draft.error = None;
        }
        cx.notify();
    }

    /// Adds paths returned by the system picker to the sheet selection. When
    /// the sheet was closed while the picker was open, the paths fall back to
    /// the normal composer attachment queue instead of being lost.
    pub(crate) fn attach_sheet_add_external(
        &mut self,
        paths: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.attach_sheet.is_none() || self.attach_sheet_anim.target() <= f32::EPSILON {
            self.attach_paths(paths, cx);
            return;
        }
        let Some(draft) = self.attach_sheet.as_mut() else {
            return;
        };
        let limited = add_external_paths(&mut draft.selection, paths);
        draft.error = limited.then(|| {
            format!(
                "Не больше {} файлов",
                crate::protocol::MAX_MESSAGE_ATTACHMENTS
            )
        });
        cx.notify();
    }

    /// «Обзор…»: the system file picker, for files the device library does
    /// not list (Android 13+ MediaStore shows only a subset of documents).
    pub fn attach_sheet_browse(
        &mut self,
        _event: &ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.attach_sheet_anim.target() <= f32::EPSILON {
            return;
        }
        let receiver = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        let view = cx.entity();
        cx.spawn(async move |_weak, cx| {
            let paths = match receiver.await {
                Ok(Ok(Some(paths))) => paths,
                _ => return,
            };
            let _ = view.update(cx, |view, cx| {
                view.attach_sheet_add_external(paths, cx);
            });
        })
        .detach();
    }

    /// Retries the current tab's listing (also re-checks the Android
    /// permission).
    pub(crate) fn attach_sheet_retry(&mut self, cx: &mut Context<Self>) {
        media_library::refresh();
        cx.notify();
    }

    pub(crate) fn attach_sheet_load_more(&mut self, cx: &mut Context<Self>) {
        media_library::load_more();
        cx.notify();
    }

    pub(crate) fn attach_sheet_request_permission(
        &mut self,
        tab: MediaTab,
        cx: &mut Context<Self>,
    ) {
        media_library::request_permissions(tab);
        cx.notify();
    }

    pub(crate) fn attach_sheet_open_settings(&mut self, cx: &mut Context<Self>) {
        let _ = media_library::open_permission_settings();
        cx.notify();
    }

    /// Send button of the sheet.
    pub fn attach_sheet_send(
        &mut self,
        _event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_attach_sheet(window, cx);
    }

    /// Sends the sheet: imports the selected entries on a background thread
    /// (`media_library::import_to_cache` is blocking and copies content URIs
    /// on Android), then queues the uploads, merges the caption into the
    /// composer draft and arms the automatic submit once the uploads finish
    /// (unless the caption had to be truncated — then it waits for a manual
    /// Send). The sheet stays open on an import error and shows the message.
    pub(crate) fn submit_attach_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.attach_sheet_anim.target() <= f32::EPSILON {
            return;
        }
        let session_ready = self.selected_chat.is_some() && {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config).is_some()
        };
        let Some(draft) = self.attach_sheet.as_mut() else {
            return;
        };
        if !send_enabled(draft.selection.len(), draft.importing, session_ready) {
            if draft.selection.len() > 0 && !draft.importing && !session_ready {
                draft.error = Some("нет активного чата".to_string());
                cx.notify();
            }
            return;
        }
        let generation = draft.generation;
        let selection = draft.selection.clone();
        draft.importing = true;
        draft.error = None;
        draft.caption_focused = false;
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();

        let task = cx.background_spawn(async move { attach_sheet::import_selection(selection) });
        let view = cx.entity();
        cx.spawn(async move |_weak, cx| {
            let result = task.await;
            let _ = view.update(cx, |view, cx| {
                view.attach_sheet_finish_import(generation, result, cx);
            });
        })
        .detach();
    }

    /// Applies the background import result. A result for a closed or
    /// reopened sheet is dropped and its cache copies are removed again.
    pub(crate) fn attach_sheet_finish_import(
        &mut self,
        generation: u64,
        result: Result<attach_sheet::ImportedSelection, String>,
        cx: &mut Context<Self>,
    ) {
        let live = self
            .attach_sheet
            .as_ref()
            .is_some_and(|draft| draft.generation == generation);
        let attach_sheet::ImportedSelection {
            attachments,
            imported,
        } = match result {
            Ok(imported) => imported,
            Err(message) => {
                // A failed batch already deleted its own cache copies.
                if live && let Some(draft) = self.attach_sheet.as_mut() {
                    draft.importing = false;
                    draft.error = Some(message);
                }
                cx.notify();
                return;
            }
        };
        if !live {
            // The sheet was closed/cancelled while the worker was copying.
            attach_sheet::discard_unused_imports(&imported, &[]);
            return;
        }

        let server_index = {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config)
        };
        let (Some(server_index), Some(_chat)) = (server_index, self.selected_chat) else {
            attach_sheet::discard_unused_imports(&imported, &[]);
            if let Some(draft) = self.attach_sheet.as_mut() {
                draft.importing = false;
                draft.error = Some("нет активного чата".to_string());
            }
            cx.notify();
            return;
        };

        // The composer may already carry attachments from before the sheet;
        // the protocol cap covers the combined list.
        let available =
            crate::protocol::MAX_MESSAGE_ATTACHMENTS.saturating_sub(self.message_attachments.len());
        if attachments.len() > available {
            attach_sheet::discard_unused_imports(&imported, &[]);
            if let Some(draft) = self.attach_sheet.as_mut() {
                draft.importing = false;
                draft.error = Some(format!(
                    "Не больше {} файлов с учётом уже прикреплённых",
                    crate::protocol::MAX_MESSAGE_ATTACHMENTS
                ));
            }
            cx.notify();
            return;
        }

        // Merge the caption within the message byte limit before queueing
        // anything: a rejected merge keeps the sheet (and its caption and
        // selection) open and leaves no upload behind.
        let caption = self
            .attach_sheet
            .as_ref()
            .map(|draft| draft.caption.trim().to_string())
            .unwrap_or_default();
        let draft_was_empty = self.message_draft.is_empty();
        let merged = if caption.is_empty() {
            None
        } else {
            match attach_sheet::merge_caption(&self.message_draft, &caption) {
                attach_sheet::CaptionMerge::Merged { text, truncated } => Some((text, truncated)),
                attach_sheet::CaptionMerge::Rejected => {
                    attach_sheet::discard_unused_imports(&imported, &[]);
                    if let Some(draft) = self.attach_sheet.as_mut() {
                        draft.importing = false;
                        draft.error = Some(
                            "Подпись не помещается: поле сообщения почти заполнено".to_string(),
                        );
                    }
                    cx.notify();
                    return;
                }
            }
        };

        let net = cx.global::<NetGlobal>().net.clone();
        let mut queued = Vec::with_capacity(attachments.len());
        // Paths already handed to the upload queue; their cache copies must
        // stay so the queued uploads can still read them. On a partial
        // `queue_upload` failure the batch is not attached to the composer, but
        // the uploads queued before the failing file keep running in the net
        // layer and are only cleaned up with the rest of the cache later.
        let mut queued_paths = Vec::with_capacity(imported.len());
        for attachment in attachments {
            if !net.queue_upload(
                server_index,
                attachment.path.clone(),
                attachment.sha256.clone(),
            ) {
                attach_sheet::discard_unused_imports(&imported, &queued_paths);
                if let Some(draft) = self.attach_sheet.as_mut() {
                    draft.importing = false;
                    draft.error = Some("не удалось поставить файл в очередь".to_string());
                }
                cx.notify();
                return;
            }
            queued_paths.push(attachment.path.clone());
            queued.push(attachment);
        }

        match self.attach_sheet.as_mut() {
            Some(draft) => {
                draft.importing = false;
                draft.selection.clear();
                draft.caption_focused = false;
                draft.error = None;
                draft.caption.clear();
            }
            None => return,
        }

        self.message_attachments.extend(queued);
        let mut truncated = false;
        if let Some((text, cut)) = merged {
            if draft_was_empty {
                self.message_formatting.clear();
            }
            // The caption bytes were merged by `attach_sheet::merge_caption`;
            // an existing draft prefix is byte-identical, so its formatting
            // span offsets stay valid.
            self.message_draft = text;
            self.message_cursor = TextCursor::at_end(&self.message_draft);
            truncated = cut;
        }
        self.message_error =
            truncated.then(|| "Подпись обрезана: сообщение длиннее допустимого".to_string());
        // The user already pressed Send: the message goes out as soon as the
        // uploads are stored (see `maybe_auto_submit` in `render`). A truncated
        // caption stays in the composer instead — auto-submitting would clear
        // `message_error` and the draft on the next frame and hide that the
        // caption was cut, so the user reads the warning and sends manually.
        self.message_auto_submit = !truncated;
        self.begin_attach_sheet_close(cx);
        cx.notify();
    }

    /// Backdrop tap and Android Back/Escape: slides the sheet down and drops
    /// the draft once the tween settles (render unmounts it).
    pub fn close_attach_sheet(
        &mut self,
        _event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.attach_sheet.is_none() {
            return;
        }
        self.begin_attach_sheet_close(cx);
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    /// Starts the closing slide. The draft stays mounted during the animation;
    /// its serial is bumped so an in-flight import result is discarded.
    pub(super) fn begin_attach_sheet_close(&mut self, cx: &mut Context<Self>) {
        if self.attach_sheet.is_none() {
            return;
        }
        if self.attach_sheet_anim.target() > f32::EPSILON {
            self.attach_sheet_anim
                .animate_to_with(0.0, Instant::now(), attach_sheet::SHEET_CLOSE);
        }
        self.attach_sheet_drag = SheetDrag::default();
        if let Some(draft) = self.attach_sheet.as_mut() {
            draft.caption_focused = false;
            draft.importing = false;
            draft.generation = draft.generation.wrapping_add(1);
        }
        cx.notify();
    }

    /// Touch pan over the sheet: a downward drag moves the sheet towards the
    /// closed position and a release settles through the shared tween with the
    /// finger's velocity (like the settings drawer swipe).
    pub(crate) fn handle_attach_sheet_pan(
        &mut self,
        phase: TouchPhase,
        dx: f32,
        dy: f32,
        sheet_height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match phase {
            TouchPhase::Started => {
                let now = Instant::now();
                let can_start = self.attach_sheet_anim.target() > f32::EPSILON
                    && self.attach_sheet.as_ref().is_some_and(|draft| {
                        // Dragging closes the sheet only while the grid is at
                        // its top; otherwise the pan scrolls the grid.
                        !draft.importing && f32::from(draft.grid_scroll.offset().y) <= 0.5
                    });
                if !can_start {
                    self.attach_sheet_drag = SheetDrag::default();
                    return;
                }
                self.attach_sheet_drag =
                    SheetDrag::start(self.attach_sheet_anim.value(now), dx, dy, now);
                self.advance_attach_sheet_drag(sheet_height, window, cx);
            }
            TouchPhase::Moved => {
                if !self.attach_sheet_drag.is_active() {
                    return;
                }
                self.attach_sheet_drag.follow(dx, dy, Instant::now());
                self.advance_attach_sheet_drag(sheet_height, window, cx);
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if phase == TouchPhase::Ended && self.attach_sheet_drag.is_active() {
                    self.attach_sheet_drag.follow(dx, dy, Instant::now());
                    self.advance_attach_sheet_drag(sheet_height, window, cx);
                }
                let now = Instant::now();
                let claimed = self.attach_sheet_drag.is_dragging();
                let velocity = if claimed && phase == TouchPhase::Ended {
                    self.attach_sheet_drag.velocity(now)
                } else {
                    0.0
                };
                self.attach_sheet_drag = SheetDrag::default();
                if !claimed {
                    return;
                }
                let progress = self.attach_sheet_anim.value(now);
                let open = attach_sheet::sheet_swipe_settles_open(progress, velocity, sheet_height);
                let target = if open { 1.0 } else { 0.0 };
                let progress_velocity = if sheet_height > 0.0 {
                    -velocity / sheet_height
                } else {
                    0.0
                };
                self.attach_sheet_anim.settle_to(
                    target,
                    now,
                    progress_velocity,
                    attach_sheet::SHEET_SETTLE,
                );
                if !open {
                    if let Some(draft) = self.attach_sheet.as_mut() {
                        draft.caption_focused = false;
                        draft.importing = false;
                        draft.generation = draft.generation.wrapping_add(1);
                    }
                    window.focus(&self.key_focus, cx);
                    crate::client::keyboard::hide_keyboard();
                }
                cx.notify();
            }
        }
    }

    /// Claims the pan once it clears the slop and moves the sheet with the
    /// finger. An unclaimed pan keeps scrolling the grid as before.
    fn advance_attach_sheet_drag(
        &mut self,
        sheet_height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if sheet_height <= 0.0 {
            self.attach_sheet_drag = SheetDrag::default();
            return;
        }
        if self.attach_sheet_drag.claimed_at().is_none() {
            if !attach_sheet::sheet_swipe_claim(
                self.attach_sheet_drag.travel_x(),
                self.attach_sheet_drag.travel_y(),
            ) {
                return;
            }
            if self.attach_sheet_drag.from() <= 0.0 {
                return;
            }
            self.attach_sheet_drag.claim();
            // Claim the touch so the grid does not scroll under the sheet; the
            // listener runs in the capture phase, so this also skips the grid's
            // bubble scroll handler for the rest of the gesture.
            window.prevent_default();
            cx.stop_propagation();
        }
        let claimed_at = self
            .attach_sheet_drag
            .claimed_at()
            .unwrap_or_else(|| self.attach_sheet_drag.travel_y());
        let progress = attach_sheet::sheet_swipe_progress(
            self.attach_sheet_drag.from(),
            self.attach_sheet_drag.travel_y() - claimed_at,
            sheet_height,
        );
        self.attach_sheet_anim.set(progress);
        cx.notify();
    }

    /// Sends the message queued by the sheet once every attachment is stored.
    /// Runs at the top of every frame; an upload error cancels the automatic
    /// send and surfaces the error in the composer.
    pub(super) fn maybe_auto_submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.message_auto_submit {
            return;
        }
        if self.selected_chat.is_none() || self.message_attachments.is_empty() {
            self.message_auto_submit = false;
            return;
        }
        let server_index = {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config)
        };
        let Some(server_index) = server_index else {
            self.message_auto_submit = false;
            return;
        };
        let net = cx.global::<NetGlobal>().net.clone();
        if let Some(error) = self
            .message_attachments
            .iter()
            .find_map(|attachment| net.upload_error(server_index, &attachment.sha256))
        {
            self.message_auto_submit = false;
            self.message_error = Some(error);
            cx.notify();
            return;
        }
        if self
            .message_attachments
            .iter()
            .all(|attachment| net.is_uploaded(server_index, &attachment.sha256))
        {
            self.message_auto_submit = false;
            self.submit_message(window, cx);
        }
    }

    pub fn send_message(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_message(window, cx);
    }

    /// Queues the input as a message. Files must be fully uploaded first so a
    /// message never references bytes the server does not have yet.
    pub(super) fn submit_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = self.selected_chat else {
            return;
        };
        let text = self.message_draft.trim().to_string();
        if text.is_empty() && self.message_attachments.is_empty() {
            return;
        }
        // Protocol ranges describe the trimmed text the reader renders.
        let formatting = formatting::to_protocol(&formatting::trimmed(
            &self.message_formatting,
            &self.message_draft,
        ));

        let server_index = {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config)
        };
        let Some(server_index) = server_index else {
            self.message_error = Some("нет активного сервера".to_string());
            cx.notify();
            return;
        };

        let net = cx.global::<NetGlobal>().net.clone();
        if let Some(attachment) = self
            .message_attachments
            .iter()
            .find(|attachment| !net.is_uploaded(server_index, &attachment.sha256))
        {
            let error = net
                .upload_error(server_index, &attachment.sha256)
                .unwrap_or_else(|| "файл ещё загружается".to_string());
            self.message_error = Some(error);
            cx.notify();
            return;
        }

        let attachments = self
            .message_attachments
            .iter()
            .map(|attachment| attachment.attachment.clone())
            .collect::<Vec<_>>();

        net.queue_message(
            server_index,
            chat,
            SizedContent { text },
            formatting,
            attachments,
        );

        self.message_draft.clear();
        self.message_formatting.clear();
        self.message_cursor = TextCursor::default();
        self.message_scroll.reset();
        self.message_attachments.clear();
        self.message_error = None;
        self.message_auto_submit = false;
        self.message_focused = false;
        self.message_list.set_follow_mode(FollowMode::Tail);
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }
}
