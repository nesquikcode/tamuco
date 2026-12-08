//! Settings drawer and pages: menu state, appearance/memory pages, theme
//! editing, window background, auto-download threshold and updater actions.
use gpui::{Context, Window};
use std::time::Instant;

use crate::client::animation::{AnimationSpec, Easing};
use crate::client::config::{ClientConfig, UpdateChannel, WindowBackground, sanitize_file_stem};
use crate::client::frames::settings::{self, SettingsPage};
use crate::client::net::NetGlobal;
use crate::client::theme::Theme;

use super::*;

impl MainView {
    /// Starts or retargets the right-side settings drawer.
    pub(super) fn set_menu_open(&mut self, open: bool) {
        self.menu_open = open;
        self.menu_anim.animate_to_with(
            if open { 1.0 } else { 0.0 },
            Instant::now(),
            AnimationSpec::new(SLIDE_DURATION, Easing::EaseInOutCubic),
        );
    }

    pub fn toggle_menu(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = !self.menu_open;
        self.set_menu_open(open);
        if open {
            window.focus(&self.key_focus, cx);
            // A canceled Android installer leaves the update status in
            // `Installing`; re-check when the drawer is opened again.
            crate::client::update::recheck_if_installing();
        }
        cx.notify();
    }

    pub fn close_menu(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu_open {
            self.set_menu_open(false);
            window.focus(&self.key_focus, cx);
        }
        cx.notify();
    }

    pub fn menu_backdrop(
        &mut self,
        _event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu_open {
            self.set_menu_open(false);
            window.focus(&self.key_focus, cx);
        }
        cx.notify();
    }

    pub fn menu_open_profile(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_menu_open(false);
        self.open_account_dialog_now(window, cx);
    }

    pub fn menu_open_servers(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_menu_open(false);
        self.open_server_settings_now(window, cx);
    }

    fn open_server_settings_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.server_settings_open = true;
        self.begin_open_overlay();
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    pub fn menu_open_appearance(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_menu_open(false);
        self.open_settings_page_now(SettingsPage::Appearance, window, cx);
    }

    pub fn menu_open_memory(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_menu_open(false);
        self.open_settings_page_now(SettingsPage::Memory, window, cx);
    }

    /// Toggles the panel from the drawer's Debug section. The drawer stays
    /// open so the overlay can be observed behind it.
    #[cfg(feature = "debug-overlay")]
    pub(crate) fn toggle_debug_overlay(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.debug_overlay_open = !self.debug_overlay_open;
        cx.notify();
    }

    /// Drops the captured renderer lines. The ring refills every ~2 s.
    #[cfg(feature = "debug-overlay")]
    pub(crate) fn clear_debug_overlay(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::client::debug_overlay::clear_captured();
        cx.notify();
    }

    fn open_settings_page_now(
        &mut self,
        page: SettingsPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings_page = Some(page);
        self.theme_edit = if page == SettingsPage::Appearance {
            let (themes_dir, theme_name) = {
                let config = cx.global::<ClientConfig>();
                (
                    config.appearance.themes_dir.clone(),
                    config.appearance.theme.clone(),
                )
            };
            let (base, _warnings) = Theme::load_or_create(&themes_dir, &theme_name);
            let path = themes_dir.join(format!("{}.json", sanitize_file_stem(&theme_name)));
            Some(settings::ThemeEditDraft::new(base, path))
        } else {
            None
        };
        self.begin_open_overlay();
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    /// Applies the draft theme to the running app and saves it when all rows
    /// hold valid hex colors. Invalid rows keep the last valid values.
    pub(super) fn apply_theme_edit(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.theme_edit.as_ref() else {
            return;
        };
        let (theme, error) = draft.preview();
        let ui_scale = cx.global::<ClientConfig>().appearance.ui_scale;
        let save_error = if error.is_none() {
            match self.theme_edit.as_mut() {
                Some(draft) => draft.persist(&theme).err(),
                None => None,
            }
        } else {
            None
        };

        cx.set_global(theme.scaled(ui_scale));
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.error = error.or(save_error);
        }
    }

    /// Switches the OS window background. Desktop only in the UI; Android
    /// never shows the control.
    pub fn set_window_background(
        &mut self,
        background: WindowBackground,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let save_error = {
            let config = cx.global_mut::<ClientConfig>();
            let previous = config.appearance.background;
            config.appearance.background = background;
            match config.save() {
                Ok(()) => None,
                Err(err) => {
                    config.appearance.background = previous;
                    Some(err.to_string())
                }
            }
        };

        if let Some(error) = save_error {
            if let Some(draft) = self.theme_edit.as_mut() {
                draft.error = Some(format!("failed to save config: {error}"));
            }
        } else {
            window.set_background_appearance(crate::client::app::window_background(background));
        }
        cx.notify();
    }

    /// Persists the automatic download threshold. `0` turns it off.
    pub fn set_auto_download_max_mb(
        &mut self,
        value: u32,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let error = {
            let config = cx.global_mut::<ClientConfig>();
            let previous = config.memory.auto_download_max_mb;
            config.memory.auto_download_max_mb = value;
            config.normalize();
            match config.save() {
                Ok(()) => None,
                Err(err) => {
                    config.memory.auto_download_max_mb = previous;
                    Some(err.to_string())
                }
            }
        };

        match error {
            Some(err) => self.settings_error = Some(format!("failed to save config: {err}")),
            None => {
                self.settings_error = None;
                let limit = cx.global::<ClientConfig>().memory.auto_download_limit();
                cx.global::<NetGlobal>().net.set_auto_download_limit(limit);
            }
        }
        cx.notify();
    }

    /// Switches the updater between stable and dev releases.
    pub fn set_update_channel(&mut self, channel: UpdateChannel, cx: &mut Context<Self>) {
        let error = {
            let config = cx.global_mut::<ClientConfig>();
            let previous = config.updates.channel;
            config.updates.channel = channel;
            match config.save() {
                Ok(()) => None,
                Err(err) => {
                    config.updates.channel = previous;
                    Some(err.to_string())
                }
            }
        };

        match error {
            Some(err) => self.settings_error = Some(format!("failed to save config: {err}")),
            None => {
                self.settings_error = None;
                crate::client::update::start(channel);
            }
        }
        cx.notify();
    }

    /// Expands or collapses one node of the Memory page's cache tree.
    pub fn toggle_cache_node(&mut self, key: String, cx: &mut Context<Self>) {
        if !self.cache_expanded.remove(&key) {
            self.cache_expanded.insert(key);
        }
        cx.notify();
    }

    /// Checks or unchecks every digest in one tree node. A node that was
    /// fully selected clears; a partial or empty one selects all.
    pub fn toggle_cache_selection(&mut self, hashes: Vec<String>, cx: &mut Context<Self>) {
        let all_selected = !hashes.is_empty()
            && hashes
                .iter()
                .all(|hash| self.cache_selection.contains(hash));
        for hash in hashes {
            if all_selected {
                self.cache_selection.remove(&hash);
            } else {
                self.cache_selection.insert(hash);
            }
        }
        cx.notify();
    }

    /// Deletes the checked blobs from the cache and refreshes the tree.
    pub fn delete_cache_selection(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cache_selection.is_empty() {
            return;
        }
        let hashes = self.cache_selection.iter().cloned().collect::<Vec<_>>();
        let deleted = cx.global::<NetGlobal>().net.delete_cached_files(&hashes);
        self.cache_selection.clear();
        self.settings_error = deleted
            .error
            .map(|error| format!("failed to delete cached files: {error}"));
        cx.notify();
    }

    /// Starts downloading the release the drawer is offering.
    pub fn download_update(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let crate::client::update::UpdateStatus::Available(release) =
            crate::client::update::status()
        {
            crate::client::update::download(release);
        }
        cx.notify();
    }

    /// Retries a failed update check from the drawer.
    pub fn retry_update_check(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::client::update::check();
        cx.notify();
    }

    pub(super) fn close_settings_overlay(&mut self) {
        if let Some(page) = self.settings_page.take() {
            self.settings_error = None;
            self.start_overlay_close(ClosingOverlay::Settings(page));
        }
    }

    pub fn close_settings_page(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_settings_overlay();
        window.focus(&self.key_focus, cx);
        cx.notify();
    }

    pub(super) fn begin_server_settings_close(&mut self) {
        if self.server_settings_open {
            self.server_settings_open = false;
            self.start_overlay_close(ClosingOverlay::Servers);
        }
    }

    pub fn close_server_settings(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.begin_server_settings_close();
        window.focus(&self.key_focus, cx);
        cx.notify();
    }
}
