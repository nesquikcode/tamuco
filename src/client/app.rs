//! Shared client bootstrap for desktop and mobile targets.

use gpui::{
    App, AppContext, Application, Bounds, Global, Pixels, TitlebarOptions,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, px, size,
};

use crate::client::config::{ClientConfig, WindowBackground};
use crate::client::frames::main::MainView;
use crate::client::net::{NetGlobal, NetState};
use crate::client::theme::Theme;

impl Global for ClientConfig {}
impl Global for Theme {}

pub fn run() {
    let app = Application::new();

    app.run(|cx: &mut App| {
        let config = ClientConfig::load_or_default();
        let (theme, theme_warnings) =
            Theme::load_or_create(&config.appearance.themes_dir, &config.appearance.theme);

        for warning in config.warnings.iter().chain(theme_warnings.iter()) {
            eprintln!("tamuco: {warning}");
        }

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
        };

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
        cx.set_global(NetGlobal { net });

        cx.open_window(options, |_window, cx| cx.new(MainView::new))
            .expect("failed to open the main window");
        cx.activate(true);
    });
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

fn window_background(background: WindowBackground) -> WindowBackgroundAppearance {
    match background {
        WindowBackground::Opaque => WindowBackgroundAppearance::Opaque,
        WindowBackground::Transparent => WindowBackgroundAppearance::Transparent,
        WindowBackground::Blurred => WindowBackgroundAppearance::Blurred,
    }
}
