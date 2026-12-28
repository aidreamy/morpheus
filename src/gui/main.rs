mod app;
mod assets;
mod component;
mod keymap;
mod left_panel;
mod routes;
mod theme;
mod ui;
mod util;

use gpui::{Bounds, QuitMode, WindowBounds, WindowOptions, prelude::*, px, size};

fn main() {
    if morpheus::server::run_stdio_subcommand() || morpheus::mcp_server::run_stdio_subcommand() {
        return;
    }
    morpheus::github::oauth::capture_launch_configuration();
    dotenvy::dotenv().ok();
    #[cfg(debug_assertions)]
    let mock_issues = std::env::args_os().any(|arg| arg == "--mock-issues");
    if let Err(error) = morpheus::util::logger::try_init("gui_main") {
        eprintln!("morpheus-gui: logging disabled: {error}");
    }
    let app = gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .with_assets(assets::Source);
    app.run(move |cx| {
        gpui_base::init(cx);
        let saved = morpheus::setup::Setup::load().appearance.theme;
        cx.set_global(theme::named(&saved).unwrap_or_else(theme::morpheus));
        keymap::bind(cx);
        let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
        let open_window = cx.open_window(
            WindowOptions {
                app_id: Some("morpheus-gui".into()),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(480.), px(360.))),
                ..Default::default()
            },
            move |window, cx| {
                let desktop = cx.new(|cx| app::Desktop::new(window, cx));
                #[cfg(debug_assertions)]
                if mock_issues {
                    desktop.update(cx, |desktop, cx| desktop.open_mock_issues(window, cx));
                }
                desktop
            },
        );
        cx.spawn(async move |cx| {
            if let Err(error) = open_window.await {
                eprintln!("morpheus-gui: {error}");
                std::process::exit(1);
            }
            cx.update(|cx| cx.activate(true));
        })
        .detach();
    });
}
