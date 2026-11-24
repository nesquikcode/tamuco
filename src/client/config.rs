use serde_json::{from_str, to_string};
use std::{
    fs::{read, write},
    path::PathBuf,
};

use serde::{Serialize, Deserialize};

const DEFAULT_CONFIG_PATH: &str = "./tamuco-client.json";
const DEFAULT_WINDOW_WIDTH: u16 = 384;
const DEFAULT_WINDOW_HEIGHT: u16 = 256;

#[derive(Serialize, Deserialize)]
pub struct StoredServer {
    pub name: String,
    pub pubkey: [u8; 32],
    pub privkey: [u8; 32]
}

#[derive(Serialize, Deserialize)]
pub struct DesktopConfig {
    pub window_width: u16,
    pub window_height: u16,
    pub servers: Vec<StoredServer>,

    #[serde(skip)]
    pub path: Option<PathBuf>
}

impl DesktopConfig {
    pub fn load(path: Option<PathBuf>) -> DesktopConfig {
        let actual_path: PathBuf = match path {
            Some(v) => v,
            None => PathBuf::from(DEFAULT_CONFIG_PATH),
        };
        let result = read(<PathBuf as AsRef<std::path::Path>>::as_ref(&actual_path));
        match result {
            Ok(raw_config) => {
                let mut decoded: DesktopConfig =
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
    pub fn load_or_default() -> DesktopConfig {
        let path = PathBuf::from(DEFAULT_CONFIG_PATH);
        if path.exists() {
            return DesktopConfig::load(Some(path));
        }

        let mut config = DesktopConfig {
            window_height: DEFAULT_WINDOW_HEIGHT,
            window_width: DEFAULT_WINDOW_WIDTH,
            servers: Vec::new(),
            path: Some(path.clone())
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