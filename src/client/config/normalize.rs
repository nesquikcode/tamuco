//! Normalization of user-provided config values after loading.
//!
//! Values are clamped into usable ranges, relative avatar/theme paths are
//! resolved against the config directory, and invalid server fields are fixed
//! or cleared with a warning. Nothing here changes the JSON schema.

use super::*;

use crate::protocol::{MAX_NICKNAME_SIZE, validate_username};
use std::path::{Path, PathBuf};
use uuid::Uuid;

impl ClientConfig {
    /// Clamps user values into a range the UI can actually use.
    pub fn normalize(&mut self) {
        self.window.normalize();
        self.layout.normalize();
        self.compact.normalize();
        self.appearance.ui_scale = self.appearance.ui_scale.clamp(0.5, 3.0);
        self.memory.normalize();
        self.notifications.normalize();

        let base = self
            .path
            .as_deref()
            .and_then(Path::parent)
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_default();

        self.plugins.normalize(&base);

        let themes_dir = self
            .appearance
            .themes_dir
            .to_string_lossy()
            .trim()
            .to_string();
        self.appearance.themes_dir = if themes_dir.is_empty() {
            base.join(DEFAULT_THEMES_DIR)
        } else {
            let path = PathBuf::from(&themes_dir);
            if path.is_absolute() {
                path
            } else {
                // Relative themes dirs live next to the config (like avatars),
                // so a bare `themes` on Android lands in the app data dir.
                base.join(path)
            }
        };

        let sanitized = sanitize_file_stem(&self.appearance.theme);
        if sanitized != self.appearance.theme {
            self.warnings.push(format!(
                "theme name '{}' is not a plain file name; using '{}'",
                self.appearance.theme, sanitized
            ));
            self.appearance.theme = sanitized;
        }

        // Old configs kept these fields at the top level.
        if self.profile.nickname.is_none() {
            self.profile.nickname = self.legacy_nickname.take();
        }
        if self.profile.avatar.is_none() {
            self.profile.avatar = self.legacy_avatar.take();
        }
        self.legacy_nickname = None;
        self.legacy_avatar = None;

        self.profile.normalize(&base, &mut self.warnings);

        for server in &mut self.servers {
            server.normalize(&base, &mut self.warnings);
        }
    }
}

impl PluginsConfig {
    fn normalize(&mut self, base: &Path) {
        let raw = self.directory.to_string_lossy().trim().to_string();
        self.directory = if raw.is_empty() {
            base.join(DEFAULT_PLUGINS_DIR)
        } else {
            let path = PathBuf::from(raw);
            if path.is_absolute() {
                path
            } else {
                base.join(path)
            }
        };
    }
}

impl ProfileConfig {
    fn normalize(&mut self, base: &Path, warnings: &mut Vec<String>) {
        self.nickname = normalize_nickname(self.nickname.take(), warnings);
        self.avatar = normalize_avatar(self.avatar.take(), base);
    }
}

/// Trims and length-limits a display nickname. An empty value means "leave the
/// server-side nickname unchanged".
fn normalize_nickname(raw: Option<String>, warnings: &mut Vec<String>) -> Option<String> {
    let mut nickname = raw
        .map(|raw| raw.trim().to_string())
        .filter(|nickname| !nickname.is_empty())?;

    if nickname.len() >= MAX_NICKNAME_SIZE {
        let mut end = MAX_NICKNAME_SIZE - 1;
        while !nickname.is_char_boundary(end) {
            end -= 1;
        }
        nickname.truncate(end);
        warnings.push(format!("nickname is too long; truncated to {end} bytes"));
    }

    Some(nickname)
}

/// Trims an avatar path and resolves relative paths against the config
/// directory.
fn normalize_avatar(raw: Option<PathBuf>, base: &Path) -> Option<PathBuf> {
    let path = raw
        .map(|path| PathBuf::from(path.to_string_lossy().trim()))
        .filter(|path| !path.as_os_str().is_empty())?;

    if path.is_absolute() {
        return Some(path);
    }

    std::path::absolute(base.join(&path)).ok().or(Some(path))
}

impl WindowConfig {
    fn normalize(&mut self) {
        self.width_percent = self.width_percent.clamp(10.0, 100.0);
        self.height_percent = self.height_percent.clamp(10.0, 100.0);
        self.min_width = self.min_width.clamp(320.0, 4096.0);
        self.min_height = self.min_height.clamp(200.0, 4096.0);
    }
}

impl LayoutConfig {
    fn normalize(&mut self) {
        self.server_rail_ratio = self.server_rail_ratio.clamp(0.03, 0.25);
        self.server_rail_min = self.server_rail_min.clamp(40.0, 160.0);
        self.server_rail_max = self.server_rail_max.clamp(self.server_rail_min, 240.0);
        self.chat_list_ratio = self.chat_list_ratio.clamp(0.10, 0.60);
        self.chat_list_min = self.chat_list_min.clamp(120.0, 480.0);
        self.chat_list_max = self.chat_list_max.clamp(self.chat_list_min, 720.0);
        self.compact_breakpoint = self.compact_breakpoint.clamp(320.0, 2000.0);
        self.message_width_ratio = self.message_width_ratio.clamp(0.10, 1.0);
    }
}

impl CompactConfig {
    fn normalize(&mut self) {
        self.width = self.width.clamp(320.0, 1600.0);
        self.height = self.height.clamp(200.0, 1200.0);
        self.hotkey = self.hotkey.trim().to_string();
    }
}

impl MemoryConfig {
    fn normalize(&mut self) {
        self.auto_download_max_mb = self.auto_download_max_mb.min(MAX_AUTO_DOWNLOAD_MAX_MB);
    }
}

impl NotificationsConfig {
    fn normalize(&mut self) {
        self.disabled_chats.retain(|key| !key.trim().is_empty());
        self.disabled_users.retain(|key| !key.trim().is_empty());
    }
}

impl ServerConfig {
    fn normalize(&mut self, base: &Path, warnings: &mut Vec<String>) {
        self.name = self.name.trim().to_string();
        self.host = self.host.trim().to_string();
        self.username = self
            .username
            .take()
            .map(|username| username.trim().to_string())
            .filter(|username| !username.is_empty());
        if let Some(username) = &self.username {
            match validate_username(username) {
                Ok(valid) => self.username = Some(valid),
                Err(reason) => {
                    warnings.push(format!(
                        "server '{}': invalid username '{username}': {reason}",
                        self.name
                    ));
                    self.username = None;
                }
            }
        }

        if self.host.is_empty() {
            self.host = "127.0.0.1".to_string();
        }
        if self.name.is_empty() {
            self.name = self.host.clone();
        }
        if self.port == 0 {
            self.port = DEFAULT_SERVER_PORT;
        }
        if let Some(profile) = &mut self.profile {
            profile.normalize(base, warnings);
            if profile.is_empty() {
                self.profile = None;
            }
        }
        if self.client_uuid.is_none() {
            self.client_uuid = Some(Uuid::new_v4());
        }
        self.pinned_server_key = self
            .pinned_server_key
            .take()
            .map(|key| key.trim().to_string())
            .filter(|key| !key.is_empty());
    }
}
