//! Settings drawer and pages: menu state, appearance/memory pages, theme
//! editing, window background, auto-download threshold and updater actions.
use gpui::{Context, Window};
use std::time::Instant;

use crate::client::animation::{AnimationSpec, Easing};
use crate::client::config::{ClientConfig, UpdateChannel, WindowBackground, sanitize_file_stem};
use crate::client::frames::settings::{self, SettingsPage};
use crate::client::net::NetGlobal;
use crate::client::theme::{AccentChoice, Theme, ThemePreset, ThemeStyle};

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

    /// Settles the drawer after a pan release without dropping the finger's
    /// speed: `velocity` is the progress speed at the moment of release.
    pub(super) fn set_menu_open_settle(&mut self, open: bool, velocity: f32) {
        self.menu_open = open;
        self.menu_anim.settle_to(
            if open { 1.0 } else { 0.0 },
            Instant::now(),
            velocity,
            AnimationSpec::new(SLIDE_DURATION, Easing::EaseOutCubic),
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

    pub fn menu_open_plugins(
        &mut self,
        _event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_menu_open(false);
        self.open_settings_page_now(SettingsPage::Plugins, window, cx);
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
            let (themes_dir, theme_name, ui_scale) = {
                let config = cx.global::<ClientConfig>();
                (
                    config.appearance.themes_dir.clone(),
                    config.appearance.theme.clone(),
                    config.appearance.ui_scale,
                )
            };
            let (base, _warnings) = Theme::load_or_create(&themes_dir, &theme_name);
            let path = themes_dir.join(format!("{}.json", sanitize_file_stem(&theme_name)));
            Some(settings::ThemeEditDraft::new(base, path, ui_scale))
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
            // Keep the base in sync with the valid rows even when one row is
            // mid-edit and invalid, so a style/accent change keeps the rest.
            if let Some(draft) = self.theme_edit.as_mut() {
                draft.sync_from_preview(&theme);
            }
            None
        };

        cx.set_global(theme.scaled(ui_scale));
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.error = error.or(save_error);
        }
    }

    /// Applies the draft theme live without writing the file. Used while a
    /// metric slider is dragged: the preview repaints on every sample, the
    /// disk write happens once when the drag ends.
    pub(super) fn preview_theme_edit(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.theme_edit.as_ref() else {
            return;
        };
        let (theme, error) = draft.preview();
        let ui_scale = cx.global::<ClientConfig>().appearance.ui_scale;
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.sync_from_preview(&theme);
            draft.error = error;
        }
        cx.set_global(theme.scaled(ui_scale));
        cx.notify();
    }

    /// Persists the theme when a metric slider drag finishes.
    pub fn commit_theme_edit(&mut self, cx: &mut Context<Self>) {
        self.apply_theme_edit(cx);
        cx.notify();
    }

    /// Applies a preset palette to the open theme draft, live and on disk.
    pub fn apply_theme_preset(&mut self, preset: ThemePreset, cx: &mut Context<Self>) {
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.apply_preset(preset);
        }
        self.apply_theme_edit(cx);
        cx.notify();
    }

    /// Applies a visual style (Calm/Glass/Compact) with its metric defaults.
    pub fn apply_theme_style(&mut self, style: ThemeStyle, cx: &mut Context<Self>) {
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.apply_style(style);
        }
        self.apply_theme_edit(cx);
        cx.notify();
    }

    /// Recolors the accent family from the accent palette chips.
    pub fn apply_theme_accent(&mut self, choice: AccentChoice, cx: &mut Context<Self>) {
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.apply_accent(choice);
        }
        self.apply_theme_edit(cx);
        cx.notify();
    }

    /// Sets the corner radius from the editor slider fraction (`0..=1`). Live
    /// preview only; [`MainView::commit_theme_edit`] saves on release.
    pub fn set_theme_radius(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.set_radius_fraction(fraction);
        }
        self.preview_theme_edit(cx);
    }

    /// Sets the spacing density from the editor slider fraction (`0..=1`).
    /// Live preview only; [`MainView::commit_theme_edit`] saves on release.
    pub fn set_theme_density(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.set_density_fraction(fraction);
        }
        self.preview_theme_edit(cx);
    }

    /// Sets the base font size from the editor slider fraction (`0..=1`).
    /// Live preview only; [`MainView::commit_theme_edit`] saves on release.
    pub fn set_theme_font_scale(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.set_font_fraction(fraction);
        }
        self.preview_theme_edit(cx);
    }

    /// Sets the Glass panel opacity from the editor slider fraction
    /// (`0..=1`). Live preview only; [`MainView::commit_theme_edit`] saves on
    /// release.
    pub fn set_theme_glass_opacity(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.set_glass_opacity_fraction(fraction);
        }
        self.preview_theme_edit(cx);
    }

    /// Sets the Glass matte amount from the editor slider fraction (`0..=1`).
    /// Live preview only; [`MainView::commit_theme_edit`] saves on release.
    pub fn set_theme_glass_matte(&mut self, fraction: f32, cx: &mut Context<Self>) {
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.set_glass_matte_fraction(fraction);
        }
        self.preview_theme_edit(cx);
    }

    /// Restores the built-in default theme (Tamuco Slate, Calm) and saves it.
    pub fn reset_theme_edit(
        &mut self,
        _event: &gpui::ClickEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(draft) = self.theme_edit.as_mut() {
            draft.reset();
        }
        self.apply_theme_edit(cx);
        cx.notify();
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

    /// Expands or collapses the Memory page's server dropdown.
    pub fn toggle_cache_menu(&mut self, cx: &mut Context<Self>) {
        self.cache_menu_open = !self.cache_menu_open;
        cx.notify();
    }

    /// Picks the server shown in the cache browser and closes the dropdown.
    pub fn select_cache_server(&mut self, key: String, cx: &mut Context<Self>) {
        self.cache_server = Some(key);
        self.cache_menu_open = false;
        self.cache_preview = None;
        self.cache_limit = settings::CACHE_PAGE;
        cx.notify();
    }

    /// Narrows the cache grid to one kind. `None` shows every kind.
    pub fn set_cache_kind(&mut self, kind: Option<CacheKind>, cx: &mut Context<Self>) {
        self.cache_kind = kind;
        self.cache_preview = None;
        self.cache_limit = settings::CACHE_PAGE;
        cx.notify();
    }

    /// Extends the cache grid by one page of thumbnails.
    pub fn show_more_cache(&mut self, cx: &mut Context<Self>) {
        self.cache_limit = self.cache_limit.saturating_add(settings::CACHE_PAGE);
        cx.notify();
    }

    /// Opens the large preview for a blob, or closes it when it is already up.
    pub fn open_cache_preview(&mut self, sha256: String, cx: &mut Context<Self>) {
        if self.cache_preview.as_deref() == Some(sha256.as_str()) {
            self.cache_preview = None;
        } else {
            self.cache_preview = Some(sha256);
        }
        cx.notify();
    }

    pub fn close_cache_preview(&mut self, cx: &mut Context<Self>) {
        self.cache_preview = None;
        cx.notify();
    }

    /// Borrows the cache browser state for the Memory page renderer.
    pub(super) fn cache_view(&self) -> settings::CacheView<'_> {
        settings::CacheView {
            server: self.cache_server.as_deref(),
            kind: self.cache_kind,
            menu_open: self.cache_menu_open,
            preview: self.cache_preview.as_deref(),
            selected: &self.cache_selection,
            limit: self.cache_limit,
        }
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
        self.cache_preview = None;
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
