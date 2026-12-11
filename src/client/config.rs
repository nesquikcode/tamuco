//! User-editable client configuration.
//!
//! The file is plain JSON. Unknown fields are ignored and missing fields get
//! defaults, so old or hand-written configs keep working.
//!
//! The data types and shared helpers live in this module root so the public
//! paths stay stable; the load/save entry points are in `io`, normalization in
//! `normalize`.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod io;
mod normalize;

#[cfg(test)]
mod tests;

pub const DEFAULT_CONFIG_PATH: &str = "tamuco-client.json";
pub const DEFAULT_THEMES_DIR: &str = "themes";
pub const DEFAULT_THEME_NAME: &str = "default";
pub const DEFAULT_PLUGINS_DIR: &str = "plugins";
pub const DEFAULT_SERVER_PORT: u16 = 8080;

pub const DEFAULT_WINDOW_WIDTH_PERCENT: f32 = 50.0;
pub const DEFAULT_WINDOW_HEIGHT_PERCENT: f32 = 50.0;
pub const DEFAULT_WINDOW_MIN_WIDTH: f32 = 480.0;
pub const DEFAULT_WINDOW_MIN_HEIGHT: f32 = 320.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientConfig {
    pub window: WindowConfig,
    pub layout: LayoutConfig,
    pub compact: CompactConfig,
    pub appearance: AppearanceConfig,
    /// Automatic attachment downloads (the Memory settings page).
    pub memory: MemoryConfig,
    /// Release channel used by the in-app update checker.
    pub updates: UpdatesConfig,
    /// Default account profile shared by every server. Servers can override
    /// it with `ServerConfig::profile`.
    pub profile: ProfileConfig,
    pub servers: Vec<ServerConfig>,

    /// Native plugin discovery. Disabled by default so an existing install
    /// keeps loading exactly zero plugins until the user opts in.
    pub plugins: PluginsConfig,

    /// OS notifications for incoming chat messages. Purely local: the server
    /// never learns which chats or users are silenced.
    pub notifications: NotificationsConfig,

    /// Address (`host:port`) of the server selected on the previous run. It is
    /// resolved back to an index on startup, so a reordered list still opens
    /// the same server and a removed one falls back to the first entry.
    pub last_server: Option<String>,

    /// Pre-profile configs stored the nickname and avatar as top-level fields.
    /// They are migrated into `profile` on load and never serialized again.
    #[serde(default, rename = "nickname", skip_serializing_if = "Option::is_none")]
    legacy_nickname: Option<String>,
    #[serde(default, rename = "avatar", skip_serializing_if = "Option::is_none")]
    legacy_avatar: Option<PathBuf>,

    #[serde(skip)]
    pub path: Option<PathBuf>,
    #[serde(skip)]
    pub warnings: Vec<String>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            window: WindowConfig::default(),
            layout: LayoutConfig::default(),
            compact: CompactConfig::default(),
            appearance: AppearanceConfig::default(),
            memory: MemoryConfig::default(),
            updates: UpdatesConfig::default(),
            profile: ProfileConfig::default(),
            servers: Vec::new(),
            plugins: PluginsConfig::default(),
            notifications: NotificationsConfig::default(),
            last_server: None,
            legacy_nickname: None,
            legacy_avatar: None,
            path: None,
            warnings: Vec::new(),
        }
    }
}

/// Shared account settings. `nickname` is the display name announced through
/// `ClientInfo`; `avatar` is the local image uploaded and bound to the user.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileConfig {
    pub nickname: Option<String>,
    pub avatar: Option<PathBuf>,
}

impl ProfileConfig {
    pub fn is_empty(&self) -> bool {
        self.nickname.is_none() && self.avatar.is_none()
    }
}

/// Native plugin discovery and trust settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginsConfig {
    /// Load plugins at startup. Off by default: a config without a `plugins`
    /// section behaves exactly like a build with no loader.
    pub enabled: bool,
    /// Directory scanned for `.dll`/`.so`/`.dylib` modules. A relative path is
    /// resolved next to the config file, like the theme and avatar paths.
    pub directory: PathBuf,
}

impl Default for PluginsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            directory: PathBuf::from(DEFAULT_PLUGINS_DIR),
        }
    }
}

/// OS notification preferences for incoming chat messages.
///
/// Chats and users are keyed by the server address (`host:port`), so a chat
/// with the same UUID on two servers keeps independent settings. Everything
/// here is local: the server is never told about a disabled chat, and a
/// silenced user can still send messages (unlike a chat mute).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationsConfig {
    /// Master switch. When off, no OS notification is posted at all.
    pub enabled: bool,
    /// Chats that never raise a notification, as `chat_key` strings.
    pub disabled_chats: BTreeSet<String>,
    /// Users silenced inside one chat, as `user_key` strings.
    pub disabled_users: BTreeSet<String>,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            disabled_chats: BTreeSet::new(),
            disabled_users: BTreeSet::new(),
        }
    }
}

impl NotificationsConfig {
    /// Key of one chat on one server.
    pub fn chat_key(server: &str, chat: Uuid) -> String {
        format!("{server}|{chat}")
    }

    /// Key of one author inside one chat. `author` is the display name the
    /// notification would show, because the protocol exposes no author UUID.
    pub fn user_key(server: &str, chat: Uuid, author: &str) -> String {
        format!("{server}|{chat}|{author}")
    }

    /// Whether a chat may raise notifications.
    pub fn chat_enabled(&self, server: &str, chat: Uuid) -> bool {
        self.enabled && !self.disabled_chats.contains(&Self::chat_key(server, chat))
    }

    /// Whether one author's messages may raise notifications in a chat.
    pub fn user_enabled(&self, server: &str, chat: Uuid, author: &str) -> bool {
        self.chat_enabled(server, chat)
            && !self
                .disabled_users
                .contains(&Self::user_key(server, chat, author))
    }

    /// Turns the whole-chat notifications on or off.
    pub fn set_chat_enabled(&mut self, server: &str, chat: Uuid, enabled: bool) {
        let key = Self::chat_key(server, chat);
        if enabled {
            self.disabled_chats.remove(&key);
        } else {
            self.disabled_chats.insert(key);
        }
    }

    /// Turns one author's notifications in a chat on or off.
    pub fn set_user_enabled(&mut self, server: &str, chat: Uuid, author: &str, enabled: bool) {
        let key = Self::user_key(server, chat, author);
        if enabled {
            self.disabled_users.remove(&key);
        } else {
            self.disabled_users.insert(key);
        }
    }
}

/// Effective profile after applying a server override on top of the global
/// profile.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectiveProfile {
    pub nickname: Option<String>,
    pub avatar: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowConfig {
    pub width_percent: f32,
    pub height_percent: f32,
    pub min_width: f32,
    pub min_height: f32,
    pub resizable: bool,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            width_percent: DEFAULT_WINDOW_WIDTH_PERCENT,
            height_percent: DEFAULT_WINDOW_HEIGHT_PERCENT,
            min_width: DEFAULT_WINDOW_MIN_WIDTH,
            min_height: DEFAULT_WINDOW_MIN_HEIGHT,
            resizable: true,
        }
    }
}

/// Widths are ratios of the window width, clamped by explicit pixel limits.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutConfig {
    pub server_rail_ratio: f32,
    pub server_rail_min: f32,
    pub server_rail_max: f32,
    pub chat_list_ratio: f32,
    pub chat_list_min: f32,
    pub chat_list_max: f32,
    pub compact_breakpoint: f32,
    /// Largest share of the chat pane a message bubble may occupy.
    pub message_width_ratio: f32,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            server_rail_ratio: 0.08,
            server_rail_min: 56.0,
            server_rail_max: 96.0,
            chat_list_ratio: 0.30,
            chat_list_min: 220.0,
            chat_list_max: 420.0,
            compact_breakpoint: 760.0,
            message_width_ratio: 0.5,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CompactConfig {
    pub width: f32,
    pub height: f32,
    pub keep_on_top: bool,
    pub hotkey: String,
}

impl Default for CompactConfig {
    fn default() -> Self {
        Self {
            width: 384.0,
            height: 256.0,
            keep_on_top: true,
            hotkey: "ctrl+shift+space".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub theme: String,
    pub themes_dir: PathBuf,
    pub background: WindowBackground,
    /// UI scale factor applied to every theme metric. Android defaults to a
    /// larger scale for touch; desktop defaults to 1.0. Both are editable.
    pub ui_scale: f32,
}

/// Default UI scale: phones get larger touch targets, desktop stays 1.0.
#[cfg(target_os = "android")]
const DEFAULT_UI_SCALE: f32 = 1.35;
/// Default UI scale on desktop platforms.
#[cfg(not(target_os = "android"))]
const DEFAULT_UI_SCALE: f32 = 1.0;

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            theme: DEFAULT_THEME_NAME.to_string(),
            themes_dir: PathBuf::from(DEFAULT_THEMES_DIR),
            background: WindowBackground::Opaque,
            ui_scale: DEFAULT_UI_SCALE,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowBackground {
    #[default]
    Opaque,
    Transparent,
    Blurred,
}

/// Attachment download policy shown on the Memory settings page.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MemoryConfig {
    /// Files up to this many mebibytes download without a click. `0` turns
    /// automatic downloads off; clicking a tile always downloads it.
    pub auto_download_max_mb: u32,
}

pub const DEFAULT_AUTO_DOWNLOAD_MAX_MB: u32 = 10;
pub const MAX_AUTO_DOWNLOAD_MAX_MB: u32 = 1024;

impl Default for MemoryConfig {
    fn default() -> Self {
        Self {
            auto_download_max_mb: DEFAULT_AUTO_DOWNLOAD_MAX_MB,
        }
    }
}

impl MemoryConfig {
    /// Byte limit for automatic downloads; `0` means disabled.
    pub fn auto_download_limit(&self) -> u64 {
        u64::from(self.auto_download_max_mb) * 1024 * 1024
    }
}

/// Release channel preference of the in-app updater.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    /// Tagged `v<semver>` releases only.
    #[default]
    Stable,
    /// Every release, including `dev-*` pre-releases from `main`.
    Dev,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdatesConfig {
    pub channel: UpdateChannel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub name: String,
    pub host: String,
    pub port: u16,
    /// Unique handle on this server, used to find the user by name. `None`
    /// clears the server-side handle.
    pub username: Option<String>,
    /// Optional nickname/avatar override for this server. `None` uses the
    /// shared `ClientConfig::profile`.
    pub profile: Option<ProfileConfig>,
    /// Stable client identity. Generated once if omitted.
    pub client_uuid: Option<Uuid>,
    /// Optional pinned server Noise key as hex (`#`/`0x` and separators allowed).
    pub pinned_server_key: Option<String>,
    pub auto_connect: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            host: "127.0.0.1".to_string(),
            port: DEFAULT_SERVER_PORT,
            username: None,
            profile: None,
            client_uuid: None,
            pinned_server_key: None,
            auto_connect: true,
        }
    }
}

impl ServerConfig {
    pub fn address(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    pub fn client_uuid(&self) -> Uuid {
        self.client_uuid.unwrap_or_else(Uuid::new_v4)
    }

    pub fn pinned_key(&self) -> Result<Option<[u8; 32]>, String> {
        match self.pinned_server_key.as_deref() {
            None => Ok(None),
            Some(raw) if raw.trim().is_empty() => Ok(None),
            Some(raw) => parse_hex_32(raw)
                .map(Some)
                .map_err(|err| format!("server '{}': {err}", self.name)),
        }
    }

    pub fn set_pinned_key(&mut self, key: [u8; 32]) {
        self.pinned_server_key = Some(hex_32(key));
    }
}

/// Keeps a theme name a safe single file stem.
pub fn sanitize_file_stem(name: &str) -> String {
    let trimmed = name.trim();
    let without_ext = trimmed
        .strip_suffix(".json")
        .or_else(|| trimmed.strip_suffix(".JSON"))
        .unwrap_or(trimmed);

    let cleaned: String = without_ext
        .chars()
        .map(|ch| {
            if ch.is_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect();

    if cleaned.is_empty() {
        DEFAULT_THEME_NAME.to_string()
    } else {
        cleaned
    }
}

pub fn parse_hex_32(raw: &str) -> Result<[u8; 32], String> {
    let cleaned: String = raw
        .trim()
        .trim_start_matches("0x")
        .trim_start_matches("0X")
        .chars()
        .filter(|ch| !ch.is_ascii_whitespace() && *ch != ':' && *ch != '-')
        .collect();

    if cleaned.len() != 64 {
        return Err(format!("expected 64 hex characters, got {}", cleaned.len()));
    }

    let mut key = [0u8; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        let start = index * 2;
        *byte = u8::from_str_radix(&cleaned[start..start + 2], 16)
            .map_err(|_| format!("invalid hex at byte {index}"))?;
    }
    Ok(key)
}

pub fn hex_32(key: [u8; 32]) -> String {
    use std::fmt::Write;

    let mut out = String::with_capacity(64);
    for byte in key {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Writes `value` as pretty JSON to `path` through a temporary file and a
/// rename, creating missing parent directories. Shared with theme files.
pub(crate) fn save_json_atomic<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }

    let data = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| String::from("config.json"));
    let temp_path = path.with_file_name(format!("{file_name}.tmp"));

    fs::write(&temp_path, data)?;
    if let Err(err) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(err);
    }
    Ok(())
}
