//! `NetState` construction, storage directories, runtime status/metadata and
//! registration plumbing.

use std::path::Path;

use crate::client::config::{ClientConfig, sanitize_file_stem};

use super::*;

/// Where per-server keys and the downloaded-file cache live.
///
/// Desktop: next to the config (`<config-dir>/keys`, `<config-dir>/cache`).
/// Android: the private internal app dir — keys and file blobs must stay out
/// of the user-visible external storage where the config and themes live.
fn storage_dirs(_config: &ClientConfig) -> (PathBuf, PathBuf) {
    #[cfg(target_os = "android")]
    {
        let private = crate::client::mobile::private_dir();
        (private.join("keys"), private.join("cache"))
    }
    #[cfg(not(target_os = "android"))]
    {
        let base = _config
            .config_path()
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        (base.join("keys"), base.join("cache"))
    }
}

impl NetState {
    pub fn new(config: &ClientConfig) -> Self {
        let (keys_dir, cache_dir) = storage_dirs(config);

        // `Api::load_or_create` writes a new key file but does not create the
        // directory, so make sure it exists before any worker starts.
        if let Err(err) = std::fs::create_dir_all(&keys_dir) {
            eprintln!(
                "tamuco: failed to create client keys directory '{}': {err}",
                keys_dir.display()
            );
        }
        if let Err(err) = std::fs::create_dir_all(&cache_dir) {
            eprintln!(
                "tamuco: failed to create client cache directory '{}': {err}",
                cache_dir.display()
            );
        }
        let chat_cache_dir = cache_dir.join("chats");
        if let Err(err) = std::fs::create_dir_all(&chat_cache_dir) {
            eprintln!(
                "tamuco: failed to create chat cache directory '{}': {err}",
                chat_cache_dir.display()
            );
        }

        let runtimes = config
            .servers
            .iter()
            .enumerate()
            .map(|(config_index, server)| ServerRuntime {
                config_index,
                name: server.name.clone(),
                address: server.address(),
                status: ServerStatus::Offline,
                detail: None,
                generation: 0,
                metadata: None,
            })
            .collect::<Vec<_>>();

        let net = Self {
            runtimes: Mutex::new(runtimes),
            configs: Mutex::new(config.servers.clone()),
            keys_dir,
            profile: Mutex::new(config.profile.clone()),
            avatar_hashes: Mutex::new(HashMap::new()),
            chat_previews: Mutex::new(HashMap::new()),
            username_errors: Mutex::new(HashMap::new()),
            outbox: Mutex::new(Vec::new()),
            chat_messages: Mutex::new(HashMap::new()),
            history_states: Mutex::new(HashMap::new()),
            history_requests: Mutex::new(Vec::new()),
            chats: Mutex::new(HashMap::new()),
            chat_creates: Mutex::new(HashMap::new()),
            chat_create_attempts: Mutex::new(HashMap::new()),
            chat_create_errors: Mutex::new(HashMap::new()),
            chat_updates: Mutex::new(HashMap::new()),
            chat_update_attempts: Mutex::new(HashMap::new()),
            chat_update_errors: Mutex::new(HashMap::new()),
            rejected: Mutex::new(Vec::new()),
            registration: Mutex::new(Arc::new(Vec::new())),
            recovery_submissions: Mutex::new(HashMap::new()),
            cache_dir,
            cache_analysis: Mutex::new(None),
            chat_cache_dir,
            uploads: Mutex::new(Vec::new()),
            uploaded: Mutex::new(HashSet::new()),
            local_files: Mutex::new(HashMap::new()),
            downloads: Mutex::new(Vec::new()),
            file_errors: Mutex::new(HashMap::new()),
            plugin_pushes: Mutex::new(Vec::new()),
            installed_plugins: Mutex::new(Vec::new()),
            plugin_adverts: Mutex::new(HashMap::new()),
            plugin_required: Mutex::new(HashMap::new()),
            auto_download_limit: AtomicU64::new(config.memory.auto_download_limit()),
            revision: AtomicU64::new(0),
            statuses_cache: Mutex::new(None),
            status_revision: AtomicU64::new(0),
            metadata_revision: AtomicU64::new(0),
        };

        net.load_chat_cache(&config.servers);
        net
    }

    pub fn keys_dir(&self) -> &Path {
        &self.keys_dir
    }

    /// Reads the 32-byte client Noise key of one configured server. Uses the
    /// same legacy-name fallback as the connection worker, so a server whose
    /// key file predates UUID naming still exports the identity it really uses.
    pub fn client_key(&self, config: &ServerConfig) -> Result<[u8; 32], String> {
        let path = super::transport::client_key_path(&self.keys_dir, config);
        let raw = std::fs::read(&path)
            .map_err(|err| format!("failed to read client key '{}': {err}", path.display()))?;
        raw.try_into().map_err(|raw: Vec<u8>| {
            format!(
                "client key '{}' must be 32 bytes, got {}",
                path.display(),
                raw.len()
            )
        })
    }

    /// Stores a client key imported from an account link. The server binds a
    /// user to the first static key it sees, so the imported key must land at
    /// the UUID-derived path before the next connection starts.
    pub fn save_client_key(&self, uuid: Uuid, key: [u8; 32]) -> Result<(), String> {
        if let Err(err) = std::fs::create_dir_all(&self.keys_dir) {
            return Err(format!(
                "failed to create client keys directory '{}': {err}",
                self.keys_dir.display()
            ));
        }
        let path = self.keys_dir.join(format!("{uuid}.key"));
        crate::protocol::api::Api::with_key(uuid, key)
            .save_key(&path)
            .map_err(|err| format!("failed to write client key '{}': {err}", path.display()))
    }

    /// Replaces the shared profile and restarts servers whose effective
    /// profile changed.
    pub fn set_global_profile(self: &Arc<Self>, profile: ProfileConfig) {
        let old = {
            let mut current = self.profile.lock().unwrap();
            if *current == profile {
                return;
            }
            std::mem::replace(&mut *current, profile)
        };

        let servers = self.configs.lock().unwrap().clone();
        for (index, server) in servers.into_iter().enumerate() {
            let old_effective = crate::client::config::EffectiveProfile {
                nickname: server
                    .profile
                    .as_ref()
                    .and_then(|profile| profile.nickname.clone())
                    .or_else(|| old.nickname.clone()),
                avatar: server
                    .profile
                    .as_ref()
                    .and_then(|profile| profile.avatar.clone())
                    .or_else(|| old.avatar.clone()),
            };
            if old_effective != self.profile_for(index) {
                self.update_server(index, server);
            }
        }
    }

    pub fn runtimes(&self) -> Vec<ServerRuntime> {
        self.runtimes.lock().unwrap().clone()
    }

    /// Monotonic revision bumped by every mutator that changes what the UI
    /// paints. An idle poll compares it across ticks and skips a repaint when
    /// nothing changed.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    pub fn bump_revision(&self) {
        self.revision.fetch_add(1, Ordering::Relaxed);
    }

    /// Per-server statuses in config order, shared as an `Arc` slice.
    ///
    /// The snapshot is cached and rebuilt only when a runtime status changes,
    /// so the UI can read it more than once per frame without taking the
    /// `runtimes` lock or allocating.
    pub fn statuses(&self) -> Arc<[ServerStatus]> {
        let mut cache = self.statuses_cache.lock().unwrap();
        let runtimes = self.runtimes.lock().unwrap();
        // Mutators bump `status_revision` while holding `runtimes`, so reading
        // it under the same lock pairs every snapshot with the right revision.
        let revision = self.status_revision.load(Ordering::Relaxed);
        if let Some((cached_revision, statuses)) = cache.as_ref()
            && *cached_revision == revision
        {
            return Arc::clone(statuses);
        }
        let statuses: Arc<[ServerStatus]> = runtimes
            .iter()
            .map(|runtime| runtime.status)
            .collect::<Vec<_>>()
            .into();
        *cache = Some((revision, Arc::clone(&statuses)));
        statuses
    }

    /// Revision of the cached [`Self::statuses`] snapshot; moves whenever a
    /// server status changes.
    pub fn status_revision(&self) -> u64 {
        self.status_revision.load(Ordering::Relaxed)
    }

    /// Revision bumped whenever a server's advertised metadata changes (or
    /// the server list / a placeholder name changes). The UI can gate
    /// `adopt_server_metadata` on it instead of scanning the config every
    /// frame.
    pub fn metadata_revision(&self) -> u64 {
        self.metadata_revision.load(Ordering::Relaxed)
    }

    /// Last `ConnectionAccept` metadata for a config index.
    pub fn metadata(&self, index: usize) -> Option<ServerMetadata> {
        self.runtimes
            .lock()
            .unwrap()
            .iter()
            .find(|runtime| runtime.config_index == index)
            .and_then(|runtime| runtime.metadata.clone())
    }

    /// Plugin ids the UI loaded. Replaces the set advertised in `PluginHello`
    /// on the next connection.
    pub fn set_installed_plugins(&self, ids: Vec<PluginId>) {
        *self.installed_plugins.lock().unwrap() = ids;
        self.bump_revision();
    }

    pub fn installed_plugins(&self) -> Vec<PluginId> {
        self.installed_plugins.lock().unwrap().clone()
    }

    /// Queues one plugin payload for the UI, dropping the oldest push once the
    /// queue reaches [`PLUGIN_PUSH_LIMIT`].
    pub(in crate::client::net) fn store_plugin_push(
        &self,
        server_index: usize,
        plugin_id: PluginId,
        payload: Vec<u8>,
    ) {
        let mut pushes = self.plugin_pushes.lock().unwrap();
        if pushes.len() >= PLUGIN_PUSH_LIMIT {
            pushes.remove(0);
        }
        pushes.push(PluginPush {
            server_index,
            plugin_id,
            payload,
        });
        self.bump_revision();
    }

    pub fn take_plugin_pushes(&self) -> Vec<PluginPush> {
        std::mem::take(&mut *self.plugin_pushes.lock().unwrap())
    }

    pub(in crate::client::net) fn store_plugin_adverts(
        &self,
        server_index: usize,
        api: u16,
        plugins: Vec<PluginAdvert>,
        required: Vec<PluginId>,
    ) {
        self.plugin_adverts.lock().unwrap().insert(
            server_index,
            PluginAdvertsState {
                api,
                plugins,
                required,
            },
        );
        self.bump_revision();
    }

    pub fn plugin_adverts(&self, index: usize) -> Option<PluginAdvertsState> {
        self.plugin_adverts.lock().unwrap().get(&index).cloned()
    }

    pub(in crate::client::net) fn store_plugin_required(
        &self,
        server_index: usize,
        missing: Vec<PluginId>,
    ) {
        self.plugin_required
            .lock()
            .unwrap()
            .insert(server_index, missing);
        self.bump_revision();
    }

    /// Required plugins the server reported missing after `PluginHello`.
    pub fn plugin_required(&self, index: usize) -> Vec<PluginId> {
        self.plugin_required
            .lock()
            .unwrap()
            .get(&index)
            .cloned()
            .unwrap_or_default()
    }

    pub(super) fn is_current(&self, index: usize, generation: u64) -> bool {
        self.runtimes
            .lock()
            .unwrap()
            .iter()
            .find(|runtime| runtime.config_index == index)
            .is_some_and(|runtime| runtime.generation == generation)
    }

    /// Invalidates older workers and marks a fresh connection attempt.
    pub(super) fn start_attempt(&self, index: usize) -> Option<u64> {
        let generation = {
            let mut runtimes = self.runtimes.lock().unwrap();
            let runtime = runtimes
                .iter_mut()
                .find(|runtime| runtime.config_index == index)?;
            runtime.generation += 1;
            runtime.status = ServerStatus::Connecting;
            runtime.detail = None;
            self.status_revision.fetch_add(1, Ordering::Relaxed);
            runtime.generation
        };

        // Chunk reservations belong to the previous socket generation. Put
        // them back so the new download workers can fetch them.
        self.reset_download_claims(index);

        // Plugin adverts are per connection: wait for the new server's
        // advertisement before sending `PluginHello` again.
        self.plugin_adverts.lock().unwrap().remove(&index);
        self.plugin_required.lock().unwrap().remove(&index);

        self.bump_revision();
        Some(generation)
    }

    pub(super) fn set_metadata(&self, index: usize, generation: u64, metadata: ServerMetadata) {
        let mut runtimes = self.runtimes.lock().unwrap();
        if let Some(runtime) = runtimes
            .iter_mut()
            .find(|runtime| runtime.config_index == index)
        {
            if runtime.generation == generation {
                // A reconnect that advertises the same metadata is not a
                // change: skip both revisions so neither the UI revision
                // poll nor an adoption gated on `metadata_revision` wakes up.
                // Derived equality keeps every current and future field in
                // the comparison.
                let unchanged = runtime
                    .metadata
                    .as_ref()
                    .is_some_and(|current| current == &metadata);
                if unchanged {
                    return;
                }
                runtime.metadata = Some(metadata);
                self.metadata_revision.fetch_add(1, Ordering::Relaxed);
                self.bump_revision();
            }
        }
    }

    pub fn registration_requests(&self) -> Arc<Vec<RegistrationRequest>> {
        self.registration.lock().unwrap().clone()
    }

    /// Called by the recovery dialog. The worker picks the password up on its
    /// next poll and sends `SetRecovery`.
    pub fn submit_recovery(&self, server_index: usize, secret: String) {
        self.recovery_submissions
            .lock()
            .unwrap()
            .insert(server_index, secret);
    }

    pub(super) fn begin_registration(
        &self,
        server_index: usize,
        config: &ServerConfig,
        generation: u64,
        recovery: bool,
    ) {
        if !self.is_current(server_index, generation) {
            return;
        }

        let mut registration = self.registration.lock().unwrap();
        let requests = Arc::make_mut(&mut *registration);
        if let Some(request) = requests
            .iter_mut()
            .find(|request| request.server_index == server_index)
        {
            request.name = config.name.clone();
            request.address = config.address();
            request.recovery = recovery;
            request.error = None;
        } else {
            requests.push(RegistrationRequest {
                server_index,
                name: config.name.clone(),
                address: config.address(),
                recovery,
                error: None,
            });
        }
        drop(registration);

        self.set_runtime(
            server_index,
            generation,
            ServerStatus::Connecting,
            Some("set recovery password".to_string()),
        );
    }

    pub(super) fn set_registration_error(
        &self,
        server_index: usize,
        generation: u64,
        error: String,
    ) {
        if !self.is_current(server_index, generation) {
            return;
        }
        let mut registration = self.registration.lock().unwrap();
        let requests = Arc::make_mut(&mut *registration);
        if let Some(request) = requests
            .iter_mut()
            .find(|request| request.server_index == server_index)
        {
            request.error = Some(error);
            self.bump_revision();
        }
    }

    pub(super) fn clear_registration(&self, server_index: usize) {
        let mut registration = self.registration.lock().unwrap();
        Arc::make_mut(&mut registration).retain(|request| request.server_index != server_index);
        drop(registration);
        self.recovery_submissions
            .lock()
            .unwrap()
            .remove(&server_index);
        self.bump_revision();
    }

    pub(super) fn take_recovery_submission(&self, server_index: usize) -> Option<String> {
        self.recovery_submissions
            .lock()
            .unwrap()
            .remove(&server_index)
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Directory holding the cached chat list and messages of one server.
    pub(super) fn server_cache_dir(&self, server_index: usize) -> Option<PathBuf> {
        let address = self.configs.lock().unwrap().get(server_index)?.address();
        Some(self.chat_cache_dir.join(sanitize_file_stem(&address)))
    }

    pub(super) fn status(&self, index: usize) -> Option<ServerStatus> {
        self.runtimes
            .lock()
            .unwrap()
            .iter()
            .find(|runtime| runtime.config_index == index)
            .map(|runtime| runtime.status)
    }

    pub(super) fn set_runtime(
        &self,
        index: usize,
        generation: u64,
        status: ServerStatus,
        detail: Option<String>,
    ) {
        let mut runtimes = self.runtimes.lock().unwrap();
        if let Some(runtime) = runtimes
            .iter_mut()
            .find(|runtime| runtime.config_index == index)
        {
            if runtime.generation == generation {
                if runtime.status != status {
                    self.status_revision.fetch_add(1, Ordering::Relaxed);
                }
                runtime.status = status;
                runtime.detail = detail;
                self.bump_revision();
            }
        }
    }
}
