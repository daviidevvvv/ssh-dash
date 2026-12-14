#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod brand;
#[cfg(windows)]
mod native_caption;
mod network;
mod tunnel;
#[cfg(all(windows, target_arch = "x86_64"))]
mod updater;
mod wake;

use app::SshDashApp;
#[cfg(not(windows))]
use gpui_kit::component::TitleBar;
use gpui_kit::*;

const APP_TITLE: &str = "SSH Dash";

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

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            brand::load_fonts(cx);

            #[cfg(windows)]
            let defaults = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some(APP_TITLE.into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            #[cfg(not(windows))]
            let defaults = TitleBar::window_options();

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
                ..defaults
            };

            gpui_kit::open_window(options, cx, move |window, cx| {
                #[cfg(windows)]
                if let Err(error) = native_caption::enable(window) {
                    log::error!("Impossibile impostare la barra del titolo di Windows: {error}");
                }
                brand::apply(window, cx);
                window.set_window_title(APP_TITLE);
                #[cfg(windows)]
                if let Err(error) = native_caption::set_app_icon(window) {
                    log::warn!("Icona di SSH Dash non disponibile: {error}");
                }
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
