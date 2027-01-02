//! Text input state: focus, carets and selections, click/drag/context-menu
//! handling, edit commands and the shared file-attachment path.
use gpui::{
    App, ClipboardEntry, ClipboardItem, Context, KeyDownEvent, LongPressEvent, SharedString,
    TouchPhase, WeakEntity, Window,
};
use std::path::PathBuf;
use std::time::Instant;

use crate::client::config::ClientConfig;
use crate::client::formatting;
use crate::client::frames::chat;
use crate::client::frames::chat_dialog;
use crate::client::frames::chat_info;
use crate::client::frames::server_dialog;
use crate::client::frames::settings::SettingsPage;
use crate::client::net::NetGlobal;
use crate::client::widgets::text_edit::{self, TextCursor, TextLimit};
use crate::protocol::MAX_MESSAGE_ATTACHMENTS;

use super::*;

/// What a click inside a text field does, by click count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FieldTap {
    /// 1: place the caret under the pointer.
    Caret,
    /// 2: select the word under the pointer.
    Word,
    /// 3 or more: select the whole field.
    All,
}

fn field_tap(click_count: usize) -> FieldTap {
    match click_count {
        0 | 1 => FieldTap::Caret,
        2 => FieldTap::Word,
        _ => FieldTap::All,
    }
}

impl MainView {
    /// Focuses the invisible key anchor and opens the software keyboard.
    ///
    /// Tapping an input must always *show* the IME. Toggling would close an
    /// already visible keyboard, and a local "shown" flag goes stale as soon
    /// as the user hides the IME with the system back button.
    pub(super) fn focus_text_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::show_keyboard();
        cx.notify();
    }

    /// The field that currently receives editing. Mirrors the priority used by
    /// [`MainView::root_key`] so typing never goes to a hidden field.
    fn focused_target(&self) -> Option<EditTarget> {
        if self.recovery_server.is_some() {
            return self.recovery_focused.then_some(EditTarget::Recovery);
        }
        if self.account_dialog.is_some() {
            return self
                .account_dialog
                .as_ref()
                .filter(|draft| draft.focused)
                .map(|_| EditTarget::Account);
        }
        if self.server_dialog.is_some() {
            return self
                .server_dialog
                .as_ref()
                .filter(|draft| draft.focused)
                .map(|draft| EditTarget::Server(draft.field));
        }
        if self.chat_dialog.is_some() {
            return self
                .chat_dialog
                .as_ref()
                .filter(|draft| draft.focused)
                .map(|draft| EditTarget::Chat(draft.field));
        }
        if self.chat_info.is_some() {
            return self
                .chat_info
                .as_ref()
                .filter(|draft| draft.focused)
                .map(|draft| EditTarget::ChatInfo(draft.field));
        }
        // The attachment sheet sits above the composer; while it is open only
        // its caption field can own typing.
        if let Some(draft) = self.attach_sheet.as_ref() {
            return draft.caption_focused.then_some(EditTarget::AttachCaption);
        }
        if self.settings_page == Some(SettingsPage::Appearance) {
            return self
                .theme_edit
                .as_ref()
                .and_then(|draft| draft.focused)
                .map(EditTarget::ThemeColor);
        }
        if self.selected_chat.is_some() && self.message_focused {
            return Some(EditTarget::Message);
        }
        None
    }

    /// Keeps the stored cursor in step with focus. Moving focus to another
    /// field starts a fresh caret at its end.
    pub(super) fn sync_edit_target(&mut self) -> Option<EditTarget> {
        let target = self.focused_target();
        if self.edit_target != target {
            self.edit_target = target;
            if let Some(target) = target {
                if let Some((text, cursor, _, _)) = self.edit_field(target) {
                    *cursor = TextCursor::at_end(text);
                }
            }
        }
        target
    }

    /// Mutable access to a field's value and cursor, plus its typing rules.
    fn edit_field(
        &mut self,
        target: EditTarget,
    ) -> Option<(&mut String, &mut TextCursor, TextLimit, fn(char) -> bool)> {
        let (text, cursor, limit, accept): (
            &mut String,
            &mut TextCursor,
            TextLimit,
            fn(char) -> bool,
        ) = match target {
            EditTarget::Recovery => (
                &mut self.recovery_password,
                &mut self.recovery_cursor,
                TextLimit::bytes(1024),
                text_edit::any_char,
            ),
            EditTarget::Account => {
                let draft = self.account_dialog.as_mut()?;
                (
                    &mut draft.nickname,
                    &mut draft.edit,
                    TextLimit::chars(64),
                    text_edit::any_char,
                )
            }
            EditTarget::Server(field) => {
                let draft = self.server_dialog.as_mut()?;
                match field {
                    server_dialog::DialogField::Name => (
                        &mut draft.name,
                        &mut draft.edit,
                        TextLimit::chars(128),
                        text_edit::any_char,
                    ),
                    server_dialog::DialogField::Address => (
                        &mut draft.host_port,
                        &mut draft.edit,
                        TextLimit::chars(255),
                        text_edit::address_char,
                    ),
                    server_dialog::DialogField::Username => (
                        &mut draft.username,
                        &mut draft.edit,
                        TextLimit::chars(crate::protocol::MAX_USERNAME_SIZE),
                        text_edit::username_char,
                    ),
                    server_dialog::DialogField::ProfileNickname => (
                        &mut draft.profile_nickname,
                        &mut draft.edit,
                        TextLimit::chars(crate::protocol::MAX_NICKNAME_SIZE),
                        text_edit::any_char,
                    ),
                }
            }
            EditTarget::Chat(field) => {
                let draft = self.chat_dialog.as_mut()?;
                match field {
                    chat_dialog::ChatField::Name => (
                        &mut draft.name,
                        &mut draft.edit,
                        TextLimit::chars(64),
                        text_edit::any_char,
                    ),
                    chat_dialog::ChatField::Description => (
                        &mut draft.description,
                        &mut draft.edit,
                        TextLimit::chars(1024),
                        text_edit::any_char,
                    ),
                    chat_dialog::ChatField::Members => (
                        &mut draft.members_raw,
                        &mut draft.edit,
                        TextLimit::chars(256),
                        text_edit::any_char,
                    ),
                }
            }
            EditTarget::ChatInfo(field) => {
                let draft = self.chat_info.as_mut()?;
                match field {
                    chat_info::ChatInfoField::Name => (
                        &mut draft.name,
                        &mut draft.cursor,
                        TextLimit::chars(64),
                        text_edit::any_char,
                    ),
                    chat_info::ChatInfoField::Description => (
                        &mut draft.description,
                        &mut draft.cursor,
                        TextLimit::chars(1024),
                        text_edit::any_char,
                    ),
                    chat_info::ChatInfoField::Member => (
                        &mut draft.member_input,
                        &mut draft.cursor,
                        TextLimit::chars(256),
                        text_edit::any_char,
                    ),
                }
            }
            EditTarget::ThemeColor(index) => {
                let draft = self.theme_edit.as_mut()?;
                let (text, cursor) = draft.field_mut(index)?;
                (text, cursor, TextLimit::chars(9), text_edit::hex_char)
            }
            EditTarget::AttachCaption => {
                let draft = self.attach_sheet.as_mut()?;
                (
                    &mut draft.caption,
                    &mut draft.caption_cursor,
                    TextLimit::chars(crate::client::frames::chat::attach_sheet::CAPTION_LIMIT),
                    text_edit::any_char,
                )
            }
            EditTarget::Message => (
                &mut self.message_draft,
                &mut self.message_cursor,
                TextLimit::bytes(crate::protocol::MAX_CHATMESSAGE_SIZE),
                text_edit::multiline_char,
            ),
        };
        cursor.clamp(text);
        Some((text, cursor, limit, accept))
    }

    pub(super) fn with_edit<R>(
        &mut self,
        target: EditTarget,
        edit: impl FnOnce(&mut String, &mut TextCursor, TextLimit, fn(char) -> bool) -> R,
    ) -> Option<R> {
        let (before, result) = {
            let (text, cursor, limit, accept) = self.edit_field(target)?;
            // Only the message field carries author formatting; every other
            // field edits plain text and pays nothing extra.
            let before = (target == EditTarget::Message).then(|| text.clone());
            let result = edit(text, cursor, limit, accept);
            (before, result)
        };
        if let Some(before) = before {
            self.message_formatting = formatting::transform_after_edit(
                &self.message_formatting,
                &before,
                &self.message_draft,
            );
        }
        Some(result)
    }

    /// Focuses a field without touching where the caret is.
    fn focus_field(&mut self, target: EditTarget) {
        match target {
            EditTarget::Recovery => self.recovery_focused = true,
            EditTarget::Account => {
                if let Some(draft) = self.account_dialog.as_mut() {
                    draft.focused = true;
                }
            }
            EditTarget::Server(field) => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    draft.field = field;
                    draft.focused = true;
                }
            }
            EditTarget::Chat(field) => {
                if let Some(draft) = self.chat_dialog.as_mut() {
                    draft.field = field;
                    draft.focused = true;
                }
            }
            EditTarget::ChatInfo(field) => {
                if let Some(draft) = self.chat_info.as_mut() {
                    draft.field = field;
                    draft.focused = true;
                }
            }
            EditTarget::ThemeColor(index) => {
                if let Some(draft) = self.theme_edit.as_mut() {
                    draft.focused = Some(index);
                }
            }
            EditTarget::AttachCaption => {
                if let Some(draft) = self.attach_sheet.as_mut() {
                    draft.caption_focused = true;
                }
            }
            EditTarget::Message => self.message_focused = true,
        }
    }

    /// Places the caret at `index`, used by taps inside a field.
    fn set_target_cursor(&mut self, target: EditTarget, index: usize) {
        if let Some((text, cursor, _, _)) = self.edit_field(target) {
            let len = text.chars().count();
            *cursor = TextCursor::collapsed(index.min(len));
        }
        self.edit_target = Some(target);
    }

    /// Left click inside a field: focus it, move the caret, open the IME.
    /// A double click selects the word under the pointer and a triple click
    /// selects the whole field; both then open the same menu a long press and
    /// right click show. The caret placement is the click-1 behaviour.
    fn field_clicked(
        &mut self,
        target: EditTarget,
        index: usize,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        self.focus_field(target);
        let tap = field_tap(event.click_count);
        match tap {
            FieldTap::Caret => self.set_target_cursor(target, index),
            FieldTap::Word => {
                self.edit_target = Some(target);
                let _ = self.with_edit(target, |text, cursor, _, _| {
                    let word = text_edit::word_range(text, index);
                    *cursor = TextCursor {
                        anchor: word.start,
                        cursor: word.end,
                    };
                });
            }
            FieldTap::All => {
                self.edit_target = Some(target);
                let _ = self.with_edit(target, |text, cursor, _, _| {
                    text_edit::select_all(text, cursor);
                });
            }
        }
        if tap != FieldTap::Caret {
            self.show_context_menu(
                MenuTarget::Field(target),
                f32::from(event.position.x),
                f32::from(event.position.y),
                None,
                cx,
            );
        }
        self.focus_text_input(window, cx);
    }

    /// Pointer moved while the left button is held inside the focused field:
    /// keep the click anchor and move the caret, which grows the selection.
    fn field_dragged(
        &mut self,
        target: EditTarget,
        index: usize,
        _event: &gpui::MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.edit_target != Some(target) {
            return;
        }
        let Some((text, cursor, _, _)) = self.edit_field(target) else {
            return;
        };
        let len = text.chars().count();
        let next = index.min(len);
        if cursor.cursor != next {
            cursor.cursor = next;
            cx.notify();
        }
    }

    /// Right click inside a field: keep a selection if there is one, otherwise
    /// place the caret, then show the clipboard menu.
    fn field_context(
        &mut self,
        target: EditTarget,
        index: usize,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_field(target);
        let switched = self.edit_target != Some(target);
        self.edit_target = Some(target);
        let has_selection = !switched
            && self
                .with_edit(target, |_, cursor, _, _| cursor.has_selection())
                .unwrap_or(false);
        if !has_selection {
            self.set_target_cursor(target, index);
        }
        self.show_context_menu(
            MenuTarget::Field(target),
            f32::from(event.position.x),
            f32::from(event.position.y),
            None,
            cx,
        );
        self.focus_text_input(window, cx);
    }

    /// Long press inside a field: select the word under the finger (or place
    /// the caret when the press missed a word) and open the same menu as a
    /// right click, anchored at the press point.
    fn field_long_pressed(
        &mut self,
        target: EditTarget,
        index: usize,
        event: &LongPressEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The composer stays painted under an open dialog or media viewer. A
        // press there belongs to the top layer, not to the hidden field.
        if self.has_open_overlay() || self.media_viewer.is_some() || self.selected_chat.is_none() {
            return;
        }
        self.focus_field(target);
        self.edit_target = Some(target);
        let _ = self.with_edit(target, |text, cursor, _, _| {
            let word = text_edit::word_range(text, index);
            *cursor = TextCursor {
                anchor: word.start,
                cursor: word.end,
            };
        });
        self.show_context_menu(
            MenuTarget::Field(target),
            f32::from(event.start_position.x),
            f32::from(event.start_position.y),
            None,
            cx,
        );
        self.focus_text_input(window, cx);
        cx.notify();
    }

    /// Opens the context menu for a message bubble. `text` is the selected
    /// substring when the long press landed on a word or a link, or the whole
    /// trimmed message when it landed on whitespace/punctuation. `anchor` is the
    /// window rectangle of that selection when it is measurable, so the panel
    /// can sit over the highlighted words.
    pub(crate) fn open_message_context(
        &mut self,
        text: SharedString,
        x: f32,
        y: f32,
        anchor: Option<WindowRect>,
        cx: &mut Context<Self>,
    ) {
        // A press over a dialog or the media viewer belongs to that top layer
        // even though the bubble is still painted.
        if self.has_open_overlay() || self.media_viewer.is_some() || self.selected_chat.is_none() {
            return;
        }
        // An already-open menu keeps its panel and glides to the new anchor
        // instead of closing and reopening.
        self.show_context_menu(MenuTarget::Message(text), x, y, anchor, cx);
    }

    /// Whether a context menu is currently on screen. Read by the message
    /// gesture so a right click does not retarget it through the backdrop.
    pub(crate) fn context_menu_open(&self) -> bool {
        self.context_menu.is_some()
    }

    /// Shows the context menu, or retargets the one already on screen. A fresh
    /// panel is placed and faded in by the next render; an open panel keeps its
    /// items and glides from its painted position to the new anchor.
    fn show_context_menu(
        &mut self,
        target: MenuTarget,
        x: f32,
        y: f32,
        anchor: Option<WindowRect>,
        cx: &mut Context<Self>,
    ) {
        if self.context_menu.is_none() {
            let now = Instant::now();
            self.menu_fresh = true;
            // Seed at the press point; the render snaps the panel to its
            // placed position before the appearance tween becomes visible.
            self.menu_x.set(x);
            self.menu_y.set(y);
            self.menu_appear.set(0.0);
            self.menu_appear.animate_to_with(1.0, now, MENU_APPEAR);
        }
        self.context_menu = Some(ContextMenuState {
            target,
            x,
            y,
            anchor,
        });
        cx.notify();
    }

    fn clear_edit_feedback(&mut self, target: EditTarget) {
        match target {
            EditTarget::Recovery => self.recovery_error = None,
            EditTarget::Account => {
                if let Some(draft) = self.account_dialog.as_mut() {
                    draft.error = None;
                }
            }
            EditTarget::Server(_) => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    draft.error = None;
                }
            }
            EditTarget::Chat(_) => {
                if let Some(draft) = self.chat_dialog.as_mut() {
                    draft.error = None;
                }
            }
            EditTarget::ChatInfo(_) => {
                if let Some(draft) = self.chat_info.as_mut() {
                    draft.error = None;
                }
            }
            EditTarget::ThemeColor(_) => {
                if let Some(draft) = self.theme_edit.as_mut() {
                    draft.error = None;
                }
            }
            EditTarget::AttachCaption => {
                if let Some(draft) = self.attach_sheet.as_mut() {
                    draft.error = None;
                }
            }
            EditTarget::Message => self.message_error = None,
        }
    }

    /// Handles editing keys and clipboard shortcuts for the focused field.
    /// Returns `false` for keys the dialogs still own (Enter, Tab, Escape).
    pub(super) fn handle_edit_key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.sync_edit_target() else {
            return false;
        };
        let keystroke = &event.keystroke;
        let key = keystroke.key.as_str();
        let extend = keystroke.modifiers.shift;
        let command = keystroke.modifiers.control || keystroke.modifiers.platform;
        let mut changed = true;

        if command {
            match key {
                "a" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::select_all(text, cursor)
                    });
                }
                "c" => self.edit_copy(target, cx),
                "x" => self.edit_cut(target, cx),
                "v" => self.edit_paste(target, cx),
                "left" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::move_word(text, cursor, -1, extend)
                    });
                }
                "right" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::move_word(text, cursor, 1, extend)
                    });
                }
                "home" => {
                    let _ = self.with_edit(target, |_, cursor, _, _| {
                        text_edit::move_home(cursor, extend)
                    });
                }
                "end" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::move_end(text, cursor, extend)
                    });
                }
                "backspace" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::delete_word(text, cursor, -1)
                    });
                }
                "delete" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::delete_word(text, cursor, 1)
                    });
                }
                _ => changed = false,
            }
        } else if keystroke.modifiers.alt || keystroke.modifiers.function {
            changed = false;
        } else {
            match key {
                "left" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::move_horizontal(text, cursor, -1, extend)
                    });
                }
                "right" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::move_horizontal(text, cursor, 1, extend)
                    });
                }
                "home" | "up" => {
                    let _ = self.with_edit(target, |_, cursor, _, _| {
                        text_edit::move_home(cursor, extend)
                    });
                }
                "end" | "down" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::move_end(text, cursor, extend)
                    });
                }
                "backspace" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::backspace(text, cursor)
                    });
                }
                "delete" => {
                    let _ = self.with_edit(target, |text, cursor, _, _| {
                        text_edit::delete_forward(text, cursor)
                    });
                }
                "enter" | "return" => {
                    // The message input is multi-line: Shift+Enter on desktop
                    // and Enter from the Android IME insert a line break.
                    // Sending on Android happens only through the button.
                    let newline = target == EditTarget::Message
                        && (cfg!(target_os = "android") || keystroke.modifiers.shift);
                    if newline {
                        let _ = self.with_edit(target, |text, cursor, limit, accept| {
                            text_edit::insert(text, cursor, "\n", accept, limit)
                        });
                    } else {
                        changed = false;
                    }
                }
                "tab" | "escape" => changed = false,
                _ => {
                    let input = if key == "space" {
                        " "
                    } else {
                        keystroke.key_char.as_deref().unwrap_or("")
                    };
                    if input.is_empty() {
                        changed = false;
                    } else {
                        let _ = self.with_edit(target, |text, cursor, limit, accept| {
                            text_edit::insert(text, cursor, input, accept, limit)
                        });
                    }
                }
            }
        }

        if changed {
            self.clear_edit_feedback(target);
            if matches!(target, EditTarget::ThemeColor(_)) {
                self.apply_theme_edit(cx);
            }
            cx.notify();
        }
        changed
    }

    fn edit_copy(&mut self, target: EditTarget, cx: &mut Context<Self>) {
        let selected = self
            .with_edit(target, |text, cursor, _, _| {
                text_edit::selected_text(text, cursor).map(str::to_string)
            })
            .flatten();
        if let Some(selected) = selected {
            cx.write_to_clipboard(ClipboardItem::new_string(selected));
        }
    }

    fn edit_cut(&mut self, target: EditTarget, cx: &mut Context<Self>) {
        self.edit_copy(target, cx);
        let _ = self.with_edit(target, |text, cursor, _, _| {
            text_edit::delete_selection(text, cursor)
        });
    }

    /// Pastes text into the field, or uploads files when the message input is
    /// the target and the clipboard contains paths.
    fn edit_paste(&mut self, target: EditTarget, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        let mut text = None;
        let mut files: Vec<PathBuf> = Vec::new();
        for entry in item.entries {
            match entry {
                ClipboardEntry::String(value) => text = Some(value.text),
                ClipboardEntry::ExternalPaths(paths) => files.extend(paths.paths().iter().cloned()),
                ClipboardEntry::Image(_) => {}
            }
        }

        if target.accepts_files() && !files.is_empty() {
            self.attach_paths(files, cx);
            return;
        }

        if let Some(text) = text {
            let _ = self.with_edit(target, |value, cursor, limit, accept| {
                text_edit::insert(value, cursor, &text, accept, limit)
            });
        }
    }

    pub(super) fn context_menu_action(&mut self, command: EditCommand, cx: &mut Context<Self>) {
        let Some(menu) = self.context_menu.take() else {
            return;
        };
        self.menu_fresh = false;
        self.menu_appear.set(0.0);
        let target = match menu.target {
            MenuTarget::Field(target) => {
                match command {
                    EditCommand::Cut => self.edit_cut(target, cx),
                    EditCommand::Copy => self.edit_copy(target, cx),
                    EditCommand::Paste => self.edit_paste(target, cx),
                    EditCommand::SelectAll => {
                        let _ = self.with_edit(target, |text, cursor, _, _| {
                            text_edit::select_all(text, cursor)
                        });
                    }
                    EditCommand::Format(toggle) => {
                        if target == EditTarget::Message {
                            let range = self
                                .with_edit(target, |text, cursor, _, _| {
                                    let selection = cursor.range();
                                    text_edit::byte_index(text, selection.start)
                                        ..text_edit::byte_index(text, selection.end)
                                })
                                .unwrap_or(0..0);
                            if range.start < range.end {
                                self.message_formatting =
                                    formatting::toggle(&self.message_formatting, range, toggle);
                            }
                        }
                    }
                }
                Some(target)
            }
            MenuTarget::Message(text) => {
                // Copy the live bubble selection when one is still active, so
                // it wins over the payload captured when the menu opened, and
                // fall back to the whole message for a press on whitespace.
                if command == EditCommand::Copy {
                    let copy = chat::message_selection::selected_text_for(text.as_str())
                        .unwrap_or_else(|| text.to_string());
                    cx.write_to_clipboard(ClipboardItem::new_string(copy));
                }
                chat::message_selection::clear();
                None
            }
        };
        if let Some(target) = target
            && matches!(target, EditTarget::ThemeColor(_))
        {
            self.apply_theme_edit(cx);
        }
        cx.notify();
    }

    pub(super) fn close_context_menu(
        &mut self,
        event: &gpui::MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A double tap opens the menu already, and the third tap of the same
        // sequence then lands on this backdrop instead of the field or bubble
        // it covers: gpui reports that press as `click_count == 3`. Finish the
        // gesture by selecting everything and keep the menu up, rather than
        // treating the continuation of the tap sequence as an outside click.
        let target = self.context_menu.as_ref().map(|menu| menu.target.clone());
        if event.click_count >= 3
            && let Some(target) = target
        {
            let finished = match target {
                MenuTarget::Field(target) => self
                    .with_edit(target, |text, cursor, _, _| {
                        text_edit::select_all(text, cursor);
                    })
                    .is_some(),
                MenuTarget::Message(text) => {
                    chat::message_selection::select_all_text(text.as_str())
                }
            };
            if finished {
                cx.notify();
                return;
            }
        }
        if self.context_menu.take().is_some() {
            self.menu_fresh = false;
            self.menu_appear.set(0.0);
            chat::message_selection::clear();
            cx.notify();
        }
    }

    /// Right click outside an open menu: glide the panel to the press point
    /// instead of closing and reopening it. The target and its selection stay
    /// unchanged, so only the position moves.
    pub(super) fn move_context_menu(
        &mut self,
        event: &gpui::MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.context_menu.as_mut() else {
            return;
        };
        let x = f32::from(event.position.x);
        let y = f32::from(event.position.y);
        menu.x = x;
        menu.y = y;
        // A bubble menu re-centers on the pointer; a field menu keeps its
        // left-aligned press-point behaviour.
        menu.anchor = match &menu.target {
            MenuTarget::Field(_) => None,
            MenuTarget::Message(_) => Some((x, y, 0.0, 0.0)),
        };
        cx.notify();
    }

    /// Ctrl+V of files, and the file picker, share this queueing path.
    pub(super) fn attach_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let server_index = {
            let config = cx.global::<ClientConfig>();
            self.active_server_index(&config)
        };
        let Some(server_index) = server_index else {
            return;
        };
        let net = cx.global::<NetGlobal>().net.clone();

        for path in paths {
            if self.message_attachments.len() >= MAX_MESSAGE_ATTACHMENTS {
                self.message_error = Some(format!("не больше {MAX_MESSAGE_ATTACHMENTS} файлов"));
                break;
            }
            match chat::pending_attachment(&path) {
                Ok(attachment) => {
                    if net.queue_upload(
                        server_index,
                        attachment.path.clone(),
                        attachment.sha256.clone(),
                    ) {
                        self.message_attachments.push(attachment);
                        self.message_error = None;
                    } else {
                        self.message_error =
                            Some("не удалось поставить файл в очередь".to_string());
                    }
                }
                Err(err) => self.message_error = Some(err),
            }
        }
        cx.notify();
    }

    /// Drops focus from every input and hides the software keyboard. Bound to
    /// taps outside a field, both in dialogs and in the chat pane.
    pub fn dismiss_text_input(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recovery_focused = false;
        self.message_focused = false;
        self.context_menu = None;
        chat::message_selection::clear();
        if let Some(draft) = self.account_dialog.as_mut() {
            draft.focused = false;
        }
        if let Some(draft) = self.server_dialog.as_mut() {
            draft.focused = false;
        }
        if let Some(draft) = self.chat_dialog.as_mut() {
            draft.focused = false;
        }
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.focused = None;
        }
        if let Some(draft) = self.attach_sheet.as_mut() {
            draft.caption_focused = false;
        }
        window.focus(&self.key_focus, cx);
        crate::client::keyboard::hide_keyboard();
        cx.notify();
    }

    /// Tap on the recovery-password field: focus it and open the keyboard.
    pub fn focus_recovery_input(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.recovery_focused = true;
        self.focus_text_input(window, cx);
    }
}

/// Builds the left-click handler stored by a [`TextField`]. The field reports
/// the character index under the pointer; the view focuses and places the
/// caret there.
pub(crate) fn field_activate(
    cx: &mut Context<MainView>,
    target: EditTarget,
) -> impl Fn(usize, &gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
    let view = cx.entity();
    move |index, event, window, cx| {
        let _ = view.update(cx, |view, cx| {
            view.field_clicked(target, index, event, window, cx);
        });
    }
}

/// Builds the right-click handler stored by a [`TextField`].
pub(crate) fn field_context(
    cx: &mut Context<MainView>,
    target: EditTarget,
) -> impl Fn(usize, &gpui::MouseDownEvent, &mut Window, &mut gpui::App) + 'static {
    let view = cx.entity();
    move |index, event, window, cx| {
        let _ = view.update(cx, |view, cx| {
            view.field_context(target, index, event, window, cx);
        });
    }
}

/// Builds the drag handler stored by a [`TextField`]; it extends the selection
/// from the click anchor while the left button is held.
pub(crate) fn field_drag(
    cx: &mut Context<MainView>,
    target: EditTarget,
) -> impl Fn(usize, &gpui::MouseMoveEvent, &mut Window, &mut gpui::App) + 'static {
    let view = cx.entity();
    move |index, event, window, cx| {
        let _ = view.update(cx, |view, cx| {
            view.field_dragged(target, index, event, window, cx);
        });
    }
}

/// Builds the long-press handler stored by a [`TextField`]. The gesture itself
/// (touch slop, hold duration, cancellation on a pan) is recognized by the
/// window before this runs.
pub(crate) fn field_long_press(
    cx: &mut Context<MainView>,
    target: EditTarget,
) -> impl Fn(usize, &LongPressEvent, &mut Window, &mut gpui::App) + 'static {
    let view = cx.entity();
    move |index, event, window, cx| {
        let _ = view.update(cx, |view, cx| {
            view.field_long_pressed(target, index, event, window, cx);
        });
    }
}

/// Whether a long-press sample should open a menu: the initial `Started` phase
/// inside the target element. Movement beyond the platform touch slop cancels
/// the press before this phase is offered. Later phases only finish or move the
/// already-open gesture, so they must not reopen the menu or let the release
/// also act as a tap.
pub(crate) fn accepts_long_press(phase: TouchPhase, inside: bool) -> bool {
    inside && phase == TouchPhase::Started
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_press_opens_once_on_the_started_phase() {
        assert!(accepts_long_press(TouchPhase::Started, true));
        // The release and the samples while the finger is held do not reopen
        // the menu (or run the tap path).
        assert!(!accepts_long_press(TouchPhase::Moved, true));
        assert!(!accepts_long_press(TouchPhase::Ended, true));
        assert!(!accepts_long_press(TouchPhase::Cancelled, true));
    }

    #[test]
    fn long_press_outside_the_element_is_ignored() {
        assert!(!accepts_long_press(TouchPhase::Started, false));
        assert!(!accepts_long_press(TouchPhase::Ended, false));
    }

    #[test]
    fn click_count_maps_to_caret_word_and_select_all() {
        assert_eq!(field_tap(0), FieldTap::Caret);
        assert_eq!(field_tap(1), FieldTap::Caret);
        assert_eq!(field_tap(2), FieldTap::Word);
        assert_eq!(field_tap(3), FieldTap::All);
        // Further taps keep selecting everything instead of wrapping around.
        assert_eq!(field_tap(4), FieldTap::All);
    }
}

/// Mirrors [`Context::listener`] for code that only has a plain [`App`].
///
/// Virtualized list items are built during layout, outside the view's render
/// borrow, so they cannot borrow a `Context<MainView>` to register handlers.
/// A weak handle is enough: the callback runs later, when the entity is free.
pub(crate) fn view_listener<E: ?Sized>(
    view: &WeakEntity<MainView>,
    listener: impl Fn(&mut MainView, &E, &mut Window, &mut Context<MainView>) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let view = view.clone();
    move |event: &E, window: &mut Window, cx: &mut App| {
        let _ = view.update(cx, |view, cx| listener(view, event, window, cx));
    }
}
