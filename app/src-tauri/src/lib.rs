//! Getrix shell (docs/03 + docs/04 §7.8–7.9): one library crate for
//! desktop and mobile (Android Phase 1). `main.rs` is a thin desktop
//! caller; on mobile Tauri invokes [`run`] via `mobile_entry_point`.
//!
//! Boot sequence: open/migrate the database, restore downloads (safe
//! mode suppresses auto-resume), repair native-messaging manifests
//! (desktop), start the loopback API (desktop) — emitting
//! `startup_step` progress for the splash window (desktop; mobile
//! has a single main window). One `DownloadManager` is shared
//! between the loopback API (extensions/CLI) and Tauri IPC commands
//! (`command`).
//!
//! Desktop-only surface, all behind `cfg(desktop)`: tray icon/window,
//! splash window flow, autostart, single-instance, window-state,
//! arboard clipboard watch, native-messaging host + browser manifest
//! repair, signed updater, remote (phone) dashboard via the loopback
//! API server, media-component download/auto-update bootstrap, and
//! when-done shell/power actions. Mobile keeps the download/media/
//! torrent IPC commands; desktop-only commands stay registered with
//! honest unavailable stubs so the IPC surface is identical.

#[cfg(desktop)]
use dm_api::clipboard::{detect_clipboard_url, ClipboardSource};
use dm_api::server::{dispatch_command, dispatch_command_for_caller, Caller};
use dm_api::{ApiServer, DownloadManager};
use dm_core::DmError;
use dm_store::{DownloadState, ListFilter, Store};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
#[cfg(desktop)]
use tauri::image::Image;
#[cfg(desktop)]
use tauri::menu::MenuBuilder;
#[cfg(all(desktop, target_os = "macos"))]
use tauri::menu::{AboutMetadata, MenuItem, PredefinedMenuItem, SubmenuBuilder};
#[cfg(desktop)]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Manager, State};
#[cfg(desktop)]
use tauri::{WebviewUrl, WebviewWindowBuilder};
#[cfg(desktop)]
use tauri_plugin_autostart::ManagerExt as AutostartManagerExt;
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_notification::NotificationExt;

/// Session map from native notification ids to the single download record
/// the notification acts on. Batch notices are not mapped: their action
/// opens the downloads list instead. Never persisted; cleared on restart.
static NOTIFICATION_TARGETS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<i32, String>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));
static NOTIFICATION_ID: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(1);
use tauri_plugin_opener::OpenerExt;

#[derive(Default)]
struct PendingTorrents {
    items: Vec<Value>,
    rejected: usize,
}

#[derive(Default)]
struct PendingDeepLinks {
    links: Vec<String>,
    dropped: usize,
}

#[derive(Default)]
struct StartupWindowState {
    complete: bool,
    pending_open: bool,
    /// A getrix:// capture arrived before the first show: finish_startup
    /// must open only the download dialog, never the full app window.
    deep_link_capture: bool,
}

struct AppState {
    data_dir: PathBuf,
    safe_mode: bool,
    minimized: bool,
    manager: Mutex<Option<std::sync::Arc<DownloadManager>>>,
    // Desktop loopback API server; always None on mobile.
    #[cfg_attr(mobile, allow(dead_code))]
    server: Mutex<Option<ApiServer>>,
    boot_error: Mutex<Option<String>>,
    ready: Mutex<bool>,
    startup_window: Mutex<StartupWindowState>,
    steps_done: Mutex<Vec<String>>,
    interrupted: Mutex<usize>,
    selected: Mutex<Option<String>>,
    pending_torrents: Mutex<PendingTorrents>,
    pending_deep_links: Mutex<PendingDeepLinks>,
    pending_add_dialog: Mutex<bool>,
    pending_tray_selection: Mutex<Option<String>>,
    when_done_listener: Mutex<Option<Instant>>,
}

impl AppState {
    fn mark_step(&self, step: &str) {
        let mut v = self.steps_done.lock().unwrap();
        if !v.iter().any(|s| s == step) {
            v.push(step.to_owned());
        }
    }

    fn manager(&self) -> Result<std::sync::Arc<DownloadManager>, DmError> {
        self.manager
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| DmError::new("not_ready", "Getrix is still starting"))
    }

    fn db_path(&self) -> PathBuf {
        self.data_dir.join("getrix.db")
    }
}

fn show_main(app: &tauri::AppHandle) {
    if let Some(state) = app.try_state::<AppState>() {
        let mut startup = state.startup_window.lock().unwrap();
        if !startup.complete {
            startup.pending_open = true;
            // Keep the gate until the splash is presented, so completion cannot
            // hide it just before this request shows it again.
            if let Some(splash) = app.get_webview_window("splash") {
                let _ = splash.show();
                let _ = splash.set_focus();
            }
            return;
        }
    } else {
        return;
    }
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn hide_splash(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("splash") {
        let _ = w.hide();
    }
}

fn boot(
    #[cfg_attr(mobile, allow(unused_variables))] app: &tauri::AppHandle,
    state: &AppState,
) -> Result<(), String> {
    let store = Store::open(&state.db_path()).map_err(|e| format!("database: {e}"))?;
    state.mark_step("database");
    let manager = DownloadManager::shared(store);
    // When-done runs shell/power actions: desktop only.
    #[cfg(desktop)]
    manager.enable_when_done();
    *state.manager.lock().unwrap() = Some(manager.clone());
    // Remote control (LAN dashboard + QR pairing): register for the
    // listener and restart it if the user left it enabled.
    dm_api::remote_listener::register_manager(&manager);
    dm_api::remote_listener::autostart(&manager);

    let interrupted = {
        let store = manager.store().lock().unwrap();
        let count = |state: DownloadState| {
            store.count_downloads(&ListFilter {
                state: Some(state),
                ..Default::default()
            })
        };
        let downloading =
            count(DownloadState::Downloading).map_err(|e| format!("database: {e}"))?;
        let probing = count(DownloadState::Probing).map_err(|e| format!("database: {e}"))?;
        let total = downloading
            .checked_add(probing)
            .ok_or_else(|| "database: interrupted count overflow".to_owned())?;
        usize::try_from(total).map_err(|_| "database: invalid interrupted count".to_owned())?
    };
    *state.interrupted.lock().unwrap() = interrupted;

    // Apply safe-mode suppression only to this restore. Never rewrite the
    // persisted preference: interruption must not strand a temporary value.
    if state.safe_mode {
        manager.restore_without_auto_resume()
    } else {
        manager.restore()
    }
    .map_err(|e| e.message)?;
    state.mark_step("restore");

    // Safe mode avoids automatic browser-manifest writes at startup. The
    // step is complete even when skipped; it is not a connection claim.
    // Browser extensions/native messaging are desktop-only; on mobile
    // the step completes as a no-op so startup state stays comparable.
    #[cfg(desktop)]
    if !state.safe_mode {
        let _ = repair_native_messaging_manifests(app);
    }
    state.mark_step("manifests");

    // G5: let the extension's Repair button (first run / options)
    // trigger the same manifest rewrite as Settings → Browsers.
    #[cfg(desktop)]
    {
        let repair_app = app.clone();
        dm_api::server::set_repair_hook(move || {
            let n = repair_native_messaging_manifests(&repair_app);
            json!({ "repaired": n })
        });
    }

    // Loopback API (extensions/CLI) + remote phone dashboard are
    // desktop-only: mobile has no extension host, and a listening
    // socket with a discovery file would be pure attack surface.
    #[cfg(desktop)]
    {
        let discovery = state.data_dir.join("discovery.json");
        let server = ApiServer::start_with_manager(manager.clone(), Some(&discovery))
            .map_err(|e| e.to_string())?;
        *state.server.lock().unwrap() = Some(server);
    }
    state.mark_step("api");

    state.mark_step("ready");
    *state.ready.lock().unwrap() = true;
    Ok(())
}

/// Chrome extension ID, pinned by the `key` in
/// extensions/chrome/manifest.json so dev and store builds share it.
#[cfg(desktop)]
const CHROME_EXTENSION_ID: &str = "imdbbkcepopjmgojcpmaacnbgeocbgcd";
/// Firefox add-on ID (`browser_specific_settings.gecko.id`).
#[cfg(desktop)]
const FIREFOX_EXTENSION_ID: &str = "getrix@getrix.app";
#[cfg(desktop)]
const NMHOST_NAME: &str = "com.getrix.host";

#[cfg(desktop)]
fn nmhost_exe_name() -> &'static str {
    if cfg!(windows) {
        "dm-nmhost.exe"
    } else {
        "dm-nmhost"
    }
}

#[cfg(desktop)]
fn resolve_nmhost(app: &tauri::AppHandle) -> Option<PathBuf> {
    let name = nmhost_exe_name();
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join(name)))
        .filter(|p| p.exists())
        .or_else(|| {
            app.path()
                .resource_dir()
                .ok()
                .map(|d| d.join(name))
                .filter(|p| p.exists())
        })
        // Packages without the dm-nmhost sidecar still connect: the app
        // executable doubles as the native-messaging host (it detects
        // the browser's native-messaging arguments at launch and runs
        // the relay; see `is_native_messaging_invocation`).
        .or_else(|| std::env::current_exe().ok().filter(|p| p.is_file()))
}

#[cfg(desktop)]
fn chrome_manifest_json(exe: &Path) -> String {
    json!({
        "name": NMHOST_NAME,
        "description": "Getrix download bridge",
        "path": exe.to_string_lossy(),
        "type": "stdio",
        "allowed_origins": [format!("chrome-extension://{CHROME_EXTENSION_ID}/")],
    })
    .to_string()
}

#[cfg(desktop)]
fn firefox_manifest_json(exe: &Path) -> String {
    json!({
        "name": NMHOST_NAME,
        "description": "Getrix download bridge",
        "path": exe.to_string_lossy(),
        "type": "stdio",
        "allowed_extensions": [FIREFOX_EXTENSION_ID],
    })
    .to_string()
}

/// Atomic write that never follows a symlink at the destination:
/// a planted symlink in a browser config dir must not redirect
/// the manifest/wrapper write onto an arbitrary file. Writes a
/// fresh temp file in the same directory (create_new) and renames
/// it over the destination; a symlinked destination is refused
/// outright rather than replaced silently.
#[cfg(desktop)]
fn atomic_write_no_follow(path: &Path, content: &str, mode: u32) -> bool {
    if std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    for _ in 0..16 {
        let nonce = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let tmp = parent.join(format!(".{name}.getrix-tmp-{}-{nonce}", std::process::id()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        match opts.open(&tmp) {
            Ok(mut f) => {
                use std::io::Write;
                let ok = f.write_all(content.as_bytes()).is_ok() && f.sync_all().is_ok();
                drop(f);
                if !ok {
                    let _ = std::fs::remove_file(&tmp);
                    return false;
                }
                // Re-check: destination may have been swapped for a
                // symlink while we wrote the temp file.
                if std::fs::symlink_metadata(path)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    let _ = std::fs::remove_file(&tmp);
                    return false;
                }
                return std::fs::rename(&tmp, path).is_ok();
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return false,
        }
    }
    false
}

#[cfg(desktop)]
fn write_manifest_file(path: &Path, content: &str, create_parent: bool) -> bool {
    if let Some(parent) = path.parent() {
        if create_parent {
            let _ = std::fs::create_dir_all(parent);
        }
        if !parent.exists() {
            return false;
        }
    }
    atomic_write_no_follow(path, content, 0o644)
}

/// Writes an executable wrapper script (Flatpak/Snap Firefox bridges
/// the sandbox gap via a script inside the browser-visible tree).
#[cfg(all(desktop, unix))]
fn write_wrapper(path: &Path, body: &str) -> bool {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    atomic_write_no_follow(path, body, 0o755)
}

#[cfg(all(desktop, windows))]
fn reg_set_default(key: &str, value: &str) -> bool {
    // Absolute System32 path only: a planted reg.exe earlier on
    // PATH must never run with our arguments. Fail closed when
    // SystemRoot is missing/implausible.
    let Some(system_root) = std::env::var_os("SystemRoot") else {
        return false;
    };
    let reg = PathBuf::from(system_root).join("System32").join("reg.exe");
    if !reg.is_absolute() || !reg.is_file() {
        return false;
    }
    std::process::Command::new(reg)
        .args(["add", key, "/ve", "/d", value, "/f"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Reads the default (unnamed) string value of `HKCU\<subkey>`.
///
/// Direct advapi32 call instead of spawning `reg query`:
/// `browser_status` is polled every 5 s while Settings is open, so it
/// must not spawn processes. No new dependency for one well-known API.
#[cfg(all(desktop, windows))]
fn reg_get_default(subkey: &str) -> Option<String> {
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: isize,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            value_type: *mut u32,
            data: *mut std::ffi::c_void,
            data_len: *mut u32,
        ) -> i32;
    }
    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
    // RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ: accept either string type;
    // a non-string value is not a manifest path.
    const RRF_RT_REG_SZ: u32 = 0x0000_0002;
    const RRF_RT_REG_EXPAND_SZ: u32 = 0x0000_0004;

    let wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    // Manifest paths fit easily; grow once if the value is longer
    // (ERROR_MORE_DATA reports the required size in `len`).
    const ERROR_MORE_DATA: i32 = 234;
    let mut buf = vec![0u16; 1024];
    let mut len = (buf.len() * 2) as u32;
    let mut rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide.as_ptr(),
            std::ptr::null(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut len,
        )
    };
    if rc == ERROR_MORE_DATA && len > 0 {
        buf = vec![0u16; (len as usize).div_ceil(2)];
        rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                wide.as_ptr(),
                std::ptr::null(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
    }
    if rc != 0 || len == 0 {
        return None;
    }
    let units = (len as usize / 2).min(buf.len());
    let text = String::from_utf16_lossy(&buf[..units]);
    Some(text.trim_end_matches('\0').to_owned())
}

/// Whether this browser's native-messaging registration is actually in
/// place. On Windows the manifest file alone proves nothing — every
/// Chromium-family browser shares one file, so file existence would
/// report Brave/Edge/etc. "Registered" even if only Chrome's registry
/// key was written. The browser reads the registry, so check that the
/// key points at the expected manifest and the file exists.
#[cfg(desktop)]
fn manifest_registered(browser: &str, path: &Path) -> bool {
    #[cfg(windows)]
    {
        return path.exists()
            && dm_nmhost::windows_registration(browser)
                .and_then(|reg| reg_get_default(reg.registry_subkey))
                .is_some_and(|value| dm_nmhost::windows_registry_value_matches(&value, path));
    }
    #[allow(unreachable_code)]
    {
        let _ = browser;
        path.exists()
    }
}

/// Best-effort native-messaging manifest repair (docs/04 §7.8, docs/05
/// §7). Rewrites host manifests on every launch so a moved binary or a
/// fresh browser profile self-heals. Returns registrations written.
#[cfg(desktop)]
fn repair_native_messaging_manifests(app: &tauri::AppHandle) -> usize {
    let Some(exe) = resolve_nmhost(app) else {
        return 0;
    };
    let chrome = chrome_manifest_json(&exe);
    let firefox = firefox_manifest_json(&exe);
    let mut written = 0usize;

    #[cfg(target_os = "linux")]
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        // Native Chrome.
        let chrome_root = home.join(".config/google-chrome");
        if chrome_root.exists() {
            let path = chrome_root.join("NativeMessagingHosts/com.getrix.host.json");
            if write_manifest_file(&path, &chrome, true) {
                written += 1;
            }
        }
        // Chromium-family browsers share the Chrome manifest: Brave,
        // Vivaldi, Edge, Opera and Chromium.
        for rel in [
            "BraveSoftware/Brave-Browser",
            "vivaldi",
            "microsoft-edge",
            "opera",
            "chromium",
        ] {
            let root = home.join(".config").join(rel);
            if root.exists() {
                let path = root.join("NativeMessagingHosts/com.getrix.host.json");
                if write_manifest_file(&path, &chrome, true) {
                    written += 1;
                }
            }
        }
        // Native Firefox.
        let ff_root = home.join(".mozilla");
        if ff_root.exists() {
            let path = ff_root.join("native-messaging-hosts/com.getrix.host.json");
            if write_manifest_file(&path, &firefox, true) {
                written += 1;
            }
        }
        // Flatpak Firefox: manifest + wrapper inside the sandbox-visible
        // tree; the wrapper reaches the host binary via flatpak-spawn.
        let flatpak_ff = home.join(".var/app/org.mozilla.firefox");
        if flatpak_ff.exists() {
            let nm_dir = flatpak_ff.join(".mozilla/native-messaging-hosts");
            let wrapper = nm_dir.join("com.getrix.host.wrapper.sh");
            let body = format!(
                "#!/bin/sh\nexec flatpak-spawn --host \"{}\" \"$@\"\n",
                exe.display()
            );
            if write_wrapper(&wrapper, &body) {
                let path = nm_dir.join("com.getrix.host.json");
                let m = firefox_manifest_json(&wrapper);
                if write_manifest_file(&path, &m, true) {
                    written += 1;
                }
            }
        }
        // Snap Firefox: same-tree wrapper with the absolute host path.
        // Snap confinement may still block exec outside ~/snap/firefox;
        // browser_status surfaces guidance for that case.
        let snap_ff = home.join("snap/firefox/common");
        if snap_ff.exists() {
            let nm_dir = snap_ff.join(".mozilla/native-messaging-hosts");
            let wrapper = nm_dir.join("com.getrix.host.wrapper.sh");
            let body = format!("#!/bin/sh\nexec \"{}\" \"$@\"\n", exe.display());
            if write_wrapper(&wrapper, &body) {
                let path = nm_dir.join("com.getrix.host.json");
                let m = firefox_manifest_json(&wrapper);
                if write_manifest_file(&path, &m, true) {
                    written += 1;
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let chrome_root = home.join("Library/Application Support/Google/Chrome");
        if chrome_root.exists() {
            let path = chrome_root.join("NativeMessagingHosts/com.getrix.host.json");
            if write_manifest_file(&path, &chrome, true) {
                written += 1;
            }
        }
        // Chromium-family browsers share the Chrome manifest.
        for rel in [
            "BraveSoftware/Brave-Browser",
            "Vivaldi",
            "Microsoft Edge",
            "com.operasoftware.Opera",
            "Chromium",
        ] {
            let root = home.join("Library/Application Support").join(rel);
            if root.exists() {
                let path = root.join("NativeMessagingHosts/com.getrix.host.json");
                if write_manifest_file(&path, &chrome, true) {
                    written += 1;
                }
            }
        }
        let ff_root = home.join("Library/Application Support/Mozilla");
        if ff_root.exists() {
            let path = ff_root.join("NativeMessagingHosts/com.getrix.host.json");
            if write_manifest_file(&path, &firefox, true) {
                written += 1;
            }
        }
    }

    #[cfg(windows)]
    {
        // All seven registrations (Chrome, Firefox, Brave, Vivaldi,
        // Edge, Opera, Chromium) from the shared table that status
        // reporting reads back — writing a key status never checks is
        // how five browsers stayed "Not reported" after Repair.
        // Keys are written unconditionally (not only for detected
        // browsers) so a browser installed later works immediately;
        // status separates "registered" from "not installed".
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Getrix/NativeMessagingHosts");
        for reg in dm_nmhost::WINDOWS_BROWSER_REGISTRATIONS {
            let path = base.join(reg.manifest_file);
            let content = if reg.browser == "firefox" {
                &firefox
            } else {
                &chrome
            };
            if write_manifest_file(&path, content, true)
                && reg_set_default(
                    &format!(r"HKCU\{}", reg.registry_subkey),
                    &path.to_string_lossy(),
                )
            {
                written += 1;
            }
        }
    }

    written
}

fn build_snapshot(
    manager: &DownloadManager,
    selected: Option<&str>,
) -> Result<Value, dm_store::StoreError> {
    let store = manager.store().lock().unwrap();
    let rows = store.list_downloads(&ListFilter {
        limit: 10000,
        ..Default::default()
    })?;
    let total = store.count_downloads(&ListFilter::default())?;
    let downloads = manager.snapshot_downloads(&rows);
    let mut payload = json!({"downloads": downloads, "total": total});
    if let Some(id) = selected {
        payload["segments"] = json!(store.list_segments(id)?);
        payload["selected_id"] = json!(id);
    }
    Ok(payload)
}

#[cfg(desktop)]
fn compute_tray_state(rows: &[Value], last_failure: Instant) -> &'static str {
    if last_failure.elapsed() < Duration::from_secs(5) {
        "error"
    } else if rows
        .iter()
        .any(|r| matches!(r["state"].as_str(), Some("downloading" | "probing")))
    {
        "active"
    } else if rows.iter().any(|r| r["state"] == "paused") {
        "paused"
    } else {
        "idle"
    }
}

#[cfg(desktop)]
fn tray_image(state: &str) -> Option<Image<'static>> {
    // Raw RGBA generated from the @2x tray PNGs (64x64) at build time.
    let bytes: &'static [u8] = match state {
        "active" => include_bytes!("../icons/tray/active.rgba"),
        "paused" => include_bytes!("../icons/tray/paused.rgba"),
        "error" => include_bytes!("../icons/tray/error.rgba"),
        _ => include_bytes!("../icons/tray/idle.rgba"),
    };
    Some(Image::new_owned(bytes.to_vec(), 64, 64))
}

/// Three missed 5-second heartbeats: fail safe to cancellation rather than
/// dispatch an action whose countdown may have no live observer.
#[cfg(desktop)]
const WHEN_DONE_LISTENER_TTL: Duration = Duration::from_secs(15);

/// Keeps managed media components (yt-dlp, deno, ffmpeg) installed
/// and current. The tools are not bundled: the setup thread starts
/// the first download immediately (while onboarding is on screen) and
/// this thread retries every 5 minutes until all are present — an
/// offline first launch must not leave media broken until the next
/// restart. Once everything is installed it only checks for updates
/// (publisher check throttles itself to 12 h per component).
/// Runs entirely off the main thread; failures only log and surface
/// through components_list install state.
#[cfg(desktop)]
fn media_auto_update_thread(handle: tauri::AppHandle) {
    std::thread::sleep(std::time::Duration::from_secs(20));
    loop {
        {
            // Only wait for a booted backend: the component registry
            // lives in the shared data dir, but a failed boot should
            // not trigger downloads.
            let state = handle.state::<AppState>();
            if let Ok(manager) = state.manager() {
                let ensured = dm_api::ensure_media_components();
                if ensured > 0 {
                    eprintln!("getrix: bootstrapped {ensured} media tool(s) online");
                }
                // components_auto_update setting (default on) gates
                // only this unattended updater; first install above
                // and manual install/check are unaffected.
                if dm_api::components_auto_update_enabled(&manager) {
                    let updated = dm_api::auto_update_media_components();
                    if !updated.is_empty() {
                        eprintln!("getrix: auto-updated: {}", updated.join(", "));
                    }
                }
            }
        }
        let wait = if dm_api::media_components_ready() {
            6 * 60 * 60
        } else {
            5 * 60
        };
        std::thread::sleep(std::time::Duration::from_secs(wait));
    }
}

fn snapshot_thread(app: tauri::AppHandle) {
    #[cfg(desktop)]
    let when_done_clock = Instant::now();
    #[cfg(desktop)]
    let (sleep_error_tx, sleep_error_rx) = std::sync::mpsc::channel::<String>();
    let mut prev_snapshot: Option<Value> = None;
    let mut snapshot_unavailable = false;
    let mut next_sleep = Duration::ZERO;
    let mut fast_until = Instant::now();
    let mut granted_asset_files: HashSet<PathBuf> = HashSet::new();
    let mut prev_states: HashMap<String, String> = HashMap::new();
    #[cfg(target_os = "android")]
    let mut fgs_last: Option<(String, i32, bool, String)> = None;
    #[cfg(target_os = "android")]
    let mut fgs_at = Instant::now() - Duration::from_secs(10);
    #[cfg(target_os = "android")]
    let mut wifi_paused: HashSet<String> = HashSet::new();
    let mut offline_paused: HashSet<String> = HashSet::new();
    let mut offline_media_paused: HashSet<String> = HashSet::new();
    #[cfg(target_os = "android")]
    let mut prev_media_states: HashMap<String, String> = HashMap::new();
    #[cfg(target_os = "android")]
    let mut media_check_at = Instant::now() - Duration::from_secs(2);
    // Active media (yt-dlp) summary for the FGS notification:
    // (count, downloaded, total, title, detail, percent, thumb, paused).
    let mut media_fgs: (usize, u64, u64, String, String, i32, String, usize) =
        (0, 0, 0, String::new(), String::new(), -1, String::new(), 0);
    #[cfg(desktop)]
    let mut last_failure = Instant::now() - Duration::from_secs(3600);
    #[cfg(desktop)]
    let mut current_tray = "idle".to_owned();
    loop {
        std::thread::sleep(next_sleep);
        let state = app.state::<AppState>();
        let manager = match state.manager() {
            Ok(m) => m,
            Err(_) => {
                next_sleep = Duration::from_millis(250);
                if !snapshot_unavailable {
                    snapshot_unavailable = true;
                    emit_to_labels(&app, &["main", "tray"], "snapshot-unavailable", ());
                }
                continue;
            }
        };
        // When-done shell/power actions: desktop only.
        #[cfg(desktop)]
        {
            let quit_handle = app.clone();
            let error_sender = sleep_error_tx.clone();
            let executor = dm_api::when_done::SystemExecutor::with_error_handler(
                move || {
                    let handle = quit_handle.clone();
                    std::thread::spawn(move || handle.exit(0));
                    Ok(())
                },
                move |message| {
                    let _ = error_sender.send(message);
                },
            );
            for event in manager.tick_when_done(when_done_clock.elapsed(), &executor) {
                if matches!(event, dm_api::manager::WhenDoneEvent::Remaining { .. }) {
                    // Keep ticking promptly while a countdown is live.
                    fast_until = Instant::now() + Duration::from_secs(2);
                    let acknowledged = state
                        .when_done_listener
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|at| at.elapsed() <= WHEN_DONE_LISTENER_TTL);
                    if !acknowledged {
                        manager.cancel_when_done();
                        let _ = app.emit_to(
                            "main",
                            "when-done",
                            dm_api::manager::WhenDoneEvent::Error {
                                message: "The countdown interface did not confirm readiness; the action was cancelled.".into(),
                            },
                        );
                        continue;
                    }
                }
                if matches!(
                    event,
                    dm_api::manager::WhenDoneEvent::Remaining { seconds: 30, .. }
                ) {
                    // A hidden or minimized app must not silently run a power action.
                    // If startup has not completed or the window cannot be presented,
                    // disarm the backend instead of bypassing initial readiness.
                    if !state.startup_window.lock().unwrap().complete {
                        manager.cancel_when_done();
                        let _ = app.emit_to(
                            "main",
                            "when-done",
                            dm_api::manager::WhenDoneEvent::Error {
                                message: "The countdown could not be shown during startup; the action was cancelled.".into(),
                            },
                        );
                        continue;
                    }
                    let shown = app
                        .get_webview_window("main")
                        .ok_or_else(|| "main window is unavailable".to_string())
                        .and_then(|window| {
                            window.show().map_err(|e| e.to_string())?;
                            if window.is_minimized().map_err(|e| e.to_string())? {
                                window.unminimize().map_err(|e| e.to_string())?;
                            }
                            window.set_focus().map_err(|e| e.to_string())
                        });
                    if shown.is_err() {
                        manager.cancel_when_done();
                        let _ = app.emit_to(
                            "main",
                            "when-done",
                            dm_api::manager::WhenDoneEvent::Error {
                                message:
                                    "The countdown could not be shown; the action was cancelled."
                                        .into(),
                            },
                        );
                        continue;
                    }
                }
                if app.emit_to("main", "when-done", event).is_err() {
                    // Disarm any pending action if its event cannot be delivered,
                    // and require a fresh listener acknowledgment before retrying.
                    manager.cancel_when_done();
                    *state.when_done_listener.lock().unwrap() = None;
                }
            }
            for message in sleep_error_rx.try_iter() {
                let _ = app.emit_to(
                    "main",
                    "when-done",
                    dm_api::manager::WhenDoneEvent::Error { message },
                );
            }
        }
        let selected = state.selected.lock().unwrap().clone();
        let snap = match build_snapshot(&manager, selected.as_deref()) {
            Ok(snapshot) => {
                if snapshot_unavailable {
                    // Re-emit even an unchanged snapshot so the UI can clear its warning.
                    prev_snapshot = None;
                    snapshot_unavailable = false;
                }
                snapshot
            }
            Err(_) => {
                next_sleep = Duration::from_millis(500);
                if !snapshot_unavailable {
                    snapshot_unavailable = true;
                    emit_to_labels(&app, &["main", "tray"], "snapshot-unavailable", ());
                }
                continue;
            }
        };

        let rows: Vec<Value> = snap["downloads"].as_array().cloned().unwrap_or_default();
        let mut completed_names: Vec<String> = Vec::new();
        let mut completed_ids: Vec<String> = Vec::new();
        let mut failed_names: Vec<String> = Vec::new();
        let mut failed_ids: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut any_active = false;
        for r in &rows {
            let id = r["id"].as_str().unwrap_or_default().to_owned();
            let st = r["state"].as_str().unwrap_or_default().to_owned();
            let name = r["filename"].as_str().unwrap_or("download").to_owned();
            if let Some(prev) = prev_states.get(&id) {
                if prev != &st {
                    if st == "completed" {
                        completed_names.push(name.clone());
                        completed_ids.push(id.clone());
                    } else if st == "failed" {
                        failed_names.push(name.clone());
                        failed_ids.push(id.clone());
                    }
                }
            }
            if matches!(
                st.as_str(),
                "downloading" | "probing" | "queued" | "merging" | "verifying"
            ) {
                any_active = true;
            }
            // Grant the asset protocol exactly the completed media files
            // the preview can play, wherever the user saved them (C4) —
            // never a whole directory tree.
            if st == "completed" {
                if let (Some(save_path), Some(filename)) =
                    (r["save_path"].as_str(), r["filename"].as_str())
                {
                    let previewable = Path::new(filename)
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| {
                            matches!(
                                e.to_ascii_lowercase().as_str(),
                                "mp3"
                                    | "flac"
                                    | "wav"
                                    | "ogg"
                                    | "m4a"
                                    | "opus"
                                    | "aac"
                                    | "mp4"
                                    | "webm"
                                    | "mkv"
                                    | "mov"
                                    | "avi"
                                    | "m4v"
                                    | "ts"
                            )
                        });
                    if previewable {
                        if let Ok(path) = contained_download_file(save_path, filename) {
                            if !granted_asset_files.contains(&path)
                                && app.asset_protocol_scope().allow_file(&path).is_ok()
                            {
                                granted_asset_files.insert(path);
                            }
                        }
                    }
                }
            }
            prev_states.insert(id.clone(), st);
            seen.insert(id);
        }
        prev_states.retain(|id, _| seen.contains(id));
        if !completed_names.is_empty() || !failed_names.is_empty() {
            // A when-done countdown may arm on completion; tick promptly
            // for a few seconds instead of dropping to the idle cadence.
            fast_until = Instant::now() + Duration::from_secs(5);
        }

        if !failed_names.is_empty() {
            #[cfg(desktop)]
            {
                last_failure = Instant::now();
            }
            let _ = app.emit_to(
                "main",
                "download_failed",
                json!({"names": failed_names, "count": failed_names.len()}),
            );
        }
        if !completed_names.is_empty() {
            let _ = app.emit_to(
                "main",
                "download_completed",
                json!({"names": completed_names.clone(), "ids": completed_ids.clone(), "count": completed_names.len()}),
            );
            let (title, body) = if completed_names.len() == 1 {
                ("Download complete".to_owned(), completed_names[0].clone())
            } else {
                (
                    format!("{} downloads completed", completed_names.len()),
                    completed_names.join(", "),
                )
            };
            let notifications_on = match state.manager() {
                Ok(m) => {
                    let store = m.store().lock().unwrap();
                    match store.get_setting("ui_notifications") {
                        Ok(Some(value)) => value != "0",
                        Ok(None) => true,
                        Err(_) => false,
                    }
                }
                Err(_) => false,
            };
            if notifications_on {
                let notification_id =
                    NOTIFICATION_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if completed_ids.len() == 1 {
                    if let Some(id) = completed_ids.first() {
                        if let Ok(mut targets) = NOTIFICATION_TARGETS.lock() {
                            // Bounded session map: an evicted id falls back
                            // to opening the downloads list, never wrong data.
                            if targets.len() >= 128 {
                                targets.clear();
                            }
                            targets.insert(notification_id, id.clone());
                        }
                    }
                }
                let action_type = if completed_ids.len() == 1 {
                    "download-complete-single"
                } else {
                    "download-complete-batch"
                };
                // Android posts its own completion notification with
                // Open-file action (snapshot loop below); avoid doubles.
                #[cfg(not(target_os = "android"))]
                let _ = app
                    .notification()
                    .builder()
                    .title(title)
                    .body(body)
                    .id(notification_id)
                    .action_type_id(action_type)
                    .show();
                #[cfg(desktop)]
                {
                    open_finish_dialog(
                        &app,
                        &json!({
                            "names": completed_names.clone(),
                            "ids": completed_ids.clone(),
                            "count": completed_names.len(),
                        }),
                    );
                }
            }
        }

        // Tray icon + taskbar/dock progress: desktop only.
        #[cfg(desktop)]
        {
            let tray_state = compute_tray_state(&rows, last_failure);
            if tray_state != current_tray {
                current_tray = tray_state.to_owned();
                if let Some(tray) = app.tray_by_id("main") {
                    if let Some(img) = tray_image(tray_state) {
                        let _ = tray.set_icon(Some(img));
                    }
                }
                // Taskbar / dock progress (U2): Windows taskbar, Unity/GNOME, macOS dock.
                if let Some(window) = app.get_webview_window("main") {
                    use tauri::window::{ProgressBarState, ProgressBarStatus};
                    let (status, progress) = match tray_state {
                        "active" => {
                            let mut sum = 0u64;
                            let mut n = 0u64;
                            for r in &rows {
                                let active =
                                    matches!(r["state"].as_str(), Some("downloading" | "probing"));
                                if !active {
                                    continue;
                                }
                                n += 1;
                                if let (Some(size), Some(dl)) =
                                    (r["size"].as_u64(), r["downloaded"].as_u64())
                                {
                                    if size > 0 {
                                        sum += (dl * 100 / size).min(100);
                                    }
                                }
                            }
                            let pct = if n > 0 { (sum / n).min(100) } else { 0 };
                            (ProgressBarStatus::Normal, Some(pct))
                        }
                        "error" => (ProgressBarStatus::Error, None),
                        "paused" => (ProgressBarStatus::Paused, None),
                        _ => (ProgressBarStatus::None, None),
                    };
                    let _ = window.set_progress_bar(ProgressBarState {
                        status: Some(status),
                        progress,
                    });
                }
            }
        }

        // Android: FGS progress + notification actions, completion/
        // failure notifications, Wi-Fi-only enforcement.
        #[cfg(target_os = "android")]
        {
            for (action, id) in dm_media::android::drain_actions() {
                let targets: Vec<String> = if id.is_empty() {
                    rows.iter()
                        .filter(|r| {
                            matches!(
                                r["state"].as_str(),
                                Some(
                                    "downloading"
                                        | "probing"
                                        | "queued"
                                        | "paused"
                                        | "merging"
                                        | "verifying"
                                )
                            )
                        })
                        .filter_map(|r| r["id"].as_str().map(str::to_owned))
                        .collect()
                } else {
                    vec![id.clone()]
                };
                for t in &targets {
                    match action.as_str() {
                        "pause" => {
                            let _ = manager.pause(t);
                        }
                        "resume" | "retry" => {
                            let _ = manager.resume(t);
                        }
                        "cancel" => {
                            let _ = manager.cancel(t);
                        }
                        _ => {}
                    }
                }
                // Media jobs too (1.0.4): notification Pause/Resume/
                // Cancel previously only touched direct downloads, so
                // a TikTok download ignored the notification buttons.
                if let Ok(media) = dispatch_command(&manager, "media_jobs", &json!({})) {
                    if let Some(items) = media["items"].as_array() {
                        for job in items {
                            let (Some(jid), Some(jstate)) =
                                (job["id"].as_str(), job["state"].as_str())
                            else {
                                continue;
                            };
                            if !id.is_empty() && id != jid {
                                continue;
                            }
                            match action.as_str() {
                                "pause"
                                    if matches!(
                                        jstate,
                                        "extracting"
                                            | "downloading_video"
                                            | "downloading_audio"
                                            | "merging"
                                            | "post_processing"
                                    ) =>
                                {
                                    let _ = dispatch_command(
                                        &manager,
                                        "media_pause",
                                        &json!({"id": jid}),
                                    );
                                }
                                "resume" if jstate == "paused" => {
                                    let _ = dispatch_command(
                                        &manager,
                                        "media_resume",
                                        &json!({"id": jid}),
                                    );
                                }
                                "retry" if jstate == "failed" => {
                                    if let Some(u) = job["url"].as_str() {
                                        let _ = dispatch_command(
                                            &manager,
                                            "media_download",
                                            &json!({"url": u, "preset": "best", "mode": "delegate",
                                                    "title": job["title"], "thumbnail": job["thumbnail"]}),
                                        );
                                    }
                                }
                                "cancel"
                                    if matches!(
                                        jstate,
                                        "queued"
                                            | "extracting"
                                            | "downloading_video"
                                            | "downloading_audio"
                                            | "merging"
                                            | "post_processing"
                                            | "paused"
                                    ) =>
                                {
                                    let _ = dispatch_command(
                                        &manager,
                                        "media_cancel",
                                        &json!({"id": jid}),
                                    );
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            // Offline: pause active downloads (they show "Waiting for
            // connection" in the UI) and auto-resume when back online.
            // Only downloads we paused here are resumed — a user's own
            // pause is never undone.
            {
                let status = dm_media::android::system_status();
                let connected = status["connected"].as_bool();
                if connected == Some(false) {
                    for r in &rows {
                        if matches!(r["state"].as_str(), Some("downloading" | "probing")) {
                            if let Some(id) = r["id"].as_str() {
                                if manager.pause(id).is_ok() {
                                    offline_paused.insert(id.to_owned());
                                }
                            }
                        }
                    }
                    if let Ok(media) = dispatch_command(&manager, "media_jobs", &json!({})) {
                        if let Some(items) = media["items"].as_array() {
                            for job in items {
                                let state = job["state"].as_str().unwrap_or("");
                                if matches!(
                                    state,
                                    "extracting" | "downloading_video" | "downloading_audio"
                                ) {
                                    if let Some(id) = job["id"].as_str() {
                                        if dispatch_command(
                                            &manager,
                                            "media_pause",
                                            &json!({"id": id}),
                                        )
                                        .is_ok()
                                        {
                                            offline_media_paused.insert(id.to_owned());
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else if connected == Some(true) {
                    for id in offline_paused.drain().collect::<Vec<_>>() {
                        let _ = manager.resume(&id);
                    }
                    for id in offline_media_paused.drain().collect::<Vec<_>>() {
                        let _ = dispatch_command(&manager, "media_resume", &json!({"id": id}));
                    }
                }
            }
            let wifi_only = {
                let store = manager.store().lock().unwrap();
                matches!(store.get_setting("ui_wifi_only"), Ok(Some(v)) if v == "1")
            };
            if wifi_only {
                let status = dm_media::android::system_status();
                let metered = status["metered"].as_bool().unwrap_or(false)
                    || (status["connected"].as_bool() == Some(true)
                        && status["wifi"].as_bool() != Some(true));
                if metered {
                    for r in &rows {
                        if matches!(r["state"].as_str(), Some("downloading" | "probing")) {
                            if let Some(id) = r["id"].as_str() {
                                if manager.pause(id).is_ok() {
                                    wifi_paused.insert(id.to_owned());
                                }
                            }
                        }
                    }
                } else if !wifi_paused.is_empty() {
                    for id in wifi_paused.drain().collect::<Vec<_>>() {
                        let _ = manager.resume(&id);
                    }
                }
            }
            let notifications_on = {
                let store = manager.store().lock().unwrap();
                !matches!(store.get_setting("ui_notifications"), Ok(Some(v)) if v == "0")
            };
            // Publish completed downloads to the picked SAF folder or
            // MediaStore Downloads/Getrix (transition-only: history
            // from before this feature is not mass-copied on launch),
            // then notify with the published copy as the tap target.
            for (name, id) in completed_names.iter().zip(completed_ids.iter()) {
                if let Some(root) = rows
                    .iter()
                    .find(|r| r["id"].as_str() == Some(id.as_str()))
                    .and_then(|r| {
                        let sp = r["save_path"].as_str()?;
                        let f = r["filename"].as_str()?;
                        contained_download_file(sp, f).ok()
                    })
                {
                    android_publish_and_notify(name.clone(), root, notifications_on);
                } else if notifications_on {
                    dm_media::android::notify_complete(name, "");
                }
            }
            if notifications_on {
                for (name, id) in failed_names.iter().zip(failed_ids.iter()) {
                    dm_media::android::notify_failed(name, id);
                }
            }
            // Media (yt-dlp) jobs live outside the downloads table;
            // publish on the transition to done. Jobs are in-memory
            // only, so a first-sight "done" is a job that started and
            // finished between checks, never old history.
            if media_check_at.elapsed() >= Duration::from_millis(250) {
                media_check_at = Instant::now();
                if let Ok(media) = dispatch_command(&manager, "media_jobs", &json!({})) {
                    let mut seen_media: HashSet<String> = HashSet::new();
                    if let Some(items) = media["items"].as_array() {
                        for job in items {
                            let (Some(id), Some(state)) =
                                (job["id"].as_str(), job["state"].as_str())
                            else {
                                continue;
                            };
                            seen_media.insert(id.to_owned());
                            let was_done = prev_media_states.get(id).is_some_and(|p| p == "done");
                            let was_failed =
                                prev_media_states.get(id).is_some_and(|p| p == "failed");
                            if state == "failed" && !was_failed && notifications_on {
                                let name = job["title"]
                                    .as_str()
                                    .unwrap_or("Media download")
                                    .to_string();
                                dm_media::android::notify_failed(&name, id);
                            }
                            if state == "done" && !was_done {
                                if let Some(final_path) = job["final_path"].as_str() {
                                    let root = PathBuf::from(final_path);
                                    let name = root
                                        .file_name()
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| "Media download".into());
                                    android_publish_and_notify(name, root, notifications_on);
                                }
                            }
                            prev_media_states.insert(id.to_owned(), state.to_owned());
                        }
                    }
                    prev_media_states.retain(|id, _| seen_media.contains(id));
                    // FGS summary: social/media progress must show in
                    // the notification, not only direct downloads.
                    let (mut count, mut dl, mut total) = (0usize, 0u64, 0u64);
                    let mut title = String::new();
                    let mut detail = String::new();
                    let mut percent: i32 = -1;
                    let mut thumb = String::new();
                    let mut paused_media = 0usize;
                    if let Some(items) = media["items"].as_array() {
                        for job in items {
                            let state = job["state"].as_str().unwrap_or("");
                            if state == "paused" {
                                paused_media += 1;
                            }
                            if !matches!(
                                state,
                                "queued"
                                    | "extracting"
                                    | "downloading_video"
                                    | "downloading_audio"
                                    | "merging"
                                    | "post_processing"
                            ) {
                                continue;
                            }
                            count += 1;
                            let p = &job["progress"];
                            dl += p["downloaded_bytes"].as_u64().unwrap_or(0);
                            total += p["total_bytes"]
                                .as_u64()
                                .or_else(|| p["total_bytes_estimate"].as_u64())
                                .unwrap_or(0);
                            if title.is_empty() {
                                title = job["title"]
                                    .as_str()
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_owned)
                                    .or_else(|| {
                                        p["filename"]
                                            .as_str()
                                            .and_then(|s| s.rsplit(['/', '\\']).next())
                                            .map(str::to_owned)
                                    })
                                    .unwrap_or_else(|| "Media download".to_owned());
                                thumb = job["thumbnail"].as_str().unwrap_or_default().to_owned();
                                // Weighted overall % (video+audio+merge),
                                // never the raw per-stream ratio.
                                if let Some(o) = p["overall_percent"].as_f64() {
                                    percent = o.round().clamp(0.0, 100.0) as i32;
                                }
                                let stage = p["phase"].as_str().unwrap_or(match state {
                                    "extracting" => "Checking link",
                                    "downloading_audio" => "Downloading audio",
                                    "merging" => "Merging",
                                    "post_processing" => "Finishing",
                                    "queued" => "Queued",
                                    _ => "Downloading video",
                                });
                                let speed = p["speed"].as_f64().filter(|s| *s > 0.0);
                                let eta = p["eta_seconds"].as_f64().filter(|e| *e > 0.0);
                                let mb = p["downloaded_bytes"]
                                    .as_u64()
                                    .filter(|b| *b > 0)
                                    .map(|b| format!("{:.1} MB", b as f64 / 1_000_000.0));
                                detail = match (mb, speed, eta) {
                                    (Some(mb), Some(s), Some(e)) => format!(
                                        "{stage} · {mb} · {:.1} MB/s · {} left",
                                        s / 1_000_000.0,
                                        if e >= 60.0 {
                                            format!(
                                                "{}m {:02}s",
                                                (e / 60.0) as u64,
                                                (e % 60.0) as u64
                                            )
                                        } else {
                                            format!("{}s", e.round() as u64)
                                        },
                                    ),
                                    (Some(mb), Some(s), None) => {
                                        format!("{stage} · {mb} · {:.1} MB/s", s / 1_000_000.0)
                                    }
                                    (Some(mb), None, _) => format!("{stage} · {mb}"),
                                    (None, Some(s), _) => {
                                        format!("{stage} · {:.1} MB/s", s / 1_000_000.0)
                                    }
                                    _ => stage.to_owned(),
                                };
                            }
                        }
                    }
                    media_fgs = (
                        count,
                        dl,
                        total,
                        title,
                        detail,
                        percent,
                        thumb,
                        paused_media,
                    );
                }
            }
            let active_rows: Vec<&Value> = rows
                .iter()
                .filter(|r| {
                    matches!(
                        r["state"].as_str(),
                        Some("downloading" | "probing" | "queued" | "merging" | "verifying")
                    )
                })
                .collect();
            let paused_rows = rows
                .iter()
                .filter(|r| r["state"].as_str() == Some("paused"))
                .count()
                + media_fgs.7;
            if active_rows.is_empty() && paused_rows == 0 && media_fgs.0 == 0 {
                if fgs_last.is_some() {
                    dm_media::android::fgs_stop();
                    fgs_last = None;
                }
            } else {
                let paused = active_rows.is_empty() && media_fgs.0 == 0;
                let (mut dl, mut total) = (media_fgs.1, media_fgs.2);
                for r in &active_rows {
                    dl += r["downloaded"].as_u64().unwrap_or(0);
                    total += r["size"].as_u64().unwrap_or(0);
                }
                // Single media job: its weighted overall %. Mixed/
                // direct: byte ratio. (Raw media bytes jump when the
                // audio stream starts — the 1.0.4 progress bug.)
                let percent = if media_fgs.0 == 1 && active_rows.is_empty() && media_fgs.5 >= 0 {
                    media_fgs.5
                } else if total > 0 {
                    ((dl * 100) / total).min(100) as i32
                } else {
                    -1
                };
                let title = if paused {
                    format!(
                        "{paused_rows} download{} paused",
                        if paused_rows == 1 { "" } else { "s" }
                    )
                } else if active_rows.len() + media_fgs.0 == 1 && media_fgs.0 == 1 {
                    media_fgs.3.clone()
                } else if active_rows.len() == 1 && media_fgs.0 == 0 {
                    active_rows[0]["filename"]
                        .as_str()
                        .unwrap_or("Downloading")
                        .to_owned()
                } else {
                    format!("{} downloads", active_rows.len() + media_fgs.0)
                };
                let detail = if percent >= 0 && !media_fgs.4.is_empty() {
                    format!("{percent}% · {}", media_fgs.4)
                } else if percent >= 0 {
                    format!("{percent}%")
                } else {
                    media_fgs.4.clone()
                };
                let key = (title.clone(), percent, paused, detail.clone());
                if fgs_last.as_ref() != Some(&key) && fgs_at.elapsed() >= Duration::from_millis(500)
                {
                    dm_media::android::fgs_update_thumb(
                        &title,
                        percent,
                        paused,
                        &detail,
                        &media_fgs.6,
                    );
                    fgs_last = Some(key);
                    fgs_at = Instant::now();
                }
            }
        }

        if prev_snapshot.as_ref() != Some(&snap) {
            let _ = app.emit_to("main", "snapshot", &snap);
            #[cfg(desktop)]
            {
                let _ = app.emit_to("tray", "snapshot", tray_snapshot(&snap));
            }
            prev_snapshot = Some(snap);
        }
        // Idle cadence (C11): full rebuilds at 10 Hz only while something
        // is transferring or a countdown is live. Idle-but-visible polls
        // at 2 Hz so external adds still appear promptly; hidden to tray
        // backs off to 0.5 Hz (completion still wakes via any_active).
        next_sleep = if any_active || media_fgs.0 > 0 || Instant::now() < fast_until {
            Duration::from_millis(100)
        } else if ["main", "tray"].iter().any(|label| {
            app.get_webview_window(label)
                .and_then(|w| w.is_visible().ok())
                .unwrap_or(false)
        }) {
            Duration::from_millis(500)
        } else {
            Duration::from_millis(2000)
        };
    }
}

#[cfg(desktop)]
struct ArboardSource {
    clip: Mutex<Option<arboard::Clipboard>>,
}

#[cfg(desktop)]
impl ClipboardSource for ArboardSource {
    fn current_text(&self) -> Option<String> {
        let mut guard = self.clip.lock().unwrap();
        if guard.is_none() {
            *guard = arboard::Clipboard::new().ok();
        }
        guard.as_mut().and_then(|c| c.get_text().ok())
    }
}

#[cfg(desktop)]
fn clipboard_thread(app: tauri::AppHandle) {
    let source = ArboardSource {
        clip: Mutex::new(None),
    };
    let mut last: Option<String> = None;
    loop {
        std::thread::sleep(Duration::from_millis(900));
        let state = app.state::<AppState>();
        let enabled = match state.manager() {
            Ok(m) => {
                let store = m.store().lock().unwrap();
                match store.get_setting("ui_clipboard_watch") {
                    Ok(Some(value)) => value != "0",
                    Ok(None) => true,
                    Err(_) => false,
                }
            }
            Err(_) => false,
        };
        if !enabled {
            last = None;
            continue;
        }
        if let Some(url) = detect_clipboard_url(&source) {
            if last.as_deref() != Some(url.as_str()) {
                last = Some(url.clone());
                emit_to_labels(
                    &app,
                    &["main", "add-dialog"],
                    "clipboard_url_detected",
                    json!({"url": url.as_str()}),
                );
                // IDM-style: a freshly copied link opens the separate
                // download dialog once the backend is ready.
                let ready = app
                    .try_state::<AppState>()
                    .map(|s| s.startup_window.lock().unwrap().complete)
                    .unwrap_or(false);
                if ready {
                    if let Err(e) = open_add_dialog(&app, Some(&url), false) {
                        eprintln!("getrix: clipboard download dialog: {e}");
                    }
                }
            }
        }
    }
}

fn url_from_deep_link(raw: &str) -> Option<String> {
    // In-app routes (getrix://media?url=…, getrix://settings/…) pass
    // through whole so the UI can navigate; a bare link capture
    // (getrix://?url=…) carries only its percent-encoded target.
    if let Some(rest) = raw.strip_prefix("getrix://") {
        let host_end = rest.find(|c| c == '/' || c == '?').unwrap_or(rest.len());
        if host_end > 0 {
            return Some(raw.to_string());
        }
    }
    let (_, query) = raw.split_once('?')?;
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "url" {
                return Some(dm_engine::util::percent_decode(v));
            }
        }
    }
    None
}

fn handle_deep_link(app: &tauri::AppHandle, raw: &str) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };
    let url = if raw.len() <= 65_536 {
        url_from_deep_link(raw)
    } else {
        None
    };
    // In-app routes (media picker, settings) are not silent link captures:
    // they must surface the main window so the user sees the destination.
    let is_route = url.as_deref().is_some_and(|u| u.starts_with("getrix://"));
    {
        let mut pending = state.pending_deep_links.lock().unwrap();
        if let Some(url) = url {
            if pending.links.len() < 16 {
                pending.links.push(url);
            } else {
                pending.dropped = pending.dropped.saturating_add(1);
            }
        } else if raw.len() > 65_536 {
            pending.dropped = pending.dropped.saturating_add(1);
        } else {
            return;
        }
        {
            let mut startup = state.startup_window.lock().unwrap();
            if !startup.complete {
                startup.deep_link_capture = true;
            }
        }
    }
    // IDM-style: a captured link must not surface the full app. The main
    // window (even when hidden) drains the queue and opens only the
    // compact download dialog; if main is gone the fallback below opens
    // that dialog directly.
    let main_alive = app.get_webview_window("main").is_some();
    if main_alive {
        let _ = app.emit_to("main", "deep_link_available", ());
        if is_route {
            show_main(app);
        }
    } else {
        let next = {
            let mut pending = state.pending_deep_links.lock().unwrap();
            if pending.links.len() == 1 {
                pending.links.pop()
            } else {
                None
            }
        };
        match next {
            // A route needs the main window; requeue it and surface the
            // app — the UI drains the queue once it has subscribed.
            Some(next) if next.starts_with("getrix://") => {
                {
                    let mut pending = state.pending_deep_links.lock().unwrap();
                    if pending.links.len() < 16 {
                        pending.links.push(next);
                    } else {
                        pending.dropped = pending.dropped.saturating_add(1);
                    }
                }
                show_main(app);
            }
            Some(next) => {
                if let Err(e) = open_add_dialog(app, Some(&next), true) {
                    eprintln!("getrix: deep-link download dialog: {e}");
                    let mut pending = state.pending_deep_links.lock().unwrap();
                    if pending.links.len() < 16 {
                        pending.links.push(next);
                    } else {
                        pending.dropped = pending.dropped.saturating_add(1);
                    }
                }
            }
            None => {}
        }
    }
}

#[cfg(desktop)]
fn request_add_dialog(app: &tauri::AppHandle) {
    // The add dialog is its own window now; no need to surface the main
    // window just to host a modal.
    if let Err(e) = open_add_dialog(app, None, false) {
        eprintln!("getrix: add dialog: {e}");
    }
}

#[tauri::command]
fn take_pending_add_dialog(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<bool, Value> {
    require_main_window(&window)?;
    Ok(std::mem::take(
        &mut *state.pending_add_dialog.lock().unwrap(),
    ))
}

#[tauri::command]
fn open_add_dialog_window(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    url: Option<String>,
) -> Result<(), String> {
    require_main_window(&window).map_err(|_| "main window required".to_owned())?;
    if let Some(url) = &url {
        check_len_str("url", url, 65_536)?;
    }
    open_add_dialog(&app, url.as_deref(), true)
}

/// Quick-download sheet Start (Android): execute in the Rust core
/// directly, NOT via the WebView store. The old path queued the
/// request for the UI and backgrounded the app 1.8 s later; on a
/// cold start the WebView often had not loaded/subscribed yet (and
/// JS is throttled once backgrounded), so Start silently did
/// nothing on Qasim's phone. Returns false only when the manager is
/// not ready yet, so the poller retries instead of dropping it.
#[cfg(target_os = "android")]
fn execute_quick_start(app: &tauri::AppHandle, raw: &str) -> bool {
    let Some(state) = app.try_state::<AppState>() else {
        return false;
    };
    let manager = match state.manager() {
        Ok(m) => m,
        Err(_) => return false, // still booting: retry next poll
    };
    let parsed: Value = match serde_json::from_str(raw.trim_start_matches("getrixquick:")) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("getrix: quick-start bad payload: {e}");
            dm_media::android::notify_failed("Quick download couldn't start", "");
            return true;
        }
    };
    let kind = parsed
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("media");
    let url = parsed.get("url").and_then(Value::as_str).unwrap_or("");
    let preset = parsed
        .get("preset")
        .and_then(Value::as_str)
        .unwrap_or("best");
    if url.is_empty() {
        dm_media::android::notify_failed("Quick download couldn't start", "");
        return true;
    }
    // FGS first, while we may still be foreground: Android 12+
    // blocks background FGS starts, and without it OriginOS can
    // kill the process once the sheet returns to the previous app.
    dm_media::android::fgs_update("Downloading", -1, false, "Starting…");
    let mut results: Vec<Result<Value, DmError>> = Vec::new();
    match kind {
        "media" => {
            let entries: Vec<String> = parsed
                .get("entries")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .filter(|v: &Vec<String>| !v.is_empty())
                .unwrap_or_else(|| vec![url.to_owned()]);
            for u in entries {
                let mut payload = json!({"url": u, "preset": preset, "mode": "delegate"});
                if let Some(title) = parsed.get("title").and_then(Value::as_str) {
                    payload["title"] = json!(title);
                }
                if let Some(thumb) = parsed.get("thumbnail").and_then(Value::as_str) {
                    payload["thumbnail"] = json!(thumb);
                }
                // Real probed quality from the quick sheet: the
                // selector already carries its audio leg (explicit
                // video+audio merge pair or a combined file).
                if let Some(sel) = parsed.get("format_selector").and_then(Value::as_str) {
                    payload["format_selector"] = json!(sel);
                }
                if let Some(ids) = parsed.get("format_ids").and_then(Value::as_array) {
                    payload["format_ids"] = json!(ids);
                }
                let merge = parsed
                    .get("merge_output_format")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| (preset != "audio").then(|| "mp4".to_owned()));
                if let Some(merge) = merge {
                    payload["merge_output_format"] = json!(merge);
                }
                results.push(dispatch_command(&manager, "media_download", &payload));
            }
        }
        "torrent" => {
            let (cmd, payload) = if url.starts_with("magnet:") {
                ("torrent_add_magnet", json!({"magnet": url}))
            } else {
                ("torrent_add_url", json!({"url": url}))
            };
            results.push(dispatch_command(&manager, cmd, &payload));
        }
        _ => results.push(dispatch_command(
            &manager,
            "add_download",
            &json!({"url": url}),
        )),
    }
    let failed = results.iter().filter(|r| r.is_err()).count();
    for r in &results {
        match r {
            Ok(v) => eprintln!("getrix: quick-start started: {v}"),
            Err(e) => eprintln!("getrix: quick-start failed: {} {}", e.code, e.message),
        }
    }
    if failed > 0 && failed == results.len() {
        // Never silent: visible failure notification, tap opens app
        // where the user can retry from Add.
        dm_media::android::notify_failed(
            "Quick download couldn't start — tap to retry in Getrix",
            "",
        );
        dm_media::android::fgs_stop();
    }
    let _ = app.emit_to("main", "deep_link_available", ());
    true
}

#[tauri::command]
fn take_pending_deep_links(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, Value> {
    require_main_window(&window)?;
    // Android share/deep-link intents queue in Kotlin GetrixBridge;
    // drain them here (magnet/.torrent route to external-torrent flow).
    #[cfg(target_os = "android")]
    {
        let app = window.app_handle().clone();
        for link in dm_media::android::drain_incoming_links() {
            if link.starts_with("getrixquick:") {
                // Core executes it; never hand to the (possibly
                // backgrounded) WebView. Not-ready is retried by
                // the poller via requeue below.
                if !execute_quick_start(&app, &link) {
                    let mut pending = state.pending_deep_links.lock().unwrap();
                    if pending.links.len() < 16 {
                        pending.links.push(link);
                    }
                }
            } else if link.starts_with("magnet:?") || link.ends_with(".torrent") {
                handle_external_torrent(&app, &link, None);
            } else if link.starts_with("getrix://") {
                handle_deep_link(&app, &link);
            } else {
                let mut pending = state.pending_deep_links.lock().unwrap();
                if pending.links.len() < 16 {
                    pending.links.push(link);
                }
            }
        }
    }
    let mut pending = state.pending_deep_links.lock().unwrap();
    // getrixquick: entries are core-executed (poller retries until
    // the manager is ready); never leak them to the WebView store.
    let (quick, links): (Vec<String>, Vec<String>) = std::mem::take(&mut pending.links)
        .into_iter()
        .partition(|l| l.starts_with("getrixquick:"));
    pending.links = quick;
    Ok(json!({
        "links": links,
        "dropped": std::mem::take(&mut pending.dropped),
    }))
}

// Queue external inputs until the UI has subscribed, including cold starts.
fn handle_external_torrent(app: &tauri::AppHandle, raw: &str, cwd: Option<&str>) {
    use std::io::Read;
    let mut recognized = raw.starts_with("magnet:?");
    let input =
        if recognized {
            if raw.len() <= 65_536 {
                Some(json!({"kind":"magnet", "url":raw}))
            } else {
                None
            }
        } else {
            let path = if raw.starts_with("file:") {
                tauri::Url::parse(raw)
                    .ok()
                    .and_then(|url| url.to_file_path().ok())
            } else {
                let path = PathBuf::from(raw);
                Some(if path.is_relative() {
                    cwd.map(PathBuf::from).unwrap_or_default().join(path)
                } else {
                    path
                })
            };
            path.and_then(|path| {
            if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("torrent")) { return None; }
            recognized = true;
            let mut bytes = Vec::new();
            std::fs::File::open(&path).ok()?.take(512 * 1024 + 1).read_to_end(&mut bytes).ok()?;
            if bytes.len() > 512 * 1024 { return None; }
            Some(json!({"kind":"file", "name":path.file_name()?.to_string_lossy(), "bytes":bytes}))
        })
        };
    if !recognized {
        return;
    }
    if let Some(state) = app.try_state::<AppState>() {
        let mut pending = state.pending_torrents.lock().unwrap();
        match input {
            Some(item) if pending.items.len() < 16 => pending.items.push(item),
            _ => pending.rejected = pending.rejected.saturating_add(1),
        }
        drop(pending);
        show_main(app);
        let _ = app.emit_to("main", "external_torrent_available", ());
    }
}

#[tauri::command]
fn take_external_torrents(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, Value> {
    require_main_window(&window)?;
    let mut pending = state.pending_torrents.lock().unwrap();
    Ok(json!({
        "items": std::mem::take(&mut pending.items),
        "rejected": std::mem::take(&mut pending.rejected),
    }))
}

#[cfg(desktop)]
fn toggle_tray_window(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("tray") {
        if w.is_visible().unwrap_or(false) {
            let _ = w.hide();
        } else {
            let _ = w.show();
            let _ = w.set_focus();
        }
    }
}

#[cfg(desktop)]
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The separate, IDM-style download dialog window. Focused if it is
/// already open; `refresh_existing` refills its URL field (deep links),
/// while clipboard captures only steal focus so typing is preserved.
#[cfg(desktop)]
fn open_add_dialog(
    app: &tauri::AppHandle,
    url: Option<&str>,
    refresh_existing: bool,
) -> Result<(), String> {
    if let Some(w) = app.get_webview_window("add-dialog") {
        if refresh_existing {
            if let Some(url) = url {
                let _ = w.emit("add_dialog_url", json!({ "url": url }));
            }
        }
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return Ok(());
    }
    let page = match url {
        Some(u) => format!("dialog.html?url={}", percent_encode(u)),
        None => "dialog.html".to_string(),
    };
    let w = WebviewWindowBuilder::new(app, "add-dialog", WebviewUrl::App(page.into()))
        .title("Getrix — Download File Info")
        .inner_size(520.0, 540.0)
        .min_inner_size(440.0, 400.0)
        .resizable(true)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .center()
        .build()
        .map_err(|e| format!("cannot open the add-download window: {e}"))?;
    let _ = w.show();
    Ok(())
}

/// Mobile: there is no separate add-dialog window. Queue the request
/// for the single main window (drained via `take_pending_add_dialog`
/// / `take_pending_deep_links`) and nudge it if it is already up; the
/// mobile UI presents its Add sheet. Never drops the URL silently:
/// it joins the same bounded pending-deep-link queue as share intents.
#[cfg(mobile)]
fn open_add_dialog(
    app: &tauri::AppHandle,
    url: Option<&str>,
    _refresh_existing: bool,
) -> Result<(), String> {
    let state = app
        .try_state::<AppState>()
        .ok_or_else(|| "Getrix is still starting".to_owned())?;
    if let Some(url) = url {
        let mut pending = state.pending_deep_links.lock().unwrap();
        if pending.links.len() < 16 {
            pending.links.push(url.to_owned());
        } else {
            pending.dropped = pending.dropped.saturating_add(1);
        }
    }
    *state.pending_add_dialog.lock().unwrap() = true;
    let _ = app.emit_to("main", "deep_link_available", ());
    Ok(())
}

/// The separate, IDM-style "Download complete" dialog (our theming).
/// Bottom-right above the taskbar; reuses the window for later batches.
#[cfg(desktop)]
fn open_finish_dialog(app: &tauri::AppHandle, payload: &Value) {
    if let Some(w) = app.get_webview_window("finish-dialog") {
        let _ = w.emit("finish_dialog_show", payload);
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
        return;
    }
    let page = format!("finish.html?d={}", percent_encode(&payload.to_string()));
    let built = WebviewWindowBuilder::new(app, "finish-dialog", WebviewUrl::App(page.into()))
        .title("Getrix — Download complete")
        .inner_size(420.0, 236.0)
        .resizable(false)
        .decorations(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .build();
    match built {
        Ok(w) => {
            if let Ok(Some(m)) = w.primary_monitor() {
                let size = m.size();
                let scale = m.scale_factor();
                let x = (size.width as f64 - 420.0 * scale - 16.0 * scale).round() as i32;
                let y = (size.height as f64 - 236.0 * scale - 64.0 * scale).round() as i32;
                let _ = w.set_position(tauri::PhysicalPosition::new(x.max(0), y.max(0)));
            } else {
                let _ = w.center();
            }
            let _ = w.show();
        }
        Err(e) => eprintln!("getrix: finish dialog: {e}"),
    }
}

fn dm_err_value(e: DmError) -> Value {
    serde_json::to_value(e).unwrap_or(Value::Null)
}

fn forbidden() -> Value {
    dm_err_value(DmError::new(
        "forbidden",
        "this window may not call that command",
    ))
}

/// Window-scope gate for privileged IPC (C3): auxiliary windows render
/// untrusted filenames/URLs, so each command names the labels allowed to
/// call it. Custom Tauri commands are not capability-gated, making this
/// check the actual boundary.
fn require_window(window: &tauri::WebviewWindow, labels: &[&str]) -> Result<(), Value> {
    if labels.contains(&window.label()) {
        Ok(())
    } else {
        Err(forbidden())
    }
}

fn invalid(message: impl Into<String>) -> Value {
    dm_err_value(DmError::new("invalid", message.into()))
}

/// IPC input caps (S3): ids are short opaque strings, never free text.
fn check_id(id: &str) -> Result<(), Value> {
    if id.is_empty() || id.len() > 128 || id.chars().any(|c| c.is_control()) {
        return Err(invalid("invalid download id"));
    }
    Ok(())
}

fn check_opt_id(id: &Option<String>) -> Result<(), Value> {
    match id {
        Some(id) => check_id(id),
        None => Ok(()),
    }
}

fn check_len(name: &str, value: &str, max: usize) -> Result<(), Value> {
    if value.len() > max {
        return Err(invalid(format!("{name} is too long")));
    }
    Ok(())
}

fn check_len_str(name: &str, value: &str, max: usize) -> Result<(), String> {
    if value.len() > max {
        return Err(format!("{name} is too long"));
    }
    Ok(())
}

fn emit_to_labels<S: serde::Serialize + Clone>(
    app: &tauri::AppHandle,
    labels: &[&str],
    event: &str,
    payload: S,
) {
    for label in labels {
        let _ = app.emit_to(*label, event, payload.clone());
    }
}

/// Resolve a download's file with containment (S2): the stored filename
/// must be a relative path of normal components, and the canonicalized
/// result must stay inside the canonicalized save folder and exist.
fn contained_download_file(save_path: &str, filename: &str) -> Result<PathBuf, Value> {
    let rel = Path::new(filename);
    let mut components = rel.components().peekable();
    if components.peek().is_none()
        || !rel
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return Err(dm_err_value(DmError::new(
            "no_file",
            "download file name is not a plain relative path",
        )));
    }
    let base = std::fs::canonicalize(save_path)
        .map_err(|_| dm_err_value(DmError::new("no_file", "download folder no longer exists")))?;
    let path = std::fs::canonicalize(base.join(rel))
        .map_err(|_| dm_err_value(DmError::new("no_file", "download file no longer exists")))?;
    if !path.starts_with(&base) {
        return Err(dm_err_value(DmError::new(
            "no_file",
            "download file is outside its save folder",
        )));
    }
    Ok(path)
}

/// Minimal snapshot for auxiliary windows: no headers, cookies, referer,
/// save paths or checksums ever leave the main window (C4).
fn tray_snapshot(snap: &Value) -> Value {
    let rows: Vec<Value> = snap["downloads"]
        .as_array()
        .map(|rows| {
            rows.iter()
                // Private rows never reach auxiliary windows.
                .filter(|r| r["private"] != json!(true))
                .map(|r| {
                    // Strip query/fragment: signed-URL tokens in
                    // them are credentials the tray does not need.
                    let url = r["url"]
                        .as_str()
                        .map(|u| u.split(['?', '#']).next().unwrap_or(u).to_owned())
                        .unwrap_or_default();
                    json!({
                        "id": r["id"],
                        "url": url,
                        "filename": r["filename"],
                        "size": r["size"],
                        "downloaded": r["downloaded"],
                        "state": r["state"],
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let total = rows.len();
    json!({"downloads": rows, "total": total})
}

// ---- Tauri commands ----------------------------------------------------

// `async`: run dispatch on Tauri's thread pool, not the main thread.
// A plain synchronous command executes on the main thread, so a
// media_probe (yt-dlp, up to its 30 s deadline) froze the whole
// window — no spinner paint, no error toast — for its entire run,
// and queued every 1 s media-jobs poll behind it (Windows Media
// view silent failure). dispatch_command is already called
// concurrently by the HTTP/extension server threads.
#[tauri::command(async)]
fn command(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    cmd_type: String,
    payload: Value,
) -> Result<Value, Value> {
    check_len("cmd_type", &cmd_type, 64)?;
    // Cap IPC payload size (S3). The largest legitimate payload is a
    // .torrent file (512 KiB, base64) or a batch of URLs.
    if serde_json::to_string(&payload)
        .map(|p| p.len())
        .unwrap_or(usize::MAX)
        > 4 * 1024 * 1024
    {
        return Err(invalid("payload is too large"));
    }
    // Per-window command allowlists (C3): the tray can pause/resume/add,
    // the standalone add dialog can run its add flow, main is unrestricted.
    let allowed = match window.label() {
        "main" => true,
        "tray" => matches!(cmd_type.as_str(), "pause" | "resume" | "add_download"),
        "add-dialog" => matches!(
            cmd_type.as_str(),
            "add_download"
                | "add_batch"
                | "probe_url"
                | "media_supported"
                | "lookup_source"
                | "torrent_add_magnet"
                | "torrent_add_file"
                | "get_settings"
                | "queue_list"
                | "category_list"
                | "rule_list"
        ),
        _ => false,
    };
    if !allowed {
        return Err(forbidden());
    }
    let manager = state.manager().map_err(dm_err_value)?;
    // Only the main window has Desktop authority; tray/add-dialog
    // dispatch as Auxiliary (command + field allowlists, private
    // rows hidden, settings subset, configured save folders only).
    let caller = if window.label() == "main" {
        Caller::Desktop
    } else {
        Caller::Auxiliary
    };
    dispatch_command_for_caller(&manager, caller, &cmd_type, &payload).map_err(dm_err_value)
}

#[tauri::command]
fn get_snapshot(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    selected_id: Option<String>,
) -> Result<Value, Value> {
    require_window(&window, &["main", "tray", "splash"])?;
    check_opt_id(&selected_id)?;
    if window.label() != "main" && selected_id.is_some() {
        return Err(forbidden());
    }
    let manager = state.manager().map_err(dm_err_value)?;
    let snap = build_snapshot(&manager, selected_id.as_deref()).map_err(
        |_| json!({"code": "snapshot_unavailable", "message": "Download data is unavailable."}),
    )?;
    // Auxiliary windows never receive credential-adjacent row fields.
    Ok(if window.label() == "main" {
        snap
    } else {
        tray_snapshot(&snap)
    })
}

#[tauri::command]
fn set_selected(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    id: Option<String>,
) -> Result<(), Value> {
    require_main_window(&window)?;
    check_opt_id(&id)?;
    *state.selected.lock().unwrap() = id;
    Ok(())
}

#[tauri::command]
fn get_startup_state(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, Value> {
    require_window(&window, &["main", "splash"])?;
    Ok(json!({
        "ready": *state.ready.lock().unwrap(),
        "error": *state.boot_error.lock().unwrap(),
        "safeMode": state.safe_mode,
        "stepsDone": state.steps_done.lock().unwrap().clone(),
        "interrupted": *state.interrupted.lock().unwrap(),
    }))
}

#[tauri::command]
fn finish_startup(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Result<(), String> {
    require_window(&window, &["main", "splash"])
        .map_err(|_| "main or splash window required".to_owned())?;
    if !*state.ready.lock().unwrap() {
        return Err("Getrix is not ready".into());
    }
    // Serialize completion with open requests so a request received during
    // a minimized launch is not lost between the check and state transition.
    let mut startup = state.startup_window.lock().unwrap();
    if startup.complete {
        return Ok(());
    }
    // A launch driven by a captured link shows only the download dialog
    // (opened once the main webview drains the queue); keep main hidden.
    let capture_only = startup.deep_link_capture && !startup.pending_open;
    if (!state.minimized || startup.pending_open) && !capture_only {
        let main = app
            .get_webview_window("main")
            .ok_or("Main window is unavailable")?;
        main.show()
            .map_err(|e| format!("Cannot show main window: {e}"))?;
        main.set_focus()
            .map_err(|e| format!("Cannot focus main window: {e}"))?;
    }
    startup.deep_link_capture = false;
    if let Some(splash) = app.get_webview_window("splash") {
        splash
            .hide()
            .map_err(|e| format!("Cannot hide startup window: {e}"))?;
    }
    startup.complete = true;
    startup.pending_open = false;
    Ok(())
}

#[tauri::command]
fn quit_app(window: tauri::WebviewWindow, app: tauri::AppHandle) -> Result<(), Value> {
    require_window(&window, &["main", "splash"])?;
    app.exit(0);
    Ok(())
}

#[tauri::command]
fn show_main_window(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: Option<String>,
) -> Result<(), String> {
    require_window(&window, &["main", "tray", "finish-dialog"])
        .map_err(|_| "this window may not show the main window".to_owned())?;
    check_opt_id(&id).map_err(|_| "invalid download id".to_owned())?;
    if !*state.ready.lock().unwrap() || !state.startup_window.lock().unwrap().complete {
        return Err("Getrix is not ready; check the startup window and retry.".into());
    }
    let main = app
        .get_webview_window("main")
        .ok_or("Main window is unavailable")?;
    main.show().map_err(|e| e.to_string())?;
    main.set_focus().map_err(|e| e.to_string())?;
    hide_splash(&app);
    if let Some(id) = id {
        *state.pending_tray_selection.lock().unwrap() = Some(id);
        app.emit_to("main", "tray-navigation-available", ())
            .map_err(|e| e.to_string())?;
    }
    if let Some(w) = app.get_webview_window("tray") {
        let _ = w.hide();
    }
    Ok(())
}

#[tauri::command]
fn take_tray_selection(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Option<String>, Value> {
    require_main_window(&window)?;
    Ok(state.pending_tray_selection.lock().unwrap().take())
}

/// Native-messaging manifest locations per browser (docs/04 §7.7).
#[cfg(desktop)]
fn native_manifest_paths() -> Vec<(&'static str, PathBuf)> {
    #[cfg(windows)]
    {
        // Every browser Repair registers, not just Chrome/Firefox:
        // omitting Brave/Vivaldi/Edge/Opera/Chromium here left their
        // Settings rows permanently "Not reported" even though their
        // HKCU keys were written.
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Getrix/NativeMessagingHosts");
        return dm_nmhost::WINDOWS_BROWSER_REGISTRATIONS
            .iter()
            .map(|reg| (reg.browser, base.join(reg.manifest_file)))
            .collect();
    }
    #[allow(unreachable_code)]
    {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
            return Vec::new();
        };
        #[cfg(target_os = "linux")]
        {
            vec![
                (
                    "chrome",
                    home.join(".config/google-chrome/NativeMessagingHosts/com.getrix.host.json"),
                ),
                (
                    "firefox",
                    home.join(".mozilla/native-messaging-hosts/com.getrix.host.json"),
                ),
                (
                    "brave",
                    home.join(".config/BraveSoftware/Brave-Browser/NativeMessagingHosts/com.getrix.host.json"),
                ),
                (
                    "vivaldi",
                    home.join(".config/vivaldi/NativeMessagingHosts/com.getrix.host.json"),
                ),
                (
                    "edge",
                    home.join(".config/microsoft-edge/NativeMessagingHosts/com.getrix.host.json"),
                ),
                (
                    "opera",
                    home.join(".config/opera/NativeMessagingHosts/com.getrix.host.json"),
                ),
                (
                    "chromium",
                    home.join(".config/chromium/NativeMessagingHosts/com.getrix.host.json"),
                ),
            ]
        }
        #[cfg(target_os = "macos")]
        {
            vec![
                (
                    "chrome",
                    home.join("Library/Application Support/Google/Chrome/NativeMessagingHosts/com.getrix.host.json"),
                ),
                (
                    "firefox",
                    home.join("Library/Mozilla/NativeMessagingHosts/com.getrix.host.json"),
                ),
                (
                    "brave",
                    home.join("Library/Application Support/BraveSoftware/Brave-Browser/NativeMessagingHosts/com.getrix.host.json"),
                ),
                (
                    "vivaldi",
                    home.join("Library/Application Support/Vivaldi/NativeMessagingHosts/com.getrix.host.json"),
                ),
                (
                    "edge",
                    home.join("Library/Application Support/Microsoft Edge/NativeMessagingHosts/com.getrix.host.json"),
                ),
                (
                    "opera",
                    home.join("Library/Application Support/com.operasoftware.Opera/NativeMessagingHosts/com.getrix.host.json"),
                ),
                (
                    "chromium",
                    home.join("Library/Application Support/Chromium/NativeMessagingHosts/com.getrix.host.json"),
                ),
            ]
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            Vec::new()
        }
    }
}

/// Best-effort "is this browser actually installed" for status rows.
/// Filesystem checks only: browser_status is polled every 5 s while
/// Settings is open, so nothing here may spawn a process. Profiles and
/// leftovers do not count — uninstallers keep ~/.config/google-chrome or
/// ~/.mozilla behind, and that orphan is exactly the phantom "Ready"
/// this flag exists to catch.
#[cfg(desktop)]
fn browser_detected(browser: &str) -> bool {
    #[cfg(windows)]
    {
        // All seven browsers, not just Chrome/Firefox: an undetected
        // browser with a manifest reads as a phantom ("Not installed")
        // in Settings, so Brave/Vivaldi/Edge/Opera/Chromium need real
        // exe candidates. Install roots cover all-users
        // (%ProgramFiles% / %ProgramFiles(x86)%, e.g. Edge) and
        // per-user (%LOCALAPPDATA%, e.g. Vivaldi, Opera's Programs\).
        let Some(reg) = dm_nmhost::windows_registration(browser) else {
            return false;
        };
        let roots = [
            std::env::var_os("ProgramFiles").map(PathBuf::from),
            std::env::var_os("ProgramFiles(x86)").map(PathBuf::from),
            std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        ];
        return roots
            .iter()
            .flatten()
            .any(|root| reg.exe_candidates.iter().any(|rel| root.join(rel).exists()));
    }
    #[allow(unreachable_code)]
    {
        #[cfg(target_os = "macos")]
        {
            let apps: &[(&str, &[&str])] = &[
                (
                    "chrome",
                    &["/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"],
                ),
                (
                    "firefox",
                    &["/Applications/Firefox.app/Contents/MacOS/firefox"],
                ),
                (
                    "brave",
                    &["/Applications/Brave Browser.app/Contents/MacOS/Brave Browser"],
                ),
                (
                    "vivaldi",
                    &["/Applications/Vivaldi.app/Contents/MacOS/Vivaldi"],
                ),
                (
                    "edge",
                    &["/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"],
                ),
                ("opera", &["/Applications/Opera.app/Contents/MacOS/Opera"]),
                (
                    "chromium",
                    &["/Applications/Chromium.app/Contents/MacOS/Chromium"],
                ),
            ];
            return apps
                .iter()
                .find(|(k, _)| *k == browser)
                .map(|(_, paths)| paths.iter().any(|p| Path::new(p).exists()))
                .unwrap_or(false);
        }
        #[cfg(target_os = "linux")]
        {
            let candidates: &[&str] = match browser {
                "chrome" => &[
                    "/usr/bin/google-chrome",
                    "/usr/bin/google-chrome-stable",
                    "/usr/bin/chrome",
                    "/opt/google/chrome/chrome",
                    "/snap/bin/google-chrome",
                    "/var/lib/flatpak/exports/bin/com.google.Chrome",
                ],
                "firefox" => &[
                    "/usr/bin/firefox",
                    "/usr/bin/firefox-esr",
                    "/usr/bin/firefox-bin",
                    "/usr/local/bin/firefox",
                    "/snap/bin/firefox",
                    "/var/lib/flatpak/exports/bin/org.mozilla.firefox",
                ],
                "brave" => &[
                    "/usr/bin/brave-browser",
                    "/usr/bin/brave",
                    "/opt/brave.com/brave/brave-browser",
                    "/snap/bin/brave",
                    "/var/lib/flatpak/exports/bin/com.brave.Browser",
                ],
                "vivaldi" => &[
                    "/usr/bin/vivaldi-stable",
                    "/usr/bin/vivaldi",
                    "/var/lib/flatpak/exports/bin/com.vivaldi.Vivaldi",
                ],
                "edge" => &[
                    "/usr/bin/microsoft-edge",
                    "/usr/bin/microsoft-edge-stable",
                    "/var/lib/flatpak/exports/bin/com.microsoft.Edge",
                ],
                "opera" => &[
                    "/usr/bin/opera",
                    "/usr/bin/opera-stable",
                    "/var/lib/flatpak/exports/bin/com.opera.Opera",
                ],
                "chromium" => &[
                    "/usr/bin/chromium",
                    "/usr/bin/chromium-browser",
                    "/snap/bin/chromium",
                    "/var/lib/flatpak/exports/bin/org.chromium.Chromium",
                ],
                _ => &[],
            };
            if candidates.iter().any(|p| Path::new(p).exists()) {
                return true;
            }
            if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
                let home_rel: &[&str] = match browser {
                    "firefox" => &[
                        ".local/share/flatpak/exports/bin/org.mozilla.firefox",
                        ".local/bin/firefox",
                    ],
                    "chrome" => &[
                        ".local/share/flatpak/exports/bin/com.google.Chrome",
                        ".local/bin/google-chrome",
                    ],
                    "brave" => &[
                        ".local/share/flatpak/exports/bin/com.brave.Browser",
                        ".local/bin/brave-browser",
                    ],
                    "vivaldi" => &[".local/share/flatpak/exports/bin/com.vivaldi.Vivaldi"],
                    "edge" => &[".local/share/flatpak/exports/bin/com.microsoft.Edge"],
                    "opera" => &[".local/share/flatpak/exports/bin/com.opera.Opera"],
                    "chromium" => &[
                        ".local/share/flatpak/exports/bin/org.chromium.Chromium",
                        ".local/bin/chromium-browser",
                    ],
                    _ => &[],
                };
                return home_rel.iter().any(|rel| home.join(rel).exists());
            }
            return false;
        }
        #[allow(unreachable_code)]
        false
    }
}

#[cfg(desktop)]
#[tauri::command]
fn browser_status(window: tauri::WebviewWindow, app: tauri::AppHandle) -> Result<Value, Value> {
    require_main_window(&window)?;
    let mut out = json!({
        // Lets the UI hide platform-only rows (Flatpak/Snap are Linux)
        // instead of showing them as "Not reported" on Windows/macOS.
        "platform": if cfg!(windows) {
            "windows"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else if cfg!(target_os = "linux") {
            "linux"
        } else {
            "other"
        },
        "safari": {
            "available": false,
            "note": "Safari support is not available yet."
        }
    });
    for (browser, path) in native_manifest_paths() {
        out[browser] = json!({
            "manifest": manifest_registered(browser, &path),
            "path": path.to_string_lossy(),
            "detected": browser_detected(browser),
        });
    }
    // Which binary the manifests point at: the dm-nmhost sidecar when
    // shipped, otherwise the app executable itself (which runs the
    // relay when the browser spawns it with an extension origin).
    out["bridge"] = match resolve_nmhost(&app) {
        Some(p)
            if p.file_name()
                .map(|f| f == nmhost_exe_name())
                .unwrap_or(false) =>
        {
            json!({
                "mode": "sidecar",
                "path": p.to_string_lossy(),
            })
        }
        Some(p) => json!({
            "mode": "app",
            "path": p.to_string_lossy(),
            "note": "The Getrix executable doubles as the native-messaging host.",
        }),
        None => json!({
            "mode": "missing",
            "note": "No host executable was found next to the app.",
        }),
    };
    #[cfg(target_os = "linux")]
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let flatpak_ff = home.join(
            ".var/app/org.mozilla.firefox/.mozilla/native-messaging-hosts/com.getrix.host.json",
        );
        if home.join(".var/app/org.mozilla.firefox").exists() {
            out["firefox_flatpak"] = json!({
                "detected": true,
                "manifest": flatpak_ff.exists(),
                "path": flatpak_ff.to_string_lossy(),
                "note": "Flatpak Firefox reaches the host via a flatpak-spawn wrapper written by Repair.",
            });
        }
        let snap_ff =
            home.join("snap/firefox/common/.mozilla/native-messaging-hosts/com.getrix.host.json");
        if home.join("snap/firefox/common").exists() {
            out["firefox_snap"] = json!({
                "detected": true,
                "manifest": snap_ff.exists(),
                "path": snap_ff.to_string_lossy(),
                "note": "Snap Firefox may block the host binary outside ~/snap/firefox; if the extension cannot connect, use the .deb or tarball build of Firefox.",
            });
        }
        if home.join(".var/app/com.google.Chrome").exists() {
            out["chrome_flatpak"] = json!({
                "detected": true,
                "manifest": false,
                "note": "Flatpak Chrome cannot use native messaging hosts reliably; use the official Chrome build for takeover.",
            });
        }
    }
    out["extension"] = dm_api::server::extension_connection_json();
    Ok(out)
}

/// Mobile stub: no browser extensions/native messaging on mobile.
/// Same shape as desktop so the UI can render an honest empty state.
#[cfg(mobile)]
#[tauri::command]
fn browser_status(window: tauri::WebviewWindow, _app: tauri::AppHandle) -> Result<Value, Value> {
    require_main_window(&window)?;
    Ok(json!({
        "platform": std::env::consts::OS,
        "extension": { "connected": false },
        "bridge": { "mode": "unavailable", "note": "Browser extensions are a desktop feature." }
    }))
}

#[cfg(desktop)]
#[tauri::command]
fn repair_manifests(window: tauri::WebviewWindow, app: tauri::AppHandle) -> Result<usize, Value> {
    require_main_window(&window)?;
    // Re-register the getrix:// scheme too (self-healing deep links).
    let _ = app.deep_link().register("getrix");
    let _ = app.deep_link().register("magnet");
    Ok(repair_native_messaging_manifests(&app))
}

/// Mobile stub: nothing to repair; zero manifests written.
#[cfg(mobile)]
#[tauri::command]
fn repair_manifests(window: tauri::WebviewWindow, _app: tauri::AppHandle) -> Result<usize, Value> {
    require_main_window(&window)?;
    Ok(0)
}

#[tauri::command]
fn disk_free(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    path: String,
) -> Result<Option<u64>, Value> {
    require_window(&window, &["main", "add-dialog"])?;
    check_len("path", &path, 4096)?;
    // Only known download folders may be probed (S3): the configured
    // default save path and category save paths, or folders inside them.
    let manager = state.manager().map_err(dm_err_value)?;
    let mut roots: Vec<String> = Vec::new();
    if let Ok(settings) = dispatch_command(&manager, "get_settings", &json!({})) {
        if let Some(p) = settings["default_save_path"].as_str() {
            roots.push(p.to_owned());
        }
    }
    if let Ok(categories) = dispatch_command(&manager, "category_list", &json!({})) {
        if let Some(items) = categories["items"].as_array() {
            for item in items {
                if let Some(p) = item["save_path"].as_str() {
                    roots.push(p.to_owned());
                }
            }
        }
    }
    let target = std::fs::canonicalize(&path)
        .map_err(|_| invalid("path is not an existing download folder"))?;
    let allowed = roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|root| target.starts_with(&root))
            .unwrap_or(false)
    });
    if !allowed {
        return Err(forbidden());
    }
    Ok(dm_engine::util::free_space_bytes(&target))
}

#[tauri::command]
fn app_info(window: tauri::WebviewWindow, state: State<'_, AppState>) -> Result<Value, Value> {
    require_window(&window, &["main", "splash"])?;
    // The splash only needs the version; data/db paths stay main-only.
    let main = window.label() == "main";
    Ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "platform": std::env::consts::OS,
        "linux": cfg!(target_os = "linux"),
        "safeMode": state.safe_mode,
        "dataDir": if main { state.data_dir.to_string_lossy().into_owned() } else { String::new() },
        "dbPath": if main { state.db_path().to_string_lossy().into_owned() } else { String::new() },
    }))
}

#[tauri::command]
fn open_file(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), Value> {
    require_window(&window, &["main", "finish-dialog"])?;
    check_id(&id)?;
    let manager = state.manager().map_err(dm_err_value)?;
    let row = manager.get_row(&id).map_err(dm_err_value)?;
    let Some(filename) = row.filename else {
        return Err(dm_err_value(DmError::new(
            "no_file",
            "download has no file name yet",
        )));
    };
    let path = contained_download_file(&row.save_path, &filename).map_err(|_| {
        dm_err_value(DmError::new(
            "file_missing",
            "This file is no longer on your device",
        ))
    })?;
    #[cfg(target_os = "android")]
    {
        let _ = &app;
        if dm_media::android::open_file_path(&path.to_string_lossy()) {
            return Ok(());
        }
        return Err(dm_err_value(DmError::new(
            "no_app",
            "No app on this device can open this file",
        )));
    }
    #[cfg(not(target_os = "android"))]
    app.opener()
        .open_path(path.to_string_lossy().into_owned(), None::<&str>)
        .map_err(|_| {
            dm_err_value(DmError::new(
                "no_app",
                "No app on this device can open this file",
            ))
        })
}

/// Open a finished media (yt-dlp) job's file in the system
/// player/viewer. Works offline; missing file -> file_missing.
#[tauri::command]
fn open_media_file(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), Value> {
    require_window(&window, &["main"])?;
    check_id(&id)?;
    let manager = state.manager().map_err(dm_err_value)?;
    let media = dispatch_command(&manager, "media_jobs", &json!({})).map_err(dm_err_value)?;
    let final_path = media["items"].as_array().and_then(|items| {
        items
            .iter()
            .find(|j| j["id"].as_str() == Some(id.as_str()))
            .and_then(|j| j["final_path"].as_str().map(str::to_owned))
    });
    let Some(final_path) = final_path else {
        return Err(dm_err_value(DmError::new(
            "file_missing",
            "This file is no longer on your device",
        )));
    };
    if !Path::new(&final_path).is_file() {
        return Err(dm_err_value(DmError::new(
            "file_missing",
            "This file is no longer on your device",
        )));
    }
    #[cfg(target_os = "android")]
    {
        let _ = &app;
        if dm_media::android::open_file_path(&final_path) {
            return Ok(());
        }
        return Err(dm_err_value(DmError::new(
            "no_app",
            "No app on this device can open this file",
        )));
    }
    #[cfg(not(target_os = "android"))]
    app.opener()
        .open_path(final_path, None::<&str>)
        .map_err(|_| {
            dm_err_value(DmError::new(
                "no_app",
                "No app on this device can open this file",
            ))
        })
}

/// Finished-file actions (1.0.4), unified for direct downloads and
/// media jobs: share / rename / delete_file / remove_history /
/// open_location / details / thumbnail. Rename and delete act on
/// the real file AND the published MediaStore/SAF copy AND the
/// history record. Errors are plain-language.
#[tauri::command]
fn file_action(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    kind: String,
    id: String,
    action: String,
    new_name: Option<String>,
) -> Result<Value, Value> {
    require_window(&window, &["main"])?;
    check_id(&id)?;
    let manager = state.manager().map_err(dm_err_value)?;
    let plain = |code: &str, msg: &str| dm_err_value(DmError::new(code, msg.to_string()));

    // Resolve (path, url) for either record kind.
    let mut is_torrent = false;
    let (path, url): (Option<PathBuf>, String) = if kind == "media" {
        let media = dispatch_command(&manager, "media_jobs", &json!({})).map_err(dm_err_value)?;
        let job = media["items"].as_array().and_then(|items| {
            items
                .iter()
                .find(|j| j["id"].as_str() == Some(id.as_str()))
                .cloned()
        });
        match job {
            Some(job) => {
                // Containment: the recorded final path must be an
                // existing file inside the job's output folder —
                // never act on an arbitrary recorded path.
                let contained = (|| {
                    let final_path = job["final_path"].as_str()?;
                    let output_dir = job["output_dir"].as_str()?;
                    let base = std::fs::canonicalize(output_dir).ok()?;
                    let path = std::fs::canonicalize(final_path).ok()?;
                    (path.starts_with(&base) && path.is_file()).then_some(path)
                })();
                (
                    contained,
                    job["url"].as_str().unwrap_or_default().to_string(),
                )
            }
            None => (None, String::new()),
        }
    } else {
        match manager.get_row(&id) {
            Ok(row) => {
                is_torrent = row.source == "torrent";
                (
                    // No uncontained fallback join: if the recorded
                    // name escapes the save folder, there is no file
                    // to rename/delete/share.
                    row.filename
                        .as_ref()
                        .and_then(|f| contained_download_file(&row.save_path, f).ok()),
                    row.url.clone(),
                )
            }
            Err(_) => (None, String::new()),
        }
    };
    let file_name = path
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    match action.as_str() {
        "details" => {
            let (size, exists) = match &path {
                Some(p) => (std::fs::metadata(p).map(|m| m.len()).ok(), p.is_file()),
                None => (None, false),
            };
            Ok(json!({
                "name": file_name,
                "path": path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                "location": "Downloads/Getrix",
                "size": size,
                "exists": exists,
                "url": url,
            }))
        }
        "thumbnail" => {
            #[cfg(target_os = "android")]
            {
                if let Some(p) = &path {
                    let uri = dm_media::android::file_thumbnail(&p.to_string_lossy());
                    if !uri.is_empty() {
                        return Ok(json!({"thumbnail": uri}));
                    }
                }
            }
            Ok(json!({"thumbnail": Value::Null}))
        }
        "share" => {
            let Some(p) = &path else {
                return Err(plain(
                    "file_missing",
                    "This file is no longer on your device",
                ));
            };
            #[cfg(target_os = "android")]
            {
                if dm_media::android::share_file_path(&p.to_string_lossy()) {
                    return Ok(json!({"shared": true}));
                }
                return Err(plain("no_app", "No app on this device can share this file"));
            }
            #[cfg(not(target_os = "android"))]
            {
                let _ = p;
                Err(plain(
                    "unsupported",
                    "Sharing is available in the Android app",
                ))
            }
        }
        "open_location" => {
            #[cfg(target_os = "android")]
            {
                let opened = dm_media::android::open_downloads_folder();
                return Ok(json!({
                    "opened": opened,
                    "location": "Downloads/Getrix",
                    "path": path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                }));
            }
            #[cfg(not(target_os = "android"))]
            Ok(json!({"opened": false, "location": "Downloads/Getrix"}))
        }
        "rename" => {
            if is_torrent {
                return Err(plain(
                    "unsupported",
                    "Torrent files can't be renamed — remove the torrent first",
                ));
            }
            let Some(p) = &path else {
                return Err(plain(
                    "file_missing",
                    "This file is no longer on your device",
                ));
            };
            if !p.is_file() {
                return Err(plain(
                    "file_missing",
                    "This file is no longer on your device",
                ));
            }
            let raw = new_name.unwrap_or_default();
            let cleaned = sanitize_rename(&raw, &file_name).ok_or_else(|| {
                plain("invalid", "That name can't be used — try a different name")
            })?;
            if cleaned == file_name {
                return Ok(json!({"name": cleaned}));
            }
            let dest = p.with_file_name(&cleaned);
            if dest.exists() {
                return Err(plain("exists", "A file with that name already exists here"));
            }
            let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            std::fs::rename(p, &dest)
                .map_err(|_| plain("rename_failed", "Couldn't rename this file"))?;
            // Published copy + history record follow the rename.
            // Size disambiguates a deduped "(1)" published copy.
            #[cfg(target_os = "android")]
            {
                let _ = dm_media::android::rename_published(&file_name, &cleaned, size);
            }
            if kind == "media" {
                let _ = dispatch_command(
                    &manager,
                    "media_rename_final",
                    &json!({"id": id, "path": dest.to_string_lossy()}),
                );
            } else {
                let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
                let _ = store.set_meta(&id, None, Some(&cleaned), None, None, None);
            }
            Ok(json!({"name": cleaned, "path": dest.to_string_lossy()}))
        }
        "delete_file" => {
            // Delete real file + published copy, then the record.
            let size = path
                .as_ref()
                .and_then(|p| std::fs::metadata(p).ok())
                .map(|m| m.len())
                .unwrap_or(0);
            if let Some(p) = &path {
                let _ = std::fs::remove_file(p);
            }
            #[cfg(target_os = "android")]
            {
                if !file_name.is_empty() {
                    let _ = dm_media::android::delete_published(&file_name, size);
                }
            }
            if kind == "media" {
                let _ = dispatch_command(&manager, "media_remove", &json!({"id": id}));
            } else {
                // delete_file=true also stops torrent seeding/removes
                // its files through the backend.
                let _ = manager.remove(&id, true);
            }
            Ok(json!({"deleted": true}))
        }
        "remove_history" => {
            // Keep the file, drop only the history entry.
            if kind == "media" {
                let _ = dispatch_command(&manager, "media_remove", &json!({"id": id}));
            } else {
                manager.remove(&id, false).map_err(dm_err_value)?;
            }
            Ok(json!({"removed": true}))
        }
        _ => Err(plain("invalid", "Unknown action")),
    }
}

/// Validate a rename: single component, no separators/control/reserved
/// chars, extension preserved when the user omitted it, bounded.
fn sanitize_rename(raw: &str, current: &str) -> Option<String> {
    // Strip bidi/format controls (extension-spoofing names).
    let raw: String = raw
        .chars()
        .filter(|c| {
            !matches!(
                c,
                '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{200e}'
                    | '\u{200f}'
                    | '\u{feff}'
            )
        })
        .collect();
    let mut name = raw.trim().to_string();
    if name.is_empty() || name.len() > 180 {
        return None;
    }
    if name.chars().any(|c| {
        c.is_control() || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
    }) {
        return None;
    }
    if name == "." || name == ".." || name.starts_with('.') {
        return None;
    }
    // Keep the original extension when none was typed.
    let cur_ext = current.rsplit('.').next().filter(|e| *e != current);
    if !name.contains('.') {
        if let Some(ext) = cur_ext {
            name = format!("{name}.{ext}");
        }
    }
    let name = name.trim_end_matches([' ', '.']).to_string();
    if name.is_empty() {
        return None;
    }
    // Windows reserved device stems are unusable as file names.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    Some(if reserved { format!("_{name}") } else { name })
}

#[tauri::command]
fn reveal_in_folder(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<(), Value> {
    require_window(&window, &["main", "finish-dialog"])?;
    check_id(&id)?;
    let manager = state.manager().map_err(dm_err_value)?;
    let row = manager.get_row(&id).map_err(dm_err_value)?;
    // Reveal (select) the file itself; fall back to opening its folder
    // when the file is gone or not yet named (C12).
    if let Some(filename) = &row.filename {
        if let Ok(path) = contained_download_file(&row.save_path, filename) {
            if app.opener().reveal_item_in_dir(&path).is_ok() {
                return Ok(());
            }
        }
    }
    let folder = std::fs::canonicalize(&row.save_path)
        .map_err(|_| dm_err_value(DmError::new("no_file", "download folder no longer exists")))?;
    app.opener()
        .open_path(folder.to_string_lossy().into_owned(), None::<&str>)
        .map_err(|e| dm_err_value(DmError::new("open_failed", e.to_string())))
}

/// Opens the bundled extension zips folder (`resources/extensions`:
/// `getrix-chrome.zip` + `getrix-firefox.zip`) so the user can unzip
/// and load them unpacked.
#[cfg(desktop)]
#[tauri::command]
fn reveal_extension_files(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
) -> Result<(), Value> {
    require_main_window(&window)?;
    let resource_dir = app
        .path()
        .resource_dir()
        .map_err(|e| dm_err_value(DmError::new("open_failed", e.to_string())))?;
    // Tauri preserves the `resources/` prefix from tauri.conf.json in
    // the installed layout (resources/extensions/*.zip).
    let dir = resource_dir.join("resources").join("extensions");
    let dir = if dir.exists() {
        dir
    } else {
        resource_dir.join("extensions")
    };
    if !dir.exists() {
        return Err(dm_err_value(DmError::new(
            "not_found",
            "Extension files are not bundled in this build",
        )));
    }
    app.opener()
        .open_path(dir.to_string_lossy(), None::<&str>)
        .map_err(|e| dm_err_value(DmError::new("open_failed", e.to_string())))
}

/// Mobile stub: extension files are a desktop bundle artifact.
#[cfg(mobile)]
#[tauri::command]
fn reveal_extension_files(
    window: tauri::WebviewWindow,
    _app: tauri::AppHandle,
) -> Result<(), Value> {
    require_main_window(&window)?;
    Err(dm_err_value(DmError::new(
        "not_found",
        "Extension files are not bundled in this build",
    )))
}

#[cfg(desktop)]
#[tauri::command]
fn set_autostart(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    enabled: bool,
) -> Result<(), String> {
    require_main_window(&window).map_err(|_| "main window required".to_owned())?;
    if enabled {
        app.autolaunch().enable().map_err(|e| e.to_string())
    } else {
        app.autolaunch().disable().map_err(|e| e.to_string())
    }
}

/// Mobile stub: no login autostart on mobile.
#[cfg(mobile)]
#[tauri::command]
fn set_autostart(
    window: tauri::WebviewWindow,
    _app: tauri::AppHandle,
    _enabled: bool,
) -> Result<(), String> {
    require_main_window(&window).map_err(|_| "main window required".to_owned())?;
    Err("autostart is a desktop feature".into())
}

#[cfg(desktop)]
#[tauri::command]
fn get_autostart(window: tauri::WebviewWindow, app: tauri::AppHandle) -> Result<bool, String> {
    require_main_window(&window).map_err(|_| "main window required".to_owned())?;
    app.autolaunch().is_enabled().map_err(|e| e.to_string())
}

/// Mobile stub: autostart is always off/unavailable.
#[cfg(mobile)]
#[tauri::command]
fn get_autostart(window: tauri::WebviewWindow, _app: tauri::AppHandle) -> Result<bool, String> {
    require_main_window(&window).map_err(|_| "main window required".to_owned())?;
    Ok(false)
}

// These privileged settings are accessible only from the main application
// webview, never via the generic loopback/native-messaging dispatcher.
fn require_main_window(window: &tauri::WebviewWindow) -> Result<(), Value> {
    require_window(window, &["main"])
}

#[tauri::command]
fn get_when_done(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<dm_api::when_done_setting::WhenDone, Value> {
    require_main_window(&window)?;
    let manager = state.manager().map_err(dm_err_value)?;
    let store = manager.store().lock().unwrap();
    dm_api::when_done_setting::get(&store).map_err(|e| dm_err_value(e.to_dm_error()))
}

#[tauri::command]
fn set_when_done(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    value: dm_api::when_done_setting::WhenDone,
) -> Result<(), Value> {
    require_main_window(&window)?;
    // When-done executes shell/power actions: desktop only. Reject
    // arming on mobile rather than persisting a setting that can
    // never fire (or, worse, fires after a data-dir migration).
    #[cfg(mobile)]
    {
        let _ = (&state, &value);
        Err(dm_err_value(DmError::new(
            "unavailable",
            "when-done actions are a desktop feature",
        )))
    }
    #[cfg(desktop)]
    {
        if serde_json::to_string(&value)
            .map(|v| v.len())
            .unwrap_or(usize::MAX)
            > 8192
        {
            return Err(invalid("when-done value is too large"));
        }
        let manager = state.manager().map_err(dm_err_value)?;
        manager.set_when_done(&value).map_err(dm_err_value)
    }
}

#[tauri::command]
fn cancel_when_done(window: tauri::WebviewWindow, state: State<'_, AppState>) -> Result<(), Value> {
    require_main_window(&window)?;
    let manager = state.manager().map_err(dm_err_value)?;
    manager.cancel_when_done();
    Ok(())
}

/// The main-window banner acknowledges listener registration and repeats the
/// acknowledgment while mounted. A successful event emission alone never proves
/// a listener received or displayed the countdown.
#[tauri::command]
fn when_done_listener_ready(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<(), Value> {
    require_main_window(&window)?;
    *state.when_done_listener.lock().unwrap() = Some(Instant::now());
    Ok(())
}

// Keep at most one desktop capture active. The guard travels with the worker
// so cancellation of an IPC future cannot allow overlapping background jobs.
#[cfg(desktop)]
static CAPTURE_ACTIVE: Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
    Mutex::new(None);
#[cfg(desktop)]
struct CaptureGuard;
#[cfg(desktop)]
impl Drop for CaptureGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = CAPTURE_ACTIVE.lock() {
            *active = None;
        }
    }
}

#[cfg(desktop)]
#[tauri::command]
fn experimental_site_capture_cancel(window: tauri::WebviewWindow) -> Result<(), String> {
    require_main_window(&window)
        .map_err(|_| "Only the main window can cancel site capture".to_owned())?;
    let active = CAPTURE_ACTIVE
        .lock()
        .map_err(|_| "Site capture state unavailable".to_owned())?;
    if let Some(cancel) = active.as_ref() {
        cancel.store(true, std::sync::atomic::Ordering::Release);
    }
    Ok(())
}

#[cfg(desktop)]
#[tauri::command]
async fn experimental_site_capture(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    url: String,
    destination: String,
    confirm_network: bool,
) -> Result<usize, String> {
    require_main_window(&window)
        .map_err(|_| "Only the main window can capture sites".to_owned())?;
    check_len_str("url", &url, 8192)?;
    check_len_str("destination", &destination, 4096)?;
    if state.safe_mode {
        return Err("Site capture is unavailable in safe mode".into());
    }
    if !confirm_network {
        return Err("Network consent is required".into());
    }
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let mut active = CAPTURE_ACTIVE
            .lock()
            .map_err(|_| "Site capture state unavailable".to_owned())?;
        if active.is_some() {
            return Err("A site capture is already running".into());
        }
        *active = Some(cancel.clone());
    }
    let guard = CaptureGuard;
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        dm_grabber::capture_job::capture_desktop(&url, std::path::Path::new(&destination), || {
            cancel.load(std::sync::atomic::Ordering::Acquire)
        })
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|_| "Site capture worker failed".to_owned())?
}

#[cfg(desktop)]
static FTP_ACTIVE: Mutex<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> = Mutex::new(None);
#[cfg(desktop)]
struct FtpGuard;
#[cfg(desktop)]
impl Drop for FtpGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = FTP_ACTIVE.lock() {
            *active = None;
        }
    }
}

#[cfg(desktop)]
#[tauri::command]
fn experimental_ftp_cancel(window: tauri::WebviewWindow) -> Result<(), String> {
    require_main_window(&window)
        .map_err(|_| "Only the main window can cancel FTP retrieval".to_owned())?;
    let active = FTP_ACTIVE
        .lock()
        .map_err(|_| "FTP state unavailable".to_owned())?;
    if let Some(cancel) = active.as_ref() {
        cancel.store(true, std::sync::atomic::Ordering::Release);
    }
    Ok(())
}

#[cfg(desktop)]
#[tauri::command]
async fn experimental_ftp_get(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    url: String,
    server_ip: String,
    destination: String,
    max_bytes: u64,
    confirm_plaintext: bool,
    resume_existing: bool,
    confirm_partial: bool,
) -> Result<u64, String> {
    require_main_window(&window)
        .map_err(|_| "Only the main window can retrieve FTP files".to_owned())?;
    check_len_str("url", &url, 8192)?;
    check_len_str("server_ip", &server_ip, 255)?;
    check_len_str("destination", &destination, 4096)?;
    if state.safe_mode {
        return Err("FTP retrieval is unavailable in safe mode".into());
    }
    if !confirm_plaintext {
        return Err("Plaintext consent is required".into());
    }
    if resume_existing && !confirm_partial {
        return Err("Confirmation for modifying an existing partial is required".into());
    }
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let mut active = FTP_ACTIVE
            .lock()
            .map_err(|_| "FTP state unavailable".to_owned())?;
        if active.is_some() {
            return Err("An FTP retrieval is already running".into());
        }
        *active = Some(cancel.clone());
    }
    let guard = FtpGuard;
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        let cancelled = || cancel.load(std::sync::atomic::Ordering::Acquire);
        let result = if resume_existing {
            dm_engine::ftp_job::resume_desktop(
                &url,
                &server_ip,
                std::path::Path::new(&destination),
                max_bytes,
                confirm_plaintext,
                cancelled,
            )
        } else {
            dm_engine::ftp_job::retrieve_desktop(
                &url,
                &server_ip,
                std::path::Path::new(&destination),
                max_bytes,
                confirm_plaintext,
                cancelled,
            )
        };
        result.map_err(|error| error.to_string())
    })
    .await
    .map_err(|_| "FTP worker failed".to_owned())?
}

#[cfg(desktop)]
#[tauri::command]
async fn experimental_offline_export(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    source: String,
    destination: String,
) -> Result<usize, String> {
    require_main_window(&window)
        .map_err(|_| "Only the main window can export captures".to_owned())?;
    check_len_str("source", &source, 4096)?;
    check_len_str("destination", &destination, 4096)?;
    if state.safe_mode {
        return Err("Offline export is unavailable in safe mode".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        dm_grabber::offline::export_archive(
            std::path::Path::new(&source),
            std::path::Path::new(&destination),
        )
        .map_err(|error| error.to_string())
    })
    .await
    .map_err(|_| "Offline export worker failed".to_owned())?
}

/// Mobile stubs for the desktop experimental jobs (site capture,
/// FTP retrieval, offline export write to user-picked desktop paths).
#[cfg(mobile)]
#[tauri::command]
fn experimental_site_capture_cancel(window: tauri::WebviewWindow) -> Result<(), String> {
    require_main_window(&window)
        .map_err(|_| "Only the main window can cancel site capture".to_owned())?;
    Ok(())
}

#[cfg(mobile)]
#[tauri::command]
async fn experimental_site_capture(
    window: tauri::WebviewWindow,
    _state: State<'_, AppState>,
    _url: String,
    _destination: String,
    _confirm_network: bool,
) -> Result<usize, String> {
    require_main_window(&window)
        .map_err(|_| "Only the main window can capture sites".to_owned())?;
    Err("site capture is a desktop feature".into())
}

#[cfg(mobile)]
#[tauri::command]
fn experimental_ftp_cancel(window: tauri::WebviewWindow) -> Result<(), String> {
    require_main_window(&window)
        .map_err(|_| "Only the main window can cancel FTP retrieval".to_owned())?;
    Ok(())
}

#[cfg(mobile)]
#[tauri::command]
async fn experimental_ftp_get(
    window: tauri::WebviewWindow,
    _state: State<'_, AppState>,
    _url: String,
    _server_ip: String,
    _destination: String,
    _max_bytes: u64,
    _confirm_plaintext: bool,
    _resume_existing: bool,
    _confirm_partial: bool,
) -> Result<u64, String> {
    require_main_window(&window)
        .map_err(|_| "Only the main window can retrieve FTP files".to_owned())?;
    Err("FTP retrieval is a desktop feature".into())
}

#[cfg(mobile)]
#[tauri::command]
async fn experimental_offline_export(
    window: tauri::WebviewWindow,
    _state: State<'_, AppState>,
    _source: String,
    _destination: String,
) -> Result<usize, String> {
    require_main_window(&window)
        .map_err(|_| "Only the main window can export captures".to_owned())?;
    Err("offline export is a desktop feature".into())
}

const UI_SETTING_KEYS: &[&str] = &[
    "ui_motion",
    "ui_theme",
    "ui_mode",
    "ui_density",
    "ui_notifications",
    "ui_clipboard_watch",
    "ui_onboarded",
    "ui_language",
    "ui_developer",
    "ui_first_download_tip_shown",
    "ui_accent",
    "ui_saved_filters",
    "ui_wifi_only",
    "ui_quick_enabled",
    "ui_quick_quality",
    "ui_quick_auto_start",
    "ui_quick_auto_probe",
    "ui_quick_thumbnail",
    "ui_quick_close_after_start",
];

#[tauri::command]
fn get_ui_settings(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, Value> {
    require_window(&window, &["main", "add-dialog"])?;
    let mut out = json!({});
    let manager = state.manager().map_err(dm_err_value)?;
    let store = manager.store().lock().unwrap();
    for key in UI_SETTING_KEYS {
        if let Some(v) = store
            .get_setting(key)
            .map_err(|e| dm_err_value(e.to_dm_error()))?
        {
            out[key] = json!(v);
        }
    }
    Ok(out)
}

#[tauri::command]
fn set_ui_setting(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    key: String,
    value: String,
) -> Result<(), Value> {
    require_main_window(&window)?;
    check_len("key", &key, 64)?;
    check_len("value", &value, 65_536)?;
    if !UI_SETTING_KEYS.contains(&key.as_str()) {
        return Err(dm_err_value(DmError::new(
            "invalid",
            format!("unknown UI setting: {key}"),
        )));
    }
    let manager = state.manager().map_err(dm_err_value)?;
    let store = manager.store().lock().unwrap();
    store
        .set_setting(&key, &value)
        .map_err(|e| dm_err_value(e.to_dm_error()))
}

#[tauri::command]
fn android_system_status(window: tauri::WebviewWindow) -> Result<Value, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        Ok(dm_media::android::system_status())
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(json!({}))
    }
}

#[tauri::command]
fn android_open_battery_settings(window: tauri::WebviewWindow) -> Result<(), Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    dm_media::android::open_battery_settings();
    Ok(())
}

/// Native clipboard read for the mobile Add sheet Paste button
/// (WebView clipboard reads are denied on Android). Empty string
/// on desktop / empty clipboard; the UI falls back to
/// navigator.clipboard there.
#[tauri::command]
fn android_clipboard_text(window: tauri::WebviewWindow) -> Result<String, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        Ok(dm_media::android::clipboard_text())
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(String::new())
    }
}

#[tauri::command]
fn android_clipboard_set_text(window: tauri::WebviewWindow, text: String) -> Result<bool, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        Ok(dm_media::android::clipboard_set_text(&text))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = text;
        Ok(false)
    }
}

#[tauri::command]
fn android_open_notification_settings(window: tauri::WebviewWindow) -> Result<(), Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    dm_media::android::open_notification_settings();
    Ok(())
}

/// App-private Netscape cookies file exported by in-app login.
/// Must match dm_api::login_cookies_path() (GETRIX_DATA_DIR is set
/// to this same data dir at startup).
fn login_cookies_path(state: &AppState) -> std::path::PathBuf {
    state.data_dir.join("login-cookies").join("cookies.txt")
}

/// Open the in-app sign-in WebView for `url` (https site / YouTube).
/// Cookies are exported app-private and used via yt-dlp --cookies.
#[tauri::command]
fn android_login_open(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    url: String,
) -> Result<(), Value> {
    require_main_window(&window)?;
    let url = url.trim().to_owned();
    let lower = url.to_ascii_lowercase();
    if url.len() > 2048
        || !(lower.starts_with("https://") || lower.starts_with("http://"))
        || url.chars().any(|c| c.is_control() || c == ' ')
    {
        return Err(dm_err_value(DmError::new(
            "invalid",
            "sign-in address must be an http(s) URL",
        )));
    }
    // Play flavor: sign-in cookies only for allowlisted social sites.
    #[cfg(feature = "play-safe")]
    {
        let host = lower
            .split("://")
            .nth(1)
            .unwrap_or_default()
            .split(['/', ':', '?', '#'])
            .next()
            .unwrap_or_default();
        if !dm_media::is_play_safe_allowed_host(host) {
            return Err(dm_err_value(DmError::new(
                "unsupported",
                "sign-in is only available for supported social sites in this build",
            )));
        }
    }
    #[cfg(target_os = "android")]
    {
        let path = login_cookies_path(&state);
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if dm_media::android::login_open(&url, &path.to_string_lossy()) {
            return Ok(());
        }
        return Err(dm_err_value(DmError::new(
            "login_unavailable",
            "could not open the sign-in view",
        )));
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = &state;
        Err(dm_err_value(DmError::new(
            "unsupported",
            "in-app sign-in is only available on Android",
        )))
    }
}

/// Login status for Settings: hosts + cookie count only, never values.
#[tauri::command]
fn android_login_status(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<Value, Value> {
    require_main_window(&window)?;
    let path = login_cookies_path(&state);
    let mut hosts: Vec<String> = Vec::new();
    let mut count = 0usize;
    if let Ok(text) = std::fs::read_to_string(&path) {
        for line in text.lines() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let mut parts = line.split('\t');
            if let Some(domain) = parts.next() {
                if parts.count() >= 6 {
                    count += 1;
                    let host = domain.trim_start_matches('.').to_owned();
                    if !host.is_empty() && !hosts.contains(&host) {
                        hosts.push(host);
                    }
                }
            }
        }
    }
    hosts.sort();
    let updated_at = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    Ok(json!({
        "signed_in": count > 0,
        "hosts": hosts,
        "cookie_count": count,
        "updated_at": updated_at,
    }))
}

/// Logout: delete the exported cookies file and clear the WebView
/// cookie store, so neither yt-dlp nor the sign-in view stays
/// signed in.
#[tauri::command]
fn android_login_clear(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
) -> Result<(), Value> {
    require_main_window(&window)?;
    let path = login_cookies_path(&state);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(dm_err_value(DmError::new(
                "login_clear_failed",
                format!("could not delete saved cookies: {e}"),
            )))
        }
    }
    #[cfg(target_os = "android")]
    dm_media::android::login_clear_webview();
    Ok(())
}

/// SAF/MediaStore storage destination for mobile Settings > Storage:
/// {available, mode:"saf"|"mediastore", name, uri, writable,
///  defaultLabel:"Downloads/Getrix", lastError}
#[tauri::command]
fn android_storage_status(window: tauri::WebviewWindow) -> Result<Value, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        Ok(dm_media::android::storage_status())
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(json!({"available": false, "mode": "mediastore", "defaultLabel": "Downloads/Getrix"}))
    }
}

/// Launch the system folder picker (ACTION_OPEN_DOCUMENT_TREE); the
/// picked tree permission is persisted Kotlin-side. Settings re-reads
/// android_storage_status when the app regains focus.
#[tauri::command]
fn android_pick_storage_folder(window: tauri::WebviewWindow) -> Result<bool, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        Ok(dm_media::android::pick_storage_folder())
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(false)
    }
}

/// Forget the picked folder; back to MediaStore Downloads/Getrix.
#[tauri::command]
fn android_clear_storage_folder(window: tauri::WebviewWindow) -> Result<Value, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        Ok(dm_media::android::clear_storage_folder())
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(json!({"available": false, "mode": "mediastore", "defaultLabel": "Downloads/Getrix"}))
    }
}

/// yt-dlp version/update status for mobile Settings > Media tools.
/// Full flavor self-updates (checksum-verified, rollback kept); the
/// Play flavor reports pinned and never downloads code at runtime.
#[tauri::command]
fn android_ytdlp_status(window: tauri::WebviewWindow) -> Result<Value, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        Ok(dm_media::android::ytdlp_update_status())
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(json!({"available": false}))
    }
}

/// Manual yt-dlp update check + install. Network-bound and blocking,
/// so it runs on a worker thread; the UI shows progress meanwhile.
#[tauri::command]
async fn android_ytdlp_update(window: tauri::WebviewWindow) -> Result<Value, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        tauri::async_runtime::spawn_blocking(dm_media::android::ytdlp_update_now)
            .await
            .map_err(|e| json!({"available": false, "lastError": e.to_string()}))
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(json!({"available": false}))
    }
}

/// Roll yt-dlp back to the previous/bundled copy (Full flavor).
#[tauri::command]
async fn android_ytdlp_rollback(window: tauri::WebviewWindow) -> Result<Value, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        tauri::async_runtime::spawn_blocking(dm_media::android::ytdlp_rollback)
            .await
            .map_err(|e| json!({"available": false, "lastError": e.to_string()}))
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(json!({"available": false}))
    }
}

/// Toggle background yt-dlp auto-update (Full flavor only).
#[tauri::command]
fn android_ytdlp_set_auto_update(
    window: tauri::WebviewWindow,
    enabled: bool,
) -> Result<Value, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        Ok(dm_media::android::ytdlp_set_auto_update(enabled))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = enabled;
        Ok(json!({"available": false}))
    }
}

/// GitHub release update checker (mobile Settings/Updates).
#[tauri::command]
fn android_app_update_status(window: tauri::WebviewWindow) -> Result<Value, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        Ok(dm_media::android::app_update_status())
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(json!({"available": false}))
    }
}
#[tauri::command]
async fn android_app_update_check(window: tauri::WebviewWindow) -> Result<Value, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        tauri::async_runtime::spawn_blocking(dm_media::android::app_update_check)
            .await
            .map_err(|e| json!({"available": false, "lastError": e.to_string()}))
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(json!({"available": false}))
    }
}
#[tauri::command]
async fn android_app_update_download(window: tauri::WebviewWindow) -> Result<Value, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        tauri::async_runtime::spawn_blocking(dm_media::android::app_update_download)
            .await
            .map_err(|e| json!({"available": false, "lastError": e.to_string()}))
    }
    #[cfg(not(target_os = "android"))]
    {
        Ok(json!({"available": false}))
    }
}
#[tauri::command]
fn android_app_update_set_auto(
    window: tauri::WebviewWindow,
    enabled: bool,
) -> Result<Value, Value> {
    require_main_window(&window)?;
    #[cfg(target_os = "android")]
    {
        Ok(dm_media::android::app_update_set_auto(enabled))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = enabled;
        Ok(json!({"available": false}))
    }
}

/// Copy a just-completed download to the user-visible destination
/// (picked SAF folder, else MediaStore Download/Getrix — video/audio
/// collections so gallery/music apps see them), then post the
/// completion notification pointing at the published copy. Runs on a
/// worker thread: copying a large file must not stall the snapshot
/// loop (FGS progress, Wi-Fi gate). Publish failure keeps the file in
/// the app folder and the notification opens that copy instead.
#[cfg(target_os = "android")]
fn android_publish_and_notify(name: String, root: PathBuf, notify: bool) {
    std::thread::Builder::new()
        .name("getrix-publish".into())
        .spawn(move || {
            let targets = dm_media::publish_plan::publish_targets(&root);
            let mut published_uri: Option<String> = None;
            if targets.is_empty() {
                eprintln!("getrix: nothing to publish for {name} ({})", root.display());
            }
            for target in &targets {
                let (ok, uri, destination, error) = dm_media::android::publish_completed(
                    &target.source.to_string_lossy(),
                    &target.relative_dir,
                );
                if ok {
                    if published_uri.is_none() {
                        published_uri = uri;
                    }
                    eprintln!(
                        "getrix: published {} to {}",
                        target.source.display(),
                        destination.as_deref().unwrap_or("Downloads/Getrix")
                    );
                } else {
                    eprintln!(
                        "getrix: publish failed for {}: {}",
                        target.source.display(),
                        error.as_deref().unwrap_or("unknown error")
                    );
                }
            }
            if notify {
                let open_target =
                    published_uri.unwrap_or_else(|| root.to_string_lossy().into_owned());
                dm_media::android::notify_complete(&name, &open_target);
            }
        })
        .ok();
}

/// Native application menu bar — macOS only (platform convention).
/// Windows/Linux use the in-app hamburger menu in the header instead:
/// the native Win32/GTK menu bar renders white and clashes with the
/// Rim dark theme. Emits `menu_action`; the webview handles navigation.
#[cfg(all(desktop, target_os = "macos"))]
fn build_app_menu(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    fn about_meta() -> AboutMetadata<'static> {
        AboutMetadata {
            name: Some("Getrix".into()),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            copyright: Some("Copyright © 2026 Orin Developers".into()),
            authors: Some(vec!["Orin Developers".into()]),
            ..Default::default()
        }
    }

    let open_settings =
        MenuItem::with_id(app, "menu_settings", "Settings…", true, Some("CmdOrCtrl+,"))?;

    // macOS application menu (About / Settings / Hide / Quit).
    #[cfg(target_os = "macos")]
    let app_menu = {
        let show_all = MenuItem::with_id(app, "menu_show_all", "Show All", true, None::<&str>)?;
        SubmenuBuilder::new(app, "Getrix")
            .about(Some(about_meta()))
            .separator()
            .item(&open_settings)
            .separator()
            .hide()
            .hide_others()
            .item(&show_all)
            .separator()
            .quit()
            .build()?
    };

    #[cfg(not(target_os = "macos"))]
    let app_menu = SubmenuBuilder::new(app, "Getrix")
        .about(Some(about_meta()))
        .separator()
        .item(&open_settings)
        .separator()
        .quit()
        .build()?;

    let new_download = MenuItem::with_id(
        app,
        "menu_new_download",
        "New Download…",
        true,
        Some("CmdOrCtrl+N"),
    )?;
    let close_window = PredefinedMenuItem::close_window(app, None)?;
    let file_sep = PredefinedMenuItem::separator(app)?;
    let file_menu = SubmenuBuilder::new(app, "File")
        .items(&[&new_download, &open_settings, &file_sep, &close_window])
        .build()?;

    let edit_menu = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .separator()
        .select_all()
        .build()?;

    let toggle_details = MenuItem::with_id(
        app,
        "menu_toggle_details",
        "Toggle Details",
        true,
        Some("CmdOrCtrl+I"),
    )?;
    let palette = MenuItem::with_id(
        app,
        "menu_palette",
        "Command Palette…",
        true,
        Some("CmdOrCtrl+K"),
    )?;
    let shortcuts =
        MenuItem::with_id(app, "menu_shortcuts", "Keyboard Shortcuts", true, Some("?"))?;
    let pause_resume = MenuItem::with_id(
        app,
        "menu_pause_resume",
        "Pause All / Resume All",
        true,
        Some("CmdOrCtrl+Shift+P"),
    )?;
    let theme_system = MenuItem::with_id(
        app,
        "menu_theme_system",
        "Theme: System",
        true,
        None::<&str>,
    )?;
    let theme_dark = MenuItem::with_id(app, "menu_theme_dark", "Theme: Dark", true, None::<&str>)?;
    let theme_light =
        MenuItem::with_id(app, "menu_theme_light", "Theme: Light", true, None::<&str>)?;
    let view_sep = PredefinedMenuItem::separator(app)?;
    let view_menu = SubmenuBuilder::new(app, "View")
        .items(&[
            &toggle_details,
            &palette,
            &shortcuts,
            &pause_resume,
            &view_sep,
            &theme_system,
            &theme_dark,
            &theme_light,
        ])
        .build()?;

    let go_downloads = MenuItem::with_id(
        app,
        "menu_go_downloads",
        "All Downloads",
        true,
        None::<&str>,
    )?;
    let go_history = MenuItem::with_id(app, "menu_go_history", "History", true, None::<&str>)?;
    let go_media = MenuItem::with_id(app, "menu_go_media", "Media", true, None::<&str>)?;
    let go_torrents = MenuItem::with_id(app, "menu_go_torrents", "Torrents", true, None::<&str>)?;
    let go_queues = MenuItem::with_id(app, "menu_go_queues", "Queues", true, None::<&str>)?;
    let go_menu = SubmenuBuilder::new(app, "Go")
        .items(&[
            &go_downloads,
            &go_history,
            &go_media,
            &go_torrents,
            &go_queues,
        ])
        .build()?;

    #[cfg(target_os = "macos")]
    let window_menu = SubmenuBuilder::new(app, "Window")
        .minimize()
        .maximize()
        .separator()
        .close_window()
        .build()?;

    let help_shortcuts = MenuItem::with_id(
        app,
        "menu_help_shortcuts",
        "Keyboard Shortcuts",
        true,
        Some("?"),
    )?;
    let help_about = MenuItem::with_id(app, "menu_about", "About Getrix", true, None::<&str>)?;
    let help_menu = SubmenuBuilder::new(app, "Help")
        .items(&[&help_shortcuts, &help_about])
        .build()?;

    #[cfg(target_os = "macos")]
    let menu = MenuBuilder::new(app)
        .items(&[&app_menu, &file_menu, &edit_menu, &view_menu, &go_menu])
        .item(&window_menu)
        .items(&[&help_menu])
        .build()?;
    #[cfg(not(target_os = "macos"))]
    let menu = MenuBuilder::new(app)
        .items(&[&app_menu, &file_menu, &edit_menu, &view_menu, &go_menu])
        .items(&[&help_menu])
        .build()?;
    app.set_menu(menu)?;
    Ok(())
}

#[cfg(desktop)]
fn build_tray(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let menu = MenuBuilder::new(app)
        .text("open", "Open Getrix")
        .text("add_url", "Add URL…")
        .text("quick_panel", "Quick panel")
        .separator()
        .text("quit", "Quit Getrix")
        .build()?;
    let icon = tray_image("idle")
        .ok_or_else(|| -> Box<dyn std::error::Error> { "tray icon missing".into() })?;
    TrayIconBuilder::with_id("main")
        .icon(icon)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main(app),
            "add_url" => request_add_dialog(app),
            "quick_panel" => toggle_tray_window(app),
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
        })
        .build(app)?;
    Ok(())
}

/// Whether the browser spawned this process as a native-messaging
/// host, as opposed to a normal app launch.
///
/// The browsers do not agree on the arguments: Chrome passes the
/// caller's extension origin (`chrome-extension://…`), while Firefox
/// never passes a `moz-extension://` origin — it passes the path of
/// the native-messaging manifest it read plus the add-on ID
/// (`getrix@getrix.app`). Checking only for an extension origin made
/// every Firefox spawn fall through to a normal app launch, so the
/// extension reported the app as not running (W13).
#[cfg(desktop)]
fn is_native_messaging_invocation(args: &[String]) -> bool {
    // Manifest file names written by `repair_native_messaging_manifests`:
    // the plain name on Linux/macOS, the per-browser names on Windows.
    const MANIFEST_FILES: [&str; 3] = [
        "com.getrix.host.json",
        "com.getrix.host.firefox.json",
        "com.getrix.host.chrome.json",
    ];
    args.iter().any(|arg| {
        if arg.starts_with("chrome-extension://") || arg.starts_with("moz-extension://") {
            return true;
        }
        if arg == FIREFOX_EXTENSION_ID {
            return true;
        }
        // The manifest argument is a full path; compare only its file
        // name. Split on both separators by hand: a Windows path must
        // still match when this runs (or is tested) on a Unix host,
        // where `Path::file_name` does not treat `\` as a separator.
        let file_name = arg.rsplit(['/', '\\']).next().unwrap_or(arg);
        MANIFEST_FILES
            .iter()
            .any(|name| file_name.eq_ignore_ascii_case(name))
    })
}

/// Application entry point. Desktop: called by the thin `main.rs`.
/// Mobile: Tauri's generated Android/iOS glue calls this through
/// `mobile_entry_point`; there is no argv, tray, or second process.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(desktop)]
    let args: Vec<String> = std::env::args().collect();

    // Browser-spawned native messaging (see
    // `is_native_messaging_invocation` for how each browser signals
    // it): run the relay on this process's stdin/stdout and exit
    // before Tauri — and the single-instance guard — ever start.
    // This is what lets packages that do not ship `dm-nmhost[.exe]`
    // connect: the manifests fall back to pointing at the app
    // executable itself. Desktop only: mobile has no browser host.
    #[cfg(desktop)]
    if is_native_messaging_invocation(&args) {
        if let Err(e) = dm_nmhost::run_host() {
            eprintln!("getrix: native-messaging host failed: {e}");
        }
        return;
    }

    #[cfg(desktop)]
    let safe_mode =
        args.iter().any(|a| a == "--safe-mode") || std::env::var("GETRIX_SAFE_MODE").is_ok();
    #[cfg(mobile)]
    let safe_mode = std::env::var("GETRIX_SAFE_MODE").is_ok();
    #[cfg(desktop)]
    let minimized = args.iter().any(|a| a == "--minimized");
    #[cfg(mobile)]
    let minimized = false;

    let context = tauri::generate_context!();
    #[cfg(all(
        feature = "signed-updater",
        any(target_os = "windows", target_os = "linux")
    ))]
    if let Err(error) = dm_core::updater::validate_signed_updater(
        context
            .config()
            .plugins
            .0
            .get("updater")
            .unwrap_or(&serde_json::Value::Null),
    ) {
        eprintln!("Signed updater configuration rejected: {error}");
        return;
    }
    // Desktop plugin set is unchanged from the pre-split shell.
    // Mobile drops single-instance/autostart/window-state (no second
    // process, no login items, no window geometry to restore).
    #[cfg(mobile)]
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_opener::init());
    #[cfg(desktop)]
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            let mut deep = false;
            for a in &argv {
                if a.starts_with("getrix://") {
                    handle_deep_link(app, a);
                    deep = true;
                } else {
                    handle_external_torrent(app, a, Some(&cwd));
                }
            }
            // Deep links open only the compact download dialog; a plain
            // second launch (no getrix:// arg) still surfaces the app.
            if !deep {
                show_main(app);
            }
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            // Start quietly in the tray on login, not with splash + main.
            Some(vec!["--minimized"]),
        ))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_deep_link::init())
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_denylist(&["splash", "tray"])
                .build(),
        )
        .plugin(tauri_plugin_opener::init());
    #[cfg(all(
        feature = "signed-updater",
        any(target_os = "windows", target_os = "linux")
    ))]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    #[cfg(desktop)]
    let builder = builder.on_menu_event(|app, event| {
        let id = event.id().as_ref();
        // Normalize: menu ids are prefixed with menu_ in the builder.
        let action = id.strip_prefix("menu_").unwrap_or(id);
        let mapped = match action {
            "settings" | "about" | "new_download" | "palette" | "shortcuts" | "help_shortcuts"
            | "toggle_details" | "pause_resume" | "theme_system" | "theme_dark" | "theme_light"
            | "go_downloads" | "go_history" | "go_media" | "go_torrents" | "go_queues" => {
                match action {
                    "settings" => "settings",
                    "pause_resume" => "pause_resume_all",
                    "help_shortcuts" => "shortcuts",
                    other => other,
                }
            }
            // Predefined Edit items fire with their own ids; forward to the webview.
            "cut" => "edit_cut",
            "copy" => "edit_copy",
            "paste" => "edit_paste",
            "select_all" => "edit_select_all",
            _ => return,
        };
        if let Some(window) = app.get_webview_window("main") {
            let _ = window.emit("menu_action", mapped);
        }
    });
    builder
        .setup(move |app| {
            // Custom titlebar: Windows/Linux drop the native (white) frame
            // and draw caption buttons in the app header (TopBar.tsx) in
            // app colors; main starts hidden so there is no flash. macOS
            // keeps native traffic lights overlaid on the header via
            // titleBarStyle/hiddenTitle/trafficLightPosition in
            // tauri.conf.json. Resizing/snap keep working: Tauri retains
            // the thick frame on Windows and GTK resize edges on Linux.
            #[cfg(all(desktop, not(target_os = "macos")))]
            if let Some(main) = app.get_webview_window("main") {
                let _ = main.set_decorations(false);
                let _ = main.set_shadow(true);
            }
            // Refresh a pre-existing autostart entry so it picks up the
            // --minimized argument added after it was first registered.
            #[cfg(desktop)]
            if app.handle().autolaunch().is_enabled().unwrap_or(false) {
                let _ = app.handle().autolaunch().enable();
            }
            // Seed bundled media tools into the managed components
            // registry (docs/06 §2): off the startup path, once. When the
            // package ships without bundled tools (small installer), fetch
            // whatever is still missing from upstream — latest release,
            // checksum-verified — on this same background thread.
            // Media-component bootstrap downloads native tools: desktop
            // only. On Android the tools are bundled in the APK/AAB
            // (yt-dlp via embedded Python, ffmpeg/QuickJS as native
            // libs) — downloaded executables cannot run under W^X —
            // and the play-safe flavor compiles the download path out
            // entirely (dm-media `play-safe`).
            #[cfg(desktop)]
            {
                let resource_dir = app.path().resource_dir().ok();
                std::thread::spawn(move || {
                    if let Some(dir) = resource_dir {
                        let seeded = dm_api::seed_bundled_media(&dir);
                        if seeded > 0 {
                            eprintln!("getrix: seeded {seeded} bundled media tool(s)");
                        }
                    }
                    let ensured = dm_api::ensure_media_components();
                    if ensured > 0 {
                        eprintln!("getrix: bootstrapped {ensured} media tool(s) online");
                    }
                });
            }
            let handle = app.handle().clone();
            // Android share/deep-link intents queue in Kotlin; nothing
            // emits into Rust, so poll and route (magnet/.torrent ->
            // external torrent, getrix:// -> deep link, http -> pending
            // links for review in the add sheet).
            #[cfg(target_os = "android")]
            {
                let poll_handle = handle.clone();
                std::thread::spawn(move || loop {
                    // Retry quick-starts queued while the manager was
                    // still booting (cold start from the sheet).
                    if let Some(state) = poll_handle.try_state::<AppState>() {
                        let queued: Vec<String> = {
                            let mut pending = state.pending_deep_links.lock().unwrap();
                            let (quick, rest): (Vec<String>, Vec<String>) =
                                std::mem::take(&mut pending.links)
                                    .into_iter()
                                    .partition(|l| l.starts_with("getrixquick:"));
                            pending.links = rest;
                            quick
                        };
                        for link in queued {
                            if !execute_quick_start(&poll_handle, &link) {
                                let mut pending = state.pending_deep_links.lock().unwrap();
                                if pending.links.len() < 16 {
                                    pending.links.push(link);
                                }
                            }
                        }
                    }
                    for link in dm_media::android::drain_incoming_links() {
                        if link.starts_with("getrixquick:") {
                            if !execute_quick_start(&poll_handle, &link) {
                                if let Some(state) = poll_handle.try_state::<AppState>() {
                                    let mut pending = state.pending_deep_links.lock().unwrap();
                                    if pending.links.len() < 16 {
                                        pending.links.push(link);
                                    }
                                }
                            }
                            continue;
                        }
                        if link.starts_with("magnet:?") || link.ends_with(".torrent") {
                            handle_external_torrent(&poll_handle, &link, None);
                        } else if link.starts_with("getrix://") {
                            handle_deep_link(&poll_handle, &link);
                        } else if let Some(state) = poll_handle.try_state::<AppState>() {
                            {
                                let mut pending = state.pending_deep_links.lock().unwrap();
                                if pending.links.len() < 16 {
                                    pending.links.push(link);
                                }
                            }
                            let _ = poll_handle.emit_to("main", "deep_link_available", ());
                        }
                    }
                    std::thread::sleep(std::time::Duration::from_millis(400));
                });
            }
            // Register completion-notice actions; the plugin only shows
            // notification buttons when an on_action handler exists.
            {
                let notification = app.notification();
                let _ = notification.register_action_types(vec![
                    tauri_plugin_notification::ActionType::builder("download-complete-single")
                        .actions(vec![
                            tauri_plugin_notification::Action::builder("open", "Open").build(),
                            tauri_plugin_notification::Action::builder("reveal", "Reveal").build(),
                        ])
                        .build(),
                    tauri_plugin_notification::ActionType::builder("download-complete-batch")
                        .actions(vec![tauri_plugin_notification::Action::builder(
                            "open", "Open",
                        )
                        .build()])
                        .build(),
                ]);
                let action_handle = handle.clone();
                let _ = notification.on_action(move |performed| {
                    let action = performed.action_id().to_owned();
                    let target = performed.notification().and_then(|n| {
                        NOTIFICATION_TARGETS
                            .lock()
                            .ok()
                            .and_then(|mut targets| targets.remove(&n.id()))
                    });
                    if let Some(window) = action_handle.get_webview_window("main") {
                        #[cfg(desktop)]
                        {
                            let _ = window.unminimize();
                        }
                        let _ = window.show();
                        let _ = window.set_focus();
                    }
                    let _ = action_handle.emit_to(
                        "main",
                        "notification_action",
                        serde_json::json!({
                            "action": action,
                            "ids": target.map(|id| vec![id]).unwrap_or_default(),
                        }),
                    );
                });
            }
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            // dm-api resolves its data/download dirs from the
            // environment; on Android HOME is unset and it fell back
            // to "." (unwritable). Point it at the real app data dir.
            if std::env::var_os("GETRIX_DATA_DIR").is_none() {
                std::env::set_var("GETRIX_DATA_DIR", &data_dir);
            }
            app.manage(AppState {
                data_dir,
                safe_mode,
                minimized,
                manager: Mutex::new(None),
                server: Mutex::new(None),
                boot_error: Mutex::new(None),
                ready: Mutex::new(false),
                startup_window: Mutex::new(StartupWindowState::default()),
                steps_done: Mutex::new(Vec::new()),
                interrupted: Mutex::new(0),
                selected: Mutex::new(None),
                pending_torrents: Mutex::new(PendingTorrents::default()),
                pending_deep_links: Mutex::new(PendingDeepLinks::default()),
                pending_add_dialog: Mutex::new(false),
                pending_tray_selection: Mutex::new(None),
                when_done_listener: Mutex::new(None),
            });
            // Cold-start argv (deep link / .torrent path): desktop
            // only; mobile intents arrive via the deep-link plugin.
            #[cfg(desktop)]
            for arg in std::env::args().skip(1) {
                if arg.starts_with("getrix://") {
                    handle_deep_link(&handle, &arg);
                } else {
                    handle_external_torrent(&handle, &arg, None);
                }
            }

            {
                let state = app.state::<AppState>();
                if let Err(e) = boot(&handle, &state) {
                    *state.boot_error.lock().unwrap() = Some(e);
                }
            }
            #[cfg(desktop)]
            build_tray(app)?;
            #[cfg(all(desktop, target_os = "macos"))]
            if let Err(e) = build_app_menu(app) {
                eprintln!("getrix: app menu: {e}");
            }

            // Scheme registration is desktop-only; mobile schemes are
            // declared in the Android manifest / iOS plist by the
            // deep-link plugin config.
            #[cfg(desktop)]
            {
                let _ = app.deep_link().register("getrix");
                let _ = app.deep_link().register("magnet");
            }
            let link_handle = handle.clone();
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    if url.scheme() == "getrix" {
                        handle_deep_link(&link_handle, url.as_str());
                    } else {
                        handle_external_torrent(&link_handle, url.as_str(), None);
                    }
                }
            });

            let snap_handle = handle.clone();
            std::thread::spawn(move || snapshot_thread(snap_handle));
            // Clipboard watch (arboard) and media-component
            // auto-update are desktop-only; mobile share intents and
            // bundled/pinned tools replace them.
            #[cfg(desktop)]
            {
                let clip_handle = handle.clone();
                std::thread::spawn(move || clipboard_thread(clip_handle));
                let update_handle = handle.clone();
                std::thread::spawn(move || media_auto_update_thread(update_handle));
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // Close hides the main window to the tray so the tray icon can
            // reopen the same window (state intact) instead of a dead shell.
            // Desktop only: on mobile, back/close follows the platform.
            #[cfg(desktop)]
            if window.label() == "main" {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
            // OS file drops: .torrent files join the external-torrent flow;
            // anything else gets a friendly notice instead of silence.
            if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = event {
                let app = window.app_handle();
                let mut handled = false;
                for path in paths {
                    if path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("torrent"))
                    {
                        handled = true;
                        handle_external_torrent(app, &path.to_string_lossy(), None);
                    }
                }
                if !handled {
                    let _ = window.emit("file_drop_unsupported", ());
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            command,
            get_snapshot,
            set_selected,
            get_startup_state,
            finish_startup,
            take_external_torrents,
            take_pending_deep_links,
            take_pending_add_dialog,
            take_tray_selection,
            quit_app,
            disk_free,
            app_info,
            open_file,
            open_media_file,
            file_action,
            reveal_in_folder,
            reveal_extension_files,
            set_autostart,
            get_autostart,
            get_when_done,
            set_when_done,
            cancel_when_done,
            when_done_listener_ready,
            get_ui_settings,
            set_ui_setting,
            android_system_status,
            android_open_battery_settings,
            android_clipboard_text,
            android_clipboard_set_text,
            android_open_notification_settings,
            android_login_open,
            android_login_status,
            android_login_clear,
            android_storage_status,
            android_pick_storage_folder,
            android_clear_storage_folder,
            android_ytdlp_status,
            android_ytdlp_update,
            android_ytdlp_rollback,
            android_ytdlp_set_auto_update,
            android_app_update_status,
            android_app_update_check,
            android_app_update_download,
            android_app_update_set_auto,
            experimental_offline_export,
            experimental_site_capture,
            experimental_site_capture_cancel,
            experimental_ftp_get,
            experimental_ftp_cancel,
            browser_status,
            repair_manifests,
            show_main_window,
            open_add_dialog_window
        ])
        .run(context)
        .expect("error while running Getrix");
}

#[cfg(all(test, desktop))]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn chrome_origin_triggers_native_messaging() {
        let origin = format!("chrome-extension://{CHROME_EXTENSION_ID}/");
        assert!(is_native_messaging_invocation(&args(&[
            "Getrix.exe",
            &origin,
        ])));
    }

    #[test]
    fn firefox_id_and_manifest_path_trigger_native_messaging() {
        // What Firefox actually passes: the manifest path it read and
        // the add-on ID — never a moz-extension:// origin.
        assert!(is_native_messaging_invocation(&args(&[
            "Getrix.exe",
            r"C:\Users\test\AppData\Local\Getrix\NativeMessagingHosts\com.getrix.host.firefox.json",
            FIREFOX_EXTENSION_ID,
        ])));
        // Either argument on its own is enough.
        assert!(is_native_messaging_invocation(&args(&[
            "Getrix.exe",
            FIREFOX_EXTENSION_ID,
        ])));
        assert!(is_native_messaging_invocation(&args(&[
            "getrix",
            "/home/test/.mozilla/native-messaging-hosts/com.getrix.host.json",
        ])));
        assert!(is_native_messaging_invocation(&args(&[
            "Getrix.exe",
            r"C:\Users\test\AppData\Local\Getrix\NativeMessagingHosts\com.getrix.host.chrome.json",
        ])));
    }

    #[test]
    fn normal_launch_args_do_not_trigger_native_messaging() {
        for launch in [
            args(&["Getrix.exe"]),
            args(&["Getrix.exe", "--minimized"]),
            args(&["Getrix.exe", "--safe-mode", "--minimized"]),
            args(&["Getrix.exe", r"C:\Users\test\Downloads\ubuntu.torrent"]),
            args(&["getrix", "/home/test/Downloads/ubuntu.torrent"]),
            args(&[
                "Getrix.exe",
                "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
            ]),
            args(&[
                "Getrix.exe",
                "getrix://?url=https%3A%2F%2Fexample.com%2Ffile.zip",
            ]),
            // Near misses: not one of our manifest file names.
            args(&["Getrix.exe", r"C:\Users\test\com.getrix.host.json.bak"]),
            args(&["Getrix.exe", r"C:\Users\test\mycom.getrix.host.json"]),
        ] {
            assert!(
                !is_native_messaging_invocation(&launch),
                "should not trigger: {launch:?}"
            );
        }
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;

    #[test]
    fn tray_snapshot_hides_private_rows_and_url_tokens() {
        let snap = json!({
            "downloads": [
                {"id": "a", "url": "https://example.com/f.zip?sig=SECRET",
                 "filename": "f.zip", "size": 1, "downloaded": 0,
                 "state": "downloading", "private": false},
                {"id": "b", "url": "https://example.com/secret.zip",
                 "filename": "secret.zip", "size": 1, "downloaded": 0,
                 "state": "downloading", "private": true},
            ],
            "total": 2,
        });
        let tray = tray_snapshot(&snap);
        let text = tray.to_string();
        assert!(!text.contains("secret.zip"), "{text}");
        assert!(!text.contains("SECRET"), "{text}");
        assert_eq!(tray["total"], 1);
    }

    #[test]
    fn rename_strips_bidi_and_reserved_names() {
        assert_eq!(
            sanitize_rename("video\u{202e}exe.mp4", "video.mp4").as_deref(),
            Some("videoexe.mp4")
        );
        assert_eq!(
            sanitize_rename("CON.txt", "a.txt").as_deref(),
            Some("_CON.txt")
        );
        assert_eq!(sanitize_rename("../evil", "a.txt"), None);
    }

    #[cfg(all(desktop, unix))]
    #[test]
    fn manifest_write_refuses_symlink_destination() {
        let dir = std::env::temp_dir().join(format!(
            "getrix-nm-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "original").unwrap();
        let link = dir.join("manifest.json");
        std::os::unix::fs::symlink(&victim, &link).unwrap();
        assert!(!write_manifest_file(&link, "pwned", false));
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "original");
        let real = dir.join("real.json");
        assert!(write_manifest_file(&real, "{}", false));
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "{}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
