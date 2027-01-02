//! Draft state, field selection and address parsing of the server dialog.
//!
//! [`ServerDialogDraft`] is the plain state stored in `MainView` while the
//! dialog is open; rendering and click wiring live in the sibling modules.

use std::path::PathBuf;

use crate::client::animation::Tween;
use crate::client::config::{ProfileConfig, ServerConfig};
use crate::client::widgets::text_edit::TextCursor;

/// Which text field of the server dialog receives typing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogField {
    Name,
    Address,
    Username,
    ProfileNickname,
}

/// Draft state of the add/edit-server dialog, stored in `MainView` while open.
#[derive(Clone)]
pub struct ServerDialogDraft {
    /// `None` = adding a new server, `Some(i)` = editing server `i`.
    pub edit_index: Option<usize>,
    pub name: String,
    pub host_port: String,
    pub username: String,
    /// `false` = use the shared account profile; `true` = this server has its
    /// own nickname/avatar override.
    pub profile_separate: bool,
    pub profile_nickname: String,
    pub profile_avatar: Option<PathBuf>,
    pub field: DialogField,
    /// Whether one of the text fields owns keyboard focus.
    pub focused: bool,
    /// Caret and selection of the focused field.
    pub edit: TextCursor,
    /// `None` = generate a new UUID, `Some(i)` = reuse server `i`'s UUID.
    pub uuid_reuse: Option<usize>,
    /// `None` = new client key, `Some(i)` = pin server `i`'s pinned key.
    pub key_pin: Option<usize>,
    /// Edit mode only: remove the current pinned server key.
    pub clear_pin: bool,
    pub auto_connect: bool,
    /// `true` = the advanced options are expanded.
    pub advanced_open: bool,
    /// Reveal progress of the advanced section: `0` collapsed, `1` shown. The
    /// section fades and slides in (opacity + a small offset) instead of
    /// popping; it is unmounted once the fade-out reaches zero.
    pub advanced_anim: Tween,
    pub error: Option<String>,
}

impl Default for ServerDialogDraft {
    fn default() -> Self {
        Self {
            edit_index: None,
            name: String::new(),
            host_port: String::new(),
            username: String::new(),
            profile_separate: false,
            profile_nickname: String::new(),
            profile_avatar: None,
            field: DialogField::Address,
            focused: false,
            edit: TextCursor::default(),
            uuid_reuse: None,
            key_pin: None,
            clear_pin: false,
            auto_connect: true,
            advanced_open: false,
            advanced_anim: Tween::new(0.0),
            error: None,
        }
    }
}

impl ServerDialogDraft {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn edit(index: usize, server: &ServerConfig) -> Self {
        let profile = server.profile.clone();
        let advanced_open = server.profile.is_some() || server.pinned_server_key.is_some();
        Self {
            edit_index: Some(index),
            name: server.name.clone(),
            host_port: server.address(),
            username: server.username.clone().unwrap_or_default(),
            profile_separate: profile.is_some(),
            profile_nickname: profile
                .as_ref()
                .and_then(|profile| profile.nickname.clone())
                .unwrap_or_default(),
            profile_avatar: profile.and_then(|profile| profile.avatar),
            field: DialogField::Name,
            focused: false,
            edit: TextCursor::default(),
            uuid_reuse: None,
            key_pin: None,
            clear_pin: false,
            auto_connect: server.auto_connect,
            advanced_open,
            // A dialog that opens with the section expanded shows it at rest,
            // not mid-reveal.
            advanced_anim: Tween::new(if advanced_open { 1.0 } else { 0.0 }),
            error: None,
        }
    }

    /// Moves focus to the next editable field. The profile nickname is only
    /// part of the cycle when a separate profile is enabled and visible.
    pub fn cycle_field(&mut self) {
        self.field = match self.field {
            DialogField::Name => DialogField::Address,
            DialogField::Address => DialogField::Username,
            DialogField::Username if self.profile_separate && self.advanced_open => {
                DialogField::ProfileNickname
            }
            DialogField::Username => DialogField::Name,
            DialogField::ProfileNickname => DialogField::Name,
        };
    }

    pub fn profile(&self) -> Option<ProfileConfig> {
        self.profile_separate.then(|| {
            let nickname = self.profile_nickname.trim();
            ProfileConfig {
                nickname: (!nickname.is_empty()).then(|| nickname.to_string()),
                avatar: self.profile_avatar.clone(),
            }
        })
    }
}

/// Parses `host:port`, also accepting bracketed IPv6 (`[::1]:8080`).
pub fn parse_host_port(input: &str) -> Result<(String, u16), String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("enter an address like 127.0.0.1:8080".to_string());
    }

    let (host, port) = input
        .rsplit_once(':')
        .ok_or_else(|| "use host:port, e.g. 127.0.0.1:8080".to_string())?;
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');

    if host.is_empty() {
        return Err("host is empty".to_string());
    }

    let port: u16 = port
        .trim()
        .parse()
        .map_err(|_| format!("invalid port '{}'", port.trim()))?;
    if port == 0 {
        return Err("port must be between 1 and 65535".to_string());
    }

    Ok((host.to_string(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_host_port() {
        assert_eq!(
            parse_host_port("127.0.0.1:8080").unwrap(),
            ("127.0.0.1".to_string(), 8080)
        );
        assert_eq!(
            parse_host_port(" example.com:443 ").unwrap(),
            ("example.com".to_string(), 443)
        );
        assert_eq!(
            parse_host_port("[::1]:9000").unwrap(),
            ("::1".to_string(), 9000)
        );
    }

    #[test]
    fn rejects_bad_addresses() {
        assert!(parse_host_port("").is_err());
        assert!(parse_host_port("example.com").is_err());
        assert!(parse_host_port(":8080").is_err());
        assert!(parse_host_port("host:0").is_err());
        assert!(parse_host_port("host:notaport").is_err());
    }
}
