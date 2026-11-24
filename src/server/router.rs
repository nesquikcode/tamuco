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

        let replaced = {
            let mut inner = self.inner.lock().unwrap();

            let mut replaced = None;
            if let Some(old_id) = inner.by_uuid.insert(connection.uuid, connection.id) {
                if old_id != connection.id {
                    replaced = inner.connections.remove(&old_id);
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
                "connection {new_id} for uuid {new_uuid} registered"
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
