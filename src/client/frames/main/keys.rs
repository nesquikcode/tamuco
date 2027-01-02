//! Keyboard routing: root/message/recovery/dialog key handlers and the
//! Android IME text drain.
use gpui::{Context, KeyDownEvent, Window};
#[cfg(target_os = "android")]
use gpui::{Keystroke, Modifiers};

use crate::client::frames::chat_dialog;
use crate::client::frames::server_dialog;
use crate::client::net::NetGlobal;

use super::*;

/// Marks a handled key-down as consumed.
///
/// On Android the Back button is delivered as Escape. If nothing consumes it,
/// the Activity treats it as its own and finishes the app; `stop_propagation`
/// is what tells the platform that the app handled the press. On desktop this
/// only stops the event from bubbling past the root handler.
fn consume_back(escape: bool, cx: &mut gpui::App) {
    if escape {
        cx.stop_propagation();
    }
}

impl MainView {
    /// Typing in the active-chat input. Enter sends, Escape is reserved.
    fn message_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.message_focused {
            return;
        }
        let keystroke = &event.keystroke;
        if keystroke.modifiers.control
            || keystroke.modifiers.alt
            || keystroke.modifiers.platform
            || keystroke.modifiers.function
        {
            return;
        }

        match keystroke.key.as_str() {
            "backspace" => {
                self.message_draft.pop();
            }
            "enter" | "return" => {
                self.submit_message(window, cx);
                return;
            }
            // The soft keyboard's action key is delivered as Escape. Sending
            // on Android happens only through the button, so this just closes
            // the keyboard.
            "escape" if cfg!(target_os = "android") => {
                crate::client::keyboard::hide_keyboard();
                return;
            }
            "space" => self.push_message_char(' '),
            _ => {
                let Some(text) = keystroke.key_char.as_ref() else {
                    return;
                };
                for ch in text.chars() {
                    self.push_message_char(ch);
                }
            }
        }

        cx.notify();
    }

    fn push_message_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        if self.message_draft.len() + ch.len_utf8() < crate::protocol::MAX_CHATMESSAGE_SIZE {
            self.message_draft.push(ch);
        }
    }

    /// Routes keyboard input to the recovery popup first, then to the
    /// add-server dialog while one of them is open.
    /// Android only: the software keyboard delivers text asynchronously
    /// (see `mobile::take_ime_text`). Route it through the same key handling
    /// as a hardware keyboard by synthesizing [`KeyDownEvent`]s.
    /// "\x08" from the IME means backspace; a newline means the IME's "done"
    /// action commits the field (mapped to Enter).
    #[cfg(target_os = "android")]
    pub(super) fn drain_android_text_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inputs = crate::client::mobile::take_ime_text();
        if inputs.is_empty() {
            return;
        }
        for text in inputs {
            for ch in text.chars() {
                let (key, key_char) = match ch {
                    '\u{8}' => ("backspace", None),
                    '\n' => ("enter", None),
                    ' ' => ("space", Some(ch.to_string())),
                    c if c.is_control() => continue,
                    c => ("", Some(c.to_string())),
                };
                let event = KeyDownEvent {
                    keystroke: Keystroke {
                        key: key.to_string(),
                        key_char,
                        modifiers: Modifiers::default(),
                    },
                    is_held: false,
                    prefer_character_input: true,
                };
                self.root_key(&event, window, cx);
            }
        }
    }

    pub fn root_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let escape = keystroke.key.as_str() == "escape"
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
            && !keystroke.modifiers.platform
            && !keystroke.modifiers.function;

        if self.media_viewer.is_some() {
            self.media_key(event, window, cx);
            consume_back(escape, cx);
            return;
        }
        if self.context_menu.is_some() && escape {
            self.context_menu = None;
            consume_back(escape, cx);
            cx.notify();
            return;
        }
        if self.handle_edit_key(event, cx) {
            consume_back(escape, cx);
            return;
        }
        if self.attach_sheet.is_some() {
            if escape {
                self.close_attach_sheet(&gpui::ClickEvent::default(), window, cx);
                consume_back(escape, cx);
                return;
            }
            if matches!(keystroke.key.as_str(), "enter" | "return") {
                self.submit_attach_sheet(window, cx);
                return;
            }
            // The sheet owns the keyboard while it is mounted; the composer
            // underneath must not react to other keys.
            return;
        }
        if self.chat_info.is_some() && self.chat_info_key(event, window, cx) {
            consume_back(escape, cx);
            return;
        }
        if self.recovery_server.is_some() {
            self.recovery_key(event, window, cx);
            // The recovery popup cannot be dismissed; swallow Back so the
            // Activity does not finish the whole app instead.
            consume_back(escape, cx);
            return;
        }
        if self.account_dialog.is_some() {
            self.account_dialog_key(event, window, cx);
            consume_back(escape, cx);
            return;
        }
        if self.server_dialog.is_some() {
            self.dialog_key(event, window, cx);
            consume_back(escape, cx);
            return;
        }
        if self.chat_dialog.is_some() {
            self.chat_dialog_key(event, window, cx);
            consume_back(escape, cx);
            return;
        }
        if self.account_transfer.is_some() && escape {
            self.close_account_transfer(window, cx);
            consume_back(escape, cx);
            cx.notify();
            return;
        }
        if self.settings_page.is_some() && escape {
            self.close_settings_overlay();
            consume_back(escape, cx);
            cx.notify();
            return;
        }
        if self.server_settings_open && escape {
            self.begin_server_settings_close();
            consume_back(escape, cx);
            cx.notify();
            return;
        }
        if self.menu_open && escape {
            self.set_menu_open(false);
            consume_back(escape, cx);
            cx.notify();
            return;
        }

        // No overlay is open: on the narrow shell the active chat is the top
        // layer, so Back returns to the chat list instead of leaving the app.
        if escape && self.selected_chat.is_some() && !self.chat_closing {
            let config = cx.global::<crate::client::config::ClientConfig>();
            let viewport = window.viewport_size();
            let layout = crate::client::layout::Layout::compute(
                f32::from(viewport.width),
                f32::from(viewport.height),
                &config.layout,
            );
            let mobile = !layout.is_desktop();
            if mobile {
                self.back_to_chat_list(&gpui::ClickEvent::default(), window, cx);
                consume_back(escape, cx);
                return;
            }
        }

        if self.selected_chat.is_some() {
            self.message_key(event, window, cx);
        }
        consume_back(escape, cx);
    }

    /// Typing in the recovery-password popup. Escape cannot dismiss it because
    /// the server keeps the connection in `REGISTERING` until `SetRecovery`.
    pub fn recovery_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.recovery_focused {
            return;
        }
        let keystroke = &event.keystroke;
        if keystroke.modifiers.control
            || keystroke.modifiers.alt
            || keystroke.modifiers.platform
            || keystroke.modifiers.function
        {
            return;
        }

        match keystroke.key.as_str() {
            "backspace" => {
                self.recovery_password.pop();
            }
            "enter" | "return" => {
                self.submit_recovery(window, cx);
                return;
            }
            "escape" => return,
            "space" => {
                if self.recovery_password.len() < 1024 {
                    self.recovery_password.push(' ');
                }
            }
            _ => {
                let Some(text) = keystroke.key_char.as_ref() else {
                    return;
                };
                for ch in text.chars() {
                    if !ch.is_control() && self.recovery_password.len() < 1024 {
                        self.recovery_password.push(ch);
                    }
                }
            }
        }

        self.recovery_error = None;
        cx.notify();
    }

    pub fn submit_recovery_click(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_recovery(window, cx);
    }

    /// Hands the typed password to the server worker, which sends
    /// `SetRecovery` and switches the connection to `FULL`.
    fn submit_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.recovery_server else {
            return;
        };
        if self.recovery_pending {
            return;
        }
        if self.recovery_password.is_empty() {
            self.recovery_error = Some("password must not be empty".to_string());
            cx.notify();
            return;
        }

        let net = cx.global::<NetGlobal>().net.clone();
        net.submit_recovery(index, self.recovery_password.clone());
        self.recovery_pending = true;
        self.recovery_error = None;
        window.refresh();
        cx.notify();
    }

    /// Typing in the account dialog. Enter saves and Escape cancels.
    pub fn account_dialog_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let focused = self
            .account_dialog
            .as_ref()
            .is_some_and(|draft| draft.focused);
        if !focused && keystroke.key.as_str() != "escape" {
            return;
        }
        if keystroke.modifiers.control
            || keystroke.modifiers.alt
            || keystroke.modifiers.platform
            || keystroke.modifiers.function
        {
            return;
        }

        match keystroke.key.as_str() {
            "backspace" => {
                if let Some(draft) = self.account_dialog.as_mut() {
                    draft.nickname.pop();
                    draft.error = None;
                }
            }
            "enter" | "return" => {
                self.submit_account_dialog(window, cx);
                return;
            }
            "escape" => {
                self.close_account_overlay();
                crate::client::keyboard::hide_keyboard();
                cx.notify();
                return;
            }
            "space" => {
                if let Some(draft) = self.account_dialog.as_mut() {
                    if draft.nickname.chars().count() < 64 {
                        draft.nickname.push(' ');
                    }
                }
            }
            _ => {
                let Some(text) = keystroke.key_char.as_ref() else {
                    return;
                };
                let Some(draft) = self.account_dialog.as_mut() else {
                    return;
                };
                for ch in text.chars() {
                    if !ch.is_control() && draft.nickname.chars().count() < 64 {
                        draft.nickname.push(ch);
                    }
                }
            }
        }

        cx.notify();
    }

    /// Typing in the server dialog. Tab switches between name and address;
    /// Enter submits and Escape cancels.
    pub fn dialog_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let focused = self
            .server_dialog
            .as_ref()
            .is_some_and(|draft| draft.focused);
        if !focused && keystroke.key.as_str() != "escape" {
            return;
        }
        if keystroke.modifiers.control
            || keystroke.modifiers.alt
            || keystroke.modifiers.platform
            || keystroke.modifiers.function
        {
            return;
        }

        match keystroke.key.as_str() {
            "tab" => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    draft.cycle_field();
                    draft.error = None;
                }
            }
            "backspace" => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    match draft.field {
                        server_dialog::DialogField::Name => {
                            draft.name.pop();
                        }
                        server_dialog::DialogField::Address => {
                            draft.host_port.pop();
                        }
                        server_dialog::DialogField::Username => {
                            draft.username.pop();
                        }
                        server_dialog::DialogField::ProfileNickname => {
                            draft.profile_nickname.pop();
                        }
                    }
                }
            }
            "enter" | "return" => {
                self.submit_server_dialog(window, cx);
                return;
            }
            "escape" => {
                self.close_server_overlay();
                crate::client::keyboard::hide_keyboard();
                cx.notify();
                return;
            }
            "space" => {
                if let Some(draft) = self.server_dialog.as_mut() {
                    match draft.field {
                        server_dialog::DialogField::Name if draft.name.len() < 128 => {
                            draft.name.push(' ');
                        }
                        server_dialog::DialogField::ProfileNickname
                            if draft.profile_nickname.len()
                                < crate::protocol::MAX_NICKNAME_SIZE =>
                        {
                            draft.profile_nickname.push(' ');
                        }
                        _ => {}
                    }
                }
            }
            _ => {
                let Some(text) = keystroke.key_char.as_ref() else {
                    return;
                };
                let Some(draft) = self.server_dialog.as_mut() else {
                    return;
                };
                match draft.field {
                    server_dialog::DialogField::Name => {
                        for ch in text.chars() {
                            if !ch.is_control() && draft.name.len() < 128 {
                                draft.name.push(ch);
                            }
                        }
                    }
                    server_dialog::DialogField::Address => {
                        for ch in text.chars() {
                            if ch.is_ascii_alphanumeric()
                                || matches!(ch, '.' | ':' | '-' | '_' | '[' | ']')
                            {
                                draft.host_port.push(ch);
                            }
                        }
                    }
                    server_dialog::DialogField::Username => {
                        for ch in text.chars() {
                            if (ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
                                && draft.username.len() < crate::protocol::MAX_USERNAME_SIZE
                            {
                                draft.username.push(ch);
                            }
                        }
                    }
                    server_dialog::DialogField::ProfileNickname => {
                        for ch in text.chars() {
                            if !ch.is_control()
                                && draft.profile_nickname.chars().count()
                                    < crate::protocol::MAX_NICKNAME_SIZE
                            {
                                draft.profile_nickname.push(ch);
                            }
                        }
                    }
                }
            }
        }

        cx.notify();
    }

    /// Typing in the create-chat dialog. Tab cycles fields, Enter adds a
    /// member (or submits) and Escape cancels.
    pub fn chat_dialog_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let keystroke = &event.keystroke;
        let focused = self.chat_dialog.as_ref().is_some_and(|draft| draft.focused);
        if !focused && keystroke.key.as_str() != "escape" {
            return;
        }
        if keystroke.modifiers.control
            || keystroke.modifiers.alt
            || keystroke.modifiers.platform
            || keystroke.modifiers.function
        {
            return;
        }

        match keystroke.key.as_str() {
            "tab" => {
                if let Some(draft) = self.chat_dialog.as_mut() {
                    draft.field = match draft.field {
                        chat_dialog::ChatField::Name => chat_dialog::ChatField::Description,
                        chat_dialog::ChatField::Description => chat_dialog::ChatField::Members,
                        chat_dialog::ChatField::Members => chat_dialog::ChatField::Name,
                    };
                    draft.error = None;
                }
            }
            "backspace" => {
                if let Some(draft) = self.chat_dialog.as_mut() {
                    match draft.field {
                        chat_dialog::ChatField::Name => {
                            draft.name.pop();
                        }
                        chat_dialog::ChatField::Description => {
                            draft.description.pop();
                        }
                        chat_dialog::ChatField::Members => {
                            draft.members_raw.pop();
                        }
                    }
                }
            }
            "enter" | "return" => {
                if let Some(draft) = self.chat_dialog.as_ref() {
                    if draft.field == chat_dialog::ChatField::Members
                        && !draft.members_raw.trim().is_empty()
                    {
                        self.chat_dialog_add_member(&gpui::ClickEvent::default(), window, cx);
                        return;
                    }
                }
                self.submit_chat_dialog(window, cx);
                return;
            }
            "escape" => {
                self.close_chat_overlay();
                crate::client::keyboard::hide_keyboard();
                cx.notify();
                return;
            }
            "space" => {
                if let Some(draft) = self.chat_dialog.as_mut() {
                    match draft.field {
                        chat_dialog::ChatField::Name if draft.name.chars().count() < 64 => {
                            draft.name.push(' ');
                        }
                        chat_dialog::ChatField::Description
                            if draft.description.chars().count() < 1024 =>
                        {
                            draft.description.push(' ');
                        }
                        chat_dialog::ChatField::Members
                            if draft.members_raw.chars().count() < 256 =>
                        {
                            draft.members_raw.push(' ');
                        }
                        _ => {}
                    }
                }
            }
            _ => {
                let Some(text) = keystroke.key_char.as_ref() else {
                    return;
                };
                let Some(draft) = self.chat_dialog.as_mut() else {
                    return;
                };
                match draft.field {
                    chat_dialog::ChatField::Name => {
                        for ch in text.chars() {
                            if !ch.is_control() && draft.name.chars().count() < 64 {
                                draft.name.push(ch);
                            }
                        }
                    }
                    chat_dialog::ChatField::Description => {
                        for ch in text.chars() {
                            if !ch.is_control() && draft.description.chars().count() < 1024 {
                                draft.description.push(ch);
                            }
                        }
                    }
                    chat_dialog::ChatField::Members => {
                        for ch in text.chars() {
                            if !ch.is_control() && draft.members_raw.chars().count() < 256 {
                                draft.members_raw.push(ch);
                            }
                        }
                    }
                }
            }
        }

        cx.notify();
    }
}
