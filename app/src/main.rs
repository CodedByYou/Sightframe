//! Sightframe: a small, fast, fully offline editor for the files you touch
//! during deployments (appsettings.json, web.config and friends).

// A windowed app on Windows: no console window next to it (release builds;
// debug builds keep the console for logs). Probe output still reaches a
// redirected stdout (`notepadpro.exe file > out.txt`, or a script's pipe).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod actions;
mod chrome;
mod compare;
mod deploy_ui;
mod release_ui;
mod connstr_ui;
mod document;
mod extras;
mod file_icons;
mod find;
mod folder_search;
mod iis_edit;
mod iis_history;
mod iis_sites;
mod iis_ui;
mod json_highlight;
mod json_snippets;
mod launcher;
mod capture;
mod md_preview;
mod mermaid;
mod logview;
mod nlog_ui;
mod opts;
mod platform_memory;
mod panels;
mod probe_bidi;
mod runtime_ui;
mod services_ui;
mod session;
mod settings;
mod sources_ui;
mod theme;
mod theme_catalog;
mod track_ui;
mod tree_ui;
mod workspace;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

use crate::workspace::Workspace;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The one main window and its workspace, for app-level actions.
pub(crate) struct MainWindow {
    pub(crate) handle: AnyWindowHandle,
    pub(crate) workspace: WeakEntity<Workspace>,
}

impl Global for MainWindow {}

/// Files the OS asked us to open (Finder "Open With", dropping on the Dock
/// icon). Filled by the platform callback, drained by the workspace.
pub type OpenRequests = Arc<Mutex<Vec<PathBuf>>>;

/// When `NOTEPADPRO_STARTUP_PROBE` is set, the first frame prints how long
/// startup took (process start to first paint) and the app exits. Used by
/// `scripts/bench.sh` / `scripts/bench-windows.ps1`.
pub static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

/// Keep the reason for a crash. A panic inside a macOS event callback ends
/// in an abort whose system crash report has no Rust message, and on
/// Windows (no console) the message would go nowhere; so it is also
/// appended to `crash.log` in the app's data folder. Probe runs leave the
/// user's folder alone.
fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default(info);
        if std::env::var_os("NOTEPADPRO_STARTUP_PROBE").is_some() {
            return;
        }
        let Some(dir) = np_core::app_dir(np_core::AppDir::Data) else {
            return;
        };
        let path = dir.join("crash.log");
        // Keep the file small: start over past 256 KB.
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > 256 * 1024) {
            let _ = std::fs::remove_file(&path);
        }
        let _ = std::fs::create_dir_all(&dir);
        let when = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let thread = std::thread::current().name().unwrap_or("?").to_string();
        let trace = std::backtrace::Backtrace::force_capture();
        let entry = format!(
            "--- Sightframe {} crashed (unix time {when}, thread {thread})\n{info}\n{trace}\n",
            env!("CARGO_PKG_VERSION")
        );
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let _ = f.write_all(entry.as_bytes());
        }
    }));
}

/// Draw our own title bar (themed, with the menus in it) instead of the
/// system one. On Windows always: the system caption ignores the theme and
/// gpui shows no menu bar there. `NOTEPADPRO_CUSTOM_TITLEBAR=1` turns it on
/// elsewhere, to check the Windows layout from a Mac.
/// Our own title bar row: Windows (`custom_titlebar`: menus, launcher,
/// caption buttons) and macOS (Xcode-style: traffic lights inline with the
/// file's name and the launcher; `NOTEPADPRO_NATIVE_TITLEBAR` keeps the
/// system's).
pub fn own_titlebar() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        custom_titlebar() || (cfg!(target_os = "macos") && std::env::var_os("NOTEPADPRO_NATIVE_TITLEBAR").is_none())
    })
}

pub fn custom_titlebar() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| cfg!(windows) || std::env::var_os("NOTEPADPRO_CUSTOM_TITLEBAR").is_some())
}

fn main() {
    // The Markdown preview's diagram worker: no window, no GUI (see `mermaid`).
    if std::env::args_os().nth(1).is_some_and(|a| a == mermaid::WORKER_ARG) {
        mermaid::run_worker();
        return;
    }
    STARTED.get_or_init(std::time::Instant::now);
    log_panics();
    // Sealing stored copies (DPAPI on Windows) is checked off the main
    // thread, before the first snapshot needs it.
    np_core::vault::warm();
    let files: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let requests: OpenRequests = Arc::default();

    let app = gpui_kit::application().with_assets(file_icons::AppAssets);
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
        cx.set_menus(actions::menus(cfg!(not(target_os = "macos"))));
        if custom_titlebar() {
            // The in-window menu bar (gpui_kit's AppMenuBar) reads these.
            gpui_kit::component::GlobalState::global_mut(cx)
                .set_app_menus(actions::menus(true).into_iter().map(Menu::owned).collect());
        }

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
        // Benchmark runs (NOTEPADPRO_STARTUP_PROBE) never take focus, so the
        // person at the computer can keep typing elsewhere while they run.
        // The window floats as a non-activating panel: a window behind
        // another is not drawn by macOS, and the probe needs frames.
        let probe = std::env::var_os("NOTEPADPRO_STARTUP_PROBE").is_some();
        if probe {
            // Never take the keyboard from the person at the computer: an
            // accessory app (no Dock icon, no menu bar) that hands activation
            // back at once. gpui makes the app a regular one when launching
            // finishes, which macOS may activate, and a key window of an
            // active app receives the typing.
            cx.set_activation_policy(ActivationPolicy::Accessory);
            deactivate_app();
            // macOS may activate a newly launched app a moment later: hand it
            // back again whenever that happens, for as long as the probe runs.
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
                    cx.update(|_| deactivate_app());
                }
            })
            .detach();
        } else {
            cx.activate(true);
        }

        let window_size = size(px(1280.), px(820.));
        // Benchmark windows sit almost entirely off-screen at the bottom right (a small
        // corner shows): still visible to macOS, so they draw as usual at full size, but
        // nothing covers the person's own windows.
        let bounds = match cx.primary_display().filter(|_| probe) {
            Some(display) => {
                let screen = display.bounds();
                Bounds::new(
                    point(
                        screen.origin.x + screen.size.width - px(240.),
                        screen.origin.y + screen.size.height - px(160.),
                    ),
                    window_size,
                )
            }
            None => Bounds::centered(None, window_size, cx),
        };
        let options = WindowOptions {
            focus: !probe,
            kind: if probe {
                gpui_kit::WindowKind::PopUp
            } else {
                gpui_kit::WindowKind::Normal
            },
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(640.), px(400.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Sightframe".into()),
                appears_transparent: own_titlebar(),
                // In the middle of our bar (38 px on macOS, 34 elsewhere).
                traffic_light_position: own_titlebar()
                    .then(|| if custom_titlebar() { point(px(9.), px(9.)) } else { point(px(13.), px(12.)) }),
            }),
            // Our title bar moves the window itself (gpui_kit's TitleBar).
            app_owns_titlebar_drag: own_titlebar(),
            ..Default::default()
        };
        let files = files.clone();
        let requests = requests.clone();
        let (handle, workspace) = gpui_kit::open_window(options, cx, move |window, cx| {
            if probe {
                click_through(window);
            }
            let view = cx.new(|cx| Workspace::new(window, requests, cx));
            view.update(cx, |ws, cx| {
                // The tabs open last time come back (hot exit); files given
                // on the command line open beside them.
                let restored = ws.restore_session(window, cx);
                if ws.session.store.is_some() {
                    session::register_restart();
                }
                session::seal_stored_copies();
                if let Some(why) = np_core::vault::user().unavailable() {
                    ws.notify_info(format!("History and unsaved drafts are stored unsealed for now: {why}."), window, cx);
                }
                // Folders go to the sidebar; with no file to show, start on
                // an empty tab (the welcome screen).
                if restored == 0 && !files.iter().any(|f| f.is_file()) {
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

/// Benchmark windows let every click and drag through to whatever is underneath, so they
/// can never become the key window and catch the person's typing (a floating panel
/// otherwise becomes key when clicked).
#[cfg(target_os = "macos")]
fn click_through(window: &Window) {
    use objc2::runtime::{AnyObject, Bool};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return;
    };
    let view = appkit.ns_view.as_ptr().cast::<AnyObject>();
    // SAFETY: `view` is the live NSView of this window; `window` and
    // `setIgnoresMouseEvents:` are plain AppKit messages on the main thread.
    unsafe {
        let native: *mut AnyObject = objc2::msg_send![view, window];
        if !native.is_null() {
            let _: () = objc2::msg_send![native, setIgnoresMouseEvents: Bool::YES];
            // A panel that only becomes key when a click needs the keyboard:
            // with every click passing through, never.
            let is_panel: Bool = objc2::msg_send![native, isKindOfClass: objc2::class!(NSPanel)];
            if is_panel.as_bool() {
                let _: () = objc2::msg_send![native, setBecomesKeyOnlyIfNeeded: Bool::YES];
            }
            let _: () = objc2::msg_send![native, resignKeyWindow];
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn click_through(_window: &Window) {}

/// Hand activation back to the app the person was using (probe runs).
#[cfg(target_os = "macos")]
fn deactivate_app() {
    use objc2::runtime::{AnyObject, Bool};
    // SAFETY: plain AppKit messages to the shared application, main thread.
    unsafe {
        let app: *mut AnyObject = objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
        if app.is_null() {
            return;
        }
        let active: Bool = objc2::msg_send![app, isActive];
        if active.as_bool() {
            let _: () = objc2::msg_send![app, deactivate];
        }
        let key: *mut AnyObject = objc2::msg_send![app, keyWindow];
        if !key.is_null() {
            let _: () = objc2::msg_send![key, resignKeyWindow];
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn deactivate_app() {}

/// Probe output: whether this app is the active one and its window the key
/// window (either would mean it could receive the person's typing).
#[cfg(target_os = "macos")]
pub fn keyboard_state(window: &Window) -> String {
    use objc2::runtime::{AnyObject, Bool};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    // SAFETY: AppKit queries on the main thread; the view is this window's.
    unsafe {
        let app: *mut AnyObject = objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
        let active: Bool = objc2::msg_send![app, isActive];
        let mut key = false;
        if let Ok(h) = HasWindowHandle::window_handle(window)
            && let RawWindowHandle::AppKit(appkit) = h.as_raw()
        {
            let view = appkit.ns_view.as_ptr().cast::<AnyObject>();
            let native: *mut AnyObject = objc2::msg_send![view, window];
            if !native.is_null() {
                let k: Bool = objc2::msg_send![native, isKeyWindow];
                key = k.as_bool();
            }
        }
        format!("app_active={} window_key={key}", active.as_bool())
    }
}

#[cfg(not(target_os = "macos"))]
pub fn keyboard_state(_window: &Window) -> String {
    String::new()
}

