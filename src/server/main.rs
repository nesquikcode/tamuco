use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use smol::net::TcpListener;

use crate::logging::logger::{LogLevel, Logger};
use crate::protocol::challenge::server as challenge_server;
use crate::server::connection::{CHALLENGE_DIFFICULTY, ServerContext, serve_connection};
use crate::server::crypto::{self, KeySource};
use crate::server::data::{DEFAULT_DATA_PATH, ServerConfig, ServerVars};
use crate::server::keys;
use crate::server::router::RouterHandle;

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
    // The master key is resolved exactly once. Broken key material stops the
    // server before it opens (and could truncate) the data file.
    let data_path = PathBuf::from(DEFAULT_DATA_PATH);
    let master_key = match crypto::MasterKey::resolve(&data_path) {
        Ok(resolved) => {
            match &resolved.source {
                KeySource::Environment => logger.warn(
                    "TAMUCO_MASTER_KEY is set: the key is visible in the process environment and inherited by child processes",
                ),
                KeySource::KeyStore => {}
                KeySource::File(path) => logger.warn(&format!(
                    "using master key file '{}' next to the data file: a stolen copy of the data directory includes the key; prefer TAMUCO_MASTER_KEY or a working OS keystore",
                    path.display()
                )),
            }
            for warning in &resolved.warnings {
                logger.warn(warning);
            }
            if let Some(path) = &resolved.imported_from {
                logger.warn(&format!(
                    "imported master key file '{}' into the OS keystore; the imported copy can now be removed",
                    path.display()
                ));
            }
            resolved.key
        }
        Err(err) => {
            logger.critical(&format!("failed to resolve the server master key: {err}"));
            return;
        }
    };
    let vars = match ServerVars::load_or_create(Some(data_path), Some(master_key)) {
        Ok(vars) => vars,
        Err(err) => {
            logger.critical(&format!("failed to load server data: {err}"));
            return;
        }
    };

    let ctx = ServerContext {
        vars: Arc::new(Mutex::new(vars)),
        router: RouterHandle::new(Arc::clone(&logger)),
        plugins: Arc::new(Mutex::new(crate::server::plugins::load_host(
            &config.plugins_dir,
            &logger,
        ))),
        logger: Arc::clone(&logger),
        challenge: challenge_server::ServerConfig {
            secret: keys.challenge_secret,
        },
        noise_private: keys.noise_private,
        challenge_difficulty: CHALLENGE_DIFFICULTY,
    };

    // Plugins start before the listener accepts anything, so their startup
    // hooks can populate state the first client already sees.
    {
        let mut vars = ctx.vars.lock().unwrap();
        ctx.plugins
            .lock()
            .unwrap()
            .startup(&mut vars, &ctx.router, &logger);
    }

    let address = format!("{}:{}", config.host, config.port);

    // `ctrlc` invokes the handler on its own thread. A channel lets the async
    // accept loop stop without polling an atomic flag.
    let (shutdown_tx, shutdown_rx) = smol::channel::unbounded::<()>();
    if let Err(err) = ctrlc::set_handler(move || {
        let _ = shutdown_tx.try_send(());
    }) {
        logger.warn(&format!("failed to install Ctrl+C handler: {err}"));
    }

    smol::block_on(async move {
        let listener = match TcpListener::bind(&address).await {
            Ok(listener) => listener,
            Err(err) => {
                logger.critical(&format!("failed to bind {address}: {err}"));
                return;
            }
        };

        logger.info(&format!("listening on {address}"));

        let accept_loop = async {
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
        };
        let shutdown = async {
            let _ = shutdown_rx.recv().await;
        };

        smol::future::race(accept_loop, shutdown).await;
        logger.info("shutting down");

        // Shutdown hooks run before the final save so a plugin that touches
        // server state is persisted too.
        {
            let mut vars = ctx.vars.lock().unwrap();
            ctx.plugins
                .lock()
                .unwrap()
                .shutdown(&mut vars, &ctx.router, &logger);
        }

        // Every mutation already persists; this final save also reports a
        // failed write on the way out instead of losing it silently.
        if let Err(err) = ctx.vars.lock().unwrap().save() {
            logger.critical(&format!("failed to save server data on shutdown: {err}"));
        }
    });
}
