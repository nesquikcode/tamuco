//! At-rest encryption for server persistence (phase P0).
//!
//! Two artifacts are encrypted with the same envelope but different keys:
//!
//! * `remuco-server.data` — the whole postcard state blob, encrypted directly
//!   with the master key `MK`.
//! * `files/<sha256>.meta` — the small JSON metadata file of a stored file,
//!   encrypted with `HKDF-SHA256(MK, "tamuco/meta/v1")`.
//!
//! The uploaded file bytes (`files/<sha256>`) are **not** encrypted in P0.
//! They stay content-addressed by the plaintext SHA-256 so uploads, resume and
//! deduplication keep working; they are only protected once the client encrypts
//! uploads in phase P2 (see `docs/ENCRYPTION.md`).
//!
//! Envelope layout:
//!
//! ```text
//! "TMCD" || version u8 || nonce [u8; 24] || XChaCha20-Poly1305(plaintext)
//! aad = "TMCD" || version
//! ```
//!
//! The version byte is authenticated through the AAD, so a future format cannot
//! silently accept old bytes. Metadata uses a separate derived key rather than a
//! different AAD so a swapped blob cannot be decrypted even when one envelope is
//! copied over the other.
//!
//! Key lookup order:
//!
//! 1. `TAMUCO_MASTER_KEY` (exactly 64 hex characters).
//! 2. `remuco-server.master` next to the data file, created on first start with
//!    32 random bytes and mode `0600` on Unix.
//!
//! The OS-keystore step from `docs/ENCRYPTION.md` is not implemented yet. The
//! file fallback therefore sits next to the data it protects, and `main` warns
//! that a copy of the data directory also contains the key.

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

/// Environment variable that carries the master key as 64 hex characters.
pub const ENV_VAR: &str = "TAMUCO_MASTER_KEY";

/// Key file name used when the environment variable is not set.
pub const KEY_FILE_NAME: &str = "remuco-server.master";

/// Envelope magic, also part of the AAD.
pub const MAGIC: [u8; 4] = *b"TMCD";

/// Current envelope version, also part of the AAD.
pub const VERSION: u8 = 1;

pub const MASTER_KEY_LEN: usize = 32;
pub const NONCE_LEN: usize = 24;
pub const TAG_LEN: usize = 16;

/// `magic || version || nonce`.
pub const HEADER_LEN: usize = MAGIC.len() + 1 + NONCE_LEN;

/// HKDF info that separates the metadata key from the state key.
const META_KEY_INFO: &[u8] = b"tamuco/meta/v1";

/// 32-byte server master key.
///
/// The bytes live in a [`Zeroizing`] wrapper, so dropping any copy wipes them.
/// Cloning is allowed because persistence hands copies to connection tasks; the
/// only copy that matters for secrecy is the one in the process and it is never
/// written back to disk in plaintext.
#[derive(Clone)]
pub struct MasterKey(Zeroizing<[u8; MASTER_KEY_LEN]>);

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MasterKey(<redacted>)")
    }
}

impl MasterKey {
    pub fn from_bytes(bytes: [u8; MASTER_KEY_LEN]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// Generates a fresh key from the OS randomness source.
    pub fn generate() -> Self {
        Self::from_bytes(rand::random())
    }

    pub fn as_bytes(&self) -> &[u8; MASTER_KEY_LEN] {
        &self.0
    }

    /// `HKDF-SHA256(MK, "tamuco/meta/v1")`, used for `files/<sha>.meta`.
    pub fn meta_key(&self) -> Zeroizing<[u8; MASTER_KEY_LEN]> {
        let hkdf = Hkdf::<Sha256>::new(None, self.as_bytes());
        let mut subkey = Zeroizing::new([0u8; MASTER_KEY_LEN]);
        hkdf.expand(META_KEY_INFO, subkey.as_mut())
            .expect("32 bytes is a valid HKDF-SHA256 output length");
        subkey
    }

    /// Parses the `TAMUCO_MASTER_KEY` form: 64 hex characters.
    ///
    /// Surrounding ASCII whitespace is ignored so a value pasted from a file
    /// with a trailing newline still works. The error never echoes the value.
    pub fn from_hex(value: &str) -> Result<Self, KeyError> {
        let value = value.trim();
        let bytes = decode_hex(value).ok_or(KeyError::MalformedEnvironment {
            length: value.len(),
        })?;
        Ok(Self::from_bytes(bytes))
    }

    /// Resolves the master key once at server startup.
    pub fn resolve(data_path: &Path) -> Result<ResolvedMasterKey, KeyError> {
        let environment = std::env::var(ENV_VAR).ok();
        Self::resolve_with(data_path, environment.as_deref())
    }

    /// Resolution seam for tests and embedders: `environment` replaces the
    /// process environment so unit tests never mutate global state.
    pub fn resolve_with(
        data_path: &Path,
        environment: Option<&str>,
    ) -> Result<ResolvedMasterKey, KeyError> {
        if let Some(value) = environment {
            return Ok(ResolvedMasterKey {
                key: Self::from_hex(value)?,
                source: KeySource::Environment,
            });
        }

        let path = key_file_path(data_path);
        let files_dir = crate::server::data::files_dir_for(data_path);
        if path.starts_with(&files_dir) {
            return Err(KeyError::InsideContentDirectory(path));
        }

        let key = match fs::read(&path) {
            Ok(raw) => Self::from_key_file(&path, &raw)?,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // A legacy plaintext data file can be upgraded with a freshly
                // generated key, but an encrypted one cannot: generating a new
                // key would only turn a recoverable "key missing" into a
                // misleading wrong-key error. Fail before touching anything.
                if data_file_is_envelope(data_path) {
                    return Err(KeyError::MissingKeyFile(path));
                }

                let key = Self::generate();
                write_new_key(&path, key.as_bytes()).map_err(KeyError::Io)?;
                key
            }
            Err(err) => return Err(KeyError::Io(err)),
        };

        Ok(ResolvedMasterKey {
            key,
            source: KeySource::File(path),
        })
    }

    fn from_key_file(path: &Path, raw: &[u8]) -> Result<Self, KeyError> {
        let bytes: [u8; MASTER_KEY_LEN] = raw.try_into().map_err(|_| KeyError::InvalidKeyFile {
            path: path.to_path_buf(),
            reason: format!("expected {MASTER_KEY_LEN} raw bytes, got {}", raw.len()),
        })?;
        Ok(Self::from_bytes(bytes))
    }
}

/// Where [`MasterKey::resolve`] got the key from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    Environment,
    File(PathBuf),
}

pub struct ResolvedMasterKey {
    pub key: MasterKey,
    pub source: KeySource,
}

#[derive(Debug)]
pub enum KeyError {
    MalformedEnvironment { length: usize },
    InvalidKeyFile { path: PathBuf, reason: String },
    MissingKeyFile(PathBuf),
    InsideContentDirectory(PathBuf),
    Io(io::Error),
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedEnvironment { length } => write!(
                f,
                "{ENV_VAR} must be exactly 64 hex characters (32 bytes), got {length} characters"
            ),
            Self::InvalidKeyFile { path, reason } => {
                write!(f, "invalid master key file '{}': {reason}", path.display())
            }
            Self::MissingKeyFile(path) => write!(
                f,
                "server data is already encrypted but master key file '{}' is missing; restore it or set {ENV_VAR}",
                path.display()
            ),
            Self::InsideContentDirectory(path) => write!(
                f,
                "master key file '{}' would live inside the content directory",
                path.display()
            ),
            Self::Io(err) => write!(f, "master key storage failed: {err}"),
        }
    }
}

impl std::error::Error for KeyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenError {
    /// The bytes do not start with the envelope magic; the caller may try the
    /// legacy plaintext format instead.
    NotEnvelope,
    /// The envelope is from a newer format than this build understands.
    UnsupportedVersion(u8),
    /// Authentication failed or the envelope is truncated.
    WrongKeyOrCorrupt,
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotEnvelope => f.write_str("not an encrypted envelope"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported encryption envelope version {version}")
            }
            Self::WrongKeyOrCorrupt => f.write_str("wrong master key or corrupt ciphertext"),
        }
    }
}

impl std::error::Error for OpenError {}

/// True when `raw` begins with the envelope magic.
pub fn is_envelope(raw: &[u8]) -> bool {
    raw.starts_with(&MAGIC)
}

/// Encrypts `plaintext` into an envelope.
///
/// The only possible AEAD failure is an input above the format limits, which
/// cannot happen for a state blob read from memory.
pub fn seal(key: &[u8; MASTER_KEY_LEN], plaintext: &[u8]) -> Vec<u8> {
    let nonce: [u8; NONCE_LEN] = rand::random();
    let cipher = XChaCha20Poly1305::new(key.into());
    let aad = aad_for(VERSION);

    let mut sealed = Vec::with_capacity(HEADER_LEN + plaintext.len() + TAG_LEN);
    sealed.extend_from_slice(&MAGIC);
    sealed.push(VERSION);
    sealed.extend_from_slice(&nonce);

    let ciphertext = cipher
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: plaintext,
                aad: &aad,
            },
        )
        .expect("XChaCha20-Poly1305 only rejects inputs above the format limits");
    sealed.extend_from_slice(&ciphertext);
    sealed
}

/// Decrypts an envelope, distinguishing "no envelope here" from authentication
/// failures so a caller never falls back to plaintext after a wrong key.
pub fn open(key: &[u8; MASTER_KEY_LEN], raw: &[u8]) -> Result<Vec<u8>, OpenError> {
    if !is_envelope(raw) {
        return Err(OpenError::NotEnvelope);
    }
    if raw.len() < HEADER_LEN + TAG_LEN {
        return Err(OpenError::WrongKeyOrCorrupt);
    }

    let version = raw[MAGIC.len()];
    if version != VERSION {
        return Err(OpenError::UnsupportedVersion(version));
    }

    let nonce = XNonce::from(
        <[u8; NONCE_LEN]>::try_from(&raw[MAGIC.len() + 1..HEADER_LEN])
            .expect("length checked above"),
    );
    let aad = aad_for(version);
    let cipher = XChaCha20Poly1305::new(key.into());

    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: &raw[HEADER_LEN..],
                aad: &aad,
            },
        )
        .map_err(|_| OpenError::WrongKeyOrCorrupt)
}

fn aad_for(version: u8) -> [u8; MAGIC.len() + 1] {
    let mut aad = [0u8; MAGIC.len() + 1];
    aad[..MAGIC.len()].copy_from_slice(&MAGIC);
    aad[MAGIC.len()] = version;
    aad
}

fn key_file_path(data_path: &Path) -> PathBuf {
    data_path.with_file_name(KEY_FILE_NAME)
}

/// Reads only the envelope magic so startup does not load the whole data file
/// twice just to decide whether a missing key may be generated.
fn data_file_is_envelope(data_path: &Path) -> bool {
    use std::io::Read;

    let Ok(mut file) = fs::File::open(data_path) else {
        return false;
    };
    let mut magic = [0u8; MAGIC.len()];
    file.read_exact(&mut magic).is_ok() && magic == MAGIC
}

fn decode_hex(value: &str) -> Option<[u8; MASTER_KEY_LEN]> {
    let bytes = value.as_bytes();
    if bytes.len() != MASTER_KEY_LEN * 2 {
        return None;
    }

    let mut decoded = [0u8; MASTER_KEY_LEN];
    for (target, pair) in decoded.iter_mut().zip(bytes.chunks_exact(2)) {
        *target = (hex_digit(pair[0])? << 4) | hex_digit(pair[1])?;
    }
    Some(decoded)
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn write_new_key(path: &Path, raw: &[u8; MASTER_KEY_LEN]) -> io::Result<()> {
    use std::io::Write;

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options.open(path)?;
    file.write_all(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    use uuid::Uuid;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tamuco-crypto-{name}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn hex_key(byte: u8) -> String {
        format!("{byte:02x}").repeat(MASTER_KEY_LEN)
    }

    #[test]
    fn envelope_roundtrip() {
        let key = MasterKey::from_bytes([7; MASTER_KEY_LEN]);
        let sealed = seal(key.as_bytes(), b"hello state");

        assert!(is_envelope(&sealed));
        assert_eq!(open(key.as_bytes(), &sealed).unwrap(), b"hello state");
    }

    #[test]
    fn plaintext_is_not_an_envelope() {
        assert_eq!(open(&[0; 32], b"\x04chat"), Err(OpenError::NotEnvelope));
    }

    #[test]
    fn wrong_key_is_rejected() {
        let sealed = seal(&[1; MASTER_KEY_LEN], b"state");
        assert_eq!(
            open(&[2; MASTER_KEY_LEN], &sealed),
            Err(OpenError::WrongKeyOrCorrupt)
        );
    }

    #[test]
    fn truncated_and_corrupt_envelopes_are_rejected() {
        let key = MasterKey::from_bytes([3; MASTER_KEY_LEN]);
        let sealed = seal(key.as_bytes(), b"state");

        for end in 0..sealed.len() {
            let truncated = &sealed[..end];
            if is_envelope(truncated) {
                assert!(
                    open(key.as_bytes(), truncated).is_err(),
                    "accepted a truncated envelope of {end} bytes"
                );
            }
        }

        let mut corrupt = sealed.clone();
        let last = corrupt.len() - 1;
        corrupt[last] ^= 0x01;
        assert_eq!(
            open(key.as_bytes(), &corrupt),
            Err(OpenError::WrongKeyOrCorrupt)
        );
    }

    #[test]
    fn unknown_version_is_reported() {
        let key = MasterKey::from_bytes([4; MASTER_KEY_LEN]);
        let mut sealed = seal(key.as_bytes(), b"state");
        sealed[MAGIC.len()] = VERSION + 1;
        assert_eq!(
            open(key.as_bytes(), &sealed),
            Err(OpenError::UnsupportedVersion(VERSION + 1))
        );
    }

    #[test]
    fn environment_hex_parses_with_or_without_whitespace() {
        let expected = MasterKey::from_bytes([0xab; MASTER_KEY_LEN]);
        let modern = "AB".repeat(MASTER_KEY_LEN);

        assert_eq!(
            MasterKey::from_hex(&modern).unwrap().as_bytes(),
            expected.as_bytes()
        );
        assert_eq!(
            MasterKey::from_hex(&format!("  {modern}\n"))
                .unwrap()
                .as_bytes(),
            expected.as_bytes()
        );
    }

    #[test]
    fn malformed_environment_is_an_error() {
        for value in ["", "00", &"zz".repeat(MASTER_KEY_LEN), &"00".repeat(31)] {
            assert!(matches!(
                MasterKey::from_hex(value),
                Err(KeyError::MalformedEnvironment { .. })
            ));
        }
    }

    #[test]
    fn environment_wins_over_the_key_file() {
        let dir = temp_dir("env");
        let data_path = dir.join("remuco-server.data");
        let environment = hex_key(9);

        let resolved = MasterKey::resolve_with(&data_path, Some(&environment)).unwrap();
        assert_eq!(resolved.source, KeySource::Environment);
        assert_eq!(resolved.key.as_bytes(), &[9; MASTER_KEY_LEN]);
        assert!(!dir.join(KEY_FILE_NAME).exists());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn key_file_is_created_and_reused() {
        let dir = temp_dir("key-file");
        let data_path = dir.join("remuco-server.data");
        let key_path = dir.join(KEY_FILE_NAME);

        let first = MasterKey::resolve_with(&data_path, None).unwrap();
        assert_eq!(first.source, KeySource::File(key_path.clone()));
        assert_eq!(fs::read(&key_path).unwrap().len(), MASTER_KEY_LEN);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&key_path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let second = MasterKey::resolve_with(&data_path, None).unwrap();
        assert_eq!(first.key.as_bytes(), second.key.as_bytes());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn key_file_with_wrong_length_is_rejected() {
        let dir = temp_dir("bad-key-file");
        let data_path = dir.join("remuco-server.data");
        fs::write(dir.join(KEY_FILE_NAME), b"too short").unwrap();

        assert!(matches!(
            MasterKey::resolve_with(&data_path, None),
            Err(KeyError::InvalidKeyFile { .. })
        ));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_key_for_encrypted_data_is_an_error() {
        let dir = temp_dir("missing-key");
        let data_path = dir.join("remuco-server.data");
        fs::write(&data_path, seal(&[8; MASTER_KEY_LEN], b"old state")).unwrap();

        assert!(matches!(
            MasterKey::resolve_with(&data_path, None),
            Err(KeyError::MissingKeyFile(_))
        ));
        assert!(
            !dir.join(KEY_FILE_NAME).exists(),
            "a new key must not be generated for data it cannot open"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_plaintext_data_gets_a_new_key_file() {
        let dir = temp_dir("legacy-key");
        let data_path = dir.join("remuco-server.data");
        fs::write(&data_path, b"\x00\x00").unwrap();

        let resolved = MasterKey::resolve_with(&data_path, None).unwrap();
        assert!(matches!(resolved.source, KeySource::File(_)));
        assert_eq!(
            fs::read(dir.join(KEY_FILE_NAME)).unwrap().len(),
            MASTER_KEY_LEN
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn metadata_key_is_domain_separated() {
        let master = MasterKey::from_bytes([5; MASTER_KEY_LEN]);
        let meta = master.meta_key();
        assert_ne!(master.as_bytes(), &*meta);
    }
}
