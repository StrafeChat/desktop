//! The native shell around the Strafe web client.
//!
//! Everything that makes the desktop app more than a browser tab lives here: one window
//! with its own title bar (the frontend draws it; this side only has to allow dragging and
//! the three buttons), a tray icon so closing the window can mean "keep running", the
//! start-up preferences, a small file where the frontend keeps the accounts it can switch
//! between, the "Playing Strafe" activity on Discord (see discord.rs), and recognising the game
//! the person is playing so Strafe can show it (see games/, off until they turn it on). The
//! frontend talks to all of it through the commands at the bottom.

use std::{
    fs,
    io::Write,
    path::PathBuf,
    sync::Mutex,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tauri::{
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager, WindowEvent,
};

mod discord;
mod games;
mod music;
mod screen_capture;
mod shortcuts;
mod sso;

use discord::{Discord, Presence};

const MAIN_WINDOW: &str = "main";
const ACCOUNTS_FILE: &str = "accounts.json";
const PREFS_FILE: &str = "prefs.json";
/// Left in the config dir by `desktop_wipe_webview_storage`; honoured (and removed) at the
/// next start, before the webview exists. Holds the origin directory to wipe.
const WIPE_MARKER: &str = "wipe-indexeddb";

/// Start-up and window behaviour the person chose in Settings -> Desktop. Kept on disk
/// (and in memory, for the close handler) on this side because the window-close event
/// and the `--minimized` launch both happen before the frontend is up.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Prefs {
    /// Closing the window hides it to the tray instead of quitting - what Discord does,
    /// so a closed window still rings for calls and shows notifications.
    pub close_to_tray: bool,
    /// When launched at login (the autostart plugin passes `--minimized`), start hidden in
    /// the tray rather than opening the window.
    pub start_minimized: bool,
    /// Show "Playing Strafe" on the person's Discord profile while the window is open.
    pub discord_presence: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            start_minimized: true,
            discord_presence: true,
        }
    }
}

struct PrefsState(Mutex<Prefs>);

/// Whether the frontend has asked for the window yet. The window is created hidden and
/// shown on the frontend's first paint (no white flash while the webview loads), with a
/// fallback timer so a frontend that never loads still leaves something to look at.
struct Shown(Mutex<bool>);

fn config_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

fn read_json(path: &PathBuf) -> Option<serde_json::Value> {
    let raw = fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// Write-then-rename so a crash mid-write never leaves a half file, and owner-only on
/// Unix because the accounts file holds session tokens.
fn write_json(path: &PathBuf, value: &serde_json::Value) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    {
        let mut f = fs::File::create(&tmp).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
        }
        let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
        f.write_all(&bytes).map_err(|e| e.to_string())?;
        f.sync_all().map_err(|e| e.to_string())?;
    }
    fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn load_prefs(app: &AppHandle) -> Prefs {
    config_dir(app)
        .ok()
        .and_then(|d| read_json(&d.join(PREFS_FILE)))
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

pub(crate) fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(MAIN_WINDOW) {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    set_discord_visible(app, true);
}

/// Tell the presence thread whether the window is on screen (`try_state`: the thread is
/// started in setup, and the 8 s fallback or a second launch could in theory race it).
fn set_discord_visible(app: &AppHandle, visible: bool) {
    if let Some(d) = app.try_state::<Discord>() {
        d.set_visible(visible);
    }
}

fn reveal_main_once(app: &AppHandle) {
    let state = app.state::<Shown>();
    let mut shown = state.0.lock().unwrap();
    if *shown {
        return;
    }
    *shown = true;
    show_main(app);
}

// ---- commands ----------------------------------------------------------------------------

/// The accounts the frontend can switch between, as it stored them. The shape is the
/// frontend's business (see src/desktop/accounts.ts); this side only keeps the bytes.
#[tauri::command]
fn desktop_accounts_load(app: AppHandle) -> Result<serde_json::Value, String> {
    let dir = config_dir(&app)?;
    Ok(read_json(&dir.join(ACCOUNTS_FILE)).unwrap_or(serde_json::Value::Null))
}

#[tauri::command]
fn desktop_accounts_save(app: AppHandle, value: serde_json::Value) -> Result<(), String> {
    let dir = config_dir(&app)?;
    write_json(&dir.join(ACCOUNTS_FILE), &value)?;
    // Game sharing is per account: switching accounts switches it.
    if let Some(games) = app.try_state::<games::Games>() {
        games.accounts_saved(&value);
    }
    if let Some(music) = app.try_state::<music::Music>() {
        music.accounts_saved(&value);
    }
    Ok(())
}

#[tauri::command]
fn desktop_prefs_load(state: tauri::State<'_, PrefsState>) -> Prefs {
    state.0.lock().unwrap().clone()
}

#[tauri::command]
fn desktop_prefs_save(app: AppHandle, state: tauri::State<'_, PrefsState>, prefs: Prefs) -> Result<(), String> {
    let dir = config_dir(&app)?;
    write_json(&dir.join(PREFS_FILE), &serde_json::to_value(&prefs).map_err(|e| e.to_string())?)?;
    let was = std::mem::replace(&mut *state.0.lock().unwrap(), prefs.clone());
    if was.discord_presence != prefs.discord_presence {
        if let Some(d) = app.try_state::<Discord>() {
            d.set_enabled(prefs.discord_presence);
        }
    }
    Ok(())
}

/// What Discord should show under "Playing Strafe" right now (the frontend knows whether
/// the person is in a call; this side only knows whether the window is open). Only the main
/// window's say counts, as in the Electron shell: a popup (an OAuth consent page, say) runs
/// the whole frontend too, with no call of its own, and opening one mid-call would otherwise
/// wipe "In a voice call" from Discord until the call changed.
#[tauri::command]
fn desktop_discord_presence_set(window: tauri::WebviewWindow, discord: tauri::State<'_, Discord>, presence: Presence) {
    if window.label() != MAIN_WINDOW {
        return;
    }
    discord.set_presence(presence);
}

/// Whether this build carries a Discord application ID at all, so Settings can say when the
/// toggle cannot do anything.
#[tauri::command]
fn desktop_discord_presence_available() -> bool {
    Discord::configured()
}

/// The frontend has painted: show the window, unless this launch was asked to stay in
/// the tray.
#[tauri::command]
fn desktop_ready(app: AppHandle, state: tauri::State<'_, PrefsState>) {
    let minimized_launch = std::env::args().any(|a| a == "--minimized");
    if minimized_launch && state.0.lock().unwrap().start_minimized {
        // Mark it shown so the fallback timer does not pop the window up later either.
        *app.state::<Shown>().0.lock().unwrap() = true;
        return;
    }
    reveal_main_once(&app);
}

/// Bring the window back (from the tray, or a notification).
#[tauri::command]
fn desktop_show(app: AppHandle) {
    show_main(&app);
}

/// The webview's IndexedDB for the app origin is unusable - typically written by a newer
/// WebKitGTK than the one this build bundles (the IndexedDB files carry a metadata version
/// an older engine rejects; the E2EE engine's store is what notices) - and WebKit's database
/// server crashes on it, which takes `indexedDB.deleteDatabase` down with it. So the wipe
/// happens from here: leave a marker and relaunch; the next start removes the directory
/// before the webview opens (see wipe_webview_storage_if_asked). Linux only, where the
/// engine is bundled and the layout is known; elsewhere the frontend's own deletion works.
#[cfg(target_os = "linux")]
#[tauri::command]
fn desktop_wipe_webview_storage(app: AppHandle) -> Result<(), String> {
    let dir = config_dir(&app)?;
    fs::write(dir.join(WIPE_MARKER), b"tauri_localhost_0\n").map_err(|e| e.to_string())?;
    app.restart()
}

/// Nothing at start-up would honour the marker on WebView2 or WKWebView, so writing it and
/// restarting would come straight back to the same unreadable store - and the page, asking
/// again, would revoke yet another freshly made device each round. Refuse instead, so a call
/// that should have gone to the page's own deletion fails where it can be seen.
#[cfg(not(target_os = "linux"))]
#[tauri::command]
fn desktop_wipe_webview_storage() -> Result<(), String> {
    Err("the shell cannot wipe the webview's storage on this platform; delete it from the page".into())
}

/// Honour a wipe marker left by `desktop_wipe_webview_storage`. Runs before the Tauri app is
/// built, so the paths are computed the way Tauri does (`dirs` + identifier) rather than
/// asked of it; WebKitGTK keeps IndexedDB under `<data dir>/databases/indexeddb/v1/<origin>`.
#[cfg(target_os = "linux")]
fn wipe_webview_storage_if_asked(identifier: &str) {
    let (Some(config), Some(data)) = (dirs::config_dir(), dirs::data_dir()) else {
        return;
    };
    let marker = config.join(identifier).join(WIPE_MARKER);
    let Ok(origin) = fs::read_to_string(&marker) else {
        return;
    };
    let origin = origin.trim();
    let _ = fs::remove_file(&marker);
    // A plain directory name only - never a path component that could climb out.
    if origin.is_empty() || !origin.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        eprintln!("ignoring wipe marker with an odd origin: {origin:?}");
        return;
    }
    let target = data.join(identifier).join("databases").join("indexeddb").join("v1").join(origin);
    match fs::remove_dir_all(&target) {
        Ok(()) => eprintln!("wiped webview IndexedDB at {}", target.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!("could not wipe webview IndexedDB at {}: {e}", target.display()),
    }
}

/// Nothing is wiped here, but 1.4.0 and earlier wrote the marker on these platforms too and then
/// ignored it. Drop any it left, so it cannot fire long after the fact should this side ever
/// learn to wipe - taking that account's E2EE keys with it.
#[cfg(not(target_os = "linux"))]
fn wipe_webview_storage_if_asked(identifier: &str) {
    if let Some(config) = dirs::config_dir() {
        let _ = fs::remove_file(config.join(identifier).join(WIPE_MARKER));
    }
}

// ---- app -----------------------------------------------------------------------------------

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Open Strafe", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit Strafe", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &PredefinedMenuItem::separator(app)?, &quit])?;
    let mut tray = TrayIconBuilder::with_id("main")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .tooltip("Strafe")
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => show_main(app),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// WebKitGTK has WebRTC and getUserMedia off by default, which would leave the Linux app
/// unable to join a voice room or share a screen. Chromium (Windows) and WebKit on macOS
/// need nothing.
///
/// It also asks the embedder before every `getUserMedia`, and a request nobody answers is a
/// denial - which is what made the microphone unavailable in a call even once WebRTC itself
/// worked. The answer here is yes for the app's own pages: the person already chose to join
/// a call, and the operating system still has the final say (PipeWire or PulseAudio, and the
/// desktop portal for screen sharing). Device-info requests - what `enumerateDevices` needs
/// to return real labels for the device pickers - are granted on the same basis. Nothing
/// else is: a geolocation or notification request from inside the page gets the default
/// refusal.
#[cfg(target_os = "linux")]
fn enable_media(app: &AppHandle) {
    use webkit2gtk::{
        DeviceInfoPermissionRequest, PermissionRequestExt, SettingsExt, UserMediaPermissionRequest,
        WebViewExt,
    };
    if let Some(w) = app.get_webview_window(MAIN_WINDOW) {
        let _ = w.with_webview(|webview| {
            let wv = webview.inner();
            if let Some(settings) = WebViewExt::settings(&wv) {
                settings.set_enable_webrtc(true);
                settings.set_enable_media_stream(true);
                settings.set_enable_media_capabilities(true);
            }
            wv.connect_permission_request(|_, request| {
                use webkit2gtk::glib::object::Cast;
                let media = request.downcast_ref::<UserMediaPermissionRequest>().is_some();
                let devices = request.downcast_ref::<DeviceInfoPermissionRequest>().is_some();
                if media || devices {
                    request.allow();
                    return true;
                }
                false
            });
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn enable_media(_app: &AppHandle) {}

/// The windows have `dragDropEnabled` off (tauri.conf.json): Tauri's own drop handler takes
/// every file drop for itself - on Windows it even tells WebView2 to refuse them - so with it
/// on, a file dragged onto the composer never reached the page and drag-to-attach did nothing.
/// The engine handles drops now, and when a file lands somewhere the page does not take it,
/// the engine opens it: the window would navigate to `file:///...` in place of the app, with no
/// title bar to get back by (the frontend draws that). The app never has a reason to show a
/// local file, so that navigation is refused; every other navigation is left as it was.
fn refuse_file_navigation<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("strafe-no-file-navigation")
        .on_navigation(|_webview, url| url.scheme() != "file")
        .build()
}

pub fn run() {
    let context = tauri::generate_context!();
    wipe_webview_storage_if_asked(&context.config().identifier);

    let builder = tauri::Builder::default();

    // A second launch (double-clicking the icon while it sits in the tray) must raise the
    // running window, not open a second one with its own gateway session. Registered first,
    // as the plugin requires.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| show_main(app)));

    let builder = builder
        .plugin(
            tauri_plugin_window_state::Builder::default()
                // Visibility is ours: the window starts hidden and is shown on first paint
                // (or kept in the tray for a `--minimized` launch).
                .with_state_flags(tauri_plugin_window_state::StateFlags::all() & !tauri_plugin_window_state::StateFlags::VISIBLE)
                .build(),
        )
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_process::init())
        .plugin(refuse_file_navigation());

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let builder = builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ));

    #[cfg(target_os = "macos")]
    let builder = builder.plugin(tauri_plugin_global_shortcut::Builder::new().build());

    builder
        .manage(PrefsState(Mutex::new(Prefs::default())))
        .manage(Shown(Mutex::new(false)))
        .manage(shortcuts::Shortcuts::default())
        .manage(sso::SsoLoopback::default())
        .manage(screen_capture::ScreenCapture::default())
        .invoke_handler(tauri::generate_handler![
            desktop_accounts_load,
            desktop_accounts_save,
            desktop_prefs_load,
            desktop_prefs_save,
            desktop_ready,
            desktop_show,
            desktop_discord_presence_set,
            desktop_discord_presence_available,
            desktop_wipe_webview_storage,
            games::games_get_state,
            games::games_set_share,
            games::games_set_hidden,
            games::games_rename,
            games::games_running_programs,
            games::games_add,
            games::games_remove,
            music::music_get_state,
            music::music_set_share,
            shortcuts::shortcuts_info,
            shortcuts::shortcuts_set,
            sso::sso_listen,
            sso::sso_wait,
            sso::sso_cancel,
            screen_capture::screen_capture_sources,
            screen_capture::screen_capture_start,
            screen_capture::screen_capture_stop,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            let prefs = load_prefs(&handle);
            // The window starts hidden, so the thread hears `visible` from show_main later.
            app.manage(Discord::start(prefs.discord_presence));
            // Game activity: looks at nothing until sharing is on for the signed-in account.
            app.manage(games::start(&handle));
            // Listening activity: the same, for the song playing now.
            app.manage(music::start(&handle));
            *app.state::<PrefsState>().0.lock().unwrap() = prefs;
            build_tray(&handle)?;
            enable_media(&handle);
            // If the frontend never calls desktop_ready (dev server down, a broken build),
            // show the window anyway so the failure is visible instead of a silent process.
            let fallback = handle.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(8));
                reveal_main_once(&fallback);
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.label() != MAIN_WINDOW {
                    return;
                }
                let close_to_tray = window.app_handle().state::<PrefsState>().0.lock().unwrap().close_to_tray;
                if close_to_tray {
                    api.prevent_close();
                    let _ = window.hide();
                    set_discord_visible(window.app_handle(), false);
                }
            }
        })
        .build(context)
        .expect("error while building Strafe")
        .run(|app, event| {
            // On macOS, clicking Strafe in the Dock or opening it again from Finder or Launchpad
            // starts no second process (so the single-instance callback above never runs); the
            // running one is asked to reopen instead. With the window closed to the tray, or a
            // `--minimized` launch, that has to bring the window back or the click does nothing.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = event {
                show_main(app);
            }
            // On the way out, stop looking for games (as the Electron shell does on will-quit).
            if let tauri::RunEvent::Exit = event {
                if let Some(games) = app.try_state::<games::Games>() {
                    games.stop();
                }
                if let Some(music) = app.try_state::<music::Music>() {
                    music.stop();
                }
            }
        });
}
