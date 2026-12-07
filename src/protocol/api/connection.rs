//! Connection lifecycle: TCP setup, challenge + Noise handshake, sending,
//! receiving, polling and recovery-mode transitions.

use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use snow::Builder;

use crate::protocol::challenge::client::solve_challenge;
use crate::protocol::packets::packets::{Client, Server};
use crate::protocol::packets::{ConnectionAccess, ServerMetadata};
use crate::protocol::{ConnectionRole, MAX_FRAME_LEN};

use super::error::{ApiError, ApiResult};
use super::frame::{
    read_encrypted, read_frame, read_plain, write_encrypted, write_frame, write_plain,
};
use super::keys::{noise_params, CLIENT_KEY_LEN};
use super::{Api, FromServer, Session};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an idle session waits for a push before doing local work again.
const POLL_TIMEOUT: Duration = Duration::from_millis(20);

impl Api {
    pub fn is_connected(&self) -> bool {
        self.session.is_some()
    }

    pub fn access(&self) -> Option<ConnectionAccess> {
        self.access
    }

    pub fn server_metadata(&self) -> Option<&ServerMetadata> {
        self.metadata.as_ref()
    }

    /// Drops the current socket and session state. Safe to call when already
    /// disconnected.
    pub fn disconnect(&mut self) {
        self.session = None;
        self.access = None;
        self.metadata = None;
        self.server_static_key = None;
    }

    /// Connects and performs the whole challenge + Noise XX handshake.
    ///
    /// Returns the access level sent by the server. `RECOVERY` means that only
    /// [`Api::key_recovery`] is allowed until a key is recovered.
    /// `REGISTERING` means that only [`Api::set_recovery`] is allowed until
    /// the client sets its recovery secret.
    pub fn connect(&mut self, host: &str, port: u16) -> ApiResult<ConnectionAccess> {
        self.connect_with_role(host, port, ConnectionRole::Session)
    }

    /// Opens a secondary socket that only requests stored files. The server
    /// keeps it separate from the primary session, so pushed messages keep
    /// arriving on the session socket while several transfers run in
    /// parallel.
    pub fn connect_file_transfer(&mut self, host: &str, port: u16) -> ApiResult<ConnectionAccess> {
        self.connect_with_role(host, port, ConnectionRole::FileTransfer)
    }

    fn connect_with_role(
        &mut self,
        host: &str,
        port: u16,
        role: ConnectionRole,
    ) -> ApiResult<ConnectionAccess> {
        self.disconnect();

        let mut stream = connect_tcp(host, port)?;

        // C -> ConnectionRequest
        write_plain(&mut stream, &Client::ConnectionRequest {})?;

        // C <- ChallengeRequest
        let challenge = match read_plain(&mut stream)? {
            Server::ChallengeRequest(challenge) => challenge,
            Server::ConnectionReject { reason } => {
                return Err(ApiError::ConnectionRejected(reason));
            }
            other => return Err(unexpected("ChallengeRequest", &other)),
        };

        // C -> ChallengeResponse (PoW solved here)
        let response = solve_challenge(&challenge);
        write_plain(&mut stream, &Client::ChallengeResponse(response))?;

        // C <- ConnectionAccept
        let metadata = match read_plain(&mut stream)? {
            Server::ConnectionAccept(metadata) => metadata,
            Server::ConnectionReject { reason } => {
                return Err(ApiError::ConnectionRejected(reason));
            }
            other => return Err(unexpected("ConnectionAccept", &other)),
        };

        // Noise XX initiator:
        //   -> e
        //   <- e, ee, s, es
        //   -> s, se, payload(uuid, role)
        let mut noise = Builder::new(noise_params()?)
            .local_private_key(&self.noise_private)?
            .build_initiator()?;

        let mut buf = vec![0u8; MAX_FRAME_LEN];

        let len = noise.write_message(&[], &mut buf)?;
        write_frame(&mut stream, &buf[..len])?;

        let second = read_frame(&mut stream)?;
        noise.read_message(&second, &mut buf)?;

        let server_static: [u8; CLIENT_KEY_LEN] = noise
            .get_remote_static()
            .ok_or_else(|| ApiError::Protocol(String::from("noise: missing server static key")))?
            .try_into()
            .map_err(|_| {
                ApiError::Protocol(String::from("noise: server static key is not 32 bytes"))
            })?;

        if let Some(expected) = self.expected_server_key {
            if expected != server_static {
                return Err(ApiError::ServerKeyMismatch);
            }
        }

        let mut payload = [0u8; 17];
        payload[..16].copy_from_slice(self.uuid.as_bytes());
        payload[16] = role.as_byte();
        let len = noise.write_message(&payload, &mut buf)?;
        write_frame(&mut stream, &buf[..len])?;

        let mut transport = noise.into_transport_mode()?;

        // C <- ConnectionAccess (encrypted)
        let access = match read_encrypted(&mut stream, &mut transport)? {
            Server::ConnectionAccess(access) => access,
            Server::ConnectionReject { reason } => {
                return Err(ApiError::ConnectionRejected(reason));
            }
            other => return Err(unexpected("ConnectionAccess", &other)),
        };

        self.server_static_key = Some(server_static);
        self.session = Some(Session { stream, transport });
        self.access = Some(access);
        self.metadata = Some(metadata);

        Ok(access)
    }

    /// Base packet sender (`_send` in the API description).
    ///
    /// Serializes one `Client` packet, encrypts it as one Noise message,
    /// writes one frame, then reads one frame, decrypts it and deserializes
    /// the `Server` packet.
    ///
    /// This assumes one request produces one response and that no unsolicited
    /// server packet arrives in between. A future read dispatcher for server
    /// push packets can sit around this method.
    #[doc(alias = "_send")]
    pub fn send(&mut self, packet: Client) -> ApiResult<Server> {
        if self.session.is_none() {
            return Err(ApiError::NotConnected);
        }

        if matches!(
            &packet,
            Client::ConnectionRequest {} | Client::ChallengeResponse(_)
        ) {
            return Err(ApiError::Protocol(String::from(
                "handshake packets are only valid inside connect()",
            )));
        }

        let in_recovery = self.access == Some(ConnectionAccess::RECOVERY);
        let in_registration = self.access == Some(ConnectionAccess::REGISTERING);
        let is_recovery_packet = matches!(&packet, Client::KeyRecovery { .. });
        let is_registration_packet = matches!(&packet, Client::SetRecovery { .. });

        if in_recovery && !is_recovery_packet {
            return Err(ApiError::RecoveryRequired);
        }
        if in_registration && !is_registration_packet {
            return Err(ApiError::RegistrationRequired);
        }
        if !in_recovery && is_recovery_packet {
            return Err(ApiError::NotInRecovery);
        }
        if !in_registration && is_registration_packet {
            return Err(ApiError::NotRegistering);
        }

        let result = {
            let session = self.session.as_mut().expect("checked above");
            write_encrypted(&mut session.stream, &mut session.transport, &packet)
                .and_then(|_| read_encrypted(&mut session.stream, &mut session.transport))
        };

        if result.is_err() {
            self.disconnect();
        }

        result
    }

    /// Typed `_send` used by packet methods.
    ///
    /// Packet methods should follow this template:
    ///
    /// ```ignore
    /// impl FromServer for SomeResponse {
    ///     fn from_server(packet: Server) -> ApiResult<Self> {
    ///         match packet {
    ///             Server::Something(response) => Ok(response),
    ///             other => Err(ApiError::UnexpectedPacket(format!(
    ///                 "expected Something, got {other:?}"
    ///             ))),
    ///         }
    ///     }
    /// }
    ///
    /// pub fn do_something(&mut self, arg: Type) -> ApiResult<SomeResponse> {
    ///     self.request(Client::Something(SomeRequest { arg }))
    /// }
    /// ```
    pub fn request<R: FromServer>(&mut self, packet: Client) -> ApiResult<R> {
        R::from_server(self.send(packet)?)
    }

    /// Writes one packet without waiting for a response.
    ///
    /// Some protocol packets are notifications without an acknowledgement
    /// (for example `ClientInfo`). The server may still push packets back
    /// later; they are read by the next [`Api::send`] or [`Api::recv`].
    pub fn notify(&mut self, packet: Client) -> ApiResult<()> {
        if self.session.is_none() {
            return Err(ApiError::NotConnected);
        }
        if self.access != Some(ConnectionAccess::FULL) {
            return Err(ApiError::Protocol(String::from(
                "notifications require FULL access",
            )));
        }
        if matches!(
            &packet,
            Client::ConnectionRequest {}
                | Client::ChallengeResponse(_)
                | Client::SetRecovery { .. }
                | Client::KeyRecovery { .. }
        ) {
            return Err(ApiError::Protocol(String::from(
                "handshake packets cannot be sent as notifications",
            )));
        }

        let result = {
            let session = self.session.as_mut().expect("checked above");
            write_encrypted(&mut session.stream, &mut session.transport, &packet)
        };

        if result.is_err() {
            self.disconnect();
        }

        result
    }

    /// Reads one framed server packet without sending anything first.
    ///
    /// [`Api::send`] assumes exactly one response per request. Session workers
    /// use [`Api::notify`] plus this method to drain server pushes that arrive
    /// between a request and its response.
    pub fn recv(&mut self) -> ApiResult<Server> {
        if self.session.is_none() {
            return Err(ApiError::NotConnected);
        }

        let result = {
            let session = self.session.as_mut().expect("checked above");
            read_encrypted(&mut session.stream, &mut session.transport)
        };

        if result.is_err() {
            self.disconnect();
        }

        result
    }

    /// Reads a server push if one is already waiting, without blocking for the
    /// usual IO timeout.
    ///
    /// `peek` is used so the short polling timeout never consumes a partial
    /// frame: once any bytes are present, the normal blocking read handles the
    /// whole packet.
    pub fn try_recv(&mut self) -> ApiResult<Option<Server>> {
        if self.session.is_none() {
            return Err(ApiError::NotConnected);
        }

        let (peek, restored) = {
            let session = self.session.as_mut().expect("checked above");
            session.stream.set_read_timeout(Some(POLL_TIMEOUT))?;
            let mut probe = [0u8; 4];
            let peek = session.stream.peek(&mut probe);
            let restored = session.stream.set_read_timeout(Some(IO_TIMEOUT));
            (peek, restored)
        };

        if let Err(err) = restored {
            self.disconnect();
            return Err(err.into());
        }

        match peek {
            Ok(0) => {
                self.disconnect();
                Err(ApiError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "server closed the connection",
                )))
            }
            Ok(_) => self.recv().map(Some),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(err) => {
                self.disconnect();
                Err(err.into())
            }
        }
    }

    /// Sends `SetRecovery` in `REGISTERING` mode. On success the server stores
    /// the password hash and returns `FULL`.
    pub fn set_recovery(&mut self, secret: impl Into<String>) -> ApiResult<ConnectionAccess> {
        if self.access != Some(ConnectionAccess::REGISTERING) {
            return Err(ApiError::NotRegistering);
        }

        let response = self.send(Client::SetRecovery {
            secret: secret.into(),
        })?;

        match response {
            Server::ConnectionAccess(access) => {
                if access == ConnectionAccess::FULL {
                    self.access = Some(ConnectionAccess::FULL);
                }
                Ok(access)
            }
            Server::ConnectionReject { reason } => {
                self.disconnect();
                Err(ApiError::ConnectionRejected(reason))
            }
            other => {
                self.disconnect();
                Err(unexpected("ConnectionAccess", &other))
            }
        }
    }

    /// Sends `KeyRecovery` in `RECOVERY` mode. On success the server rebinds
    /// the presented Noise key to the UUID and returns `FULL`.
    pub fn key_recovery(&mut self, secret: impl Into<String>) -> ApiResult<ConnectionAccess> {
        if self.access != Some(ConnectionAccess::RECOVERY) {
            return Err(ApiError::NotInRecovery);
        }

        let response = self.send(Client::KeyRecovery {
            secret: secret.into(),
        })?;

        match response {
            Server::ConnectionAccess(access) => {
                if access == ConnectionAccess::FULL {
                    self.access = Some(ConnectionAccess::FULL);
                }
                Ok(access)
            }
            Server::ConnectionReject { reason } => {
                self.disconnect();
                Err(ApiError::ConnectionRejected(reason))
            }
            other => {
                self.disconnect();
                Err(unexpected("ConnectionAccess", &other))
            }
        }
    }
}

fn unexpected(expected: &str, packet: &Server) -> ApiError {
    ApiError::UnexpectedPacket(format!("expected {expected}, got {packet:?}"))
}

fn connect_tcp(host: &str, port: u16) -> ApiResult<TcpStream> {
    let mut last_error = None;

    for address in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(stream) => {
                stream.set_nodelay(true)?;
                stream.set_read_timeout(Some(IO_TIMEOUT))?;
                stream.set_write_timeout(Some(IO_TIMEOUT))?;
                return Ok(stream);
            }
            Err(err) => last_error = Some(err),
        }
    }

    Err(ApiError::Io(last_error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("no addresses for {host}:{port}"),
        )
    })))
}
