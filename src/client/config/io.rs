//! Config file I/O: loading, saving, paths, and per-server views.
//!
//! The `ClientConfig` impl blocks here only cover persistence and lookups; the
//! data types stay in the module root (along with the atomic JSON writer that
//! `save` uses) and normalization lives in `normalize`.

use super::*;

use std::{
    fs, io,
    path::{Path, PathBuf},
};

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

    /// Index of the server selected on the previous run, if it is still
    /// configured. Matching by address keeps the choice when the list is
    /// reordered or a server is renamed; a host/port edit or a removed server
    /// simply falls back to the first entry.
    pub fn last_server_index(&self) -> Option<usize> {
        let address = self.last_server.as_deref()?;
        self.servers
            .iter()
            .position(|server| server.address() == address)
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
