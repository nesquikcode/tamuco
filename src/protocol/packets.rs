use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChallengeResponse {
    pub client_nonce: [u8; 16],
    pub server_nonce: [u8; 16],
    pub ts: u64,
    pub seed: [u8; 32],
    pub difficulty: u8,
    pub mac: [u8; 32],
    pub counter: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerChallenge {
    pub client_nonce: [u8; 16],
    pub server_nonce: [u8; 16],
    pub ts: u64,
    pub seed: [u8; 32],
    pub difficulty: u8,
    pub mac: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerMetadata {
    pub protover: u8,
    pub strver: String,
    pub server_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectionAccess {
    RECOVERY,
    FULL,
}

pub mod packets {
    use serde::{Deserialize, Serialize};

    use crate::protocol::packets::{ChallengeResponse, ServerMetadata, ConnectionAccess, ServerChallenge};

    // Client chunk, e.g. "requests"
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub enum Client {
        ConnectionRequest {},
        ChallengeResponse(ChallengeResponse),

        // Noise handshake initiator
        // Client UUID - client sending own uuid in 3rd noise handshake packet

        KeyRecovery { secret: String }, // in recovery mode, in full access doesnt change anything

        // normal connection
    }

    // Server chunks, e.g. "responses"
    #[derive(Debug, Clone, Serialize, Deserialize)]
    pub enum Server {
        ChallengeRequest(ServerChallenge),
        ConnectionAccept(ServerMetadata),
        ConnectionReject { reason: String },
        
        // Noise handshake accepter

        ConnectionAccess(ConnectionAccess), // if client key recognized => full access, otherwise => recovery mode / access

        // normal connection
    }
}
