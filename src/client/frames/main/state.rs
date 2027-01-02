//! Root-view state: construction, virtualized list synchronization,
//! overlay/slide transitions, and the per-frame sync of server metadata and
//! first-connection recovery prompts.
use gpui::{Context, FollowMode, ListAlignment, ListState, Window, px};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;
use uuid::Uuid;

use crate::client::animation::{AnimationSpec, Easing, Tween};
use crate::client::config::{ClientConfig, PluginsConfig};
use crate::client::net::{NetGlobal, NetState, PendingMessage};
use crate::client::plugins::{Command, ServerEvent, load_from_config};
use crate::client::widgets::text_edit::TextCursor;
use crate::logging::logger::{LogLevel, Logger};
use crate::protocol::chat::{ClientChat, ClientMessage};

use super::render::refresh_statuses;
use super::*;

/// Directory scanned for native plugin libraries. A relative path is resolved
/// next to the config file, like themes and avatars; the process working
/// directory is never used.
fn plugin_directory(config: &ClientConfig) -> PathBuf {
    let directory = &config.plugins.directory;
    if directory.is_absolute() {
        return directory.clone();
    }

    config
        .config_path()
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map_or_else(|| directory.clone(), |parent| parent.join(directory))
}

/// Whether the cached metadata revision is stale relative to the network
/// state. The revision only moves when advertised metadata, the server list or
/// a placeholder name changes, so an unchanged revision means the config scan
/// can be skipped entirely.
fn metadata_scan_due(cached: Option<u64>, current: u64) -> bool {
    cached != Some(current)
}

/// Name [`MainView::adopt_server_metadata`] should write for one configured
/// server, or `None` when nothing changes. Only placeholder names (equal to
/// the server address) are replaced; user-edited names never are. The
/// advertised name is trimmed and capped at 128 characters.
fn adoptable_server_name(address: &str, current: &str, advertised: Option<&str>) -> Option<String> {
    if current != address {
        return None;
    }
    let name = advertised?.trim();
    if name.is_empty() || name == current {
        return None;
    }
    Some(name.chars().take(128).collect())
}

impl MainView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        refresh_statuses(cx);

        // Reopen the server that was active when the client last ran; the
        // fallback in `active_server_index` keeps the first entry for a config
        // without a remembered address.
        let selected_server = cx.global::<ClientConfig>().last_server_index();

        // Native plugins are loaded before the first frame so the handshake
        // advertises what this build really has. Startup commands are queued:
        // constructing the view has no window or chat to act on.
        let (plugins, pending_plugin_commands) = {
            let config = cx.global::<ClientConfig>();
            let logger = Logger::new("plugins", LogLevel::WARN);
            let mut plugins = load_from_config(
                &PluginsConfig {
                    enabled: config.plugins.enabled,
                    directory: plugin_directory(config),
                },
                &logger,
            );
            let commands = plugins.startup();
            (plugins, commands)
        };

        // Messages keep the newest rows at the tail. The scroll handler only
        // records that the viewport reached the history control; the next
        // render turns that into a history request, so layout never mutates
        // network state directly.
        let message_list = ListState::new(1, ListAlignment::Top, px(160.0));
        let message_at_top = Rc::new(Cell::new(false));
        {
            let at_top = message_at_top.clone();
            message_list.set_scroll_handler(move |event, _window, _cx| {
                if event.visible_range.start <= 1 {
                    at_top.set(true);
                }
            });
        }

        let view = Self {
            #[cfg(feature = "desktop")]
            compact_window: None,
            server_dialog: None,
            account_dialog: None,
            account_transfer: None,
            server_settings_open: false,
            settings_page: None,
            theme_edit: None,
            settings_error: None,
            cache_selection: HashSet::new(),
            cache_server: None,
            cache_kind: None,
            cache_menu_open: false,
            cache_preview: None,
            cache_limit: settings::CACHE_PAGE,
            menu_open: false,
            menu_anim: Tween::new(0.0),
            drawer_drag: DrawerDrag::default(),
            #[cfg(feature = "debug-overlay")]
            debug_overlay_open: false,
            recovery_server: None,
            recovery_password: String::new(),
            recovery_error: None,
            recovery_focused: false,
            recovery_pending: false,
            selected_server,
            chat_dialog: None,
            chat_info: None,
            chat_info_anim: Tween::new(0.0),
            selected_chat: None,
            chat_slide: Tween::new(0.0),
            chat_closing: false,
            overlay_anim: Tween::new(0.0),
            closing_anim: Tween::new(1.0),
            closing_overlay: None,
            recovery_request: None,
            metadata_revision: None,
            message_draft: String::new(),
            message_formatting: Vec::new(),
            message_focused: false,
            message_cursor: TextCursor::default(),
            message_scroll: TextScroll::new(),
            recovery_cursor: TextCursor::default(),
            edit_target: None,
            context_menu: None,
            menu_x: Tween::new(0.0),
            menu_y: Tween::new(0.0),
            menu_appear: Tween::new(0.0),
            menu_fresh: false,
            message_attachments: Vec::new(),
            message_error: None,
            message_auto_submit: false,
            attach_sheet: None,
            attach_sheet_anim: Tween::new(0.0),
            attach_sheet_drag: SheetDrag::default(),
            attach_sheet_serial: 0,
            message_list,
            message_list_chat: None,
            message_list_messages: 0,
            message_list_pending: 0,
            message_list_first: None,
            message_at_top,
            chat_list: ListState::new(0, ListAlignment::Top, px(120.0)),
            chat_list_server: None,
            audio_player: None,
            audio_key: None,
            audio_slider_bounds: Rc::new(Cell::new((0.0, 0.0))),
            media_viewer: None,
            media_viewer_focus: false,
            deferred_link: None,
            key_focus: cx.focus_handle(),
            plugins,
            pending_plugin_commands,
        };

        // The host is built before the first frame, so the network layer gets
        // the loaded plugin ids exactly once here. An empty host publishes an
        // empty list, leaving the handshake unchanged.
        let installed = view.plugins.ids();
        cx.global::<NetGlobal>()
            .net
            .set_installed_plugins(installed);

        view
    }

    /// True while a transition that this view drives is running, i.e. while the
    /// client already paints every vsync and reads fresh net state in `render`.
    pub(super) fn is_animating(&self, now: Instant) -> bool {
        self.menu_anim.is_animating(now)
            || self.drawer_drag.is_dragging()
            || self.overlay_anim.is_animating(now)
            || self.closing_anim.is_animating(now)
            || self.chat_info_anim.is_animating(now)
            || self
                .chat_info
                .as_ref()
                .is_some_and(|draft| draft.tab_anim.is_animating(now))
            || crate::client::widgets::kit::controls::toggles_animating(now)
            || self.chat_slide.is_animating(now)
            || self.attach_sheet_anim.is_animating(now)
            || self.attach_sheet_drag.is_dragging()
            || (self.context_menu.is_some()
                && (self.menu_x.is_animating(now)
                    || self.menu_y.is_animating(now)
                    || self.menu_appear.is_animating(now)))
            || self
                .server_dialog
                .as_ref()
                .is_some_and(|draft| draft.advanced_anim.is_animating(now))
            || (self.settings_page == Some(SettingsPage::Memory)
                && settings::memory::cache_menu_animating(now))
            || self
                .media_viewer
                .as_ref()
                .is_some_and(|viewer| viewer.is_animating(now))
    }

    /// Reconciles the virtualized message list with the data this frame will
    /// render. Appending, prepending an older page and switching chats need
    /// different handling because the list caches measured row heights.
    pub(super) fn sync_message_list(
        &mut self,
        chat: Uuid,
        messages: &[ClientMessage],
        pending: &[PendingMessage],
    ) {
        // Item 0 is the history control; messages follow, then the outbox.
        let desired = 1 + messages.len() + pending.len();
        let first = messages.first().map(|message| message.sent_at);

        if self.message_list_chat != Some(chat) {
            self.message_list.reset(desired);
            self.message_list.set_follow_mode(FollowMode::Tail);
            self.message_list_chat = Some(chat);
            self.message_list_messages = messages.len();
            self.message_list_pending = pending.len();
            self.message_list_first = first;
            return;
        }

        // Older history was prepended: insert it right after the history
        // control. `splice` shifts the scroll anchor by the inserted count, so
        // the message the user was reading stays where it is.
        if first != self.message_list_first {
            let prepended = match self.message_list_first {
                Some(old_first) => messages.partition_point(|message| message.sent_at < old_first),
                None => messages.len(),
            };
            if prepended > 0 {
                self.message_list.splice(1..1, prepended);
            }
        }

        let current = self.message_list.item_count();
        if desired > current {
            self.message_list
                .splice(current..current, desired - current);
        } else if desired < current {
            self.message_list.splice(desired..current, 0);
        }

        self.message_list_messages = messages.len();
        self.message_list_pending = pending.len();
        self.message_list_first = first;
    }

    /// Keeps the chat list's cached row count in sync. Rows change height on
    /// their own (last-message subtitle), but the List re-measures whatever is
    /// on screen; only insertions and removals need a splice.
    pub(super) fn sync_chat_list(&mut self, server_index: Option<usize>, chats: &[ClientChat]) {
        let desired = chats.len();
        if self.chat_list_server != server_index {
            self.chat_list.reset(desired);
            self.chat_list_server = server_index;
            return;
        }

        let current = self.chat_list.item_count();
        if desired > current {
            self.chat_list.splice(current..current, desired - current);
        } else if desired < current {
            self.chat_list.splice(desired..current, 0);
        }
    }

    /// Starts or retargets the modal progress toward fully visible. Retargeting
    /// from the current value makes opening another dialog during a close
    /// animation continuous instead of snapping.
    pub(super) fn begin_open_overlay(&mut self) {
        self.closing_overlay = None;
        self.closing_anim.set(1.0);
        self.overlay_anim.animate_to_with(
            1.0,
            Instant::now(),
            AnimationSpec::new(OVERLAY_DURATION, Easing::EaseInOutCubic),
        );
    }

    /// Whether any live overlay page is mounted. A dialog may close while the
    /// servers/settings page below it stays open.
    pub(super) fn has_open_overlay(&self) -> bool {
        self.server_settings_open
            || self.settings_page.is_some()
            || self.account_dialog.is_some()
            || self.account_transfer.is_some()
            || self.server_dialog.is_some()
            || self.chat_dialog.is_some()
            || self.recovery_request.is_some()
    }

    pub(super) fn start_overlay_close(&mut self, overlay: ClosingOverlay) {
        let now = Instant::now();
        let spec = AnimationSpec::new(OVERLAY_DURATION, Easing::EaseInOutCubic);
        self.closing_overlay = Some(overlay);
        self.closing_anim.set(1.0);
        self.closing_anim.animate_to_with(0.0, now, spec);

        if self.has_open_overlay() {
            // Another page is still open under the fading snapshot: keep it
            // fully visible and clickable.
            self.overlay_anim.animate_to_with(1.0, now, spec);
        } else {
            self.overlay_anim.set(0.0);
        }
    }

    pub(super) fn close_account_overlay(&mut self) {
        if let Some(draft) = self.account_dialog.take() {
            self.start_overlay_close(ClosingOverlay::Account(draft));
        }
    }

    pub(super) fn close_server_overlay(&mut self) {
        if let Some(draft) = self.server_dialog.take() {
            self.start_overlay_close(ClosingOverlay::Server(draft));
        }
    }

    pub(super) fn close_chat_overlay(&mut self) {
        if let Some(draft) = self.chat_dialog.take() {
            self.start_overlay_close(ClosingOverlay::Chat(draft));
        }
    }

    pub(super) fn begin_chat_open(&mut self, from_list: bool) {
        let now = Instant::now();
        if from_list {
            self.chat_slide.set(0.0);
        }
        self.chat_closing = false;
        self.chat_slide.animate_to_with(
            1.0,
            now,
            AnimationSpec::new(SLIDE_DURATION, Easing::EaseInOutCubic),
        );
    }

    pub(super) fn begin_chat_close(&mut self) {
        self.chat_closing = true;
        self.chat_slide.animate_to_with(
            0.0,
            Instant::now(),
            AnimationSpec::new(SLIDE_DURATION, Easing::EaseInOutCubic),
        );
    }

    /// Picks the first server waiting for a recovery password and keeps the
    /// current popup while that server still waits. Runs on every refresh.
    /// Returns `true` when the popup just opened (or switched servers), so the
    /// caller can move keyboard focus to the invisible key anchor.
    /// Replaces placeholder names (`host:port`) with the name reported by the
    /// server. User-edited names never match the address and are left alone.
    pub(super) fn adopt_server_metadata(&mut self, cx: &mut Context<Self>) {
        let net = cx.global::<NetGlobal>().net.clone();

        // The revision moves whenever advertised metadata, the server list or
        // a placeholder name changes. While it stays the same there is nothing
        // to adopt, so the config scan below is skipped entirely.
        let revision = net.metadata_revision();
        if !metadata_scan_due(self.metadata_revision, revision) {
            return;
        }

        // Compare against the live config instead of cloning the whole server
        // list: this runs on every frame, and the common case is "nothing to
        // adopt".
        let mut adopted = Vec::new();
        {
            let config = cx.global::<ClientConfig>();
            for (index, server) in config.servers.iter().enumerate() {
                let metadata = net.metadata(index);
                let advertised = metadata
                    .as_ref()
                    .map(|metadata| metadata.server_name.as_str());
                let Some(name) = adoptable_server_name(&server.address(), &server.name, advertised)
                else {
                    continue;
                };
                adopted.push((index, name));
            }
        }

        // Store the revision captured before the scan: metadata that lands
        // while we scan bumps it again and is picked up on the next frame.
        self.metadata_revision = Some(revision);

        if adopted.is_empty() {
            return;
        }

        let save_result = {
            let config = cx.global_mut::<ClientConfig>();
            for (index, name) in &adopted {
                if let Some(server) = config.servers.get_mut(*index) {
                    if server.name == server.address() {
                        server.name = name.clone();
                    }
                }
            }
            config.save()
        };

        if let Err(err) = save_result {
            eprintln!("tamuco: failed to save adopted server names: {err}");
        }

        for (index, name) in adopted {
            net.rename_server(index, name);
        }
    }

    pub fn sync_recovery(&mut self, net: &NetState) -> bool {
        let requests = net.registration_requests();

        if let Some(index) = self.recovery_server {
            if let Some(request) = requests
                .iter()
                .find(|request| request.server_index == index)
            {
                self.recovery_request = Some(request.clone());
                if request.error.is_some() {
                    self.recovery_pending = false;
                }
                return false;
            }
        }

        match requests.first() {
            Some(request) => {
                if self.recovery_server != Some(request.server_index) {
                    self.recovery_request = Some(request.clone());
                    self.recovery_server = Some(request.server_index);
                    self.recovery_password.clear();
                    self.recovery_error = None;
                    self.recovery_focused = true;
                    self.recovery_pending = false;
                    self.begin_open_overlay();
                    return true;
                }
                self.recovery_request = Some(request.clone());
                false
            }
            None => {
                // Window closed (password submitted or server dropped).
                if self.recovery_server.is_some() {
                    self.recovery_focused = false;
                    crate::client::keyboard::hide_keyboard();
                    if let Some(request) = self.recovery_request.take() {
                        let password = std::mem::take(&mut self.recovery_password);
                        let error = self.recovery_error.take();
                        self.start_overlay_close(ClosingOverlay::Recovery {
                            request,
                            password,
                            error,
                            pending: self.recovery_pending,
                        });
                    }
                }
                self.recovery_server = None;
                self.recovery_password.clear();
                self.recovery_error = None;
                self.recovery_pending = false;
                false
            }
        }
    }

    /// Drains the server plugin packets the network workers queued and applies
    /// the commands the host returns, in order, together with the startup
    /// commands queued while the view was built. Runs at the start of every
    /// frame so a notice or composer edit lands before the frame reads the
    /// chats and draft. The net layer caps its own queue, so one drain is
    /// already bounded.
    pub(super) fn sync_plugins(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let net = cx.global::<NetGlobal>().net.clone();
        let pushes = net.take_plugin_pushes();
        let mut commands = std::mem::take(&mut self.pending_plugin_commands);

        for push in pushes {
            let event = ServerEvent {
                server_index: push.server_index,
                plugin_id: push.plugin_id,
                payload: push.payload,
            };
            commands.extend(self.plugins.on_server_event(&event));
        }

        for command in commands {
            self.apply_plugin_command(command, window, cx);
        }
    }

    /// Delivers OS notifications for messages peers sent since the last frame,
    /// and routes notification taps / external deep links through the normal
    /// `tamuco://` handler. Filtering happens here because the network workers
    /// only know that a message arrived, not which chat the user is reading.
    pub(super) fn sync_notifications(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.retry_deferred_link(window, cx);
        for raw in crate::client::notifications::take_links() {
            let Some(link) = crate::client::links::parse_tamuco(&raw) else {
                continue;
            };
            self.route_link(link, window, cx);
        }

        let pending = crate::client::notifications::take();
        if pending.is_empty() {
            return;
        }

        let settings = cx.global::<ClientConfig>().notifications.clone();
        // A notification for the chat already on screen is noise while the
        // window has focus. A background window still notifies: that is the
        // whole point of the feature.
        let window_active = window.is_window_active();
        for notification in pending {
            if !settings.user_enabled(
                &notification.server_address,
                notification.chat,
                &notification.author,
            ) {
                continue;
            }
            if window_active && self.selected_chat == Some(notification.chat) {
                continue;
            }
            crate::client::notifications::show(cx, &notification);
        }
    }

    /// Routes one deep link, holding a chat link until its server has sent the
    /// chat list. A notification tap on a cold start arrives before the first
    /// connection completes, so the chat is usually not known yet.
    fn route_link(&mut self, link: TamucoLink, window: &mut Window, cx: &mut Context<Self>) {
        if let TamucoLink::Chat(chat) = &link {
            if !self.chat_known(*chat, cx) {
                self.deferred_link = Some((link, 0));
                return;
            }
        }
        self.open_tamuco_link(link, window, cx);
    }

    /// Retries the held link once per frame, giving up after ~10 seconds so a
    /// stale notification cannot keep a target pending forever.
    fn retry_deferred_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        const MAX_ATTEMPTS: u32 = 600;
        let Some((link, attempts)) = self.deferred_link.take() else {
            return;
        };
        let TamucoLink::Chat(chat) = &link else {
            self.open_tamuco_link(link, window, cx);
            return;
        };
        if self.chat_known(*chat, cx) {
            self.open_tamuco_link(link, window, cx);
        } else if attempts < MAX_ATTEMPTS {
            self.deferred_link = Some((link, attempts + 1));
        }
    }

    /// Whether any configured server's chat list already contains `chat`.
    fn chat_known(&self, chat: Uuid, cx: &mut Context<Self>) -> bool {
        let count = cx.global::<ClientConfig>().servers.len();
        let net = cx.global::<NetGlobal>().net.clone();
        (0..count).any(|index| net.chats(index).iter().any(|known| known.uuid == chat))
    }

    /// Applies one plugin command through the normal UI paths. Server packets,
    /// startup commands and settings buttons all end up here, so every source
    /// behaves the same.
    pub(crate) fn apply_plugin_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !command_applies_to_chat(&command, self.selected_chat) {
            return;
        }

        match command {
            Command::Notify { text } => self.message_error = Some(text),
            Command::OpenChat { chat } => {
                // Only switch to a chat the selected server still knows.
                let exists = {
                    let net = cx.global::<NetGlobal>().net.clone();
                    let config = cx.global::<ClientConfig>();
                    self.active_server_index(config).is_some_and(|index| {
                        net.chats(index).iter().any(|known| known.uuid == chat)
                    })
                };
                if exists {
                    self.select_chat(chat, window, cx);
                }
            }
            Command::SetComposerText { text, .. } => {
                self.message_draft = text;
                self.message_formatting.clear();
                self.message_cursor = TextCursor::at_end(&self.message_draft);
            }
            Command::SendText { text, .. } => {
                self.message_draft = text;
                self.message_formatting.clear();
                self.message_cursor = TextCursor::at_end(&self.message_draft);
                self.submit_message(window, cx);
            }
            Command::RefreshChats => {}
        }
    }
}

/// Whether a command may be applied to the chat the user is currently in.
/// Composer and send commands that name another chat would either leak text
/// into the open conversation or silently do nothing, so they are dropped.
fn command_applies_to_chat(command: &Command, selected: Option<Uuid>) -> bool {
    match command {
        Command::SendText { chat, .. } | Command::SetComposerText { chat, .. } => {
            selected == Some(*chat)
        }
        Command::OpenChat { .. } | Command::Notify { .. } | Command::RefreshChats => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_plugin_directory_resolves_next_to_the_config() {
        let mut config = ClientConfig::default();
        config.path = Some(PathBuf::from("conf/tamuco-client.json"));
        config.plugins.directory = PathBuf::from("mods");

        assert_eq!(
            plugin_directory(&config),
            PathBuf::from("conf").join("mods")
        );
    }

    #[test]
    fn absolute_plugin_directory_is_kept() {
        let mut config = ClientConfig::default();
        config.path = Some(PathBuf::from("conf/tamuco-client.json"));
        let absolute = std::env::temp_dir().join("tamuco-plugins");
        config.plugins.directory = absolute.clone();

        assert_eq!(plugin_directory(&config), absolute);
    }

    #[test]
    fn metadata_gate_skips_an_unchanged_revision_and_rescans_when_it_moves() {
        assert!(metadata_scan_due(None, 0), "first pass must scan");
        assert!(metadata_scan_due(None, 42), "first pass must scan");
        assert!(
            !metadata_scan_due(Some(7), 7),
            "unchanged revision must skip the config scan"
        );
        assert!(
            metadata_scan_due(Some(7), 8),
            "a moved revision must trigger a scan"
        );
    }

    #[test]
    fn metadata_landing_during_a_scan_is_picked_up_next_frame() {
        use std::sync::atomic::{AtomicU64, Ordering};

        // Mirrors `adopt_server_metadata`: the revision is captured before the
        // scan and stored as-is, so metadata that arrives mid-scan bumps the
        // counter again and the cached pre-scan revision stays stale.
        let revision = AtomicU64::new(5);
        let captured = revision.load(Ordering::Relaxed);
        assert!(metadata_scan_due(None, captured));

        // The scan adopts the name that was already available.
        let adopted = adoptable_server_name("example.com:8080", "example.com:8080", Some("Matrix"));
        assert_eq!(adopted.as_deref(), Some("Matrix"));

        // Metadata for another server arrives while the scan is still running.
        revision.fetch_add(1, Ordering::Relaxed);

        // Storing the pre-scan revision leaves the gate open for the next frame.
        let stored = Some(captured);
        let next = revision.load(Ordering::Relaxed);
        assert!(metadata_scan_due(stored, next));

        // The follow-up pass sees the new revision and closes the gate.
        assert!(!metadata_scan_due(Some(next), next));
    }

    #[test]
    fn adoption_only_replaces_placeholder_names() {
        let address = "example.com:8080";

        assert_eq!(
            adoptable_server_name(address, address, Some("Matrix")),
            Some("Matrix".to_string())
        );
        assert_eq!(
            adoptable_server_name(address, address, Some("  Matrix  ")),
            Some("Matrix".to_string()),
            "advertised names are trimmed"
        );
        // A name the user typed never matches the address and is left alone.
        assert_eq!(
            adoptable_server_name(address, "My server", Some("Matrix")),
            None
        );
        // No metadata, blank name or the address echoed back changes nothing.
        assert_eq!(adoptable_server_name(address, address, None), None);
        assert_eq!(adoptable_server_name(address, address, Some("   ")), None);
        assert_eq!(adoptable_server_name(address, address, Some(address)), None);
        // The adopted name is capped at 128 characters, not bytes.
        let long = "Ж".repeat(200);
        let adopted = adoptable_server_name(address, address, Some(&long)).expect("adopted");
        assert_eq!(adopted, "Ж".repeat(128));
    }

    #[test]
    fn chat_commands_are_dropped_for_an_unrelated_chat() {
        let chat = Uuid::new_v4();
        let other = Uuid::new_v4();

        assert!(command_applies_to_chat(
            &Command::Notify { text: "hi".into() },
            None
        ));
        assert!(command_applies_to_chat(&Command::RefreshChats, None));
        assert!(command_applies_to_chat(
            &Command::OpenChat { chat },
            Some(other)
        ));
        assert!(!command_applies_to_chat(
            &Command::SetComposerText {
                chat,
                text: "draft".into()
            },
            Some(other)
        ));
        assert!(command_applies_to_chat(
            &Command::SetComposerText {
                chat,
                text: "draft".into()
            },
            Some(chat)
        ));
        assert!(!command_applies_to_chat(
            &Command::SendText {
                chat,
                text: "send".into()
            },
            None
        ));
    }
}
