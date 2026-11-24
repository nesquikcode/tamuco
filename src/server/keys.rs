use std::{fs, io, path::PathBuf};

use snow::{Builder, params::NoiseParams};

pub use crate::protocol::NOISE_PATTERN;

pub const DEFAULT_KEY_PATH: &str = "./remuco-server.key";

/// Persistent server secrets.
///
/// File layout (64 bytes):
///   [0..32]  Noise XX static private key
///   [32..64] HMAC secret used by stateless challenges
#[derive(Clone)]
pub struct ServerKeys {
    pub noise_private: [u8; 32],
    pub challenge_secret: [u8; 32],
}

impl ServerKeys {
    fn encode(&self) -> [u8; 64] {
        let mut raw = [0u8; 64];
        raw[..32].copy_from_slice(&self.noise_private);
        raw[32..].copy_from_slice(&self.challenge_secret);
        raw
    }

    fn decode(raw: &[u8]) -> io::Result<Self> {
        if raw.len() != 64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("server key file must be 64 bytes, got {}", raw.len()),
            ));
        }

        let mut noise_private = [0u8; 32];
        let mut challenge_secret = [0u8; 32];
        noise_private.copy_from_slice(&raw[..32]);
        challenge_secret.copy_from_slice(&raw[32..]);

        Ok(Self {
            noise_private,
            challenge_secret,
        })
    }
}

pub fn load_or_create(path: Option<PathBuf>) -> io::Result<ServerKeys> {
    let path = path.unwrap_or_else(|| PathBuf::from(DEFAULT_KEY_PATH));

    match fs::read(&path) {
        Ok(raw) => ServerKeys::decode(&raw),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            let keys = generate()?;
            write_new_key(&path, &keys.encode())?;
            Ok(keys)
        }
        Err(err) => Err(err),
    }
}

/// Writes the key file with owner-only permissions on Unix. Windows has no
/// direct equivalent in std, so the file inherits the ACL of its directory.
fn write_new_key(path: &std::path::Path, raw: &[u8; 64]) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;

        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(raw)?;
        Ok(())
    }

    #[cfg(not(unix))]
    {
        fs::write(path, raw)
    }
}

fn generate() -> io::Result<ServerKeys> {
    let params: NoiseParams = NOISE_PATTERN.parse().map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("bad noise pattern: {err}"),
        )
    })?;

    let keypair = Builder::new(params)
        .generate_keypair()
        .map_err(|err| io::Error::other(format!("noise key generation failed: {err}")))?;

    let noise_private: [u8; 32] = keypair.private.try_into().map_err(|raw: Vec<u8>| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected noise private key length: {}", raw.len()),
        )
    })?;

    Ok(ServerKeys {
        noise_private,
        challenge_secret: rand::random(),
    })
}
