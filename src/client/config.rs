//! User-editable client configuration.
//!
//! The file is plain JSON. Unknown fields are ignored and missing fields get
//! defaults, so old or hand-written configs keep working.

use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

use crate::protocol::{MAX_NICKNAME_SIZE, validate_username};

pub const DEFAULT_CONFIG_PATH: &str = "tamuco-client.json";
pub const DEFAULT_THEMES_DIR: &str = "themes";
pub const DEFAULT_THEME_NAME: &str = "default";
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

    fn normalize(&mut self, base: &Path, warnings: &mut Vec<String>) {
        self.nickname = normalize_nickname(self.nickname.take(), warnings);
        self.avatar = normalize_avatar(self.avatar.take(), base);
    }
}

/// Effective profile after applying a server override on top of the global
/// profile.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectiveProfile {
    pub nickname: Option<String>,
    pub avatar: Option<PathBuf>,
}

impl ClientConfig {
    /// Loads the default config file, creating it on first start.
    pub fn load_or_default() -> Self {
        Self::load_from(PathBuf::from(DEFAULT_CONFIG_PATH))
    }

    /// Loads a config file. A broken file is left untouched and defaults are
    /// used in memory; the problem is reported through [`ClientConfig::warnings`].
    pub fn load_from(path: impl Into<PathBuf>) -> Self {
        let path = path.into();

        match fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<Self>(&raw) {
                Ok(mut config) => {
                    config.path = Some(path);
                    config.normalize();
                    config
                }
                Err(err) => {
                    let mut config = Self::default();
                    config.path = Some(path);
                    config.warnings.push(format!(
                        "failed to parse config: {err}; using defaults, file left untouched"
                    ));
                    config.normalize();
                    config
                }
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut config = Self::default();
                config.path = Some(path);
                config.normalize();
                if let Err(err) = config.save() {
                    config
                        .warnings
                        .push(format!("failed to create config: {err}"));
                }
                config
            }
            Err(err) => {
                let mut config = Self::default();
                config.path = Some(path);
                config
                    .warnings
                    .push(format!("failed to read config: {err}; using defaults"));
                config.normalize();
                config
            }
        }
    }

    pub fn save(&self) -> io::Result<()> {
        let path = self
            .path
            .clone()
            .unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH));
        save_json_atomic(&path, self)
    }

    pub fn config_path(&self) -> &Path {
        self.path
            .as_deref()
            .unwrap_or(Path::new(DEFAULT_CONFIG_PATH))
    }

    /// Clamps user values into a range the UI can actually use.
    pub fn normalize(&mut self) {
        self.window.normalize();
        self.layout.normalize();
        self.compact.normalize();
        self.appearance.ui_scale = self.appearance.ui_scale.clamp(0.5, 3.0);
        self.memory.normalize();

        let base = self
            .path
            .as_deref()
            .and_then(Path::parent)
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_default();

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

    /// Profile used by one server: its override fields fall back to the shared
    /// profile.
    pub fn profile_for(&self, server_index: usize) -> EffectiveProfile {
        let server_profile = self
            .servers
            .get(server_index)
            .and_then(|server| server.profile.as_ref());

        EffectiveProfile {
            nickname: server_profile
                .and_then(|profile| profile.nickname.clone())
                .or_else(|| self.profile.nickname.clone()),
            avatar: server_profile
                .and_then(|profile| profile.avatar.clone())
                .or_else(|| self.profile.avatar.clone()),
        }
    }

    /// Unique server handle, if one is configured.
    pub fn username_for(&self, server_index: usize) -> Option<String> {
        self.servers
            .get(server_index)
            .and_then(|server| server.username.clone())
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

impl WindowConfig {
    fn normalize(&mut self) {
        self.width_percent = self.width_percent.clamp(10.0, 100.0);
        self.height_percent = self.height_percent.clamp(10.0, 100.0);
        self.min_width = self.min_width.clamp(320.0, 4096.0);
        self.min_height = self.min_height.clamp(200.0, 4096.0);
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

impl CompactConfig {
    fn normalize(&mut self) {
        self.width = self.width.clamp(320.0, 1600.0);
        self.height = self.height.clamp(200.0, 1200.0);
        self.hotkey = self.hotkey.trim().to_string();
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
    fn normalize(&mut self) {
        self.auto_download_max_mb = self.auto_download_max_mb.min(MAX_AUTO_DOWNLOAD_MAX_MB);
    }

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

pub(crate) fn save_json_atomic<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }

    let data = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_key_roundtrip() {
        let key = [0xab; 32];
        let encoded = hex_32(key);
        assert_eq!(parse_hex_32(&encoded).unwrap(), key);
        assert_eq!(parse_hex_32(&format!("0x{encoded}")).unwrap(), key);
    }

    #[test]
    fn theme_name_is_sanitized() {
        assert_eq!(sanitize_file_stem("dark.json"), "dark");
        assert_eq!(sanitize_file_stem("../evil"), "___evil");
        assert_eq!(sanitize_file_stem(""), "default");
    }

    #[test]
    fn avatar_path_resolves_against_the_config_directory() {
        let mut config = ClientConfig::default();
        config.path = Some(PathBuf::from("conf/tamuco-client.json"));
        config.profile.avatar = Some(PathBuf::from("images/me.png"));
        config.normalize();

        let avatar = config.profile.avatar.expect("relative avatar must be kept");
        assert!(avatar.is_absolute());
        assert!(avatar.ends_with(Path::new("conf").join("images").join("me.png")));

        config.profile.avatar = Some(PathBuf::from("   "));
        config.normalize();
        assert!(config.profile.avatar.is_none());
    }

    #[test]
    fn legacy_top_level_profile_fields_are_migrated() {
        let mut config: ClientConfig = serde_json::from_str(
            r#"{
                "nickname": "Old name",
                "avatar": "images/old.png",
                "servers": [{"name": "s", "host": "127.0.0.1", "port": 1}]
            }"#,
        )
        .expect("old config must deserialize");

        config.normalize();
        assert_eq!(config.profile.nickname.as_deref(), Some("Old name"));
        assert!(config.profile.avatar.is_some());

        let encoded = serde_json::to_string(&config).unwrap();
        let value: serde_json::Value = serde_json::from_str(&encoded).unwrap();
        assert!(value.get("nickname").is_none(), "{encoded}");
        assert!(value.get("avatar").is_none(), "{encoded}");
        assert_eq!(
            value["profile"]["nickname"].as_str(),
            Some("Old name"),
            "{encoded}"
        );
    }

    #[test]
    fn server_profile_overrides_the_shared_profile_field_by_field() {
        let mut config = ClientConfig::default();
        config.profile.nickname = Some("shared".to_string());
        config.profile.avatar = Some(PathBuf::from("shared.png"));
        config.servers.push(ServerConfig {
            username: Some("handle".to_string()),
            profile: Some(ProfileConfig {
                nickname: Some("local".to_string()),
                avatar: None,
            }),
            ..ServerConfig::default()
        });
        config.normalize();

        let profile = config.profile_for(0);
        assert_eq!(profile.nickname.as_deref(), Some("local"));
        assert!(profile.avatar.is_some());
        assert_eq!(config.username_for(0).as_deref(), Some("handle"));
    }

    #[test]
    fn invalid_server_username_is_dropped_with_a_warning() {
        let mut config = ClientConfig::default();
        config.servers.push(ServerConfig {
            username: Some("bad name".to_string()),
            ..ServerConfig::default()
        });
        config.normalize();

        assert!(config.servers[0].username.is_none());
        assert!(
            config
                .warnings
                .iter()
                .any(|warning| warning.contains("invalid username")),
            "{:?}",
            config.warnings
        );
    }

    #[test]
    fn defaults_are_normalized() {
        let mut config = ClientConfig::default();
        config.window.width_percent = 1000.0;
        config.layout.chat_list_ratio = 5.0;
        config.layout.message_width_ratio = 5.0;
        config.servers.push(ServerConfig::default());
        config.normalize();

        assert_eq!(config.window.width_percent, 100.0);
        assert_eq!(config.layout.chat_list_ratio, 0.60);
        assert_eq!(config.layout.message_width_ratio, 1.0);
        assert!(config.servers[0].client_uuid.is_some());
    }

    #[test]
    fn auto_download_defaults_to_ten_mebibytes() {
        let config = ClientConfig::default();
        assert_eq!(config.memory.auto_download_max_mb, 10);
        assert_eq!(config.memory.auto_download_limit(), 10 * 1024 * 1024);
        assert_eq!(config.updates.channel, UpdateChannel::Stable);
    }

    #[test]
    fn auto_download_limit_is_clamped() {
        let mut config = ClientConfig::default();
        config.memory.auto_download_max_mb = 10_000;
        config.normalize();
        assert_eq!(config.memory.auto_download_max_mb, MAX_AUTO_DOWNLOAD_MAX_MB);

        config.memory.auto_download_max_mb = 0;
        config.normalize();
        assert_eq!(config.memory.auto_download_limit(), 0);
    }

    #[test]
    fn old_configs_without_memory_and_updates_get_defaults() {
        let config: ClientConfig =
            serde_json::from_str(r#"{"appearance": {"ui_scale": 1.0}, "servers": []}"#)
                .expect("old config must deserialize");
        assert_eq!(config.memory.auto_download_max_mb, 10);
        assert_eq!(config.updates.channel, UpdateChannel::Stable);
    }

    #[test]
    fn update_channel_roundtrips_through_json() {
        let mut config = ClientConfig::default();
        config.updates.channel = UpdateChannel::Dev;
        let encoded = serde_json::to_string(&config).unwrap();
        let decoded: ClientConfig = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.updates.channel, UpdateChannel::Dev);
        assert!(encoded.contains("\"dev\""));
    }
}
