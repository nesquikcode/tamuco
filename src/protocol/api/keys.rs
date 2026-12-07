//! Client Noise identity: key constants, generation, persistence and server
//! key pinning.

use std::io::{self, Write};
use std::path::Path;

use snow::{params::NoiseParams, Builder};
use uuid::Uuid;

use crate::protocol::NOISE_PATTERN;

use super::error::{ApiError, ApiResult};
use super::Api;

/// Length of one Curve25519 static key.
pub(crate) const CLIENT_KEY_LEN: usize = 32;

pub const DEFAULT_CLIENT_KEY_PATH: &str = "./remuco-client.key";

impl Api {
    /// Creates a client with a fresh Noise static key.
    ///
    /// For a stable identity across restarts, persist [`Api::noise_private`]
    /// and rebuild the client with [`Api::with_key`], or use
    /// [`Api::load_or_create`].
    pub fn new(uuid: Uuid) -> ApiResult<Self> {
        let keypair = Builder::new(noise_params()?).generate_keypair()?;
        let private: [u8; CLIENT_KEY_LEN] =
            keypair.private.try_into().map_err(|raw: Vec<u8>| {
                ApiError::InvalidKey(format!(
                    "noise key length is {}, expected {CLIENT_KEY_LEN}",
                    raw.len()
                ))
            })?;

        Ok(Self::with_key(uuid, private))
    }

    /// Creates a client from an existing 32-byte Noise static private key.
    pub fn with_key(uuid: Uuid, noise_private: [u8; CLIENT_KEY_LEN]) -> Self {
        Self {
            uuid,
            noise_private,
            expected_server_key: None,
            server_static_key: None,
            session: None,
            access: None,
            metadata: None,
        }
    }

    /// Loads a 32-byte client key from `path`, or creates it on first use.
    pub fn load_or_create(uuid: Uuid, path: impl AsRef<Path>) -> ApiResult<Self> {
        let path = path.as_ref();

        match std::fs::read(path) {
            Ok(raw) => {
                let key: [u8; CLIENT_KEY_LEN] = raw.try_into().map_err(|raw: Vec<u8>| {
                    ApiError::InvalidKey(format!(
                        "client key file must be {CLIENT_KEY_LEN} bytes, got {}",
                        raw.len()
                    ))
                })?;
                Ok(Self::with_key(uuid, key))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let api = Self::new(uuid)?;
                api.save_key(path)?;
                Ok(api)
            }
            Err(err) => Err(ApiError::Io(err)),
        }
    }

    /// Saves the Noise static private key. On Unix a new file gets mode 0600.
    pub fn save_key(&self, path: impl AsRef<Path>) -> ApiResult<()> {
        write_key_file(path.as_ref(), &self.noise_private)
    }

    pub fn uuid(&self) -> Uuid {
        self.uuid
    }

    pub fn noise_private(&self) -> [u8; CLIENT_KEY_LEN] {
        self.noise_private
    }

    /// Server Noise static key observed during the last successful handshake.
    pub fn server_static_key(&self) -> Option<[u8; CLIENT_KEY_LEN]> {
        self.server_static_key
    }

    /// Pins the server Noise static key. The next `connect` fails with
    /// [`ApiError::ServerKeyMismatch`] if the server presents another key.
    pub fn pin_server_key(&mut self, key: [u8; CLIENT_KEY_LEN]) {
        self.expected_server_key = Some(key);
    }

    pub fn clear_pinned_server_key(&mut self) {
        self.expected_server_key = None;
    }
}

pub(super) fn noise_params() -> ApiResult<NoiseParams> {
    NOISE_PATTERN.parse().map_err(ApiError::Noise)
}

fn write_key_file(path: &Path, key: &[u8; CLIENT_KEY_LEN]) -> ApiResult<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options.open(path)?;
    file.write_all(key)?;
    Ok(())
}
