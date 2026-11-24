use std::sync::{Arc, Mutex};

use smol::net::TcpListener;

use crate::logging::logger::{LogLevel, Logger};
use crate::protocol::challenge::server as challenge_server;
use crate::server::connection::{CHALLENGE_DIFFICULTY, ServerContext, serve_connection};
use crate::server::keys;
use crate::server::router::RouterHandle;
use crate::server::structs::{ServerConfig, ServerVars};

pub fn main() {
    let logger = Arc::new(Logger::new("server", LogLevel::DBG));

    let config = ServerConfig::load_or_default();
    let keys = match keys::load_or_create(None) {
        Ok(keys) => keys,
        Err(err) => {
            logger.critical(&format!("failed to load/create server keys: {err}"));
            return;
        }
    };

    let ctx = ServerContext {
        vars: Arc::new(Mutex::new(ServerVars::new())),
        router: RouterHandle::new(Arc::clone(&logger)),
        logger: Arc::clone(&logger),
        challenge: challenge_server::ServerConfig {
            secret: keys.challenge_secret,
        },
        noise_private: keys.noise_private,
        challenge_difficulty: CHALLENGE_DIFFICULTY,
    };

    let address = format!("{}:{}", config.host, config.port);

    smol::block_on(async move {
        let listener = match TcpListener::bind(&address).await {
            Ok(listener) => listener,
            Err(err) => {
                logger.critical(&format!("failed to bind {address}: {err}"));
                return;
            }
        };

        logger.info(&format!("listening on {address}"));

        loop {
            match listener.accept().await {
                Ok((stream, peer)) => {
                    logger.debug(&format!("accepted connection from {peer}"));
                    let ctx = ctx.clone();
                    smol::spawn(async move {
                        serve_connection(stream, peer, ctx).await;
                    })
                    .detach();
                }
                Err(err) => {
                    logger.warn(&format!("accept failed: {err}"));
                }
            }
        }
    });
}
