//! Desktop compact-window toggle.
use gpui::{
    AppContext, AsyncApp, Bounds, ClickEvent, Context, TitlebarOptions, WeakEntity, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, px, size,
};

use crate::client::config::ClientConfig;
use crate::client::frames::compact;

use super::*;

impl MainView {
    /// Opens the compact window and minimizes the main one, or closes the
    /// compact window and brings the main one back.
    #[cfg(feature = "desktop")]
    pub fn toggle_compact(
        &mut self,
        _event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(handle) = self.compact_window {
            if handle
                .update(cx, |_, window, _| window.remove_window())
                .is_ok()
            {
                self.compact_window = None;
                window.activate_window();
                return;
            }
            // The compact window was already closed; just bring the main back.
            self.compact_window = None;
            window.activate_window();
            return;
        }

        let (width, height, keep_on_top) = {
            let config = cx.global::<ClientConfig>();
            (
                config.compact.width,
                config.compact.height,
                config.compact.keep_on_top,
            )
        };
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Tamuco Compact".into()),
                appears_transparent: true,
                traffic_light_position: None,
            }),
            focus: true,
            show: true,
            kind: if keep_on_top {
                WindowKind::PopUp
            } else {
                WindowKind::Normal
            },
            is_movable: true,
            is_resizable: false,
            is_minimizable: false,
            display_id: None,
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("tamuco".to_string()),
            window_min_size: Some(size(px(width), px(height))),
            window_decorations: None,
            tabbing_identifier: None,
            app_owns_titlebar_drag: false,
            inactive_frame_interval: None,
            low_power_frame_interval: None,
            thermal_frame_interval: None,
            icon: None,
            use_display_p3: false,
        };

        let main_window = window.window_handle();

        // Opening a window inside a click handler deadlocks on the app lock, so
        // the compact window is opened from a spawned foreground task. The main
        // window is minimized only after the compact window actually opened.
        cx.spawn(async move |view: WeakEntity<MainView>, cx: &mut AsyncApp| {
            let result = cx.open_window(options, move |_, cx| {
                cx.new(|cx| compact::CompactView::new(main_window, cx))
            });

            match result {
                Ok(handle) => {
                    let compact = handle.into();
                    let _ = view.update(cx, |view, _| view.compact_window = Some(compact));
                    let _ = main_window.update(cx, |_, window, _| window.minimize_window());
                }
                Err(err) => eprintln!("tamuco: failed to open compact window: {err}"),
            }
        })
        .detach();
    }
}
