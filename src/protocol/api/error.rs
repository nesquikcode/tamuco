//! `ApiError` / `ApiResult` and their standard trait implementations.

use std::{fmt, io};

pub type ApiResult<T> = Result<T, ApiError>;

#[derive(Debug)]
pub enum ApiError {
    NotConnected,
    RecoveryRequired,
    NotInRecovery,
    RegistrationRequired,
    NotRegistering,
    ConnectionRejected(String),
    UnexpectedPacket(String),
    Protocol(String),
    InvalidFrame(usize),
    FrameTooLarge,
    ServerKeyMismatch,
    InvalidKey(String),
    Io(io::Error),
    Postcard(postcard::Error),
    Noise(snow::Error),
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected => f.write_str("not connected; call connect() first"),
            Self::RecoveryRequired => {
                f.write_str("connection is in recovery mode; call key_recovery() first")
            }
            Self::NotInRecovery => f.write_str("connection is not in recovery mode"),
            Self::RegistrationRequired => {
                f.write_str("connection is registering; call set_recovery() first")
            }
            Self::NotRegistering => f.write_str("connection is not registering"),
            Self::ConnectionRejected(reason) => write!(f, "server rejected connection: {reason}"),
            Self::UnexpectedPacket(message) => write!(f, "unexpected server packet: {message}"),
            Self::Protocol(message) => write!(f, "protocol error: {message}"),
            Self::InvalidFrame(len) => write!(f, "invalid frame length: {len}"),
            Self::FrameTooLarge => f.write_str("frame is too large"),
            Self::ServerKeyMismatch => {
                f.write_str("server noise static key does not match the pinned key")
            }
            Self::InvalidKey(message) => write!(f, "invalid client key: {message}"),
            Self::Io(err) => write!(f, "io error: {err}"),
            Self::Postcard(err) => write!(f, "postcard error: {err}"),
            Self::Noise(err) => write!(f, "noise error: {err}"),
        }
    }
}

impl std::error::Error for ApiError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Postcard(err) => Some(err),
            Self::Noise(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for ApiError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<postcard::Error> for ApiError {
    fn from(err: postcard::Error) -> Self {
        Self::Postcard(err)
    }
}

impl From<snow::Error> for ApiError {
    fn from(err: snow::Error) -> Self {
        Self::Noise(err)
    }
}
