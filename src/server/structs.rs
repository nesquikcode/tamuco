use serde::{Deserialize, Serialize};
use serde_json::{from_str, to_string};
use std::{
    collections::HashMap,
    fs::{read, write},
    path::PathBuf,
};
use uuid::Uuid;

use crate::protocol::chat::{Chat, ServerUser};

pub const DEFAULT_CONFIG_PATH: &str = "./remuco-server.config";

#[derive(Serialize, Deserialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,

    #[serde(skip)]
    pub path: Option<PathBuf>,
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

/// In-memory server state. Persistent keys live in `server::keys`, live
/// sockets live inside connection tasks and are only referenced by the router.
pub struct ServerVars {
    pub chats: HashMap<Uuid, Chat>,
    pub users: HashMap<Uuid, ServerUser>,
}

impl ServerVars {
    pub fn new() -> Self {
        Self {
            chats: HashMap::new(),
            users: HashMap::new(),
        }
    }
}

impl Default for ServerVars {
    fn default() -> Self {
        Self::new()
    }
}
