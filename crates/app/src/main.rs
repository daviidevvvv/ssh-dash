#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod tunnel;
mod wake;

use app::SshDashApp;
use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::*;

fn main() {
    env_logger::init();
    let args: Vec<String> = std::env::args().collect();
    let startup_tab: String = if args.iter().any(|arg| arg == "--files") {
        "files".to_string()
    } else {
        args.iter()
            .find_map(|arg| arg.strip_prefix("--tab="))
            .unwrap_or("")
            .to_string()
    };
    let open_rename = args.iter().any(|arg| arg == "--rename");
    let open_session = args.iter().any(|arg| arg == "--session");
    let open_discovery = args.iter().any(|arg| arg == "--discover");
    let (state_store, state) = ssh_dash_core::StateStore::open();
    let saved_size = state.window_size;

    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(
                None,
                size(
                    px(saved_size.map(|s| s.0).unwrap_or(1000) as f32),
                    px(saved_size.map(|s| s.1).unwrap_or(640) as f32),
                ),
                cx,
            )),
            window_min_size: Some(size(px(820.0), px(520.0))),
            ..TitleBar::window_options()
        };

        gpui_kit::open_window(options, cx, move |window, cx| {
            Theme::change(ThemeMode::Dark, Some(window), cx);
            cx.new(move |cx| {
                let mut app = SshDashApp::new(window, cx, state_store, state);
                if !startup_tab.is_empty() {
                    app.open_tab_at_startup(&startup_tab, cx);
                }
                if open_rename {
                    app.start_rename_at_startup();
                }
                if open_session {
                    app.start_terminal_session_at_startup(cx);
                }
                if open_discovery {
                    app.open_discovery_at_startup(cx);
                }
                app
            })
        })
        .detach_and_log_err(cx);
    });
}
