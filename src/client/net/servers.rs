//! Server identity helpers (profile, username, avatar), config edits and the
//! worker/retry-loop spawning.

use std::{fs::File, io::Read};

use sha2::{Digest, Sha256};

use crate::client::config::{ClientConfig, sanitize_file_stem};
use crate::protocol::FILE_CHUNK_SIZE;

use super::transport::{download_worker, worker_connect};
use super::*;

impl NetState {
    /// Effective profile for one server: server override, then shared profile.
    pub fn profile_for(&self, server_index: usize) -> crate::client::config::EffectiveProfile {
        let global = self.profile.lock().unwrap().clone();
        let server = self.configs.lock().unwrap().get(server_index).cloned();
        let override_profile = server.as_ref().and_then(|server| server.profile.as_ref());
        crate::client::config::EffectiveProfile {
            nickname: override_profile
                .and_then(|profile| profile.nickname.clone())
                .or(global.nickname),
            avatar: override_profile
                .and_then(|profile| profile.avatar.clone())
                .or(global.avatar),
        }
    }

    pub fn username_for(&self, server_index: usize) -> Option<String> {
        self.configs
            .lock()
            .unwrap()
            .get(server_index)
            .and_then(|server| server.username.clone())
    }

    pub fn username_error(&self, server_index: usize) -> Option<String> {
        self.username_errors
            .lock()
            .unwrap()
            .get(&server_index)
            .cloned()
    }

    pub(super) fn clear_username_error(&self, server_index: usize) {
        self.username_errors.lock().unwrap().remove(&server_index);
    }

    /// Local avatar digest, hashing the file on first use. `None` when the
    /// file cannot be read.
    pub(super) fn avatar_source(&self, path: PathBuf) -> Option<(PathBuf, String)> {
        if let Some(hash) = self.avatar_hashes.lock().unwrap().get(&path) {
            return Some((path, hash.clone()));
        }

        let result = (|| -> std::io::Result<String> {
            let mut file = File::open(&path)?;
            let mut hasher = Sha256::new();
            let mut buffer = [0u8; FILE_CHUNK_SIZE];
            loop {
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
            }
            Ok(hex_digest(&hasher.finalize()))
        })();

        match result {
            Ok(hash) => {
                self.avatar_hashes
                    .lock()
                    .unwrap()
                    .insert(path.clone(), hash.clone());
                Some((path, hash))
            }
            Err(err) => {
                eprintln!("tamuco: failed to read avatar '{}': {err}", path.display());
                None
            }
        }
    }

    /// Applies an edited config entry. Bumps the runtime generation so any
    /// worker still connected with the old settings stops updating state.
    pub fn update_server(self: &Arc<Self>, config_index: usize, server: ServerConfig) {
        let (identity_changed, old_address) = {
            let configs = self.configs.lock().unwrap();
            match configs.get(config_index) {
                Some(old) => (
                    old.host != server.host
                        || old.port != server.port
                        || old.client_uuid != server.client_uuid,
                    Some(old.address()),
                ),
                None => (false, None),
            }
        };

        if let Some(slot) = self.configs.lock().unwrap().get_mut(config_index) {
            *slot = server.clone();
        }

        {
            let mut runtimes = self.runtimes.lock().unwrap();
            if let Some(runtime) = runtimes
                .iter_mut()
                .find(|runtime| runtime.config_index == config_index)
            {
                runtime.generation += 1;
                runtime.name = server.name.clone();
                runtime.address = server.address();
                runtime.status = ServerStatus::Offline;
                runtime.detail = None;
                runtime.metadata = None;
                self.status_revision.fetch_add(1, Ordering::Relaxed);
                self.metadata_revision.fetch_add(1, Ordering::Relaxed);
            }
        }

        let mut registration = self.registration.lock().unwrap();
        Arc::make_mut(&mut *registration).retain(|request| request.server_index != config_index);
        drop(registration);
        self.recovery_submissions
            .lock()
            .unwrap()
            .remove(&config_index);
        self.username_errors.lock().unwrap().remove(&config_index);

        // A different address or account means queued packets no longer make
        // sense for this server slot. A rename keeps them.
        if identity_changed {
            self.outbox
                .lock()
                .unwrap()
                .retain(|pending| pending.server_index != config_index);
            self.chat_messages
                .lock()
                .unwrap()
                .retain(|(server_index, _), _| *server_index != config_index);
            self.history_states
                .lock()
                .unwrap()
                .retain(|(server_index, _), _| *server_index != config_index);
            self.history_requests
                .lock()
                .unwrap()
                .retain(|request| request.server_index != config_index);
            self.chat_previews
                .lock()
                .unwrap()
                .retain(|(server_index, _), _| *server_index != config_index);
            self.chats.lock().unwrap().remove(&config_index);
            self.chat_creates.lock().unwrap().remove(&config_index);
            self.chat_create_attempts
                .lock()
                .unwrap()
                .remove(&config_index);
            self.chat_create_errors
                .lock()
                .unwrap()
                .remove(&config_index);
            self.chat_updates
                .lock()
                .unwrap()
                .retain(|(server_index, _), _| *server_index != config_index);
            self.chat_update_attempts
                .lock()
                .unwrap()
                .retain(|(server_index, _), _| *server_index != config_index);
            self.chat_update_errors
                .lock()
                .unwrap()
                .retain(|(server_index, _), _| *server_index != config_index);
            self.rejected
                .lock()
                .unwrap()
                .retain(|rejected| rejected.server_index != config_index);
            self.uploads
                .lock()
                .unwrap()
                .retain(|job| job.server_index != config_index);
            self.uploaded
                .lock()
                .unwrap()
                .retain(|(server_index, _)| *server_index != config_index);
            self.downloads
                .lock()
                .unwrap()
                .retain(|job| job.server_index != config_index);
            self.file_errors
                .lock()
                .unwrap()
                .retain(|(server_index, _), _| *server_index != config_index);

            // The cached chats belong to the old address/account. Drop them
            // too, so a reconnect cannot show another identity's messages.
            if let Some(old_address) = old_address {
                let _ = std::fs::remove_dir_all(
                    self.chat_cache_dir.join(sanitize_file_stem(&old_address)),
                );
            }
        }

        if server.auto_connect {
            self.spawn_worker(config_index, server);
        }
        self.bump_revision();
    }

    /// Updates the display name without reconnecting. Used when a server
    /// reports its name through `ConnectionAccept(ServerMetadata)`.
    pub fn rename_server(&self, config_index: usize, name: String) {
        if let Some(slot) = self.configs.lock().unwrap().get_mut(config_index) {
            slot.name = name.clone();
        }
        if let Some(runtime) = self
            .runtimes
            .lock()
            .unwrap()
            .iter_mut()
            .find(|runtime| runtime.config_index == config_index)
        {
            // Only a change between placeholder (`host:port`) and custom name
            // affects metadata adoption; other renames need no re-scan.
            let was_placeholder = runtime.name == runtime.address;
            let is_placeholder = name == runtime.address;
            runtime.name = name;
            if was_placeholder != is_placeholder {
                self.metadata_revision.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.bump_revision();
    }

    /// Starts one worker thread per auto-connect server, then the sequential
    /// retry loop for servers that stay disconnected.
    pub fn start_all(self: &Arc<Self>, config: &ClientConfig) {
        for (index, server) in config.servers.iter().enumerate() {
            if server.auto_connect {
                self.spawn_worker(index, server.clone());
            }
        }
        self.spawn_retry_loop();
    }

    /// Registers a server appended to the config and connects it immediately.
    pub fn add_server(self: &Arc<Self>, config_index: usize, server: ServerConfig) {
        let runtime = ServerRuntime {
            config_index,
            name: server.name.clone(),
            address: server.address(),
            status: ServerStatus::Offline,
            detail: None,
            generation: 0,
            metadata: None,
        };
        {
            // Bump `status_revision` while still holding `runtimes`: a
            // concurrent `statuses()` must not snapshot the new runtime list
            // under the old revision. Atomic only, no nested lock.
            let mut runtimes = self.runtimes.lock().unwrap();
            runtimes.push(runtime);
            self.status_revision.fetch_add(1, Ordering::Relaxed);
        }
        self.configs.lock().unwrap().push(server.clone());
        self.metadata_revision.fetch_add(1, Ordering::Relaxed);

        if server.auto_connect {
            self.spawn_worker(config_index, server);
        }
        self.bump_revision();
    }

    fn spawn_worker(self: &Arc<Self>, index: usize, config: ServerConfig) {
        // Mark the server before the thread starts so the retry loop cannot
        // start a second attempt in the same tick.
        let Some(generation) = self.start_attempt(index) else {
            return;
        };

        let keys_dir = self.keys_dir.clone();
        let net = self.clone();
        std::thread::Builder::new()
            .name(format!("tamuco-net-{}", config.name))
            .spawn(move || worker_connect(index, config, generation, keys_dir, net))
            .map_err(|err| eprintln!("tamuco: failed to start net worker: {err}"))
            .ok();
    }

    /// Starts the fixed pool of download sockets for one connected session.
    /// Each worker connects lazily, so an idle server keeps only its session
    /// socket open.
    pub(super) fn spawn_download_workers(
        self: &Arc<Self>,
        index: usize,
        config: &ServerConfig,
        generation: u64,
    ) {
        for worker in 0..DOWNLOAD_WORKERS {
            let net = self.clone();
            let config = config.clone();
            let keys_dir = self.keys_dir.clone();
            std::thread::Builder::new()
                .name(format!("tamuco-download-{index}-{worker}"))
                .spawn(move || download_worker(index, config, generation, keys_dir, net))
                .map_err(|err| eprintln!("tamuco: failed to start download worker: {err}"))
                .ok();
        }
    }

    /// One background thread walks disconnected servers in config order and
    /// retries them one by one. Attempts never overlap, which keeps the
    /// challenge solver from competing with itself.
    fn spawn_retry_loop(self: &Arc<Self>) {
        let net = self.clone();
        std::thread::Builder::new()
            .name("tamuco-net-retry".to_string())
            .spawn(move || {
                loop {
                    std::thread::sleep(RETRY_INTERVAL);

                    let configs = net.configs.lock().unwrap().clone();
                    for (index, config) in configs.into_iter().enumerate() {
                        if !config.auto_connect {
                            continue;
                        }
                        let disconnected = net.status(index).is_some_and(|status| {
                            matches!(status, ServerStatus::Offline | ServerStatus::Error)
                        });
                        if disconnected {
                            let Some(generation) = net.start_attempt(index) else {
                                continue;
                            };
                            worker_connect(
                                index,
                                config,
                                generation,
                                net.keys_dir.clone(),
                                net.clone(),
                            );
                        }
                    }
                }
            })
            .map_err(|err| eprintln!("tamuco: failed to start net retry loop: {err}"))
            .ok();
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut encoded, "{byte:02x}");
    }
    encoded
}
