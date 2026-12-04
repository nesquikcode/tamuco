use sha2::{Digest, Sha256};

use crate::protocol::packets::{ChallengeResponse, ServerChallenge};

pub fn solve_challenge(ch: &ServerChallenge) -> ChallengeResponse {
    let counter = solve_pow(&ch.seed, ch.difficulty);
    ChallengeResponse {
        client_nonce: ch.client_nonce,
        server_nonce: ch.server_nonce,
        ts: ch.ts,
        seed: ch.seed,
        difficulty: ch.difficulty,
        mac: ch.mac,
        counter,
    }
}

fn solve_pow(seed: &[u8; 32], difficulty: u8) -> u64 {
    let full_bytes = (difficulty / 8) as usize;
    let rem_bits = (difficulty % 8) as u32;
    let mut counter: u64 = 0;

    loop {
        let mut h = Sha256::new();
        h.update(seed);
        h.update(&counter.to_le_bytes());
        let digest = h.finalize();

        if leading_zero_bits_ok(&digest, full_bytes, rem_bits) {
            return counter;
        }
        counter = counter.wrapping_add(1);
    }
}

#[inline]
fn leading_zero_bits_ok(digest: &[u8], full_bytes: usize, rem_bits: u32) -> bool {
    for i in 0..full_bytes {
        if digest[i] != 0 {
            return false;
        }
    }
    if rem_bits == 0 {
        return true;
    }
    let mask = 0xFFu8 << (8 - rem_bits);
    (digest[full_bytes] & mask) == 0
}
