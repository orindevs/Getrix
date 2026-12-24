//! Plain-HTTP LAN listener for the phone dashboard + remote control.
//!
//! User-approved transport: an HTTP listener bound to the machine's LAN
//! address (never loopback, never `0.0.0.0`), off unless
//! `remote_enabled` is set. Two privilege levels share the listener:
//! - Read-only summary: a 32-byte bearer token in the shareable URL
//!   fragment authorizes only `GET /api/summary` (aggregate counts; no
//!   file names, URLs or paths).
//! - Paired-device control (`remote_control`): a phone pairs once with
//!   a short-lived code shown on the desktop (QR/link), then its own
//!   per-device token authorizes listing downloads and
//!   add/pause/resume/delete. The summary token never authorizes
//!   control routes.
//! It never proxies the loopback API and exposes a fixed route set
//! only. See `docs/remote-control.md` for the security model.
use crate::manager::{AddParams, DownloadManager};
use crate::remote_control::{parse_action, project_download, RemoteAction, RemoteControl};
use crate::{remote_access::RemoteGrant, remote_http, remote_limits::Admission, remote_summary};
use dm_store::{ListFilter, Store};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread;
use std::time::{Duration, Instant};

/// Default dashboard port (fixed for v1; busy port surfaces as an error).
pub const DEFAULT_PORT: u16 = 51319;
const GRANT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_POLL: Duration = Duration::from_millis(200);
/// Summary rows are paged in hundreds and capped (remote_summary::MAX_ROWS).
const MAX_SUMMARY_ROWS: usize = 1_000;
const PAGE: i64 = 100;

struct Running {
    url: String,
    token: String,
    authority: String,
    control: Arc<Mutex<RemoteControl>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

fn state() -> &'static Mutex<Option<Running>> {
    static STATE: OnceLock<Mutex<Option<Running>>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(None))
}

/// The queue manager control routes act on. Registered by the app /
/// loopback server at startup (weakly, so shutdown is never blocked);
/// command dispatch only holds `&DownloadManager`, hence registration
/// instead of threading an `Arc` through every caller.
fn manager_slot() -> &'static Mutex<Option<Weak<DownloadManager>>> {
    static SLOT: OnceLock<Mutex<Option<Weak<DownloadManager>>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

pub fn register_manager(manager: &Arc<DownloadManager>) {
    *manager_slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(manager));
}

fn registered_manager() -> Option<Arc<DownloadManager>> {
    manager_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(Weak::upgrade)
}

/// Current dashboard status for the settings row. Includes the paired
/// device list (ids/names only, never tokens) so the desktop can show
/// and revoke devices.
fn host_port(authority: &str) -> (String, u16) {
    match authority.rsplit_once(':') {
        Some((host, port)) => (
            host.trim_matches(['[', ']']).to_owned(),
            port.parse().unwrap_or(DEFAULT_PORT),
        ),
        None => (authority.to_owned(), DEFAULT_PORT),
    }
}

pub fn status() -> Value {
    let guard = state().lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(r) => {
            let now = Instant::now();
            let mut control = r.control.lock().unwrap_or_else(|e| e.into_inner());
            let (host, port) = host_port(&r.authority);
            json!({
                "enabled": true,
                "url": r.url,
                "host": host,
                "port": port,
                "pairing_open": control.pairing_open(now),
                "pairing_expires_in_secs": control.pairing_expires_in_secs(now),
                "devices": control.devices_json(now),
            })
        }
        None => json!({
            "enabled": false, "url": null, "host": null, "port": null,
            "pairing_open": false, "pairing_expires_in_secs": null, "devices": []
        }),
    }
}

/// Opens a 10-minute pairing window and returns the URL to render as a
/// QR code (and show as a copyable link) on the desktop. The pairing
/// code rides in the URL fragment, so it is never sent to the server
/// when the phone loads the page; the page exchanges it via
/// `POST /api/pair`. Desktop-only caller (command dispatch allowlists
/// keep extension/CLI callers out).
pub fn begin_pairing() -> Result<Value, String> {
    let guard = state().lock().unwrap_or_else(|e| e.into_inner());
    let Some(r) = guard.as_ref() else {
        return Err("turn on the phone dashboard first".into());
    };
    let code = r
        .control
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .begin_pairing(Instant::now())
        .map_err(|e| e.to_string())?;
    let (host, port) = host_port(&r.authority);
    let pairing_url = format!("http://{}/#p={code}", r.authority);
    let expires_in_secs = crate::remote_control::PAIRING_TTL.as_secs();
    let devices = r
        .control
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .devices_json(Instant::now());
    Ok(json!({
        "enabled": true,
        "url": r.url,
        "host": host,
        "port": port,
        "pairing_url": pairing_url,
        "pairing_code": code,
        "expires_in_secs": expires_in_secs,
        "expires_at_ms": dm_store::now_ms() + (expires_in_secs as i64) * 1000,
        "devices": devices,
    }))
}

/// Revokes one paired device by id (desktop settings action).
pub fn revoke_device(device_id: &str) -> Value {
    let guard = state().lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(r) => {
            let mut control = r.control.lock().unwrap_or_else(|e| e.into_inner());
            let revoked = control.revoke(device_id);
            let (host, port) = host_port(&r.authority);
            json!({
                "revoked": revoked, "id": device_id, "enabled": true,
                "url": r.url, "host": host, "port": port,
                "devices": control.devices_json(Instant::now()),
            })
        }
        None => json!({
            "revoked": false, "id": device_id, "enabled": false,
            "url": null, "host": null, "port": null, "devices": []
        }),
    }
}

/// Enables or disables the LAN dashboard. Returns the shareable URL when
/// enabled. Idempotent; persists `remote_enabled` next to the listener.
pub fn set_enabled(store: &Arc<Mutex<Store>>, enable: bool) -> Result<Option<String>, String> {
    // Opt-in only (Settings toggle + pairing code): Android can host
    // remote control of its own downloads from another LAN device.
    #[cfg(target_os = "ios")]
    if enable {
        return Err("the phone dashboard is only available on desktop and Android".into());
    }
    // A30: one enable/disable transition at a time.
    static SET_LOCK: Mutex<()> = Mutex::new(());
    let _guard = SET_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if enable {
        if let Some(url) = current_url() {
            return Ok(Some(url));
        }
        let ip = lan_ip()?;
        let listener = TcpListener::bind((IpAddr::V4(ip), DEFAULT_PORT)).map_err(|e| {
            format!("Port {DEFAULT_PORT} is unavailable on the local network ({e})")
        })?;
        let authority = format!("{ip}:{DEFAULT_PORT}");
        let manager =
            registered_manager().ok_or("phone dashboard is not available in this build")?;
        let running = spawn(listener, authority, manager)?;
        let url = running.url.clone();
        {
            let mut slot = state().lock().unwrap_or_else(|e| e.into_inner());
            if slot.is_some() {
                // Lost a race with another enable; keep the first listener.
                let Running { stop, handle, .. } = running;
                stop.store(true, Ordering::SeqCst);
                if let Some(h) = handle {
                    let _ = h.join();
                }
                return Ok(slot.as_ref().map(|r| r.url.clone()));
            }
            *slot = Some(running);
        }
        if let Err(e) = store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_setting("remote_enabled", "1")
        {
            // Persist failed: roll the listener back so reported
            // state and persisted state cannot diverge.
            let taken = state().lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(r) = taken {
                r.stop.store(true, Ordering::SeqCst);
                if let Some(h) = r.handle {
                    let _ = h.join();
                }
            }
            return Err(e.to_string());
        }
        Ok(Some(url))
    } else {
        let taken = state().lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(r) = taken {
            r.stop.store(true, Ordering::SeqCst);
            if let Some(h) = r.handle {
                let _ = h.join();
            }
        }
        store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_setting("remote_enabled", "0")
            .map_err(|e| e.to_string())?;
        Ok(None)
    }
}

/// Restarts the dashboard after an app restart when the setting is on.
/// Best effort: a moved network or busy port only logs, never blocks boot.
pub fn autostart(manager: &Arc<DownloadManager>) {
    #[cfg(target_os = "ios")]
    let _ = manager;
    #[cfg(not(target_os = "ios"))]
    {
        let store = manager.store().clone();
        let enabled = store
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_setting("remote_enabled")
            .ok()
            .flatten()
            .as_deref()
            == Some("1");
        if !enabled {
            return;
        }
        register_manager(manager);
        if let Err(e) = set_enabled(&store, true) {
            eprintln!("Getrix: phone dashboard could not start: {e}");
        }
    }
}

/// Stops the listener if it is running (app shutdown).
pub fn shutdown() {
    let taken = state().lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(r) = taken {
        r.stop.store(true, Ordering::SeqCst);
        if let Some(h) = r.handle {
            let _ = h.join();
        }
    }
}

fn current_url() -> Option<String> {
    state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|r| r.url.clone())
}

/// Resolves the IPv4 address of the default route (no packets are sent by
/// a connected UDP socket; it only asks the kernel which source address a
/// connection would use). Fails when no usable network is up.
fn lan_ip() -> Result<Ipv4Addr, String> {
    for probe in ["8.8.8.8:53", "1.1.1.1:53"] {
        let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
        if sock.connect(probe).is_err() {
            continue;
        }
        let Ok(addr) = sock.local_addr() else {
            continue;
        };
        let IpAddr::V4(ip) = addr.ip() else { continue };
        // A11: RFC1918 only — never bind the dashboard to a public,
        // VPN, tether or CGNAT address the default route happens to use.
        if ip.is_private() {
            return Ok(ip);
        }
    }
    Err(
        "No private LAN address found — connect to Wi-Fi or Ethernet on a local network first."
            .into(),
    )
}

fn spawn(
    listener: TcpListener,
    authority: String,
    manager: Arc<DownloadManager>,
) -> Result<Running, String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let grant =
        RemoteGrant::issue_lan(&authority, Instant::now(), GRANT_TTL).map_err(|e| e.to_string())?;
    let token = grant.token_hex();
    let url = format!("http://{authority}/#t={token}");
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    // Fresh registry per enable: disabling the dashboard (or restarting
    // the app) revokes every paired device.
    let control = Arc::new(Mutex::new(RemoteControl::new()));
    let control_thread = control.clone();
    let authority_thread = authority.clone();
    let handle = thread::Builder::new()
        .spawn(move || {
            serve(
                listener,
                flag,
                manager,
                authority_thread,
                grant,
                control_thread,
            )
        })
        .map_err(|e| format!("could not start phone dashboard: {e}"))?;
    Ok(Running {
        url,
        token,
        authority,
        control,
        stop,
        handle: Some(handle),
    })
}

fn serve(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    manager: Arc<DownloadManager>,
    authority: String,
    grant: RemoteGrant,
    control: Arc<Mutex<RemoteControl>>,
) {
    // Admission: bounded per-IP request rate before any parsing work.
    let mut admission = Admission::new(128, 240, Duration::from_secs(60))
        .expect("admission parameters are within the documented bounds");
    let grant = Arc::new(Mutex::new(grant));
    // A15: bounded worker threads; one slow client cannot block the
    // dashboard or shutdown.
    static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    const MAX_WORKERS: usize = 32;
    loop {
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((mut stream, peer)) => {
                if !admission.admit(peer.ip(), Instant::now()) {
                    let _ = write_response(
                        &mut stream,
                        "429 Too Many Requests",
                        "application/json",
                        r#"{"error":"too many requests"}"#,
                    );
                    continue;
                }
                if ACTIVE.fetch_add(1, Ordering::SeqCst) >= MAX_WORKERS {
                    ACTIVE.fetch_sub(1, Ordering::SeqCst);
                    let _ = write_response(
                        &mut stream,
                        "503 Service Unavailable",
                        "application/json",
                        r#"{"error":"busy"}"#,
                    );
                    continue;
                }
                // A10: on expiry rotate to a fresh token and publish
                // the new URL in status; the old link stops working.
                {
                    let mut g = grant.lock().unwrap_or_else(|e| e.into_inner());
                    if g.expired(Instant::now()) {
                        if let Ok(fresh) =
                            RemoteGrant::issue_lan(&authority, Instant::now(), GRANT_TTL)
                        {
                            let token = fresh.token_hex();
                            *g = fresh;
                            {
                                let mut slot = state().lock().unwrap_or_else(|e| e.into_inner());
                                if let Some(r) = slot.as_mut() {
                                    r.token = token.clone();
                                    r.url = format!("http://{authority}/#t={token}");
                                }
                            }
                        }
                    }
                }
                let manager = manager.clone();
                let grant = grant.clone();
                let control = control.clone();
                let authority = authority.clone();
                let spawned = thread::Builder::new().spawn(move || {
                    struct Guard;
                    impl Drop for Guard {
                        fn drop(&mut self) {
                            ACTIVE.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    let _guard = Guard;
                    // The listener is non-blocking for the accept poll;
                    // on Windows the accepted socket inherits that
                    // state (std does not reset it), which would make
                    // the timeouts below meaningless and reads race
                    // the client's writes into WouldBlock aborts.
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
                    let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
                    // Snapshot the grant; never hold its lock across
                    // network reads.
                    let grant = grant.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        handle_conn(&mut stream, &manager, &grant, &control, &authority);
                    }));
                    if result.is_err() {
                        let _ = write_response(
                            &mut stream,
                            "500 Internal Server Error",
                            "application/json",
                            r#"{"error":"internal error"}"#,
                        );
                    }
                });
                if spawned.is_err() {
                    ACTIVE.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(ACCEPT_POLL),
            // Transient accept failures (e.g. fd exhaustion) must not
            // kill the listener while status still reports enabled.
            Err(_) => thread::sleep(ACCEPT_POLL),
        }
    }
}

fn handle_conn(
    stream: &mut TcpStream,
    manager: &Arc<DownloadManager>,
    grant: &RemoteGrant,
    control: &Arc<Mutex<RemoteControl>>,
    authority: &str,
) {
    let req = match remote_http::read_request(stream) {
        Ok(r) => r,
        Err(_) => {
            let _ = write_response(
                stream,
                "400 Bad Request",
                "application/json",
                r#"{"error":"bad request"}"#,
            );
            return;
        }
    };
    // A11: exact Host on every route (DNS-rebinding). The listener is
    // bound to one LAN authority; anything else is not us.
    if !req.host.eq_ignore_ascii_case(authority) {
        return forbidden(stream);
    }
    // Browser-origin guard: a cross-site page must not drive this API.
    // Same-origin fetches send Origin on POST; non-browser clients may
    // omit it, but then they still need a bearer token (no cookies are
    // used anywhere, so there is no ambient authority to abuse).
    if let Some(origin) = req.origin.as_deref() {
        if !origin.eq_ignore_ascii_case(&format!("http://{authority}")) {
            return forbidden(stream);
        }
    }
    let now = Instant::now();
    let bearer = req
        .authorization
        .as_deref()
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    match (req.method.as_str(), req.path.as_str()) {
        // The shell is static and carries no data, so it needs no token;
        // identity for data/control routes rests on Host + bearer token.
        ("GET", "/") => {
            let _ = write_response(stream, "200 OK", "text/html; charset=utf-8", DASHBOARD_HTML);
        }
        ("GET", "/api/summary") => {
            // Either privilege level may read aggregates.
            let summary_ok = grant.permits_lan("GET", "/api/summary", &req.host, bearer, now);
            let device_ok = !summary_ok
                && control
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .authorize(bearer, now)
                    .is_some();
            if !summary_ok && !device_ok {
                return forbidden(stream);
            }
            let rows = collect_rows(manager.store());
            match remote_summary::summarize(&rows) {
                Ok(summary) => match serde_json::to_string(&summary) {
                    Ok(body) => {
                        let _ = write_response(stream, "200 OK", "application/json", &body);
                    }
                    Err(_) => {
                        let _ = write_response(
                            stream,
                            "500 Internal Server Error",
                            "application/json",
                            r#"{"error":"unavailable"}"#,
                        );
                    }
                },
                Err(_) => {
                    let _ = write_response(
                        stream,
                        "503 Service Unavailable",
                        "application/json",
                        r#"{"error":"summary unavailable"}"#,
                    );
                }
            }
        }
        ("POST", "/api/pair") => {
            if !json_content_type(&req) {
                return bad_request(stream, "content-type must be application/json");
            }
            let value: Value = match serde_json::from_slice::<Value>(&req.body) {
                Ok(v) if v.is_object() => v,
                _ => return bad_request(stream, "body must be a JSON object"),
            };
            let code = value.get("code").and_then(Value::as_str).unwrap_or("");
            let name = value.get("name").and_then(Value::as_str).unwrap_or("");
            // Only {code, name} may ride along.
            if value
                .as_object()
                .is_some_and(|o| o.keys().any(|k| k != "code" && k != "name"))
            {
                return bad_request(stream, "unexpected field in request");
            }
            match control
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pair(code, name, now)
            {
                Ok((device_id, device_token)) => {
                    let body = json!({
                        "device_id": device_id,
                        "device_token": device_token,
                    })
                    .to_string();
                    let _ = write_response(stream, "200 OK", "application/json", &body);
                }
                Err(e) => {
                    let status = if matches!(e, crate::remote_control::ControlError::TooManyDevices)
                    {
                        "409 Conflict"
                    } else {
                        "403 Forbidden"
                    };
                    let body = json!({ "error": e.to_string() }).to_string();
                    let _ = write_response(stream, status, "application/json", &body);
                }
            }
        }
        ("GET", "/api/downloads") => {
            if !device_authorized(control, bearer, now) {
                return forbidden(stream);
            }
            let rows = collect_rows(manager.store());
            let items: Vec<Value> = rows.iter().map(project_download).collect();
            let body =
                json!({ "items": items, "truncated": rows.len() >= MAX_SUMMARY_ROWS }).to_string();
            let _ = write_response(stream, "200 OK", "application/json", &body);
        }
        ("POST", path) if path == "/api/downloads" || path.starts_with("/api/downloads/") => {
            // Control routes: paired-device token only. The read-only
            // summary token deliberately does not authorize these.
            if !device_authorized(control, bearer, now) {
                return forbidden(stream);
            }
            if !req.body.is_empty() && !json_content_type(&req) {
                return bad_request(stream, "content-type must be application/json");
            }
            let action = match parse_action("POST", path, &req.body) {
                Ok(a) => a,
                Err(e) => return bad_request(stream, &e.to_string()),
            };
            let result: Result<Value, String> = match action {
                RemoteAction::Add { url } => manager
                    .add_download(&AddParams {
                        url,
                        // Remote adds always land in the default
                        // folder/category with default tuning: no
                        // path, filename, header or queue control
                        // crosses the LAN boundary.
                        save_path: None,
                        filename: None,
                        category_id: None,
                        queue_id: None,
                        connections: None,
                        speed_limit_bps: None,
                        priority: None,
                        torrent_file_priorities: None,
                        torrent_limits: None,
                        torrent_sequential: false,
                        torrent_start_paused: false,
                        referer: None,
                        headers: None,
                        private: false,
                    })
                    .map(|row| json!({ "item": project_download(&row) }))
                    .map_err(|e| {
                        // No private-duplicate oracle over LAN either.
                        let private_dup = e.code == "duplicate"
                            && e.hint
                                .as_deref()
                                .is_some_and(|id| !remote_row_visible(manager, id));
                        if private_dup {
                            "This link could not be added.".to_owned()
                        } else {
                            e.message
                        }
                    }),
                // Private rows are invisible to paired LAN devices:
                // pause/resume/delete on one answers exactly like
                // an unknown id.
                RemoteAction::Pause { id } if !remote_row_visible(manager, &id) => {
                    Err("download not found".to_owned())
                }
                RemoteAction::Resume { id } if !remote_row_visible(manager, &id) => {
                    Err("download not found".to_owned())
                }
                RemoteAction::Delete { id, .. } if !remote_row_visible(manager, &id) => {
                    Err("download not found".to_owned())
                }
                RemoteAction::Pause { id } => manager
                    .pause(&id)
                    .map(|row| json!({ "item": project_download(&row) }))
                    .map_err(|e| e.message),
                RemoteAction::Resume { id } => manager
                    .resume(&id)
                    .map(|row| json!({ "item": project_download(&row) }))
                    .map_err(|e| e.message),
                RemoteAction::Delete { id, delete_file } => manager
                    .remove(&id, delete_file)
                    .map(|()| json!({ "deleted": true, "id": id }))
                    .map_err(|e| e.message),
            };
            match result {
                Ok(value) => {
                    let _ =
                        write_response(stream, "200 OK", "application/json", &value.to_string());
                }
                Err(message) => {
                    // Manager messages are user-facing by design; they
                    // never contain paths for these operations beyond
                    // what the desktop UI itself shows.
                    let body = json!({ "error": message }).to_string();
                    let _ = write_response(
                        stream,
                        "422 Unprocessable Entity",
                        "application/json",
                        &body,
                    );
                }
            }
        }
        ("GET", _) | ("POST", _) => {
            let _ = write_response(
                stream,
                "404 Not Found",
                "application/json",
                r#"{"error":"not found"}"#,
            );
        }
        _ => {
            let _ = write_response(
                stream,
                "405 Method Not Allowed",
                "application/json",
                r#"{"error":"method not allowed"}"#,
            );
        }
    }
}

fn device_authorized(control: &Arc<Mutex<RemoteControl>>, bearer: &str, now: Instant) -> bool {
    !bearer.is_empty()
        && control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .authorize(bearer, now)
            .is_some()
}

fn json_content_type(req: &remote_http::RemoteRequest) -> bool {
    req.content_type.as_deref().is_some_and(|ct| {
        let ct = ct.trim().to_ascii_lowercase();
        ct == "application/json" || ct.starts_with("application/json;")
    })
}

fn forbidden(stream: &mut TcpStream) {
    let _ = write_response(
        stream,
        "403 Forbidden",
        "application/json",
        r#"{"error":"access denied"}"#,
    );
}

fn bad_request(stream: &mut TcpStream, message: &str) {
    let body = json!({ "error": message }).to_string();
    let _ = write_response(stream, "400 Bad Request", "application/json", &body);
}

fn remote_row_visible(manager: &DownloadManager, id: &str) -> bool {
    manager.get_row(id).is_ok_and(|row| !row.private)
}

fn collect_rows(store: &Arc<Mutex<Store>>) -> Vec<dm_store::DownloadRow> {
    let store = store.lock().unwrap_or_else(|e| e.into_inner());
    let mut rows = Vec::new();
    let mut offset = 0i64;
    while rows.len() < MAX_SUMMARY_ROWS {
        match store.list_downloads(&ListFilter {
            offset,
            limit: PAGE,
            ..Default::default()
        }) {
            Ok(batch) if batch.is_empty() => break,
            Ok(batch) => {
                offset += batch.len() as i64;
                // Private-mode downloads never cross the LAN boundary.
                rows.extend(batch.into_iter().filter(|r| !r.private));
            }
            Err(_) => break,
        }
    }
    rows
}

fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

/// Static phone page: system fonts, no external assets. Three modes:
/// pairing (`#p=<code>` fragment -> POST /api/pair -> device token in
/// localStorage), paired control (add/list/pause/resume/delete), and
/// legacy read-only summary (`#t=<token>` fragment). Tokens never
/// travel in URLs the server sees: fragments stay on the phone and
/// API calls use the Authorization header.
const DASHBOARD_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Getrix</title>
<style>
  :root { color-scheme: dark; }
  * { box-sizing: border-box; margin: 0; }
  body { background: #0e1013; color: #e8eaed; font: 15px/1.45 system-ui, -apple-system, "Segoe UI", sans-serif; min-height: 100vh; padding: 20px 16px 32px; max-width: 640px; margin: 0 auto; }
  header { display: flex; align-items: baseline; gap: 10px; margin-bottom: 18px; }
  .mark { font-weight: 700; letter-spacing: .12em; font-size: 18px; }
  .live { color: #7dd3a8; font-size: 12px; letter-spacing: .08em; text-transform: uppercase; }
  .grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(140px, 1fr)); gap: 10px; }
  .card { background: #171a1f; border: 1px solid #262b33; border-radius: 10px; padding: 12px 14px; }
  .k { color: #9aa3ad; font-size: 12px; text-transform: uppercase; letter-spacing: .06em; }
  .v { font-size: 28px; font-weight: 650; font-variant-numeric: tabular-nums; margin-top: 4px; }
  .v.ok { color: #7dd3a8; } .v.bad { color: #f28b82; } .v.act { color: #8ab4f8; }
  .wide { grid-column: 1 / -1; }
  .bar { height: 8px; background: #262b33; border-radius: 4px; overflow: hidden; margin-top: 10px; }
  .bar i { display: block; height: 100%; background: #8ab4f8; width: 0; transition: width .6s ease; }
  #msg { margin-top: 16px; color: #f28b82; font-size: 14px; min-height: 20px; }
  footer { margin-top: 18px; color: #6b7480; font-size: 12px; }
  .mono { font-variant-numeric: tabular-nums; }
  .panel { background: #171a1f; border: 1px solid #262b33; border-radius: 10px; padding: 14px; margin-bottom: 14px; }
  .panel h2 { font-size: 14px; margin-bottom: 8px; }
  .row { display: flex; gap: 8px; }
  input[type="url"], input[type="text"] { flex: 1; min-width: 0; background: #0e1013; color: #e8eaed; border: 1px solid #262b33; border-radius: 8px; padding: 10px 12px; font: inherit; }
  button { background: #f5a524; color: #1a1205; border: 0; border-radius: 8px; padding: 10px 14px; font: inherit; font-weight: 650; cursor: pointer; }
  button.ghost { background: #262b33; color: #e8eaed; padding: 6px 10px; font-weight: 550; font-size: 13px; }
  button:disabled { opacity: .5; cursor: default; }
  .item { display: flex; gap: 10px; align-items: center; padding: 10px 0; border-top: 1px solid #262b33; }
  .item:first-child { border-top: 0; }
  .item .meta { flex: 1; min-width: 0; }
  .item .name { white-space: nowrap; overflow: hidden; text-overflow: ellipsis; font-weight: 600; }
  .item .sub { color: #9aa3ad; font-size: 12px; font-variant-numeric: tabular-nums; }
  .item .acts { display: flex; gap: 6px; flex-shrink: 0; }
  .hint { color: #9aa3ad; font-size: 13px; margin-bottom: 10px; }
  [hidden] { display: none !important; }
</style>
</head>
<body>
<header><span class="mark">GETRIX</span><span class="live" id="mode">Live</span></header>

<section class="panel" id="pairPanel" hidden>
  <h2>Pair this device</h2>
  <p class="hint">This phone will be able to add and control downloads on your computer over your local network. You can revoke it any time in Getrix settings.</p>
  <div class="row">
    <input type="text" id="deviceName" placeholder="Device name (e.g. My phone)" maxlength="40" autocomplete="off">
    <button id="pairBtn">Pair</button>
  </div>
</section>

<section class="panel" id="addPanel" hidden>
  <h2>Add download</h2>
  <div class="row">
    <input type="url" id="addUrl" placeholder="Paste a link or magnet link" autocomplete="off" autocapitalize="off" spellcheck="false">
    <button id="addBtn">Add</button>
  </div>
</section>

<section class="panel" id="listPanel" hidden>
  <h2>Downloads</h2>
  <div id="list"><p class="hint">Loading…</p></div>
</section>

<div class="grid">
  <div class="card"><div class="k">Active</div><div class="v act" id="active">—</div></div>
  <div class="card"><div class="k">Queued</div><div class="v" id="queued">—</div></div>
  <div class="card"><div class="k">Paused</div><div class="v" id="paused">—</div></div>
  <div class="card"><div class="k">Completed</div><div class="v ok" id="completed">—</div></div>
  <div class="card"><div class="k">Failed</div><div class="v bad" id="failed">—</div></div>
  <div class="card"><div class="k">Cancelled</div><div class="v" id="cancelled">—</div></div>
  <div class="card wide"><div class="k">Transfer</div><div class="v mono" id="transfer" style="font-size:20px">—</div>
    <div class="bar"><i id="bar"></i></div>
  </div>
</div>
<div id="msg"></div>
<footer><span id="seen"></span> · updates every 2s · local network only</footer>
<script>
(function () {
  var params = new URLSearchParams(location.hash.slice(1));
  var pairCode = params.get("p");
  var summaryToken = params.get("t");
  var deviceToken = null;
  try { deviceToken = localStorage.getItem("getrix_device_token"); } catch (e) {}
  var msg = document.getElementById("msg");
  function bytes(n) {
    if (n == null) return "—";
    var u = ["B","KB","MB","GB","TB"], i = 0, v = n;
    while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
    return (v >= 100 || i === 0 ? Math.round(v) : v.toFixed(1)) + " " + u[i];
  }
  function set(id, value) { document.getElementById(id).textContent = value; }
  function show(id, on) { document.getElementById(id).hidden = !on; }
  function token() { return deviceToken || summaryToken; }
  async function api(path, opts) {
    opts = opts || {};
    opts.headers = Object.assign({ Authorization: "Bearer " + token() }, opts.headers || {});
    if (opts.body) opts.headers["Content-Type"] = "application/json";
    var r = await fetch(path, opts);
    var data = null;
    try { data = await r.json(); } catch (e) {}
    if (!r.ok) throw new Error((data && data.error) || ("request failed (" + r.status + ")"));
    return data;
  }
  function refreshMode() {
    show("pairPanel", !!pairCode && !deviceToken);
    show("addPanel", !!deviceToken);
    show("listPanel", !!deviceToken);
    set("mode", deviceToken ? "Remote control" : (pairCode ? "Pairing" : "Live"));
  }
  document.getElementById("pairBtn").addEventListener("click", async function () {
    var btn = this; btn.disabled = true; msg.textContent = "";
    try {
      var r = await fetch("/api/pair", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ code: pairCode, name: document.getElementById("deviceName").value || "Phone" })
      });
      var data = await r.json().catch(function () { return null; });
      if (!r.ok) throw new Error((data && data.error) || "pairing failed");
      deviceToken = data.device_token;
      try { localStorage.setItem("getrix_device_token", deviceToken); } catch (e) {}
      pairCode = null;
      history.replaceState(null, "", location.pathname);
      refreshMode(); tick();
    } catch (e) {
      msg.textContent = e.message + " Show a fresh QR code in Getrix → Settings → Phone dashboard.";
    } finally { btn.disabled = false; }
  });
  document.getElementById("addBtn").addEventListener("click", async function () {
    var input = document.getElementById("addUrl");
    var url = input.value.trim();
    if (!url) return;
    var btn = this; btn.disabled = true; msg.textContent = "";
    try {
      await api("/api/downloads", { method: "POST", body: JSON.stringify({ url: url }) });
      input.value = "";
      tick();
    } catch (e) { msg.textContent = e.message; }
    finally { btn.disabled = false; }
  });
  async function act(id, verb, body) {
    msg.textContent = "";
    try {
      await api("/api/downloads/" + encodeURIComponent(id) + "/" + verb,
        { method: "POST", body: body ? JSON.stringify(body) : undefined });
      tick();
    } catch (e) { msg.textContent = e.message; }
  }
  function renderList(items) {
    var list = document.getElementById("list");
    list.textContent = "";
    if (!items.length) {
      var p = document.createElement("p");
      p.className = "hint"; p.textContent = "No downloads yet. Add one above.";
      list.appendChild(p); return;
    }
    items.forEach(function (it) {
      var row = document.createElement("div"); row.className = "item";
      var meta = document.createElement("div"); meta.className = "meta";
      var name = document.createElement("div"); name.className = "name"; name.textContent = it.name;
      var sub = document.createElement("div"); sub.className = "sub";
      sub.textContent = it.state + " · " + bytes(it.downloaded_bytes) +
        (it.size_bytes != null ? " of " + bytes(it.size_bytes) : "") +
        (it.percent != null ? " · " + it.percent.toFixed(1) + "%" : "");
      meta.appendChild(name); meta.appendChild(sub);
      var acts = document.createElement("div"); acts.className = "acts";
      function btn(label, fn) {
        var b = document.createElement("button");
        b.className = "ghost"; b.textContent = label;
        b.addEventListener("click", fn);
        acts.appendChild(b);
      }
      if (it.state === "paused" || it.state === "failed" || it.state === "cancelled") {
        btn("Resume", function () { act(it.id, "resume"); });
      } else if (it.state !== "completed") {
        btn("Pause", function () { act(it.id, "pause"); });
      }
      btn("Delete", function () {
        if (!confirm("Remove “" + it.name + "” from the download list?")) return;
        var deleteFile = confirm("Also delete the downloaded file from the computer?");
        act(it.id, "delete", { delete_file: deleteFile });
      });
      row.appendChild(meta); row.appendChild(acts);
      list.appendChild(row);
    });
  }
  async function tick() {
    if (!token()) {
      if (!pairCode) msg.textContent = "Pair this phone from Getrix → Settings → Phone dashboard.";
      return;
    }
    try {
      var s = await api("/api/summary");
      msg.textContent = "";
      set("active", s.active); set("queued", s.queued); set("paused", s.paused);
      set("completed", s.completed); set("failed", s.failed); set("cancelled", s.cancelled);
      set("transfer", bytes(s.downloaded_bytes) + " of " + bytes(s.known_size_bytes));
      var pct = s.known_size_bytes > 0 ? Math.min(100, Math.round(1000 * s.downloaded_bytes / s.known_size_bytes) / 10) : 0;
      document.getElementById("bar").style.width = pct + "%";
      set("seen", s.observed + " item" + (s.observed === 1 ? "" : "s") + " tracked");
    } catch (e) {
      msg.textContent = "Cannot reach Getrix — is it running on the computer, on the same network?";
      return;
    }
    if (deviceToken) {
      try {
        var data = await api("/api/downloads");
        renderList(data.items || []);
      } catch (e) {
        // Device was revoked or expired on the desktop.
        deviceToken = null;
        try { localStorage.removeItem("getrix_device_token"); } catch (err) {}
        refreshMode();
        msg.textContent = "This device is no longer paired. Pair again from Getrix settings.";
      }
    }
  }
  refreshMode();
  tick();
  setInterval(tick, 2000);
})();
</script>
</body>
</html>
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    fn http(addr: std::net::SocketAddr, request: &str) -> (u16, String) {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut raw = String::new();
        stream.read_to_string(&mut raw).unwrap();
        let status: u16 = raw
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = raw
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_owned())
            .unwrap_or_default();
        (status, body)
    }

    #[test]
    fn paired_device_controls_downloads_summary_token_cannot() {
        let manager = DownloadManager::shared(Store::open_in_memory().unwrap());
        // Seed one queued row directly (no engine/network involved).
        let row = {
            let store = manager.store().lock().unwrap();
            store
                .insert_download(&dm_store::NewDownload::direct(
                    "https://example.com/file.zip",
                    "/tmp",
                ))
                .unwrap()
        };
        // Test-only loopback bind; production binds the LAN address.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let authority = addr.to_string();
        let running = spawn(listener, authority.clone(), manager.clone()).unwrap();
        let summary_token = running.token.clone();
        let code = running
            .control
            .lock()
            .unwrap()
            .begin_pairing(Instant::now())
            .unwrap();

        let post = |path: &str, token: Option<&str>, body: &str| {
            let auth = token
                .map(|t| format!("Authorization: Bearer {t}\r\n"))
                .unwrap_or_default();
            http(
                addr,
                &format!(
                    "POST {path} HTTP/1.1\r\nHost: {authority}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                ),
            )
        };
        let get = |path: &str, token: Option<&str>| {
            let auth = token
                .map(|t| format!("Authorization: Bearer {t}\r\n"))
                .unwrap_or_default();
            http(
                addr,
                &format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\n{auth}\r\n"),
            )
        };

        // Summary token reads aggregates but cannot list or control.
        assert_eq!(get("/api/summary", Some(&summary_token)).0, 200);
        assert_eq!(get("/api/downloads", Some(&summary_token)).0, 403);
        assert_eq!(
            post(
                &format!("/api/downloads/{}/pause", row.id),
                Some(&summary_token),
                ""
            )
            .0,
            403
        );
        // No token / wrong pairing code.
        assert_eq!(get("/api/downloads", None).0, 403);
        assert_eq!(
            post("/api/pair", None, r#"{"code":"00","name":"x"}"#).0,
            403
        );
        // Pair for real.
        let (status, body) = post(
            "/api/pair",
            None,
            &format!(r#"{{"code":"{code}","name":"Test phone"}}"#),
        );
        assert_eq!(status, 200, "{body}");
        let paired: Value = serde_json::from_str(&body).unwrap();
        let device_token = paired["device_token"].as_str().unwrap().to_owned();
        // Code replay fails.
        assert_eq!(
            post(
                "/api/pair",
                None,
                &format!(r#"{{"code":"{code}","name":"y"}}"#)
            )
            .0,
            403
        );
        // List shows the seeded row without URL/path leakage.
        let (status, body) = get("/api/downloads", Some(&device_token));
        assert_eq!(status, 200, "{body}");
        assert!(body.contains(&row.id));
        assert!(!body.contains("example.com"), "url leaked: {body}");
        assert!(!body.contains("/tmp"), "path leaked: {body}");
        // SSRF add is rejected; unknown fields are rejected.
        assert_eq!(
            post(
                "/api/downloads",
                Some(&device_token),
                r#"{"url":"http://192.168.1.1/admin"}"#
            )
            .0,
            400
        );
        assert_eq!(
            post(
                "/api/downloads",
                Some(&device_token),
                r#"{"url":"https://example.com/x.zip","save_path":"/etc"}"#
            )
            .0,
            400
        );
        // Pause then delete the seeded row.
        let (status, body) = post(
            &format!("/api/downloads/{}/pause", row.id),
            Some(&device_token),
            "",
        );
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("paused"), "{body}");
        let (status, body) = post(
            &format!("/api/downloads/{}/delete", row.id),
            Some(&device_token),
            r#"{"delete_file":false}"#,
        );
        assert_eq!(status, 200, "{body}");
        let (_, body) = get("/api/downloads", Some(&device_token));
        assert!(!body.contains(&row.id), "{body}");
        // Cross-origin and wrong-Host requests are refused even with a
        // valid device token.
        let (status, _) = http(
            addr,
            &format!(
                "GET /api/downloads HTTP/1.1\r\nHost: {authority}\r\nOrigin: http://evil.example\r\nAuthorization: Bearer {device_token}\r\n\r\n"
            ),
        );
        assert_eq!(status, 403);
        let (status, _) = http(
            addr,
            &format!(
                "GET /api/downloads HTTP/1.1\r\nHost: evil.example\r\nAuthorization: Bearer {device_token}\r\n\r\n"
            ),
        );
        assert_eq!(status, 403);

        running.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = running.handle {
            let _ = handle.join();
        }
    }
}
