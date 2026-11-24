use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::protocol::chat::ServerUser;
use crate::protocol::packets::packets::Client;
use crate::server::router::RouterHandle;
use crate::server::structs::ServerVars;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketOutcome {
    Continue,
    Close,
}

/// Handles the plaintext application packets of a fully authenticated
/// connection.
///
/// The protocol currently defines no post-handshake client packets except
/// `KeyRecovery`, which is a no-op when access is already `FULL`. New packet
/// variants land here.
pub fn handle_packet(
    state: &mut ServerVars,
    router: &RouterHandle,
    uuid: Uuid,
    packet: Client,
) -> PacketOutcome {
    // Reserved for chat and other domain routers.
    let _ = (state, router, uuid);

    match packet {
        // The comment on the packet itself says: in full access this changes
        // nothing.
        Client::KeyRecovery { .. } => PacketOutcome::Continue,

        // Handshake packets are only valid before `ConnectionAccess`.
        Client::ConnectionRequest {} | Client::ChallengeResponse(_) => PacketOutcome::Close,
    }
}

/// Verifies the "last chance" password and, on success, binds the key from
/// this Noise handshake to the uuid.
pub fn try_recover_key(
    state: &mut ServerVars,
    uuid: Uuid,
    secret: &str,
    remote_static: &[u8],
) -> bool {
    let Some(user) = state.users.get_mut(&uuid) else {
        return false;
    };

    // An empty hash means that recovery was never configured for this user.
    if user.secret_hash.is_empty() || !verify_secret(secret, &user.secret_hash) {
        return false;
    }

    user.pubkey = remote_static.to_vec().into_boxed_slice();
    true
}

/// Placeholder password hash format: hex(SHA-256(utf8(secret))).
///
/// Replace with a password KDF (argon2/scrypt) when the recovery flow is
/// finalized; this function is the single place that defines the format.
pub fn hash_recovery_secret(secret: &str) -> String {
    let digest = Sha256::digest(secret.as_bytes());
    let mut encoded = String::with_capacity(digest.len() * 2);

    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut encoded, "{byte:02x}");
    }

    encoded
}

fn verify_secret(secret: &str, stored: &str) -> bool {
    constant_time_eq(hash_recovery_secret(secret).as_bytes(), stored.as_bytes())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }

    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Convenience for provisioning a user later. Not used by the handshake yet.
pub fn new_user(uuid: Uuid, recovery_secret: &str) -> ServerUser {
    ServerUser {
        uuids: crate::protocol::chat::UuidPair {
            real_uuid: uuid,
            virtual_uuid: uuid,
        },
        pubkey: Box::new([]),
        secret_hash: hash_recovery_secret(recovery_secret),
    }
}
