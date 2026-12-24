//! Paired-device remote control for the LAN phone dashboard.
//!
//! This is the write-capable counterpart to the read-only summary
//! (`remote_summary`): a phone pairs once with a short-lived code shown
//! on the desktop (as a QR code / link), receives its own 256-bit
//! device token, and may then add, pause, resume and delete downloads
//! and read per-download status. Everything stays on the LAN: no
//! account, no cloud relay, no proxying of the loopback API.
//!
//! Security model (plain HTTP on a trusted LAN — see
//! `docs/remote-control.md` for the residual sniffing risk and the TLS
//! follow-up):
//! - Pairing codes are 128-bit, single-use, expire in 10 minutes and
//!   burn after 5 wrong attempts. Only one pairing window is open at a
//!   time; opening a new one invalidates the old code.
//! - Device tokens are 256-bit, per-device, expire after 30 days, are
//!   held only in memory (never persisted, never logged), and die when
//!   the dashboard is disabled or the app restarts. At most
//!   [`MAX_DEVICES`] devices may be paired; each is individually
//!   revocable from the desktop.
//! - The read-only summary token does NOT authorize control routes:
//!   privilege separation between "view aggregates" and "control".
//! - Remote adds accept only a bare `url` (http/https/magnet). No
//!   save path, filename, headers, cookies or queue/category choice
//!   crosses this boundary, and literal private/loopback/link-local
//!   hosts are rejected so a paired phone cannot aim the desktop at
//!   LAN services (router admin pages, the loopback API, metadata
//!   endpoints) — the same SSRF guard the extension caller gets.
//! - Status projection exposes id, filename, state and byte counts
//!   only: never URLs, paths, headers or error text.

use std::net::IpAddr;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

pub const PAIRING_TTL: Duration = Duration::from_secs(10 * 60);
pub const DEVICE_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub const MAX_DEVICES: usize = 8;
const MAX_PAIRING_ATTEMPTS: u32 = 5;
const PAIRING_CODE_BYTES: usize = 16;
const DEVICE_TOKEN_BYTES: usize = 32;
const MAX_URL_LEN: usize = 16_384;
const MAX_DEVICE_NAME_LEN: usize = 40;

#[derive(Debug, PartialEq, Eq)]
pub enum ControlError {
    /// Pairing code missing, wrong, expired, already used or burned.
    PairingRejected,
    /// Device limit reached; revoke one on the desktop first.
    TooManyDevices,
    /// Secure random source unavailable.
    RandomUnavailable,
    /// Caller-supplied payload failed validation.
    Invalid(&'static str),
}
impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PairingRejected => {
                f.write_str("pairing code rejected — show a fresh code in Getrix and try again")
            }
            Self::TooManyDevices => {
                f.write_str("too many paired devices — revoke one in Getrix first")
            }
            Self::RandomUnavailable => f.write_str("secure random source unavailable"),
            Self::Invalid(msg) => f.write_str(msg),
        }
    }
}
impl std::error::Error for ControlError {}

fn random_hex(bytes: usize) -> Result<String, ControlError> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|_| ControlError::RandomUnavailable)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Constant-time equality for hex secrets of possibly unequal length.
/// Length itself is not secret (fixed sizes), so it may leak.
fn secret_eq(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

struct PairingWindow {
    code: String,
    expires: Instant,
    attempts_left: u32,
}

struct Device {
    id: String,
    name: String,
    token: String,
    expires: Instant,
    last_seen: Instant,
}

/// In-memory registry of the open pairing window and paired devices.
/// Owned by the LAN listener; dropped (revoking everything) when the
/// dashboard is disabled.
#[derive(Default)]
pub struct RemoteControl {
    pairing: Option<PairingWindow>,
    devices: Vec<Device>,
}

impl RemoteControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// Opens a fresh pairing window, invalidating any previous code.
    /// Returns the code to embed in the QR/link fragment (`#p=<code>`).
    pub fn begin_pairing(&mut self, now: Instant) -> Result<String, ControlError> {
        self.prune(now);
        if self.devices.len() >= MAX_DEVICES {
            return Err(ControlError::TooManyDevices);
        }
        let code = random_hex(PAIRING_CODE_BYTES)?;
        self.pairing = Some(PairingWindow {
            code: code.clone(),
            expires: now + PAIRING_TTL,
            attempts_left: MAX_PAIRING_ATTEMPTS,
        });
        Ok(code)
    }

    /// Whether a pairing window is currently open (for desktop status;
    /// never reveals the code itself).
    pub fn pairing_open(&self, now: Instant) -> bool {
        self.pairing
            .as_ref()
            .is_some_and(|w| now < w.expires && w.attempts_left > 0)
    }

    /// Seconds until the open pairing window expires, when open.
    pub fn pairing_expires_in_secs(&self, now: Instant) -> Option<u64> {
        self.pairing
            .as_ref()
            .filter(|w| now < w.expires && w.attempts_left > 0)
            .map(|w| w.expires.saturating_duration_since(now).as_secs())
    }

    /// Exchanges a pairing code for a per-device token. The code is
    /// consumed on success and burned after too many wrong guesses.
    /// Returns `(device_id, device_token)`.
    pub fn pair(
        &mut self,
        code: &str,
        name: &str,
        now: Instant,
    ) -> Result<(String, String), ControlError> {
        self.prune(now);
        let Some(window) = self.pairing.as_mut() else {
            return Err(ControlError::PairingRejected);
        };
        if now >= window.expires || window.attempts_left == 0 {
            self.pairing = None;
            return Err(ControlError::PairingRejected);
        }
        if !secret_eq(code, &window.code) {
            window.attempts_left -= 1;
            if window.attempts_left == 0 {
                self.pairing = None;
            }
            return Err(ControlError::PairingRejected);
        }
        // Correct code: consume it before doing anything fallible so a
        // replay can never mint a second device.
        self.pairing = None;
        if self.devices.len() >= MAX_DEVICES {
            return Err(ControlError::TooManyDevices);
        }
        let id = random_hex(8)?;
        let token = random_hex(DEVICE_TOKEN_BYTES)?;
        self.devices.push(Device {
            id: id.clone(),
            name: sanitize_device_name(name),
            token: token.clone(),
            expires: now + DEVICE_TTL,
            last_seen: now,
        });
        Ok((id, token))
    }

    /// Authorizes a device bearer token, refreshing `last_seen`.
    /// Returns the device id. Compares against every device without
    /// early exit so timing does not reveal which slot matched.
    pub fn authorize(&mut self, bearer: &str, now: Instant) -> Option<String> {
        self.prune(now);
        let mut matched: Option<usize> = None;
        for (i, device) in self.devices.iter().enumerate() {
            if secret_eq(bearer, &device.token) {
                matched = Some(i);
            }
        }
        let device = &mut self.devices[matched?];
        device.last_seen = now;
        Some(device.id.clone())
    }

    /// Revokes one device by id. Returns whether it existed.
    pub fn revoke(&mut self, device_id: &str) -> bool {
        let before = self.devices.len();
        // Empty id = revoke all (Settings "revoke all" action).
        self.devices
            .retain(|d| !device_id.is_empty() && d.id != device_id);
        self.devices.len() != before
    }

    /// Desktop-facing device list: ids and names only, never tokens.
    pub fn devices_json(&mut self, now: Instant) -> serde_json::Value {
        self.prune(now);
        serde_json::Value::Array(
            self.devices
                .iter()
                .map(|d| {
                    serde_json::json!({
                        "id": d.id,
                        "name": d.name,
                        "expires_in_secs": d.expires.saturating_duration_since(now).as_secs(),
                        "last_seen_secs_ago": now.saturating_duration_since(d.last_seen).as_secs(),
                    })
                })
                .collect(),
        )
    }

    fn prune(&mut self, now: Instant) {
        self.devices.retain(|d| now < d.expires);
        if self
            .pairing
            .as_ref()
            .is_some_and(|w| now >= w.expires || w.attempts_left == 0)
        {
            self.pairing = None;
        }
    }
}

fn sanitize_device_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_DEVICE_NAME_LEN)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Phone".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// One validated remote-control action.
#[derive(Debug, PartialEq, Eq)]
pub enum RemoteAction {
    Add { url: String },
    Pause { id: String },
    Resume { id: String },
    Delete { id: String, delete_file: bool },
}

/// Parses and validates a control request. `body` is the raw JSON body
/// (empty for bodyless actions). Unknown fields are rejected outright:
/// the remote surface is exactly `{url}` / `{delete_file?}`, nothing
/// else may ride along.
pub fn parse_action(method: &str, path: &str, body: &[u8]) -> Result<RemoteAction, ControlError> {
    if method != "POST" {
        return Err(ControlError::Invalid("method not allowed"));
    }
    if path == "/api/downloads" {
        let value = parse_json_object(body)?;
        reject_unknown_keys(&value, &["url"])?;
        let url = value
            .get("url")
            .and_then(serde_json::Value::as_str)
            .ok_or(ControlError::Invalid("url is required"))?;
        validate_remote_url(url)?;
        return Ok(RemoteAction::Add {
            url: url.to_owned(),
        });
    }
    // /api/downloads/{id}/pause|resume|delete
    let mut parts = path.split('/');
    let (Some(""), Some("api"), Some("downloads"), Some(id), Some(verb), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return Err(ControlError::Invalid("unknown route"));
    };
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(ControlError::Invalid("invalid download id"));
    }
    match verb {
        "pause" | "resume" => {
            if !body.is_empty() {
                let value = parse_json_object(body)?;
                reject_unknown_keys(&value, &[])?;
            }
            Ok(if verb == "pause" {
                RemoteAction::Pause { id: id.to_owned() }
            } else {
                RemoteAction::Resume { id: id.to_owned() }
            })
        }
        "delete" => {
            let delete_file = if body.is_empty() {
                false
            } else {
                let value = parse_json_object(body)?;
                reject_unknown_keys(&value, &["delete_file"])?;
                match value.get("delete_file") {
                    None => false,
                    Some(serde_json::Value::Bool(b)) => *b,
                    Some(_) => {
                        return Err(ControlError::Invalid("delete_file must be a boolean"));
                    }
                }
            };
            Ok(RemoteAction::Delete {
                id: id.to_owned(),
                delete_file,
            })
        }
        _ => Err(ControlError::Invalid("unknown route")),
    }
}

fn parse_json_object(body: &[u8]) -> Result<serde_json::Value, ControlError> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| ControlError::Invalid("body must be JSON"))?;
    if !value.is_object() {
        return Err(ControlError::Invalid("body must be a JSON object"));
    }
    Ok(value)
}

fn reject_unknown_keys(value: &serde_json::Value, allowed: &[&str]) -> Result<(), ControlError> {
    if let Some(obj) = value.as_object() {
        for key in obj.keys() {
            if !allowed.contains(&key.as_str()) {
                return Err(ControlError::Invalid("unexpected field in request"));
            }
        }
    }
    Ok(())
}

/// Validates a remotely submitted URL: http/https/magnet only, bounded,
/// no embedded credentials, and no literal private/loopback/link-local
/// host (SSRF guard). DNS names that resolve privately are an
/// engine-level concern, same as for the extension caller.
pub fn validate_remote_url(raw: &str) -> Result<(), ControlError> {
    let invalid = |msg: &'static str| ControlError::Invalid(msg);
    if raw.is_empty() || raw.len() > MAX_URL_LEN || raw.chars().any(|c| c.is_control() || c == ' ')
    {
        return Err(invalid("url is empty, too long, or contains spaces"));
    }
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("magnet:?") {
        // Magnet links carry no host to SSRF; require an info-hash so
        // junk cannot create dead rows.
        if lower.contains("xt=urn:btih:") {
            return Ok(());
        }
        return Err(invalid("magnet link has no info-hash"));
    }
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(invalid(
            "only http, https and magnet links can be added remotely",
        ));
    }
    let parsed = url::Url::parse(raw).map_err(|_| invalid("url is not valid"))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(invalid("url must not contain embedded credentials"));
    }
    let host = parsed.host_str().ok_or(invalid("url has no host"))?;
    let host_lower = host.to_ascii_lowercase();
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
        || host_lower.ends_with(".internal")
    {
        return Err(invalid(
            "downloads from local/private network addresses cannot be added remotely",
        ));
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        let blocked = match ip {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                v4.is_private()
                    || v4.is_loopback()
                    || v4.is_link_local()
                    || v4.is_multicast()
                    || v4.is_broadcast()
                    || v4.is_unspecified()
                    || v4.is_documentation()
                    || (o[0] == 100 && (64..=127).contains(&o[1]))
                    || (o[0] == 192 && o[1] == 0)
                    || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
                    || o[0] >= 240
            }
            IpAddr::V6(v6) => {
                let seg = v6.segments();
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || (seg[0] & 0xfe00) == 0xfc00
                    || (seg[0] & 0xffc0) == 0xfe80
                    || (seg[0] == 0x2001 && seg[1] == 0x0db8)
                    || v6
                        .to_ipv4_mapped()
                        .is_some_and(|v4| v4.is_private() || v4.is_loopback() || v4.is_link_local())
            }
        };
        if blocked {
            return Err(invalid(
                "downloads from local/private network addresses cannot be added remotely",
            ));
        }
    }
    Ok(())
}

/// Safe per-download projection for a paired device: enough to monitor
/// and control, nothing that leaks where the file lives or came from.
pub fn project_download(row: &dm_store::DownloadRow) -> serde_json::Value {
    let size = row.size.filter(|s| *s >= 0);
    let percent = match size {
        Some(s) if s > 0 => Some(((row.downloaded.max(0) as f64 / s as f64) * 100.0).min(100.0)),
        _ => None,
    };
    serde_json::json!({
        "id": row.id,
        "name": row.filename.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| "Download".to_owned()),
        "state": row.state.as_str(),
        "downloaded_bytes": row.downloaded.max(0),
        "size_bytes": size,
        "percent": percent,
        "source": row.source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paired() -> (RemoteControl, String, Instant) {
        let now = Instant::now();
        let mut rc = RemoteControl::new();
        let code = rc.begin_pairing(now).unwrap();
        let (_id, token) = rc.pair(&code, "Qasim's phone", now).unwrap();
        (rc, token, now)
    }

    #[test]
    fn pairing_code_is_single_use_and_mints_working_token() {
        let now = Instant::now();
        let mut rc = RemoteControl::new();
        let code = rc.begin_pairing(now).unwrap();
        assert_eq!(code.len(), PAIRING_CODE_BYTES * 2);
        let (id, token) = rc.pair(&code, "Phone", now).unwrap();
        assert_eq!(token.len(), DEVICE_TOKEN_BYTES * 2);
        assert_eq!(rc.authorize(&token, now).as_deref(), Some(id.as_str()));
        // Replay of the same code must fail.
        assert_eq!(
            rc.pair(&code, "Other", now),
            Err(ControlError::PairingRejected)
        );
    }

    #[test]
    fn pairing_burns_after_wrong_attempts_and_expires() {
        let now = Instant::now();
        let mut rc = RemoteControl::new();
        let code = rc.begin_pairing(now).unwrap();
        for _ in 0..MAX_PAIRING_ATTEMPTS {
            assert!(rc.pair("00", "Phone", now).is_err());
        }
        assert_eq!(
            rc.pair(&code, "Phone", now),
            Err(ControlError::PairingRejected),
            "burned window rejects even the right code"
        );
        let code = rc.begin_pairing(now).unwrap();
        assert_eq!(
            rc.pair(&code, "Phone", now + PAIRING_TTL + Duration::from_secs(1)),
            Err(ControlError::PairingRejected)
        );
    }

    #[test]
    fn new_pairing_window_invalidates_old_code() {
        let now = Instant::now();
        let mut rc = RemoteControl::new();
        let old = rc.begin_pairing(now).unwrap();
        let new = rc.begin_pairing(now).unwrap();
        assert_ne!(old, new);
        assert!(rc.pair(&old, "Phone", now).is_err());
        assert!(rc.pair(&new, "Phone", now).is_ok());
    }

    #[test]
    fn device_token_expires_and_revokes() {
        let (mut rc, token, now) = paired();
        assert!(rc.authorize(&token, now).is_some());
        assert!(rc
            .authorize(&token, now + DEVICE_TTL + Duration::from_secs(1))
            .is_none());
        let (mut rc, token, now) = paired();
        let id = rc.authorize(&token, now).unwrap();
        assert!(rc.revoke(&id));
        assert!(rc.authorize(&token, now).is_none());
        assert!(!rc.revoke(&id));
    }

    #[test]
    fn wrong_and_summary_shaped_tokens_do_not_authorize() {
        let (mut rc, _token, now) = paired();
        assert!(rc.authorize("", now).is_none());
        assert!(rc.authorize(&"ab".repeat(32), now).is_none());
    }

    #[test]
    fn device_limit_enforced() {
        let now = Instant::now();
        let mut rc = RemoteControl::new();
        for _ in 0..MAX_DEVICES {
            let code = rc.begin_pairing(now).unwrap();
            rc.pair(&code, "Phone", now).unwrap();
        }
        assert_eq!(rc.begin_pairing(now), Err(ControlError::TooManyDevices));
    }

    #[test]
    fn devices_json_never_contains_tokens() {
        let (mut rc, token, now) = paired();
        let json = rc.devices_json(now).to_string();
        assert!(!json.contains(&token));
        assert!(json.contains("Qasim's phone"));
    }

    #[test]
    fn add_action_accepts_only_bare_url() {
        assert_eq!(
            parse_action(
                "POST",
                "/api/downloads",
                br#"{"url":"https://example.com/f.zip"}"#
            ),
            Ok(RemoteAction::Add {
                url: "https://example.com/f.zip".into()
            })
        );
        // save_path / headers / filename must not ride along.
        for body in [
            br#"{"url":"https://example.com/f.zip","save_path":"/etc"}"#.as_slice(),
            br#"{"url":"https://example.com/f.zip","headers":{"Cookie":"x"}}"#.as_slice(),
            br#"{"url":"https://example.com/f.zip","filename":"x"}"#.as_slice(),
            br#"{}"#.as_slice(),
            br#"{"url":42}"#.as_slice(),
            b"not json".as_slice(),
        ] {
            assert!(
                parse_action("POST", "/api/downloads", body).is_err(),
                "{body:?}"
            );
        }
    }

    #[test]
    fn remote_url_ssrf_and_scheme_guards() {
        for ok in [
            "https://example.com/file.zip",
            "http://93.184.216.34/file.zip",
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
        ] {
            assert!(validate_remote_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "https://127.0.0.1:51319/api/downloads",
            "http://192.168.1.1/admin",
            "http://10.0.0.5/x",
            "http://[::1]/x",
            "http://[::ffff:127.0.0.1]/x",
            "http://localhost/x",
            "http://router.local/x",
            "http://169.254.169.254/latest/meta-data/",
            "https://user:pass@example.com/x",
            "file:///etc/passwd",
            "ftp://example.com/x",
            "magnet:?dn=no-hash",
            "javascript:alert(1)",
            "",
        ] {
            assert!(validate_remote_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn pause_resume_delete_actions() {
        assert_eq!(
            parse_action("POST", "/api/downloads/abc-123/pause", b""),
            Ok(RemoteAction::Pause {
                id: "abc-123".into()
            })
        );
        assert_eq!(
            parse_action("POST", "/api/downloads/abc/resume", b"{}"),
            Ok(RemoteAction::Resume { id: "abc".into() })
        );
        assert_eq!(
            parse_action("POST", "/api/downloads/abc/delete", b""),
            Ok(RemoteAction::Delete {
                id: "abc".into(),
                delete_file: false
            })
        );
        assert_eq!(
            parse_action(
                "POST",
                "/api/downloads/abc/delete",
                br#"{"delete_file":true}"#
            ),
            Ok(RemoteAction::Delete {
                id: "abc".into(),
                delete_file: true
            })
        );
        for (method, path, body) in [
            ("GET", "/api/downloads/abc/pause", b"".as_slice()),
            ("POST", "/api/downloads/../pause", b"".as_slice()),
            ("POST", "/api/downloads/abc/explode", b"".as_slice()),
            (
                "POST",
                "/api/downloads/abc/delete",
                br#"{"delete_file":"yes"}"#.as_slice(),
            ),
            (
                "POST",
                "/api/downloads/abc/pause",
                br#"{"force":true}"#.as_slice(),
            ),
            ("POST", "/api/settings", b"{}".as_slice()),
        ] {
            assert!(parse_action(method, path, body).is_err(), "{method} {path}");
        }
    }
}
