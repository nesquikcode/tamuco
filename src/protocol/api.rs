//! Client-side API.
//!
//! [`Api::new`] only stores the client identity and does not touch the
//! network. [`Api::connect`] performs the complete pre-session handshake:
//!
//! 1. TCP connect.
//! 2. `ConnectionRequest` / `ChallengeRequest` / `ChallengeResponse`.
//! 3. Noise XX initiator handshake with the client UUID in message 3.
//! 4. Encrypted `ConnectionAccess`.
//!
//! After that, [`Api::send`] is the `_send` base used by packet methods:
//! serialize `Client` -> Noise encrypt -> frame -> wait for one framed server
//! packet -> decrypt -> deserialize `Server`. Typed packet methods use
//! [`Api::request`] and implement [`FromServer`] for their response type.

mod connection;
mod error;
mod frame;
mod keys;

pub use error::{ApiError, ApiResult};
pub use keys::DEFAULT_CLIENT_KEY_PATH;

use std::net::TcpStream;

use snow::TransportState;
use uuid::Uuid;

use crate::protocol::packets::packets::Server;
use crate::protocol::packets::{ConnectionAccess, ServerMetadata};

use keys::CLIENT_KEY_LEN;

/// Converts a whole `Server` packet into a typed response.
///
/// Implement it for response structs of future packet methods. The
/// implementation for `Server` is useful when a method needs the whole enum.
pub trait FromServer: Sized {
    fn from_server(packet: Server) -> ApiResult<Self>;
}

impl FromServer for Server {
    fn from_server(packet: Server) -> ApiResult<Self> {
        Ok(packet)
    }
}

struct Session {
    stream: TcpStream,
    transport: TransportState,
}

/// Lazy client connection. Construct it freely; the socket is opened only by
/// [`Api::connect`].
pub struct Api {
    uuid: Uuid,
    noise_private: [u8; CLIENT_KEY_LEN],
    expected_server_key: Option<[u8; CLIENT_KEY_LEN]>,
    server_static_key: Option<[u8; CLIENT_KEY_LEN]>,
    session: Option<Session>,
    access: Option<ConnectionAccess>,
    metadata: Option<ServerMetadata>,
}
