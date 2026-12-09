//! Server config file: `ServerConfig` and its load/save helpers.

use super::*;

use serde::{Deserialize, Serialize};
use serde_json::{from_str, to_string};
use std::fs::{read, write};

#[derive(Serialize, Deserialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,

    /// Directory scanned for native server plugins at startup. Relative paths
    /// are resolved by the operating system against the server's working
    /// directory; the default keeps the historical layout next to the config.
    #[serde(default = "default_plugins_dir")]
    pub plugins_dir: PathBuf,

    #[serde(skip)]
    pub path: Option<PathBuf>,
}

fn default_plugins_dir() -> PathBuf {
    PathBuf::from("plugins")
}

impl ServerConfig {
    pub fn load(path: Option<PathBuf>) -> ServerConfig {
        let actual_path: PathBuf = match path {
            Some(v) => v,
            None => PathBuf::from(DEFAULT_CONFIG_PATH),
        };
        let result = read(<PathBuf as AsRef<std::path::Path>>::as_ref(&actual_path));
        match result {
            Ok(raw_config) => {
                let mut decoded: ServerConfig =
                    from_str(&str::from_utf8(&raw_config).expect("is config saved with utf-8?"))
                        .expect("bad config format");
                decoded.path = Some(actual_path);
                decoded
            }
            Err(_) => {
                panic!("failed to read config file");
            }
        }
    }

    /// Loads the config or creates a default one on first start.
    pub fn load_or_default() -> ServerConfig {
        let path = PathBuf::from(DEFAULT_CONFIG_PATH);
        if path.exists() {
            return ServerConfig::load(Some(path));
        }

        let mut config = ServerConfig {
            host: String::from("0.0.0.0"),
            port: 8080,
            plugins_dir: default_plugins_dir(),
            path: Some(path.clone()),
        };
        config.save(Some(path));
        config
    }

    pub fn save(&mut self, path: Option<PathBuf>) {
        let actual_path: PathBuf = match path {
            Some(v) => v,
            None => match self.path.clone() {
                Some(p) => p,
                None => PathBuf::from(DEFAULT_CONFIG_PATH),
            },
        };
        let encoded = to_string(&self);
        match encoded {
            Ok(data) => {
                if let Err(err) = write(
                    <PathBuf as AsRef<std::path::Path>>::as_ref(&actual_path),
                    data,
                ) {
                    panic!("failed to write config file: {err}");
                }
            }
            Err(_) => panic!("failed to write config file"),
        };
        self.path = Some(actual_path);
    }
}
