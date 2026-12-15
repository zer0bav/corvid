mod ai_chat;
mod ai_ui;
mod app;
mod backend;
mod nav;
mod pages;
mod theme;
mod ui;
mod ui_state;

use std::net::SocketAddr;
use std::path::PathBuf;

use gpui_kit::*;

fn arg(name: &str) -> Option<String> {
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == name {
            return it.next();
        }
        if let Some(v) = a.strip_prefix(&format!("{name}=")) {
            return Some(v.to_string());
        }
    }
    None
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();

    let listen: SocketAddr = arg("--listen")
        .or_else(|| std::env::var("CORVID_LISTEN").ok())
        .unwrap_or_else(|| "127.0.0.1:8080".into())
        .parse()
        .expect("--listen must be host:port");
    let data_path = arg("--data-path")
        .map(PathBuf::from)
        .unwrap_or_else(corvid_server::default_data_path);

    let ui_dir = data_path.clone();
    let backend = match backend::Backend::start(listen, data_path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("corvid: failed to start backend: {e}");
            std::process::exit(1);
        }
    };

    // The full Lucide catalog: page icons plus the icons components draw.
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            ui_state::init(ui_dir, cx);
            let saved = ui_state::get(cx);
            theme::set(saved.mode, saved.accent, cx);
            cx.bind_keys([
                KeyBinding::new("ctrl-k", app::TogglePalette, None),
                KeyBinding::new("cmd-k", app::TogglePalette, None),
                KeyBinding::new("ctrl-b", app::ToggleSidebar, Some("corvid")),
                KeyBinding::new("ctrl-i", app::ToggleIntercept, Some("corvid")),
                KeyBinding::new("ctrl-j", ai_ui::ToggleAiDrawer, Some("corvid")),
                KeyBinding::new("ctrl-/", app::ShowShortcuts, Some("corvid")),
                KeyBinding::new("alt-1", app::GoFav1, Some("corvid")),
                KeyBinding::new("alt-2", app::GoFav2, Some("corvid")),
                KeyBinding::new("alt-3", app::GoFav3, Some("corvid")),
                KeyBinding::new("alt-4", app::GoFav4, Some("corvid")),
                KeyBinding::new("alt-5", app::GoFav5, Some("corvid")),
                KeyBinding::new("alt-6", app::GoFav6, Some("corvid")),
                KeyBinding::new("alt-7", app::GoFav7, Some("corvid")),
                KeyBinding::new("alt-8", app::GoFav8, Some("corvid")),
                KeyBinding::new("alt-9", app::GoFav9, Some("corvid")),
                KeyBinding::new("ctrl-tab", app::NextPage, Some("corvid")),
                KeyBinding::new("ctrl-shift-tab", app::PrevPage, Some("corvid")),
                KeyBinding::new("ctrl-r", app::SendSelectedToReplay, Some("corvid")),
                KeyBinding::new("ctrl-m", app::SendSelectedToAutomate, Some("corvid")),
                KeyBinding::new("ctrl-shift-c", app::SendSelectedToComparer, Some("corvid")),
                KeyBinding::new("ctrl-shift-d", app::SendSelectedToDecoder, Some("corvid")),
                KeyBinding::new("ctrl-shift-x", app::CopySelectedCurl, Some("corvid")),
                KeyBinding::new("ctrl-space", pages::replay::ReplaySend, Some("Replay")),
                KeyBinding::new("ctrl-enter", pages::replay::ReplaySend, Some("Replay")),
                KeyBinding::new(
                    "ctrl-enter",
                    pages::automate::AutomateStart,
                    Some("Automate"),
                ),
                // Outside text inputs only, so typing "/" or arrows still edits text.
                KeyBinding::new("/", app::FocusSearch, Some("corvid && !Input")),
                KeyBinding::new("escape", app::Dismiss, Some("corvid && !Input")),
                KeyBinding::new("down", app::SelectNext, Some("corvid && !Input")),
                KeyBinding::new("up", app::SelectPrev, Some("corvid && !Input")),
                // Intercept, outside the editor: F forwards, D drops, R copies to Replay.
                KeyBinding::new(
                    "f",
                    pages::intercept::InterceptForward,
                    Some("Intercept && !Input"),
                ),
                KeyBinding::new(
                    "d",
                    pages::intercept::InterceptDrop,
                    Some("Intercept && !Input"),
                ),
                KeyBinding::new("r", app::SendSelectedToReplay, Some("Intercept && !Input")),
                // Sitemap tree: arrows move, open and close nodes.
                KeyBinding::new("up", pages::sitemap::TreeUp, Some("Sitemap && !Input")),
                KeyBinding::new("down", pages::sitemap::TreeDown, Some("Sitemap && !Input")),
                KeyBinding::new("left", pages::sitemap::TreeLeft, Some("Sitemap && !Input")),
                KeyBinding::new(
                    "right",
                    pages::sitemap::TreeRight,
                    Some("Sitemap && !Input"),
                ),
            ]);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1440.), px(900.)), cx)),
                app_id: Some("corvid".into()),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| app::CorvidApp::new(backend, window, cx))
            })
            .detach_and_log_err(cx);
        });
}
