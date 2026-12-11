//! Shared client bootstrap for desktop and mobile targets.
//!
//! `run` is used by the desktop binary: it builds a windowed Windows
//! platform (via `gpui-windows`) and starts the normal windowed GPUI app.
//! Android has its own entry (`mobile::android_main`) that drives the app
//! through `gpui-mobile`, so this module never runs there.

use gpui::{
    App, Bounds, Global, Pixels, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowKind, WindowOptions, prelude::*, px, size,
};

#[cfg(target_os = "windows")]
use gpui::Application;

#[cfg(target_os = "android")]
use crate::client::config::DEFAULT_CONFIG_PATH;
use crate::client::config::{ClientConfig, WindowBackground};
use crate::client::frames::main::MainView;
use crate::client::net::{NetGlobal, NetState};
use crate::client::theme::Theme;

impl Global for ClientConfig {}
impl Global for Theme {}

/// Loads the client config. On Android the config and themes live in the
/// user-visible external files dir (`/storage/emulated/0/Android/data/<pkg>/files`);
/// keys and file cache use the private internal dir instead (see
/// [`NetState::new`]). Every relative path is resolved against the config dir
/// by [`ClientConfig::normalize`].
#[cfg(target_os = "android")]
fn load_config() -> ClientConfig {
    let dir = crate::client::mobile::config_dir();
    ClientConfig::load_from(dir.join(DEFAULT_CONFIG_PATH))
}

#[cfg(not(target_os = "android"))]
fn load_config() -> ClientConfig {
    ClientConfig::load_or_default()
}

/// Runs the shared client UI inside the windowed desktop GPUI app.
#[cfg(target_os = "windows")]
pub fn run() {
    #[cfg(feature = "debug-overlay")]
    crate::client::debug_overlay::install_logger();
    let platform = gpui_windows::WindowsPlatform::new(false)
        .expect("failed to initialise the Windows platform");
    let app = Application::new_inaccessible(std::rc::Rc::new(platform));

    app.run(|cx: &mut App| {
        bootstrap(cx);
        open_main_window(cx);
    });
}

/// Non-Windows desktop builds have no platform entry yet.
#[cfg(not(any(target_os = "windows", target_os = "android")))]
pub fn run() -> ! {
    panic!("tamuco desktop currently targets Windows only")
}

/// Registers the bundled UI fonts once per process.
///
/// `Mono` formatting asks for the `Lilex` family. A failed registration must
/// not break rendering: the text system then resolves `Lilex` through its
/// fallback stack, so those runs draw in the system face instead.
fn install_fonts(cx: &App) {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        let fonts: Vec<std::borrow::Cow<'static, [u8]>> = vec![
            std::borrow::Cow::Borrowed(
                &include_bytes!("../../assets/fonts/lilex/Lilex-Regular.ttf")[..],
            ),
            std::borrow::Cow::Borrowed(
                &include_bytes!("../../assets/fonts/lilex/Lilex-Bold.ttf")[..],
            ),
        ];
        if let Err(err) = cx.text_system().add_fonts(fonts) {
            // `log` is an optional dependency, so report without it: losing the
            // bundled face is not fatal, the fallback stack takes over.
            eprintln!("tamuco: failed to register the Lilex fonts: {err:#}");
        }
    });
}

/// Applies the shared configuration/theme/network bootstrap to an already
/// running GPUI app context. Used by both desktop and Android entry points
/// once a window context exists.
pub fn bootstrap(cx: &mut App) {
    install_fonts(cx);
    // Platform notification identity/channel before any message can arrive.
    crate::client::notifications::initialize(cx);
    let config = load_config();
    // Network workers filter incoming messages against this snapshot.
    crate::client::notifications::set_settings(config.notifications.clone());
    let (theme, theme_warnings) =
        Theme::load_or_create(&config.appearance.themes_dir, &config.appearance.theme);
    // `appearance.ui_scale` applies on every platform; Android defaults to a
    // larger touch scale, desktop to 1.0, and both are user-editable.
    let theme = theme.scaled(config.appearance.ui_scale);

    for warning in config.warnings.iter().chain(theme_warnings.iter()) {
        eprintln!("tamuco: {warning}");
    }

    cx.on_app_quit(|cx| {
        let config = cx.global::<ClientConfig>();
        if let Err(err) = config.save() {
            eprintln!("tamuco: failed to save config: {err}");
        }
        async {}
    })
    .detach();

    cx.set_global(config);
    cx.set_global(theme);

    let net = std::sync::Arc::new(NetState::new(cx.global::<ClientConfig>()));
    net.start_all(cx.global::<ClientConfig>());
    // The memory page needs the cached hierarchy; build it off the UI thread
    // while the first window is still opening.
    net.start_cache_analysis();
    cx.set_global(NetGlobal { net });

    let channel = cx.global::<ClientConfig>().updates.channel;
    crate::client::update::start(channel);
}

/// Opens the main window inside an already bootstrapped app context.
///
/// On desktop the window is sized from the config; on Android there is no
/// window bounds concept yet (the surface fills the screen), so `bounds` is
/// `None`.
pub fn open_main_window(cx: &mut App) {
    let config = cx.global::<ClientConfig>().clone();
    let bounds = initial_bounds(cx, &config);
    let min_size = size(px(config.window.min_width), px(config.window.min_height));

    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("Tamuco".into()),
            appears_transparent: true,
            traffic_light_position: None,
        }),
        focus: true,
        show: true,
        kind: WindowKind::Normal,
        is_movable: true,
        is_resizable: config.window.resizable,
        is_minimizable: true,
        display_id: None,
        window_background: window_background(config.appearance.background),
        app_id: Some("tamuco".to_string()),
        window_min_size: Some(min_size),
        window_decorations: None,
        tabbing_identifier: Some("tamuco-main".to_string()),
        app_owns_titlebar_drag: false,
        inactive_frame_interval: None,
        low_power_frame_interval: None,
        thermal_frame_interval: None,
        icon: None,
        use_display_p3: false,
    };

    cx.open_window(options, |_window, cx| cx.new(MainView::new))
        .expect("failed to open the main window");
    cx.activate(true);
}

fn initial_bounds(cx: &App, config: &ClientConfig) -> Bounds<Pixels> {
    let display_size = cx
        .primary_display()
        .map(|display| display.bounds().size)
        .unwrap_or_else(|| size(px(1280.0), px(800.0)));

    let width = (f32::from(display_size.width) * config.window.width_percent / 100.0)
        .max(config.window.min_width);
    let height = (f32::from(display_size.height) * config.window.height_percent / 100.0)
        .max(config.window.min_height);

    Bounds::centered(None, size(px(width), px(height)), cx)
}

pub(crate) fn window_background(background: WindowBackground) -> WindowBackgroundAppearance {
    match background {
        WindowBackground::Opaque => WindowBackgroundAppearance::Opaque,
        WindowBackground::Transparent => WindowBackgroundAppearance::Transparent,
        WindowBackground::Blurred => WindowBackgroundAppearance::Blurred,
    }
}
