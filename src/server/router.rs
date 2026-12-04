use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use smol::channel::Sender;
use uuid::Uuid;

use crate::logging::logger::Logger;
use crate::protocol::ConnectionRole;
use crate::protocol::packets::ConnectionAccess;
use crate::protocol::packets::packets::Server;

static NEXT_CONNECTION_ID: AtomicU64 = AtomicU64::new(1);

/// Registry entry for one authenticated TCP connection.
///
/// The socket itself is owned by the connection task. The router only keeps
/// the outbound channel, so there is no mutex around `TcpStream` and no
/// `MutexGuard` across an `.await`.
pub struct Connection {
    pub id: u64,
    pub uuid: Uuid,
    pub virtual_uuid: Uuid,
    pub access: ConnectionAccess,
    pub outgoing: Sender<Server>,
    /// Session connections receive server pushes and replace each other on
    /// reconnect. File-transfer connections stay out of `by_uuid` so several
    /// of them can serve one user at the same time.
    pub role: ConnectionRole,
}

struct RouterInner {
    connections: HashMap<u64, Connection>,
    by_uuid: HashMap<Uuid, u64>,
}

/// Cloneable handle to the shared connection pool.
#[derive(Clone)]
pub struct RouterHandle {
    inner: Arc<Mutex<RouterInner>>,
    logger: Arc<Logger>,
}

impl RouterHandle {
    pub fn new(logger: Arc<Logger>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(RouterInner {
                connections: HashMap::new(),
                by_uuid: HashMap::new(),
            })),
            logger,
        }
    }

    pub fn next_id(&self) -> u64 {
        NEXT_CONNECTION_ID.fetch_add(1, Ordering::Relaxed)
    }

    pub fn register(&self, connection: Connection) {
        let new_id = connection.id;
        let new_uuid = connection.uuid;
        let role = connection.role;

        let replaced = {
            let mut inner = self.inner.lock().unwrap();

            let mut replaced = None;
            // Only the session socket owns the user's push channel. Bulk
            // transfer sockets are tracked by id and never replace it.
            if role == ConnectionRole::Session {
                if let Some(old_id) = inner.by_uuid.insert(connection.uuid, connection.id) {
                    if old_id != connection.id {
                        replaced = inner.connections.remove(&old_id);
                    }
                }
            }

            inner.connections.insert(connection.id, connection);
            replaced
        };

        if let Some(old) = replaced {
            self.logger.debug(&format!(
                "connection {} for uuid {} replaced by {}",
                old.id, old.uuid, new_id
            ));
        } else {
            self.logger.debug(&format!(
                "connection {new_id} for uuid {new_uuid} registered ({role:?})"
            ));
        }
    }

    pub fn unregister(&self, id: u64) {
        let removed = {
            let mut inner = self.inner.lock().unwrap();

            let removed = inner.connections.remove(&id);
            if let Some(connection) = &removed {
                if inner.by_uuid.get(&connection.uuid) == Some(&id) {
                    inner.by_uuid.remove(&connection.uuid);
                }
            }
            removed
        };

        if let Some(connection) = removed {
            self.logger.debug(&format!(
                "connection {} for uuid {} removed",
                connection.id, connection.uuid
            ));
        }
    }

    pub fn send_to(&self, uuid: Uuid, packet: Server) -> bool {
        let sender = {
            let inner = self.inner.lock().unwrap();
            inner
                .by_uuid
                .get(&uuid)
                .and_then(|id| inner.connections.get(id))
                .map(|connection| connection.outgoing.clone())
        };

        match sender {
            Some(sender) => sender.try_send(packet).is_ok(),
            None => false,
        }
    }

    /// Sends one packet to a specific connection. File replies must use this:
    /// a bulk-transfer socket has its own request/response stream and cannot
    /// read packets delivered to the user's session socket.
    pub fn send_to_connection(&self, id: u64, packet: Server) -> bool {
        let sender = {
            let inner = self.inner.lock().unwrap();
            inner
                .connections
                .get(&id)
                .map(|connection| connection.outgoing.clone())
        };

        match sender {
            Some(sender) => sender.try_send(packet).is_ok(),
            None => false,
        }
    }

    pub fn access(&self, uuid: Uuid) -> Option<ConnectionAccess> {
        let inner = self.inner.lock().unwrap();
        inner
            .by_uuid
            .get(&uuid)
            .and_then(|id| inner.connections.get(id))
            .map(|connection| connection.access)
    }

    pub fn connection_count(&self) -> usize {
        self.inner.lock().unwrap().connections.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::logger::LogLevel;

    fn router() -> RouterHandle {
        RouterHandle::new(Arc::new(Logger::new("router-test", LogLevel::CRIT)))
    }

    fn connection(
        id: u64,
        uuid: Uuid,
        role: ConnectionRole,
    ) -> (Connection, smol::channel::Receiver<Server>) {
        let (outgoing, incoming) = smol::channel::unbounded();
        (
            Connection {
                id,
                uuid,
                virtual_uuid: Uuid::new_v4(),
                access: ConnectionAccess::FULL,
                outgoing,
                role,
            },
            incoming,
        )
    }

    fn reply() -> Server {
        Server::FileNotFound {
            sha256: "a".repeat(64),
        }
    }

    #[test]
    fn file_transfer_connections_do_not_replace_the_session_socket() {
        let router = router();
        let uuid = Uuid::new_v4();
        let (session, session_rx) = connection(1, uuid, ConnectionRole::Session);
        let (transfer, transfer_rx) = connection(2, uuid, ConnectionRole::FileTransfer);
        router.register(session);
        router.register(transfer);

        assert_eq!(router.connection_count(), 2);
        assert!(router.send_to(uuid, reply()));
        assert!(session_rx.try_recv().is_ok());
        assert!(transfer_rx.try_recv().is_err());

        // File replies are routed to the exact transfer socket.
        assert!(router.send_to_connection(2, reply()));
        assert!(transfer_rx.try_recv().is_ok());
        assert!(session_rx.try_recv().is_err());
    }

    #[test]
    fn a_new_session_replaces_the_old_one_but_keeps_transfer_sockets() {
        let router = router();
        let uuid = Uuid::new_v4();
        let (old_session, old_rx) = connection(1, uuid, ConnectionRole::Session);
        let (transfer, transfer_rx) = connection(2, uuid, ConnectionRole::FileTransfer);
        let (new_session, new_rx) = connection(3, uuid, ConnectionRole::Session);
        router.register(old_session);
        router.register(transfer);
        router.register(new_session);

        assert_eq!(router.connection_count(), 2);
        assert!(router.send_to(uuid, reply()));
        assert!(new_rx.try_recv().is_ok());
        assert!(old_rx.try_recv().is_err());

        assert!(router.send_to_connection(2, reply()));
        assert!(transfer_rx.try_recv().is_ok());
    }

    #[test]
    fn unregistering_a_transfer_socket_leaves_the_session_addressable() {
        let router = router();
        let uuid = Uuid::new_v4();
        let (session, session_rx) = connection(1, uuid, ConnectionRole::Session);
        let (transfer, _transfer_rx) = connection(2, uuid, ConnectionRole::FileTransfer);
        router.register(session);
        router.register(transfer);

        router.unregister(2);
        assert!(router.send_to(uuid, reply()));
        assert!(session_rx.try_recv().is_ok());
    }
}
