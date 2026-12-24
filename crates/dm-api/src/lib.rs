//! Internal API protocol types (docs/02 section 7, docs/05 section 6).
//!
//! The versioned JSON envelope shared by the browser extensions (via
//! `dm-nmhost`), the Tauri IPC layer and the loopback API.
//!
//! The hardened loopback server (`server`), the queue manager
//! (`manager`) and clipboard URL detection (`clipboard`) live here.

use serde::{Deserialize, Serialize};

pub mod clipboard;
/// Zip-slip-safe extraction for the auto-extract completion hook.
pub mod extract;
pub mod manager;
pub mod media;
/// Authorization policy for the read-only remote UI (HTTPS grant + LAN grant).
pub mod remote_access;
/// Paired-device remote control: pairing codes, device tokens,
/// action validation and safe status projection (LAN only).
pub mod remote_control;
/// Bounded remote HTTP request parser (used by `remote_listener`).
pub mod remote_http;
/// Remote connection admission primitive (applied by `remote_listener`).
pub mod remote_limits;
/// Plain-HTTP LAN listener for the phone dashboard + remote control.
pub mod remote_listener;
/// Pure read-only remote request handler; not connected to a listener.
pub mod remote_protocol;
/// Non-networked, read-only aggregate projection (served by `remote_listener`).
pub mod remote_summary;
/// Non-integrated HTTPS server configuration.
pub mod remote_tls;
pub mod server;
/// File-host share-link resolution for `site_grab`.
pub(crate) mod site_grab_hosts;
/// Arbitration of stop requests for a single engine run.
pub mod stop_intent;
/// Non-integrated bridge to share a direct-download payload budget with torrents.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub mod torrent_budget;
/// Explicit, non-queue-integrated helpers for validated torrent restart records.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub mod torrent_records;
/// Loopback capability-URL HTTP endpoint + VLC/mpv handoff for
/// playing a torrent file before it finishes downloading.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub mod torrent_stream;
/// Queue-idle countdown and execution primitives.
pub mod when_done;
/// Storage representation for the inactive when-done setting.
pub mod when_done_setting;

/// Bundle identifier shared with the Tauri shell (`app_data_dir`).
pub const APP_IDENTIFIER: &str = "com.getrix.app";

/// Default per-user data directory, mirroring Tauri's `app_data_dir()`
/// for [`APP_IDENTIFIER`] so `dm-nmhost` finds the shell's discovery
/// file. `GETRIX_DATA_DIR` overrides (tests, portable installs).
pub fn default_data_dir() -> std::path::PathBuf {
    if let Ok(d) = std::env::var("GETRIX_DATA_DIR") {
        if !d.is_empty() {
            return std::path::PathBuf::from(d);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(home)
                .join("Library/Application Support")
                .join(APP_IDENTIFIER);
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return std::path::PathBuf::from(appdata).join(APP_IDENTIFIER);
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            if !xdg.is_empty() {
                return std::path::PathBuf::from(xdg).join(APP_IDENTIFIER);
            }
        }
        if let Some(home) = std::env::var_os("HOME") {
            return std::path::PathBuf::from(home)
                .join(".local/share")
                .join(APP_IDENTIFIER);
        }
    }
    std::path::PathBuf::from(".").join(APP_IDENTIFIER)
}

/// Global proxy setting (`proxy_url`), validated. `Ok(None)` = off.
/// A corrupt stored value is an error: callers must fail closed
/// rather than silently connecting directly.
pub fn configured_proxy(store: &dm_store::Store) -> Result<Option<String>, String> {
    let raw = store.get_setting("proxy_url").map_err(|e| e.to_string())?;
    Ok(dm_core::proxy::proxy_setting(raw.as_deref())?.map(|p| p.url))
}

/// App-private Netscape cookies file written by the Android in-app
/// login (WebView) flow. Lives under the data dir (app-private on
/// Android), never in a user-visible download folder.
pub fn login_cookies_path() -> std::path::PathBuf {
    default_data_dir().join("login-cookies").join("cookies.txt")
}

/// The login cookies file when it exists and is non-empty; media
/// probe/download then pass it to yt-dlp as `--cookies <file>`.
pub fn login_cookies_file() -> Option<std::path::PathBuf> {
    let path = login_cookies_path();
    let meta = std::fs::metadata(&path).ok()?;
    (meta.is_file() && meta.len() > 0).then_some(path)
}

pub use manager::DownloadManager;
pub use media::{
    auto_update_media_components, components_auto_update_enabled, ensure_media_components,
    media_components_ready, seed_bundled_media,
};

/// Platform default download folder — the OS Downloads directory when it
/// can be determined, else `~/Downloads`, else the home directory, else
/// `.`. Used wherever `default_save_path` is unset (or a stale `"."`
/// from an older build) so downloads never land in the install dir.
pub fn default_download_dir() -> String {
    // Android has no HOME/Downloads; downloads land in the app-private
    // data dir (published to MediaStore on completion). Returning "."
    // here made every download fail "cannot write to destination".
    #[cfg(target_os = "android")]
    {
        let dir = default_data_dir().join("downloads");
        let _ = std::fs::create_dir_all(&dir);
        return dir.to_string_lossy().into_owned();
    }
    #[allow(unreachable_code)]
    fn home_dir() -> Option<std::path::PathBuf> {
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| {
                // Windows: USERPROFILE when HOME is absent.
                std::env::var_os("USERPROFILE")
                    .filter(|h| !h.is_empty())
                    .map(std::path::PathBuf::from)
            })
    }
    let Some(home) = home_dir() else {
        return ".".to_string();
    };
    // XDG user-dirs (Linux/BSD): XDG_DOWNLOAD_DIR="$HOME/Downloads".
    if let Ok(txt) = std::fs::read_to_string(home.join(".config/user-dirs.dirs")) {
        for line in txt.lines() {
            let Some(value) = line.strip_prefix("XDG_DOWNLOAD_DIR=") else {
                continue;
            };
            let value = value.trim().trim_matches('"');
            let expanded = if value.starts_with("$HOME/") {
                home.join(value.trim_start_matches("$HOME/"))
            } else if value == "$HOME" {
                home.clone()
            } else if value.starts_with('/') {
                std::path::PathBuf::from(value)
            } else {
                continue;
            };
            return expanded.to_string_lossy().into_owned();
        }
    }
    let downloads = home.join("Downloads");
    downloads.to_string_lossy().into_owned()
}

/// Treat unset/blank/`"."` stored values as "no preference".
fn normalize_save_path(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != ".")
}
pub use server::{ApiServer, Caller};

/// Maximum accepted protocol message size, extension side (docs/05 section 6).
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// Protocol version. Unknown major versions are rejected with a friendly
/// update message; unknown fields are ignored (docs/05 section 6).
pub const PROTOCOL_VERSION: u32 = 1;

/// Message envelope: `{ "v": 1, "id": "uuid", "type": "...", "payload": {} }`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Envelope {
    /// Protocol version (`v` on the wire).
    pub v: u32,
    /// Correlation id; replies echo it.
    pub id: String,
    /// Message type, e.g. `hello`, `add_download`, `ping`.
    #[serde(rename = "type")]
    pub msg_type: String,
    /// Type-specific body.
    #[serde(default)]
    pub payload: serde_json::Value,
}

impl Envelope {
    /// Builds an envelope with the current protocol version.
    pub fn new(
        id: impl Into<String>,
        msg_type: impl Into<String>,
        payload: serde_json::Value,
    ) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id: id.into(),
            msg_type: msg_type.into(),
            payload,
        }
    }
}
