//! The shell and its supervisor. The window is the frontend bundle; everything
//! that touches a process lives in `runtime`.

mod api;
mod backup;
mod firewall;
mod import;
mod layout;
mod library;
mod logs;
mod probe;
mod qr;
mod runtime;
mod settings;
mod watch;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, RunEvent, State, WindowEvent};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_updater::UpdaterExt;

use layout::Layout;
use runtime::{Runtime, StatusView};
use settings::Settings;

struct Shared {
    settings: Mutex<Settings>,
    runtime: Mutex<Runtime>,
    progress: Mutex<import::ImportProgress>,
    watch: Mutex<watch::Watch>,
    config_dir: PathBuf,
    /// Cached because the phone card polls every second and every check is a
    /// `netsh` process. Refreshed at startup and whenever the rule changes.
    firewall: Mutex<bool>,
    /// The last status built. Starting up can hold the runtime for a while
    /// (database setup), and the window must not freeze waiting for it.
    last_view: Mutex<Option<StatusView>>,
}

fn snapshot(shared: &Shared, message: Option<String>) -> StatusView {
    let settings = shared.settings.lock().expect("settings lock").clone();
    let cached = shared.last_view.lock().expect("view lock").clone();
    let runtime = match (shared.runtime.try_lock(), cached) {
        (Ok(runtime), _) => runtime,
        (Err(_), Some(mut view)) => {
            view.message = message;
            return view;
        }
        (Err(_), None) => shared.runtime.lock().expect("runtime lock"),
    };
    let layout = Layout::new(Path::new(&settings.library_folder));
    let mut view = runtime.view(&settings, &layout, message);
    view.firewall = *shared.firewall.lock().expect("firewall lock");
    *shared.last_view.lock().expect("view lock") = Some(view.clone());
    view
}

#[tauri::command(async)]
fn runtime_status(state: State<'_, Arc<Shared>>) -> StatusView {
    snapshot(&state, None)
}

#[tauri::command(async)]
fn runtime_start(state: State<'_, Arc<Shared>>) -> StatusView {
    state.runtime.lock().expect("runtime lock").start();
    snapshot(&state, None)
}

#[tauri::command(async)]
fn runtime_stop(state: State<'_, Arc<Shared>>) -> StatusView {
    state.runtime.lock().expect("runtime lock").stop();
    snapshot(&state, Some("Stopped.".into()))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ServerSetup {
    initialised: bool,
}

/// Whether this fresh installation already has its admin account. Polled by the
/// first-run screen, which is the only thing standing between a new user and the
/// hub.
#[tauri::command(async)]
fn server_setup(state: State<'_, Arc<Shared>>) -> Result<ServerSetup, String> {
    let port = state.settings.lock().expect("settings lock").server_port;
    let response = api::request(port, "GET", "/api/server/config", None)
        .map_err(|error| format!("The local server did not answer: {error}"))?;
    if response.status != 200 {
        return Err(api_message(&response));
    }
    let json: serde_json::Value = serde_json::from_str(&response.body)
        .map_err(|error| format!("Unexpected answer from the server: {error}"))?;
    Ok(ServerSetup {
        initialised: json["isInitialized"].as_bool().unwrap_or(false),
    })
}

/// Create the first admin. Immich only accepts this while `isInitialized` is
/// false, so the command is safe to expose: a second call is refused by the
/// server itself.
#[tauri::command(async)]
fn create_admin(
    name: String,
    email: String,
    password: String,
    state: State<'_, Arc<Shared>>,
) -> Result<(), String> {
    let port = state.settings.lock().expect("settings lock").server_port;
    let payload = serde_json::json!({
        "name": name.trim(),
        "email": email.trim(),
        "password": password,
    })
    .to_string();

    let response = api::request(port, "POST", "/api/auth/admin-sign-up", Some(&payload))
        .map_err(|error| format!("The local server did not answer: {error}"))?;

    if !matches!(response.status, 200 | 201) {
        return Err(api_message(&response));
    }

    // The account exists from here on; everything below is best effort.
    if let Some(secret) = create_api_key(port, &payload, &response.body) {
        let mut settings = state.settings.lock().expect("settings lock");
        settings.api_key = secret;
        let _ = settings.save(&state.config_dir);
    }

    Ok(())
}

/// Swap a session for an API key the importer can keep using.
///
/// The sign-up response normally carries the token, but a login with the same
/// credentials is just as good and re-checks the account, so it is tried second.
fn create_api_key(port: u16, credentials: &str, sign_up_body: &str) -> Option<String> {
    let token = serde_json::from_str::<serde_json::Value>(sign_up_body)
        .ok()
        .and_then(|json| json["accessToken"].as_str().map(str::to_string))
        .or_else(|| {
            let login = api::request(port, "POST", "/api/auth/login", Some(credentials)).ok()?;
            let json: serde_json::Value = serde_json::from_str(&login.body).ok()?;
            json["accessToken"].as_str().map(str::to_string)
        })?;

    let auth = format!("Bearer {token}");
    // The next call can land while the server still has "not initialised" cached
    // from a moment ago, so give it a few tries before giving up.
    for attempt in 0..8 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        let Ok(created) = api::request_with(
            port,
            "POST",
            "/api/api-keys",
            // `permissions` is required; "all" keeps the key working for any
            // future import path without a migration.
            Some(r#"{"name":"Immich Desktop","permissions":["all"]}"#),
            &[("Authorization", &auth)],
        ) else {
            continue;
        };
        if let Ok(key) = serde_json::from_str::<serde_json::Value>(&created.body) {
            if let Some(secret) = key["secret"].as_str() {
                return Some(secret.to_string());
            }
        }
        eprintln!(
            "api key attempt {attempt} failed: {} {}",
            created.status,
            created.body.trim()
        );
    }
    None
}

#[tauri::command]
fn set_api_key(key: String, state: State<'_, Arc<Shared>>) -> Result<StatusView, String> {
    {
        let mut settings = state.settings.lock().expect("settings lock");
        settings.api_key = key.trim().to_string();
        settings
            .save(&state.config_dir)
            .map_err(|error| format!("Could not save settings: {error}"))?;
    }
    Ok(snapshot(&state, Some("API key saved.".into())))
}

#[tauri::command]
fn import_status(state: State<'_, Arc<Shared>>) -> import::ImportProgress {
    state.progress.lock().expect("progress lock").clone()
}

/// Drop handler and folder picker both land here. The upload runs on its own
/// thread so the window never blocks on a folder of raw files.
#[tauri::command]
fn import_paths(
    paths: Vec<String>,
    state: State<'_, Arc<Shared>>,
) -> Result<import::ImportProgress, String> {
    let shared = state.inner().clone();
    {
        let progress = shared.progress.lock().expect("progress lock");
        if progress.running {
            return Err("An import is already running.".into());
        }
    }

    let settings = shared.settings.lock().expect("settings lock").clone();
    if settings.api_key.is_empty() {
        return Err("No API key yet — create one in the library under Settings → API Keys.".into());
    }

    let files = import::collect(&paths, &Layout::own_media(Path::new(&settings.library_folder)));
    if files.is_empty() {
        return Err("No photos or videos found there.".into());
    }

    let total = files.len();
    {
        let mut progress = shared.progress.lock().expect("progress lock");
        *progress = import::ImportProgress {
            running: true,
            total,
            ..Default::default()
        };
    }

    std::thread::spawn(move || {
        for file in files {
            {
                let mut progress = shared.progress.lock().expect("progress lock");
                progress.current = file
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default()
                    .to_string();
            }

            let outcome = import::upload(settings.server_port, &settings.api_key, &file);

            let mut progress = shared.progress.lock().expect("progress lock");
            progress.done += 1;
            match outcome {
                Ok(import::Outcome::Created) => progress.imported += 1,
                Ok(import::Outcome::Duplicate) => progress.duplicates += 1,
                Err(error) => {
                    progress.failed += 1;
                    progress.last_error = Some(error);
                }
            }
            if progress.done >= progress.total {
                progress.running = false;
                progress.current.clear();
            }
        }
    });

    Ok(import_status(state))
}

/// Whether the server answers only this machine or the whole local network.
/// The listening address is fixed when the server starts, so a change restarts
/// it — a phone cannot reach a socket bound to loopback, however right the
/// address on the hub looks.
#[tauri::command(async)]
fn set_allow_phones(enabled: bool, state: State<'_, Arc<Shared>>) -> Result<StatusView, String> {
    let changed = {
        let mut settings = state.settings.lock().expect("settings lock");
        if settings.allow_phones == enabled {
            false
        } else {
            settings.allow_phones = enabled;
            settings
                .save(&state.config_dir)
                .map_err(|error| format!("Could not save settings: {error}"))?;
            true
        }
    };

    if changed {
        state.runtime.lock().expect("runtime lock").restart_server();
    }

    // Turning the switch on is also the moment the phone starts depending on the
    // firewall, so that is when Windows is asked — not on a schedule.
    if enabled {
        let program = runtime::server_program(&state.settings.lock().expect("settings lock"));
        let allowed = firewall::install(&program);
        *state.firewall.lock().expect("firewall lock") = allowed;
    }

    Ok(snapshot(
        &state,
        Some(if enabled {
            "Phones on this network can connect.".into()
        } else {
            "Only this computer can connect.".into()
        }),
    ))
}

/// Ask Windows for the inbound rule the phone needs. This is the only part of
/// phone access that needs administrator rights, and it is why the switch can be
/// on while the phone still cannot reach anything.
#[tauri::command(async)]
fn allow_firewall(state: State<'_, Arc<Shared>>) -> Result<StatusView, String> {
    let program = runtime::server_program(&state.settings.lock().expect("settings lock"));
    let allowed = firewall::install(&program);
    *state.firewall.lock().expect("firewall lock") = allowed;

    Ok(snapshot(
        &state,
        Some(if allowed {
            "Windows now allows this app on private networks. If your phone cannot connect, set this network to Private in Windows.".into()
        } else {
            "Windows did not allow the app. The firewall prompt has to be accepted for phones to connect."
                .into()
        }),
    ))
}

/// The phone card's code, drawn from the address the app is already showing.
#[tauri::command]
fn phone_qr(url: String) -> Result<String, String> {
    qr::svg(&url)
}

#[tauri::command]
fn watch_status(state: State<'_, Arc<Shared>>) -> watch::WatchView {
    state.watch.lock().expect("watch lock").view()
}

/// Point the watcher at a folder, or pass an empty path to stop watching. The
/// folder is checked here rather than in the UI so a stored path is always one
/// that exists.
#[tauri::command]
fn set_watch_folder(
    path: String,
    state: State<'_, Arc<Shared>>,
) -> Result<watch::WatchView, String> {
    let chosen = path.trim();
    let folder = if chosen.is_empty() {
        String::new()
    } else {
        let folder = PathBuf::from(chosen);
        if !folder.is_dir() {
            return Err("That folder is not there any more.".into());
        }
        let library = PathBuf::from(&state.settings.lock().expect("settings lock").library_folder);
        // Only the app's own media folder is off limits: everything in it is
        // already stored, so watching it would re-upload every original. An
        // older Immich upload location inside the library folder is fine.
        if folder.starts_with(Layout::own_media(&library)) {
            return Err("Pick a folder outside the library's own media folder.".into());
        }
        folder.to_string_lossy().into_owned()
    };

    {
        let mut settings = state.settings.lock().expect("settings lock");
        settings.watch_folder = folder.clone();
        settings
            .save(&state.config_dir)
            .map_err(|error| format!("Could not save settings: {error}"))?;
    }

    let mut watch = state.watch.lock().expect("watch lock");
    watch.sync(&folder);
    Ok(watch.view())
}

/// The tail of a service's log file. `source` is `all`, `server` or `database`.
#[tauri::command]
fn logs_read(
    source: String,
    limit: Option<usize>,
    state: State<'_, Arc<Shared>>,
) -> Result<logs::LogView, String> {
    let folder = state.settings.lock().expect("settings lock").library_folder.clone();
    logs::read(&Layout::new(Path::new(&folder)), &source, limit)
}

/// Measured from the folder itself, so the Storage screen reports what is there
/// instead of a fixed number. The walk runs off the UI thread: a library with a
/// hundred thousand originals takes long enough to notice.
#[tauri::command]
async fn library_usage(state: State<'_, Arc<Shared>>) -> Result<library::Usage, String> {
    let folder = state.settings.lock().expect("settings lock").library_folder.clone();
    tauri::async_runtime::spawn_blocking(move || library::usage(Path::new(&folder)))
        .await
        .map_err(|error| format!("Could not measure the library: {error}"))
}

/// Immich answers validation failures with `{"message": ["..."]}`; a bare
/// string and an unparseable body are both possible, so fall back to the text.
fn api_message(response: &api::Response) -> String {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(&response.body) else {
        let text = response.body.trim();
        return if text.is_empty() {
            format!("The server answered {}", response.status)
        } else {
            text.to_string()
        };
    };
    match &json["message"] {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) => {
            let joined: Vec<&str> = items.iter().filter_map(|item| item.as_str()).collect();
            if joined.is_empty() {
                format!("The server answered {}", response.status)
            } else {
                joined.join("\n")
            }
        }
        _ => format!("The server answered {}", response.status),
    }
}

/// The library is Immich's own web app, opened in this window.
///
/// It has to be the same top-level page, not a frame and not a second window:
/// Immich's session cookies are `SameSite=Lax`, so a cross-site frame is treated
/// as third-party and never finishes a login, and a remote-URL window renders
/// blank on WebView2. Navigating here keeps the origin first-party, which is
/// what makes the account persist.
#[tauri::command]
fn open_library(app: tauri::AppHandle, state: State<'_, Arc<Shared>>) -> Result<(), String> {
    let port = state.settings.lock().expect("settings lock").server_port;
    let url = tauri::Url::parse(&format!("http://127.0.0.1:{port}/"))
        .map_err(|error| format!("Could not build the library address: {error}"))?;
    let window = app
        .get_webview_window("main")
        .ok_or("The main window is gone.")?;

    // Where the hub lives, captured before leaving it: the chip navigates back to
    // this address, because history belongs to whichever app is loaded.
    let hub = window.url().map(|current| hub_target(&current)).unwrap_or_default();

    window
        .navigate(url)
        .map_err(|error| format!("Could not open the library: {error}"))?;

    // The chip has to outlive the navigation that is still loading, so it is
    // re-applied for a few seconds; the script itself is idempotent.
    let script = BACK_CHIP.replace("__HUB__", &hub);
    let webview = window.clone();
    std::thread::spawn(move || {
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(400));
            let _ = webview.eval(&script);
        }
    });

    Ok(())
}

/// Whether a page this window loaded is the library rather than the hub.
///
/// The hub is `tauri://localhost` on a Mac and `http://tauri.localhost` on
/// Windows; the library is always the loopback server, on whatever port the
/// settings chose. Only the host is compared, so a route inside Immich (a shared
/// album, say) counts as the library too.
fn is_library_page(url: &tauri::Url) -> bool {
    url.host_str() == Some("127.0.0.1")
}

/// The address the back chip returns to, given whatever URL the hub is showing.
///
/// A whole URL, never an origin. The hub is served over `tauri://localhost` on
/// macOS, which is not a special scheme, so the URL standard gives it an *opaque*
/// origin that serialises as the string `null`. Navigating to that resolves
/// against the Immich page that is loaded at the time and asks the server for
/// `/null`, which answers "Not found: /null - 404": a dead end, not the hub.
fn hub_target(current: &tauri::Url) -> String {
    let mut address = current.clone();
    address.set_query(None);
    address.set_fragment(None);
    let text = address.to_string();
    if text.is_empty() || text == "null" {
        String::new()
    } else {
        text
    }
}

/// Injected into every page this window loads; it draws nothing until the page is
/// the local server, where our own chrome no longer exists and the only way back
/// to the hub is history.
const BACK_CHIP: &str = r#"
(() => {
  const HUB = '__HUB__';
  if (!HUB || HUB === 'null') return;
  if (location.href.startsWith(HUB)) return;
  if (document.getElementById('hbd-back')) return;
  const chip = document.createElement('button');
  chip.id = 'hbd-back';
  chip.type = 'button';
  chip.textContent = '\u2190 Back to hub';
  chip.style.cssText = [
    'position:fixed','z-index:2147483647','bottom:14px','left:50%',
    'transform:translateX(-50%)',
    'padding:7px 12px','border-radius:999px','border:0','cursor:pointer',
    'font:500 12px/1 system-ui,sans-serif','color:#f4f2ff',
    'background:rgba(24,20,40,.82)','backdrop-filter:blur(10px)',
    'box-shadow:0 6px 20px rgba(0,0,0,.45),inset 0 0 0 1px rgba(255,255,255,.16)',
  ].join(';');
  chip.addEventListener('click', () => {
    try {
      location.href = HUB;
    } catch {
      location.replace(HUB);
    }
    // A WebKit build may refuse to leave an http page for a custom scheme without
    // raising anything. If that happened we are still on the server a moment
    // later, and the hub is the entry behind it in this window's history.
    setTimeout(() => { if (location.href.startsWith('http')) history.back(); }, 700);
  });
  const mount = () => document.body && document.body.appendChild(chip);
  document.body ? mount() : addEventListener('DOMContentLoaded', mount);
})();
"#;

#[tauri::command(async)]
fn set_library_folder(path: String, state: State<'_, Arc<Shared>>) -> Result<StatusView, String> {
    let path = layout::plain(Path::new(&path));
    let folder = PathBuf::from(&path);
    // Someone who was running keeps running: the switch stops the old library and
    // starts the new one, so a folder change is not also a server stop.
    let was_running = state.runtime.lock().expect("runtime lock").desired;
    state
        .runtime
        .lock()
        .expect("runtime lock")
        .set_folder(&folder)?;

    {
        let mut settings = state.settings.lock().expect("settings lock");
        settings.library_folder = path;
        // The key belongs to an account in the old library. Carrying it over would
        // make imports fail against the new server while hiding the field that
        // asks for a working one; a fresh library issues its own key at sign-up.
        settings.api_key.clear();
        // A different library may not have its admin account yet.
        settings.account_ready = false;
        settings
            .save(&state.config_dir)
            .map_err(|error| format!("Could not save settings: {error}"))?;
    }

    if was_running {
        state.runtime.lock().expect("runtime lock").start();
    }

    Ok(snapshot(&state, Some("Library folder updated.".into())))
}

/// The look a fresh install opens on, and the one an unreadable or stale
/// settings value falls back to. Dark, because the system look is what this hub
/// is for.
pub const DEFAULT_UI_STYLE: &str = "dark";

/// The looks the hub can wear.
///
/// Kept here as well as in the frontend because the shell restyles the window
/// frame and the native theme from the same value: a look the hub knew and the
/// shell did not would put a light page in a dark frame.
const UI_STYLES: [&str; 2] = ["light", "dark"];

/// The frame colour and native theme a style asks for.
///
/// Split out from `apply_style_chrome` so a test can check it: a style the hub
/// knows and this match does not would land on the default's frame, sharing its
/// colour and failing that test — which is the only thing that would notice.
/// One look is worn on both platforms now, so both paint the frame.
fn chrome_for(style: &str) -> (u8, u8, u8, tauri::Theme) {
    match style {
        // NSWindow's own background in each appearance.
        "light" => (0xec, 0xec, 0xec, tauri::Theme::Light),
        // Dark, and the default. A settings file from a build that shipped a look
        // this one no longer has lands here too, matching the page: the webview
        // falls back to the same look, so the two can never disagree.
        _ => (0x1e, 0x1e, 0x1e, tauri::Theme::Dark),
    }
}

/// Paint the window to match the style behind the webview.
///
/// The frame and the native chrome live outside CSS. Without this, a light page
/// sits in a dark window with dark scrollbars and dark dialogs, which reads as
/// two apps rather than one. Called only when the style actually changes:
/// re-applying a value the window already has makes macOS reset its frame, the
/// trap the decorations switch already hit once.
///
/// Every platform. The hub wears the Mac look on Windows too since the glass
/// sheet was removed, so a Windows window gets the same painted frame, and its
/// title-bar area no longer shows the `#080711` the glass look opened on.
fn apply_style_chrome(window: &tauri::WebviewWindow, style: &str) {
    let (red, green, blue, theme) = chrome_for(style);
    let _ = window.set_background_color(Some(tauri::window::Color(red, green, blue, 0xff)));
    let _ = window.set_theme(Some(theme));
}

/// The look the hub wears. Applies immediately in the page; this makes it
/// survive a relaunch, and drags the window frame along with it.
#[tauri::command]
fn set_ui_style(
    app: tauri::AppHandle,
    style: String,
    state: State<'_, Arc<Shared>>,
) -> Result<StatusView, String> {
    if !UI_STYLES.contains(&style.as_str()) {
        return Err(format!("Unknown style: {style}"));
    }

    let changed = {
        let mut settings = state.settings.lock().expect("settings lock");
        if settings.ui_style == style {
            false
        } else {
            settings.ui_style = style.clone();
            settings
                .save(&state.config_dir)
                .map_err(|error| format!("Could not save settings: {error}"))?;
            true
        }
    };

    if changed {
        if let Some(window) = app.get_webview_window("main") {
            apply_style_chrome(&window, &style);
        }
    }

    Ok(snapshot(&state, None))
}

/// A release the updater found on the channel.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Release {
    version: String,
    /// The release body, which is where the notes are.
    notes: Option<String>,
    date: Option<String>,
}

/// What the release channel answered. `available` is null for the ordinary
/// answer: this build is the newest one there is.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateCheck {
    current: String,
    available: Option<Release>,
}

/// Download progress, emitted as `update-progress` while an update installs.
/// A release carries a whole runtime, so the download is hundreds of megabytes
/// and a spinner with no size would read as hung.
#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateProgress {
    received: u64,
    total: Option<u64>,
}

/// Ask the release channel for a newer build.
///
/// The endpoint and the public key are compiled in (`plugins.updater` in
/// tauri.conf.json), so the page cannot point this at another manifest. `check`
/// is a read: nothing installs until `update_install` is called.
#[tauri::command]
async fn update_check(app: tauri::AppHandle) -> Result<UpdateCheck, String> {
    let current = app.package_info().version.to_string();
    let update = app
        .updater()
        .map_err(|error| format!("The updater is not configured in this build: {error}"))?
        .check()
        .await
        .map_err(|error| format!("Could not reach the release channel: {error}"))?;

    Ok(UpdateCheck {
        current,
        available: update.map(|update| Release {
            version: update.version,
            notes: update.body,
            date: update.date.map(|date| date.to_string()),
        }),
    })
}

/// Download, verify and install the newest build, then restart into it.
///
/// The installer is checked against the public key bundled in the app before
/// anything runs, so a tampered or truncated download fails here and leaves the
/// installed build alone. A successful install ends in `restart`, which replaces
/// this process; the command only returns when something went wrong.
#[tauri::command]
async fn update_install(app: tauri::AppHandle) -> Result<(), String> {
    let update = app
        .updater()
        .map_err(|error| format!("The updater is not configured in this build: {error}"))?
        .check()
        .await
        .map_err(|error| format!("Could not reach the release channel: {error}"))?;

    let Some(update) = update else {
        return Err("This build is already the newest one.".into());
    };

    let progress = app.clone();
    let mut received = 0u64;
    // One event per percent rather than per chunk: a chunk is tens of kilobytes
    // and the installer is hundreds of megabytes, so per-chunk would flood the
    // webview with twenty thousand events nobody can read.
    let mut last_percent = u64::MAX;

    let installer = update
        .download(
            move |chunk, total| {
                received += chunk as u64;
                if let Some(total) = total.filter(|total| *total > 0) {
                    let percent = received.saturating_mul(100) / total;
                    if percent == last_percent {
                        return;
                    }
                    last_percent = percent;
                }
                let _ = progress.emit("update-progress", UpdateProgress { received, total });
            },
            || {},
        )
        .await
        .map_err(|error| format!("The update could not be downloaded: {error}"))?;

    // The installer replaces files the running services have open.
    let shared = app.state::<Arc<Shared>>().inner().clone();
    shared.runtime.lock().expect("runtime lock").stop();
    if let Err(error) = update.install(installer) {
        shared.runtime.lock().expect("runtime lock").start();
        return Err(format!("The update could not be installed: {error}"));
    }


    app.restart()
}

#[tauri::command(async)]
fn list_backups(state: State<'_, Arc<Shared>>) -> backup::Backups {
    let folder = state.settings.lock().expect("settings lock").library_folder.clone();
    backup::list(Path::new(&folder))
}

#[tauri::command(async)]
fn back_up_now(state: State<'_, Arc<Shared>>) -> Result<(), String> {
    let settings = state.settings.lock().expect("settings lock").clone();
    backup::start(settings.server_port, &settings.api_key)
}

#[tauri::command(async)]
fn open_backup_folder(state: State<'_, Arc<Shared>>) -> Result<(), String> {
    let folder = state.settings.lock().expect("settings lock").library_folder.clone();
    backup::open_folder(Path::new(&folder))
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Background {
    keep_running: bool,
    start_at_login: bool,
}

#[tauri::command(async)]
fn background_options(app: tauri::AppHandle, state: State<'_, Arc<Shared>>) -> Background {
    Background {
        keep_running: state.settings.lock().expect("settings lock").keep_running,
        start_at_login: app.autolaunch().is_enabled().unwrap_or(false),
    }
}

#[tauri::command(async)]
fn set_keep_running(enabled: bool, state: State<'_, Arc<Shared>>) -> Result<(), String> {
    let mut settings = state.settings.lock().expect("settings lock");
    settings.keep_running = enabled;
    settings
        .save(&state.config_dir)
        .map_err(|error| format!("Could not save settings: {error}"))
}

#[tauri::command(async)]
fn set_start_at_login(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    let autostart = app.autolaunch();
    if enabled {
        autostart.enable()
    } else {
        autostart.disable()
    }
    .map_err(|error| format!("Could not change that: {error}"))
}

fn show_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// The icon that stays when the window is closed. Quit here stops the server.
fn add_tray(app: &tauri::App) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open Immich Desktop", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit and stop the server", true, None::<&str>)?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("Immich Desktop")
        .menu(&Menu::with_items(app, &[&open, &quit])?)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_window(app),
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
                show_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// Once the server has its first account it may listen on the network.
fn note_account(shared: &Shared) {
    let settings = shared.settings.lock().expect("settings lock").clone();
    if settings.account_ready || !server_up(shared) {
        return;
    }
    let initialised = api::request(settings.server_port, "GET", "/api/server/config", None)
        .ok()
        .filter(|response| response.status == 200)
        .and_then(|response| serde_json::from_str::<serde_json::Value>(&response.body).ok())
        .is_some_and(|json| json["isInitialized"].as_bool() == Some(true));
    if !initialised {
        return;
    }
    {
        let mut current = shared.settings.lock().expect("settings lock");
        current.account_ready = true;
        let _ = current.save(&shared.config_dir);
    }
    if settings.allow_phones {
        shared.runtime.lock().expect("runtime lock").restart_server();
    }
}

fn server_up(shared: &Shared) -> bool {
    shared
        .runtime
        .lock()
        .expect("runtime lock")
        .services
        .iter()
        .any(|service| service.id == "server" && service.state == runtime::State::Running)
}

/// Immich only backs up at 2 am, which a desktop often sleeps through. Ask for
/// one whenever the newest is more than a day old.
fn back_up_if_stale(shared: &Shared) {
    let settings = shared.settings.lock().expect("settings lock").clone();
    if !settings.account_ready || settings.api_key.is_empty() || !server_up(shared) {
        return;
    }
    if backup::is_stale(Path::new(&settings.library_folder)) {
        if let Err(error) = backup::start(settings.server_port, &settings.api_key) {
            eprintln!("automatic backup: {error}");
        }
    }
}

/// Whether a runtime root really contains something to run.
fn holds_runtime(root: &str) -> bool {
    let root = Path::new(root);
    root.join("pg").join("bin").is_dir()
        && root.join("immich").join("server").join("dist").join("main.js").is_file()
}

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        // Reads `plugins.updater` from tauri.conf.json: the GitHub release
        // endpoint and the minisign public key that verifies every installer.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--hidden"]),
        ))
        // A second launch focuses the first window instead of starting a rival
        // supervisor over the same data directory.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_window(app);
        }))
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let keep = window
                    .try_state::<Arc<Shared>>()
                    .is_some_and(|shared| shared.settings.lock().expect("settings lock").keep_running);
                if keep {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        // The window is frameless so the hub can draw its own controls, but the
        // library is Immich's own page and draws no chrome at all. On a Mac that
        // left nothing to grab: no traffic lights, no title bar, and a resize
        // that only worked from a window edge a user had to find blind. Hand the
        // window back to macOS while that page is showing — real buttons, real
        // edges, native move and resize — and take it away again for the hub,
        // which would otherwise draw a second set beside the real ones.
        .on_page_load(|webview, payload| {
            #[cfg(target_os = "macos")]
            {
                // The library is the local server; the hub is `tauri://localhost`
                // on a Mac and `http://tauri.localhost` on Windows, so the host is
                // what tells them apart on both.
                //
                // Only when it actually differs: this runs on every page load, and
                // re-applying the style mask to a window that already has the one
                // asked for makes macOS reset its frame — the startup hub load
                // alone was enough to open the window zoomed to the whole screen.
                let window = webview.window();
                let library = is_library_page(payload.url());
                // A failed query answers `None`, which differs from either value and
                // so still applies the change: the chrome matters more than the frame.
                if window.is_decorated().ok() != Some(library) {
                    let _ = window.set_decorations(library);
                }
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (webview, payload);
        })
        .setup(|app| {
            let config_dir = app
                .path()
                .app_config_dir()
                .unwrap_or_else(|_| PathBuf::from("."));

            let mut settings = Settings::load(&config_dir);
            // An install ships its own runtime beside the executable. A saved
            // path is only kept when it still holds one, so a build that moved
            // on, or a leftover path from a development copy, cannot leave the
            // app pointing at binaries that are not there any more.
            if let Ok(resources) = app.path().resource_dir() {
                let bundled = layout::plain(&resources.join("runtime"));
                if holds_runtime(&bundled) && !holds_runtime(&settings.runtime_root) {
                    settings.runtime_root = bundled;
                }
            }

            let layout = Layout::new(Path::new(&settings.library_folder));
            if let Err(error) = layout.create() {
                eprintln!("could not create the library layout: {error}");
            }

            // A previous hard kill leaves Postgres and node behind; take our own
            // children back before starting a new set, including any that lost the
            // pid file that was supposed to make them findable.
            Runtime::reap(&layout, &settings);

            let mut watcher = watch::Watch::load(&config_dir);
            watcher.sync(&settings.watch_folder);

            let server_program = runtime::server_program(&settings);
            let shared = Arc::new(Shared {
                settings: Mutex::new(settings),
                runtime: Mutex::new(Runtime::default()),
                progress: Mutex::new(import::ImportProgress::default()),
                watch: Mutex::new(watcher),
                config_dir,
                firewall: Mutex::new(firewall::allowed(&server_program)),
                last_view: Mutex::new(None),
            });
            app.manage(shared.clone());

            // The frame and the native chrome follow the saved style from the
            // first frame, not from the first click.
            if let Some(window) = app.get_webview_window("main") {
                let style = shared.settings.lock().expect("settings lock").ui_style.clone();
                apply_style_chrome(&window, &style);
            }


            add_tray(app)?;
            // Started at login: stay in the tray. The window is created hidden.
            let hidden = std::env::args().any(|arg| arg == "--hidden")
                && shared.settings.lock().expect("settings lock").keep_running;
            if !hidden {
                show_window(app.handle());
            }

            // The point of the app is that it is already running when it opens.
            shared.runtime.lock().expect("runtime lock").start();

            // The watched folder runs on its own thread: an upload can take a
            // while, and the supervisor's 400 ms tick must not wait for it.
            let watcher = shared.clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_millis(2500));

                let settings = watcher.settings.lock().expect("settings lock").clone();
                let server_up = watcher
                    .runtime
                    .lock()
                    .expect("runtime lock")
                    .services
                    .iter()
                    .any(|service| service.id == "server" && service.state == runtime::State::Running);

                let pending = {
                    let mut watch = watcher.watch.lock().expect("watch lock");
                    watch.sync(&settings.watch_folder);
                    let waiting = if !watch.active() {
                        None
                    } else if !server_up {
                        Some("Waiting for the server to start.".to_string())
                    } else if settings.api_key.is_empty() {
                        Some("Waiting for an API key.".to_string())
                    } else {
                        None
                    };
                    let blocked = waiting.is_some();
                    watch.set_waiting(waiting);
                    if blocked {
                        Vec::new()
                    } else {
                        watch.scan(&Layout::own_media(Path::new(&settings.library_folder)))
                    }
                };

                for (number, file) in pending.iter().enumerate() {
                    {
                        let mut watch = watcher.watch.lock().expect("watch lock");
                        watch.announce(file);
                    }
                    // No lock is held across the request: the hub polls this
                    // state, and a 120 second upload would freeze its screen.
                    let outcome = import::upload(settings.server_port, &settings.api_key, file);
                    let mut watch = watcher.watch.lock().expect("watch lock");
                    watch.record(file, outcome);
                    if number % 50 == 49 {
                        watch.flush(&watcher.config_dir);
                    }
                }
                watcher.watch.lock().expect("watch lock").flush(&watcher.config_dir);
            });

            let monitor = shared.clone();
            std::thread::spawn(move || {
                let mut ticks: u32 = 0;
                loop {
                    let settings = monitor.settings.lock().expect("settings lock").clone();
                    let layout = Layout::new(Path::new(&settings.library_folder));
                    if let Ok(mut runtime) = monitor.runtime.lock() {
                        runtime.tick(&settings, &layout);
                    }
                    // Every couple of seconds.
                    if ticks % 5 == 0 {
                        note_account(&monitor);
                    }
                    // A minute after start, then hourly.
                    if ticks % 9000 == 150 {
                        back_up_if_stale(&monitor);
                    }
                    // Every ten minutes.
                    if ticks % 1500 == 0 {
                        logs::rotate(&layout.logs, logs::MAX_LOG_BYTES);
                    }
                    ticks = ticks.wrapping_add(1);
                    std::thread::sleep(Duration::from_millis(400));
                }
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            runtime_status,
            runtime_start,
            runtime_stop,
            set_library_folder,
            server_setup,
            create_admin,
            open_library,
            set_api_key,
            import_status,
            import_paths,
            logs_read,
            library_usage,
            watch_status,
            set_watch_folder,
            set_allow_phones,
            set_ui_style,
            allow_firewall,
            phone_qr,
            update_check,
            update_install,
            list_backups,
            back_up_now,
            open_backup_folder,
            background_options,
            set_keep_running,
            set_start_at_login
        ])
        .build(tauri::generate_context!())
        .expect("error while building Immich Desktop")
        .run(|app_handle, event| {
            // Clicking the Dock icon brings a hidden window back.
            #[cfg(target_os = "macos")]
            if matches!(event, RunEvent::Reopen { .. }) {
                show_window(app_handle);
            }
            if matches!(event, RunEvent::Exit) {
                if let Some(shared) = app_handle.try_state::<Arc<Shared>>() {
                    if let Ok(mut runtime) = shared.runtime.lock() {
                        runtime.stop();
                    }
                }
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{chrome_for, hub_target, is_library_page, DEFAULT_UI_STYLE, UI_STYLES};

    /// The chip used to carry `origin()`, which is the literal string `null` for
    /// the `tauri:` scheme — the bug that sent the library to `/null` on the
    /// server, where the only thing waiting was a 404.
    #[test]
    fn the_hub_address_is_a_url_not_an_opaque_origin() {
        let hub = tauri::Url::parse("tauri://localhost/index.html").expect("parses");
        assert_eq!(hub_target(&hub), "tauri://localhost/index.html");
        assert_ne!(hub_target(&hub), "null");
    }

    /// A hash route belongs to the hub's own router; carrying it back would land
    /// on a page the user never visited from the library.
    #[test]
    fn the_hub_address_drops_query_and_fragment() {
        let hub = tauri::Url::parse("http://tauri.localhost/#/overview?tab=1").expect("parses");
        assert_eq!(hub_target(&hub), "http://tauri.localhost/");
    }

    /// The native title bar is handed to the window only for the library. Both hub
    /// spellings — the `tauri:` scheme on a Mac and the `tauri.localhost` host on
    /// Windows — have to count as the hub, or the app would end up with the real
    /// traffic lights beside the ones the hub draws.
    #[test]
    fn the_library_page_is_the_loopback_server_not_the_hub() {
        for library in [
            "http://127.0.0.1:2283/",
            "http://127.0.0.1:2283/search?query=bee",
            "http://127.0.0.1:8080/photos/1417edaa",
        ] {
            let url = tauri::Url::parse(library).expect("parses");
            assert!(is_library_page(&url), "{library} is the library");
        }
        for hub in ["tauri://localhost/index.html", "http://tauri.localhost/"] {
            let url = tauri::Url::parse(hub).expect("parses");
            assert!(!is_library_page(&url), "{hub} is the hub");
        }
    }

    /// Every look the hub can send has to have its own frame. The fallback in
    /// `chrome_for` is the default look's frame, so a look missing from that
    /// match would share Dark's colour and fail the distinctness check below.
    #[test]
    fn every_look_has_its_own_frame_and_theme() {
        let mut frames = std::collections::HashSet::new();
        let mut dark = std::collections::HashSet::new();
        for style in UI_STYLES {
            let (red, green, blue, theme) = chrome_for(style);
            assert!(frames.insert((red, green, blue)), "{style} shares a frame colour");
            dark.insert(matches!(theme, tauri::Theme::Dark));
        }
        assert_eq!(frames.len(), UI_STYLES.len());
        // A light page in a dark frame is the bug this function exists to stop,
        // and it is invisible in a unit test unless the two walks disagree here.
        assert_eq!(dark.len(), 2, "the two walks need opposite native themes");
        assert!(matches!(chrome_for("light").3, tauri::Theme::Light));
        assert!(matches!(chrome_for("dark").3, tauri::Theme::Dark));
    }

    /// The default has to be one the hub actually offers, or a fresh install
    /// would open on a frame whose page never loads.
    #[test]
    fn the_default_look_is_one_the_hub_has() {
        assert!(UI_STYLES.contains(&DEFAULT_UI_STYLE), "{DEFAULT_UI_STYLE} is not shipped");
    }
}
