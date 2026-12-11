mod app;
mod assets;
mod component;
mod keymap;
mod left_panel;
mod routes;
mod theme;
mod ui;
mod util;

use gpui::{Application, Bounds, WindowBounds, WindowOptions, prelude::*, px, size};

fn main() {
    if morpheus::mcp_server::run_stdio_subcommand() {
        return;
    }
    morpheus::github::oauth::capture_launch_configuration();
    dotenvy::dotenv().ok();
    #[cfg(debug_assertions)]
    let mock_issues = std::env::args_os().any(|arg| arg == "--mock-issues");
    if let Err(error) = morpheus::util::logger::try_init("gui_main") {
        eprintln!("morpheus-gui: logging disabled: {error}");
    }
    let app = Application::new().with_assets(assets::Source);
    app.run(move |cx| {
        let saved = morpheus::setup::Setup::load().appearance.theme;
        cx.set_global(theme::named(&saved).unwrap_or_else(theme::morpheus));
        keymap::bind(cx);
        cx.on_window_closed(|cx| {
            // GPUI's X11 backend still holds its platform state here.
            cx.spawn(async |cx| {
                cx.update(|cx| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                })
            })
            .detach();
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1080.), px(720.)), cx);
        let result = cx.open_window(
            WindowOptions {
                app_id: Some("morpheus-gui".into()),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(480.), px(360.))),
                ..Default::default()
            },
            |window, cx| {
                let desktop = cx.new(|cx| app::Desktop::new(window, cx));
                #[cfg(debug_assertions)]
                if mock_issues {
                    desktop.update(cx, |desktop, cx| desktop.open_mock_issues(window, cx));
                }
                desktop
            },
        );
        if let Err(error) = result {
            eprintln!("morpheus-gui: {error}");
            std::process::exit(1);
        }
        cx.activate(true);
    });
}
