//! NotePad Pro: a small, fast, fully offline editor for the files you touch
//! during deployments (appsettings.json, web.config and friends).

mod actions;
mod chrome;
mod compare;
mod document;
mod extras;
mod find;
mod logview;
mod panels;
mod settings;
mod theme;
mod track_ui;
mod workspace;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

use crate::workspace::Workspace;

/// The one main window and its workspace, for app-level actions.
struct MainWindow {
    handle: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
}

impl Global for MainWindow {}

/// Files the OS asked us to open (Finder "Open With", dropping on the Dock
/// icon). Filled by the platform callback, drained by the workspace.
pub type OpenRequests = Arc<Mutex<Vec<PathBuf>>>;

/// When `NOTEPADPRO_STARTUP_PROBE` is set, the first frame prints how long
/// startup took (process start to first paint) and the app exits. Used by
/// `scripts/bench.sh` / `scripts/bench-windows.ps1`.
pub static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

fn main() {
    STARTED.get_or_init(std::time::Instant::now);
    let files: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let requests: OpenRequests = Arc::default();

    let app = gpui_kit::application().with_assets(gpui_kit::assets::Assets);
    {
        let requests = requests.clone();
        app.on_open_urls(move |urls| {
            let paths = urls.iter().filter_map(|u| {
                let path = u.strip_prefix("file://")?;
                Some(PathBuf::from(percent_decode(path)))
            });
            if let Ok(mut q) = requests.lock() {
                q.extend(paths);
            }
        });
    }

    app.run(move |cx| {
        gpui_kit::init(cx);
        theme::load_bundled(cx);
        actions::bind_keys(cx);
        cx.set_menus(actions::menus());

        // Quit always goes through the unsaved-changes prompt, even when
        // focus is outside the workspace (a menu or dialog is open).
        cx.on_action(|_: &actions::Quit, cx| {
            let Some(main) = cx.try_global::<MainWindow>() else {
                cx.quit();
                return;
            };
            let (handle, ws) = (main.handle, main.workspace.clone());
            let _ = handle.update(cx, |_, window, cx| {
                let ok = ws
                    .update(cx, |ws, cx| ws.confirm_quit(window, cx))
                    .unwrap_or(true);
                if ok {
                    cx.quit();
                }
            });
        });
        // Closing the last window ends the app, like Notepad.
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let mode = match cx.window_appearance() {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
            _ => ThemeMode::Light,
        };
        Theme::change(mode, None, cx);
        cx.activate(true);

        let bounds = Bounds::centered(None, size(px(1280.), px(820.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(640.), px(400.))),
            titlebar: Some(TitlebarOptions {
                title: Some("NotePad Pro".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let files = files.clone();
        let requests = requests.clone();
        let (handle, workspace) = gpui_kit::open_window(options, cx, move |window, cx| {
            let view = cx.new(|cx| Workspace::new(window, requests, cx));
            view.update(cx, |ws, cx| {
                // Folders go to the sidebar; with no file to show, start on
                // an empty tab (the welcome screen).
                if !files.iter().any(|f| f.is_file()) {
                    ws.new_file(window, cx);
                }
                for f in &files {
                    ws.open_path(f.clone(), window, cx);
                }
            });
            view
        })
        .expect("failed to open the main window");
        cx.set_global(MainWindow {
            handle,
            workspace: workspace.downgrade(),
        });
    });
}

/// Decode `%20`-style escapes in a file URL path.
fn percent_decode(s: &str) -> String {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
