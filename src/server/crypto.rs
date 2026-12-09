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
//! 2. The OS keystore entry for this data directory (Windows Credential
//!    Manager, macOS Keychain or the freedesktop Secret Service on Linux).
//! 3. `remuco-server.master` next to the data file, created on first start with
//!    32 random bytes and mode `0600` on Unix. This is the legacy fallback.
//!
//! New keys go to the OS keystore whenever it is available. A legacy key file
//! is imported into the keystore, verified by reading it back, and then renamed
//! to `remuco-server.master.imported`; the operator can delete that copy after
//! confirming the server starts from the keystore entry. If the keystore is
//! unavailable the file fallback still works, and `main` warns that a copy of
//! the data directory also contains the key. Encrypted data never gets a fresh
//! key: a missing key is a startup error.

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// Environment variable that carries the master key as 64 hex characters.
pub const ENV_VAR: &str = "TAMUCO_MASTER_KEY";

/// Service name of the OS-keystore entry. The username is derived from the
/// canonical data path so two data directories never share a key by accident.
pub const KEYSTORE_SERVICE: &str = "tamuco-server";

/// Key file name used when neither the environment nor the OS keystore
/// provides a key.
pub const KEY_FILE_NAME: &str = "remuco-server.master";

/// Name a legacy key file gets after it has been imported into the OS keystore.
pub const IMPORTED_KEY_FILE_NAME: &str = "remuco-server.master.imported";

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

    /// Resolution seam for embedders: `environment` replaces the process
    /// environment so unit tests never mutate global state. Uses the real OS
    /// keystore; tests use [`Self::resolve_with_store`] with a mock instead.
    pub fn resolve_with(
        data_path: &Path,
        environment: Option<&str>,
    ) -> Result<ResolvedMasterKey, KeyError> {
        Self::resolve_with_store(data_path, environment, &SystemKeyStore)
    }

    /// Backend-injected resolution so tests never touch a real credential
    /// store. The order is environment, OS keystore, legacy file, generate.
    fn resolve_with_store(
        data_path: &Path,
        environment: Option<&str>,
        store: &dyn KeyStore,
    ) -> Result<ResolvedMasterKey, KeyError> {
        if let Some(value) = environment {
            return Ok(ResolvedMasterKey {
                key: Self::from_hex(value)?,
                source: KeySource::Environment,
                imported_from: None,
                warnings: Vec::new(),
            });
        }

        let mut warnings = Vec::new();
        let mut keystore_error = None;
        let user = key_store_user(data_path);

        match store.get(KEYSTORE_SERVICE, &user) {
            Ok(Some(secret)) => {
                return Ok(ResolvedMasterKey {
                    key: Self::from_store_secret(&secret)?,
                    source: KeySource::KeyStore,
                    imported_from: None,
                    warnings,
                });
            }
            Ok(None) => {}
            Err(err) => {
                warnings.push(format!(
                    "OS keystore is unavailable ({err}); falling back to the master key file"
                ));
                keystore_error = Some(err);
            }
        }
        let keystore_available = keystore_error.is_none();

        let path = key_file_path(data_path);
        let files_dir = crate::server::data::files_dir_for(data_path);
        if path.starts_with(&files_dir) {
            return Err(KeyError::InsideContentDirectory(path));
        }

        let legacy_key = match fs::read(&path) {
            Ok(raw) => Some(Self::from_key_file(&path, &raw)?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(KeyError::Io(err)),
        };

        if let Some(key) = legacy_key {
            if keystore_available {
                match store_key_verified(store, &user, key.as_bytes())? {
                    StoreKeyOutcome::Stored => {
                        let imported = imported_key_path(&path);
                        match fs::rename(&path, &imported) {
                            Ok(()) => {
                                return Ok(ResolvedMasterKey {
                                    key,
                                    source: KeySource::KeyStore,
                                    imported_from: Some(imported),
                                    warnings,
                                });
                            }
                            Err(err) => {
                                warnings.push(format!(
                                    "imported master key file '{}' into the OS keystore, but could not rename it to '{}': {err}; remove the old file manually",
                                    path.display(),
                                    imported.display()
                                ));
                                return Ok(ResolvedMasterKey {
                                    key,
                                    source: KeySource::KeyStore,
                                    imported_from: None,
                                    warnings,
                                });
                            }
                        }
                    }
                    StoreKeyOutcome::NotStored(err) => warnings.push(format!(
                        "failed to import master key file '{}' into the OS keystore ({err}); continuing with the legacy key file",
                        path.display()
                    )),
                }
            }

            return Ok(ResolvedMasterKey {
                key,
                source: KeySource::File(path),
                imported_from: None,
                warnings,
            });
        }

        // A legacy plaintext data file can be upgraded with a freshly generated
        // key, but an encrypted one cannot: generating a new key would only
        // turn a recoverable "key missing" into a misleading wrong-key error.
        // Fail before touching anything.
        if data_file_is_envelope(data_path) {
            return Err(KeyError::MissingKeyFile {
                path,
                keystore_error: keystore_error.map(|err| err.to_string()),
            });
        }

        let key = Self::generate();
        if keystore_available {
            match store_key_verified(store, &user, key.as_bytes())? {
                StoreKeyOutcome::Stored => {
                    return Ok(ResolvedMasterKey {
                        key,
                        source: KeySource::KeyStore,
                        imported_from: None,
                        warnings,
                    });
                }
                StoreKeyOutcome::NotStored(err) => warnings.push(format!(
                    "failed to store the new master key in the OS keystore ({err}); falling back to the key file"
                )),
            }
        }

        write_new_key(&path, key.as_bytes()).map_err(KeyError::Io)?;
        Ok(ResolvedMasterKey {
            key,
            source: KeySource::File(path),
            imported_from: None,
            warnings,
        })
    }

    fn from_key_file(path: &Path, raw: &[u8]) -> Result<Self, KeyError> {
        let bytes: [u8; MASTER_KEY_LEN] = raw.try_into().map_err(|_| KeyError::InvalidKeyFile {
            path: path.to_path_buf(),
            reason: format!("expected {MASTER_KEY_LEN} raw bytes, got {}", raw.len()),
        })?;
        Ok(Self::from_bytes(bytes))
    }

    /// Parses the 64 hex characters stored in the OS keystore.
    fn from_store_secret(secret: &str) -> Result<Self, KeyError> {
        let secret = secret.trim();
        let bytes = decode_hex(secret).ok_or_else(|| KeyError::InvalidKeyStore {
            reason: format!("expected 64 hex characters, got {}", secret.len()),
        })?;
        Ok(Self::from_bytes(bytes))
    }
}

/// Where [`MasterKey::resolve`] got the key from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    Environment,
    KeyStore,
    File(PathBuf),
}

pub struct ResolvedMasterKey {
    pub key: MasterKey,
    pub source: KeySource,
    /// Set when a legacy key file was imported into the keystore and renamed.
    pub imported_from: Option<PathBuf>,
    /// Non-fatal problems worth logging, such as a keystore that was not
    /// available and forced the file fallback.
    pub warnings: Vec<String>,
}

#[derive(Debug)]
pub enum KeyError {
    MalformedEnvironment {
        length: usize,
    },
    InvalidKeyFile {
        path: PathBuf,
        reason: String,
    },
    MissingKeyFile {
        path: PathBuf,
        keystore_error: Option<String>,
    },
    InvalidKeyStore {
        reason: String,
    },
    KeyStoreVerification {
        reason: String,
    },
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
            Self::MissingKeyFile {
                path,
                keystore_error,
            } => {
                write!(
                    f,
                    "server data is already encrypted but no master key is available; restore OS keystore entry, master key file '{}' or set {ENV_VAR}",
                    path.display()
                )?;
                if let Some(keystore_error) = keystore_error {
                    write!(f, " (OS keystore unavailable: {keystore_error})")?;
                }
                Ok(())
            }
            Self::InvalidKeyStore { reason } => {
                write!(f, "OS keystore holds an invalid master key: {reason}")
            }
            Self::KeyStoreVerification { reason } => write!(
                f,
                "OS keystore failed to verify the master key it stored: {reason}"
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

/// Narrow credential-store interface used by master-key resolution.
///
/// `user` has already been namespaced by [`key_store_user`]. Tests implement
/// this with an in-memory map so no test depends on a running OS keyring.
pub(crate) trait KeyStore {
    fn get(&self, service: &str, user: &str) -> Result<Option<String>, KeyStoreError>;
    fn set(&self, service: &str, user: &str, secret: &str) -> Result<(), KeyStoreError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KeyStoreError(String);

impl KeyStoreError {
    fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for KeyStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for KeyStoreError {}

/// Real backend: Windows Credential Manager, macOS Keychain, or the
/// freedesktop Secret Service on Linux through `keyring`'s synchronous v1 API.
struct SystemKeyStore;

impl KeyStore for SystemKeyStore {
    fn get(&self, service: &str, user: &str) -> Result<Option<String>, KeyStoreError> {
        let entry = keyring::Entry::new(service, user).map_err(map_keyring_error)?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(map_keyring_error(err)),
        }
    }

    fn set(&self, service: &str, user: &str, secret: &str) -> Result<(), KeyStoreError> {
        let entry = keyring::Entry::new(service, user).map_err(map_keyring_error)?;
        entry.set_password(secret).map_err(map_keyring_error)
    }
}

fn map_keyring_error(err: keyring::Error) -> KeyStoreError {
    KeyStoreError::new(err.to_string())
}

enum StoreKeyOutcome {
    Stored,
    NotStored(KeyStoreError),
}

/// Writes the key and reads it back immediately, so a store that silently drops
/// or mangles the value cannot become the next startup's "valid" key.
fn store_key_verified(
    store: &dyn KeyStore,
    user: &str,
    raw: &[u8; MASTER_KEY_LEN],
) -> Result<StoreKeyOutcome, KeyError> {
    let encoded = Zeroizing::new(encode_hex(raw));
    if let Err(err) = store.set(KEYSTORE_SERVICE, user, encoded.as_str()) {
        return Ok(StoreKeyOutcome::NotStored(err));
    }

    match store.get(KEYSTORE_SERVICE, user) {
        Ok(Some(stored)) if stored.as_str() == encoded.as_str() => Ok(StoreKeyOutcome::Stored),
        Ok(Some(_)) => Err(KeyError::KeyStoreVerification {
            reason: "the value read back differs from the value written".to_string(),
        }),
        Ok(None) => Err(KeyError::KeyStoreVerification {
            reason: "the entry disappeared immediately after it was written".to_string(),
        }),
        Err(err) => Err(KeyError::KeyStoreVerification {
            reason: format!("read-back failed: {err}"),
        }),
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

fn imported_key_path(path: &Path) -> PathBuf {
    path.with_file_name(IMPORTED_KEY_FILE_NAME)
}

/// Keystore username for a data directory: lowercase hex SHA-256 of the
/// canonical data file path. Two copies of the same path share a key; moving
/// the data directory to a different path intentionally starts a new namespace.
fn key_store_user(data_path: &Path) -> String {
    let canonical = canonical_data_path(data_path);
    let digest = Sha256::digest(canonical.as_os_str().as_encoded_bytes());
    encode_hex(digest.as_slice())
}

/// `fs::canonicalize` fails before the data file exists, so canonicalize the
/// parent and append the file name. Both spellings collapse to the same path
/// once the file exists, so the keystore username stays stable across restarts.
fn canonical_data_path(data_path: &Path) -> PathBuf {
    if let Ok(canonical) = fs::canonicalize(data_path) {
        return canonical;
    }

    let parent = data_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    match fs::canonicalize(parent) {
        Ok(parent) => match data_path.file_name() {
            Some(name) => parent.join(name),
            None => parent,
        },
        Err(_) => data_path.to_path_buf(),
    }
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

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let mut encoded = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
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

    use std::{collections::HashMap, sync::Mutex};

    use uuid::Uuid;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tamuco-crypto-{name}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn hex_key(byte: u8) -> String {
        format!("{byte:02x}").repeat(MASTER_KEY_LEN)
    }

    #[derive(Default)]
    struct MockKeyStore {
        entries: Mutex<HashMap<(String, String), String>>,
        get_error: Option<String>,
        set_error: Option<String>,
        store_wrong_value: bool,
    }

    impl MockKeyStore {
        fn with_entry(user: &str, secret: &str) -> Self {
            let store = Self::default();
            store.entries.lock().unwrap().insert(
                (KEYSTORE_SERVICE.to_string(), user.to_string()),
                secret.to_string(),
            );
            store
        }

        fn stored(&self, user: &str) -> Option<String> {
            self.entries
                .lock()
                .unwrap()
                .get(&(KEYSTORE_SERVICE.to_string(), user.to_string()))
                .cloned()
        }

        fn is_empty(&self) -> bool {
            self.entries.lock().unwrap().is_empty()
        }
    }

    impl KeyStore for MockKeyStore {
        fn get(&self, service: &str, user: &str) -> Result<Option<String>, KeyStoreError> {
            if let Some(err) = &self.get_error {
                return Err(KeyStoreError::new(err.clone()));
            }
            Ok(self
                .entries
                .lock()
                .unwrap()
                .get(&(service.to_string(), user.to_string()))
                .cloned())
        }

        fn set(&self, service: &str, user: &str, secret: &str) -> Result<(), KeyStoreError> {
            if let Some(err) = &self.set_error {
                return Err(KeyStoreError::new(err.clone()));
            }
            let value = if self.store_wrong_value {
                let mut wrong = secret.to_string();
                let first = wrong.remove(0);
                wrong.insert(0, if first == '0' { '1' } else { '0' });
                wrong
            } else {
                secret.to_string()
            };
            self.entries
                .lock()
                .unwrap()
                .insert((service.to_string(), user.to_string()), value);
            Ok(())
        }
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
    fn environment_wins_over_keystore_and_key_file() {
        let dir = temp_dir("env");
        let data_path = dir.join("remuco-server.data");
        let user = key_store_user(&data_path);
        let store = MockKeyStore::with_entry(&user, &hex_key(7));
        fs::write(dir.join(KEY_FILE_NAME), [8; MASTER_KEY_LEN]).unwrap();

        let resolved =
            MasterKey::resolve_with_store(&data_path, Some(&hex_key(9)), &store).unwrap();
        assert_eq!(resolved.source, KeySource::Environment);
        assert_eq!(resolved.key.as_bytes(), &[9; MASTER_KEY_LEN]);
        assert_eq!(store.stored(&user), Some(hex_key(7)));
        assert!(dir.join(KEY_FILE_NAME).exists());
        assert!(resolved.imported_from.is_none());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn keystore_wins_over_the_legacy_key_file() {
        let dir = temp_dir("keystore-order");
        let data_path = dir.join("remuco-server.data");
        let user = key_store_user(&data_path);
        let store = MockKeyStore::with_entry(&user, &hex_key(7));
        fs::write(dir.join(KEY_FILE_NAME), [8; MASTER_KEY_LEN]).unwrap();

        let resolved = MasterKey::resolve_with_store(&data_path, None, &store).unwrap();
        assert_eq!(resolved.source, KeySource::KeyStore);
        assert_eq!(resolved.key.as_bytes(), &[7; MASTER_KEY_LEN]);
        assert!(resolved.imported_from.is_none());
        assert!(dir.join(KEY_FILE_NAME).exists());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn new_key_is_generated_and_stored_in_the_keystore() {
        let dir = temp_dir("keystore-new");
        let data_path = dir.join("remuco-server.data");
        let user = key_store_user(&data_path);
        let store = MockKeyStore::default();

        let first = MasterKey::resolve_with_store(&data_path, None, &store).unwrap();
        assert_eq!(first.source, KeySource::KeyStore);
        assert!(!dir.join(KEY_FILE_NAME).exists());

        let stored = store.stored(&user).expect("the new key was not stored");
        assert_eq!(stored.len(), MASTER_KEY_LEN * 2);
        assert_eq!(
            MasterKey::from_hex(&stored).unwrap().as_bytes(),
            first.key.as_bytes()
        );

        let second = MasterKey::resolve_with_store(&data_path, None, &store).unwrap();
        assert_eq!(second.source, KeySource::KeyStore);
        assert_eq!(first.key.as_bytes(), second.key.as_bytes());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_key_file_is_imported_and_renamed() {
        let dir = temp_dir("keystore-import");
        let data_path = dir.join("remuco-server.data");
        let key_path = dir.join(KEY_FILE_NAME);
        let imported_path = dir.join(IMPORTED_KEY_FILE_NAME);
        let user = key_store_user(&data_path);
        let store = MockKeyStore::default();
        fs::write(&key_path, [0x33; MASTER_KEY_LEN]).unwrap();

        let resolved = MasterKey::resolve_with_store(&data_path, None, &store).unwrap();
        assert_eq!(resolved.source, KeySource::KeyStore);
        assert_eq!(resolved.key.as_bytes(), &[0x33; MASTER_KEY_LEN]);
        assert_eq!(resolved.imported_from, Some(imported_path.clone()));
        assert!(!key_path.exists(), "the imported file must be renamed");
        assert_eq!(
            fs::read(&imported_path).unwrap().len(),
            MASTER_KEY_LEN,
            "the operator keeps one last plaintext copy until it is removed"
        );
        assert_eq!(store.stored(&user), Some(hex_key(0x33)));

        let second = MasterKey::resolve_with_store(&data_path, None, &store).unwrap();
        assert_eq!(second.source, KeySource::KeyStore);
        assert_eq!(resolved.key.as_bytes(), second.key.as_bytes());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn key_file_is_created_and_reused_when_the_keystore_is_unavailable() {
        let dir = temp_dir("key-file");
        let data_path = dir.join("remuco-server.data");
        let key_path = dir.join(KEY_FILE_NAME);
        let store = MockKeyStore {
            get_error: Some("secret service is not running".to_string()),
            ..MockKeyStore::default()
        };
        fs::write(&data_path, b"\x00\x00").unwrap();

        let first = MasterKey::resolve_with_store(&data_path, None, &store).unwrap();
        assert_eq!(first.source, KeySource::File(key_path.clone()));
        assert_eq!(first.warnings.len(), 1);
        assert_eq!(fs::read(&key_path).unwrap().len(), MASTER_KEY_LEN);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&key_path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        let second = MasterKey::resolve_with_store(&data_path, None, &store).unwrap();
        assert_eq!(first.key.as_bytes(), second.key.as_bytes());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn key_file_with_wrong_length_is_rejected() {
        let dir = temp_dir("bad-key-file");
        let data_path = dir.join("remuco-server.data");
        let store = MockKeyStore::default();
        fs::write(dir.join(KEY_FILE_NAME), b"too short").unwrap();

        assert!(matches!(
            MasterKey::resolve_with_store(&data_path, None, &store),
            Err(KeyError::InvalidKeyFile { .. })
        ));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_key_for_encrypted_data_is_an_error() {
        let dir = temp_dir("missing-key");
        let data_path = dir.join("remuco-server.data");
        let key_path = dir.join(KEY_FILE_NAME);
        let store = MockKeyStore::default();
        fs::write(&data_path, seal(&[8; MASTER_KEY_LEN], b"old state")).unwrap();

        let err = match MasterKey::resolve_with_store(&data_path, None, &store) {
            Ok(_) => panic!("resolved a key for data it cannot open"),
            Err(err) => err,
        };
        match err {
            KeyError::MissingKeyFile {
                path,
                keystore_error,
            } => {
                assert_eq!(path, key_path);
                assert!(keystore_error.is_none());
            }
            other => panic!("unexpected error: {other}"),
        }
        assert!(
            !dir.join(KEY_FILE_NAME).exists(),
            "a new key must not be generated for data it cannot open"
        );
        assert!(store.is_empty(), "a new key must not be stored");

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn keystore_failure_does_not_generate_a_key_for_encrypted_data() {
        let dir = temp_dir("missing-key-keystore");
        let data_path = dir.join("remuco-server.data");
        let store = MockKeyStore {
            get_error: Some("secret service is not running".to_string()),
            ..MockKeyStore::default()
        };
        fs::write(&data_path, seal(&[8; MASTER_KEY_LEN], b"old state")).unwrap();

        match MasterKey::resolve_with_store(&data_path, None, &store) {
            Err(KeyError::MissingKeyFile {
                keystore_error: Some(error),
                ..
            }) => assert!(error.contains("secret service is not running")),
            Ok(_) => panic!("resolved a key for data it cannot open"),
            Err(other) => panic!("unexpected error: {other}"),
        }
        assert!(!dir.join(KEY_FILE_NAME).exists());
        assert!(store.is_empty());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn keystore_failure_falls_back_to_the_legacy_key_file() {
        let dir = temp_dir("keystore-fallback");
        let data_path = dir.join("remuco-server.data");
        let key_path = dir.join(KEY_FILE_NAME);
        let store = MockKeyStore {
            get_error: Some("secret service is not running".to_string()),
            ..MockKeyStore::default()
        };
        fs::write(&key_path, [0x44; MASTER_KEY_LEN]).unwrap();

        let resolved = MasterKey::resolve_with_store(&data_path, None, &store).unwrap();
        assert_eq!(resolved.source, KeySource::File(key_path.clone()));
        assert_eq!(resolved.key.as_bytes(), &[0x44; MASTER_KEY_LEN]);
        assert!(resolved.imported_from.is_none());
        assert_eq!(resolved.warnings.len(), 1);
        assert!(key_path.exists());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn keystore_write_failure_falls_back_to_a_key_file() {
        let dir = temp_dir("keystore-write-failure");
        let data_path = dir.join("remuco-server.data");
        let key_path = dir.join(KEY_FILE_NAME);
        let store = MockKeyStore {
            set_error: Some("store is read-only".to_string()),
            ..MockKeyStore::default()
        };

        let resolved = MasterKey::resolve_with_store(&data_path, None, &store).unwrap();
        assert_eq!(resolved.source, KeySource::File(key_path.clone()));
        assert_eq!(fs::read(&key_path).unwrap().len(), MASTER_KEY_LEN);
        assert!(resolved.warnings.iter().any(|w| w.contains("read-only")));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn keystore_read_back_mismatch_is_an_error() {
        let dir = temp_dir("keystore-verify");
        let data_path = dir.join("remuco-server.data");
        let store = MockKeyStore {
            store_wrong_value: true,
            ..MockKeyStore::default()
        };

        assert!(matches!(
            MasterKey::resolve_with_store(&data_path, None, &store),
            Err(KeyError::KeyStoreVerification { .. })
        ));
        assert!(
            !dir.join(KEY_FILE_NAME).exists(),
            "verification failure must not silently downgrade to a file"
        );

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn malformed_keystore_value_does_not_fall_back_to_the_file() {
        let dir = temp_dir("keystore-malformed");
        let data_path = dir.join("remuco-server.data");
        let key_path = dir.join(KEY_FILE_NAME);
        let user = key_store_user(&data_path);
        let store = MockKeyStore::with_entry(&user, "not-a-key");
        fs::write(&key_path, [0x55; MASTER_KEY_LEN]).unwrap();

        assert!(matches!(
            MasterKey::resolve_with_store(&data_path, None, &store),
            Err(KeyError::InvalidKeyStore { .. })
        ));
        assert!(key_path.exists());
        assert_eq!(store.stored(&user).as_deref(), Some("not-a-key"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn keystore_username_is_stable_per_data_path() {
        let dir = temp_dir("keystore-user");
        let first = key_store_user(&dir.join("one.data"));
        let second = key_store_user(&dir.join("two.data"));

        assert_eq!(first.len(), 64);
        assert_eq!(first, key_store_user(&dir.join("one.data")));
        assert_ne!(first, second);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore = "requires a real OS credential store"]
    fn system_keystore_roundtrip() {
        let store = SystemKeyStore;
        let service = format!("{KEYSTORE_SERVICE}-test-{}", Uuid::new_v4());
        let user = "roundtrip";
        let secret = hex_key(0x5a);

        store
            .set(&service, user, &secret)
            .expect("real OS keystore is available");
        assert_eq!(store.get(&service, user).unwrap(), Some(secret));
        keyring::Entry::new(&service, user)
            .unwrap()
            .delete_credential()
            .expect("test entry is deleted");
    }

    #[test]
    fn metadata_key_is_domain_separated() {
        let master = MasterKey::from_bytes([5; MASTER_KEY_LEN]);
        let meta = master.meta_key();
        assert_ne!(master.as_bytes(), &*meta);
    }
}
