use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use crate::protocol::packets::{ServerChallenge, ChallengeResponse};

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct ServerConfig {
    pub secret: [u8; 32],
}

pub fn generate_challenge(
    cfg: &ServerConfig,
    client_nonce: &[u8; 16],
    client_ip: &[u8; 4],
    difficulty: u8,
) -> ServerChallenge {
    let server_nonce: [u8; 16] = rand::random();
    let seed: [u8; 32] = rand::random();

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;

    let mac = compute_mac(
        &cfg.secret,
        client_nonce,
        &server_nonce,
        ts,
        &seed,
        difficulty,
        client_ip,
    );

    ServerChallenge {
        client_nonce: *client_nonce,
        server_nonce,
        ts,
        seed,
        difficulty,
        mac,
    }
}

fn compute_mac(
    secret: &[u8; 32],
    client_nonce: &[u8; 16],
    server_nonce: &[u8; 16],
    ts: u64,
    seed: &[u8; 32],
    difficulty: u8,
    client_ip: &[u8; 4],
) -> [u8; 32] {
    let mut m = HmacSha256::new_from_slice(secret).expect("hmac key");
    m.update(b"challenge-v1");
    m.update(client_nonce);
    m.update(server_nonce);
    m.update(&ts.to_be_bytes());
    m.update(seed);
    m.update(&[difficulty]);
    m.update(client_ip);
    let out = m.finalize().into_bytes();
    let mut res = [0u8; 32];
    res.copy_from_slice(&out);
    res
}

fn verify_mac(
    secret: &[u8; 32],
    challenge: &ChallengeResponse,
    client_ip: &[u8; 4],
) -> bool {
    let mut mac = HmacSha256::new_from_slice(secret).unwrap();

    mac.update(b"challenge-v1");
    mac.update(&challenge.client_nonce);
    mac.update(&challenge.server_nonce);
    mac.update(&challenge.ts.to_be_bytes());
    mac.update(&challenge.seed);
    mac.update(&[challenge.difficulty]);
    mac.update(client_ip);

    mac.verify_slice(&challenge.mac).is_ok()
}

/// Default lifetime of a challenge. The client has to answer within this window.
pub const DEFAULT_MAX_AGE_MS: u64 = 2_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChallengeVerifyError {
    Expired,
    BadMac,
    BadProofOfWork,
}

impl std::fmt::Display for ChallengeVerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ChallengeVerifyError::Expired => write!(f, "challenge expired"),
            ChallengeVerifyError::BadMac => write!(f, "challenge mac mismatch"),
            ChallengeVerifyError::BadProofOfWork => write!(f, "bad proof of work"),
        }
    }
}

impl std::error::Error for ChallengeVerifyError {}

/// Verifies a stateless challenge response. Nothing is stored between
/// `generate_challenge` and this call.
pub fn verify_challenge(
    cfg: &ServerConfig,
    response: &ChallengeResponse,
    client_ip: &[u8; 4],
    max_age_ms: u64,
) -> Result<(), ChallengeVerifyError> {
    let now = now_ms();

    if response.ts > now || now.saturating_sub(response.ts) > max_age_ms {
        return Err(ChallengeVerifyError::Expired);
    }

    if !verify_mac(&cfg.secret, response, client_ip) {
        return Err(ChallengeVerifyError::BadMac);
    }

    if !verify_pow(&response.seed, response.counter, response.difficulty) {
        return Err(ChallengeVerifyError::BadProofOfWork);
    }

    Ok(())
}

fn verify_pow(seed: &[u8; 32], counter: u64, difficulty: u8) -> bool {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(seed);
    hasher.update(counter.to_le_bytes());
    let digest = hasher.finalize();

    let full_bytes = (difficulty / 8) as usize;
    let rem_bits = (difficulty % 8) as u32;

    for byte in &digest[..full_bytes] {
        if *byte != 0 {
            return false;
        }
    }

    if rem_bits == 0 {
        return true;
    }

    let mask = 0xFFu8 << (8 - rem_bits);
    (digest[full_bytes] & mask) == 0
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}