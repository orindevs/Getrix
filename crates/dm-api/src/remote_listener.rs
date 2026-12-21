//! Plain-HTTP LAN listener for the read-only phone dashboard.
//!
//! User-approved transport: an HTTP listener bound to the machine's LAN
//! address (never loopback, never `0.0.0.0`), guarded by a 32-byte bearer
//! token embedded in the shareable URL fragment, admitting one fixed
//! `GET`-only surface: the static shell page and one aggregate summary.
//! It never proxies the loopback API, never serves file names, URLs or
//! paths, and is off unless `remote_enabled` is set.
use crate::manager::DownloadManager;
use crate::{remote_access::RemoteGrant, remote_http, remote_limits::Admission, remote_summary};
use dm_store::{ListFilter, Store};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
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
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

fn state() -> &'static Mutex<Option<Running>> {
    static STATE: OnceLock<Mutex<Option<Running>>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(None))
}

/// Current dashboard status for the settings row.
pub fn status() -> Value {
    let guard = state().lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(r) => json!({ "enabled": true, "url": r.url }),
        None => json!({ "enabled": false, "url": null }),
    }
}

/// Enables or disables the LAN dashboard. Returns the shareable URL when
/// enabled. Idempotent; persists `remote_enabled` next to the listener.
pub fn set_enabled(store: &Arc<Mutex<Store>>, enable: bool) -> Result<Option<String>, String> {
    // The phone dashboard is a desktop feature: on mobile the phone
    // *is* the app, and a LAN listener is pure attack surface.
    #[cfg(any(target_os = "android", target_os = "ios"))]
    if enable {
        return Err("the phone dashboard is only available on desktop".into());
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
        let running = spawn(listener, authority, store.clone())?;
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
pub fn autostart(manager: &DownloadManager) {
    // Desktop-only (see set_enabled): never auto-start on mobile,
    // even if a synced/restored setting says it was on.
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let _ = manager;
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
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
    store: Arc<Mutex<Store>>,
) -> Result<Running, String> {
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let grant =
        RemoteGrant::issue_lan(&authority, Instant::now(), GRANT_TTL).map_err(|e| e.to_string())?;
    let token = grant.token_hex();
    let url = format!("http://{authority}/#t={token}");
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let handle = thread::Builder::new()
        .spawn(move || serve(listener, flag, store, authority, grant))
        .map_err(|e| format!("could not start phone dashboard: {e}"))?;
    Ok(Running {
        url,
        token,
        stop,
        handle: Some(handle),
    })
}

fn serve(
    listener: TcpListener,
    stop: Arc<AtomicBool>,
    store: Arc<Mutex<Store>>,
    authority: String,
    grant: RemoteGrant,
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
                let store = store.clone();
                let grant = grant.clone();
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
                        handle_conn(&mut stream, &store, &grant, &authority);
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
    store: &Arc<Mutex<Store>>,
    grant: &RemoteGrant,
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
    let now = Instant::now();
    match (req.method.as_str(), req.path.as_str()) {
        // The shell is static and carries no data, so it needs no token;
        // identity for the data route rests on Host + bearer token.
        ("GET", "/") => {
            // A11: Host-check the shell too (DNS-rebinding).
            if !req.host.eq_ignore_ascii_case(authority) {
                let _ = write_response(
                    stream,
                    "403 Forbidden",
                    "application/json",
                    r#"{"error":"access denied"}"#,
                );
                return;
            }
            let _ = write_response(stream, "200 OK", "text/html; charset=utf-8", DASHBOARD_HTML);
        }
        ("GET", "/api/summary") => {
            let bearer = req
                .authorization
                .as_deref()
                .and_then(|v| v.strip_prefix("Bearer "))
                .unwrap_or("");
            if !grant.permits_lan("GET", "/api/summary", &req.host, bearer, now) {
                let _ = write_response(
                    stream,
                    "403 Forbidden",
                    "application/json",
                    r#"{"error":"access denied"}"#,
                );
                return;
            }
            let rows = collect_rows(store);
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
        ("GET", _) => {
            let _ = write_response(
                stream,
                "404 Not Found",
                "application/json",
                r#"{"error":"not found"}"#,
            );
        }
        _ => {
            // The parser only admits GET/POST; nothing else exists here.
            let _ = write_response(
                stream,
                "405 Method Not Allowed",
                "application/json",
                r#"{"error":"method not allowed"}"#,
            );
        }
    }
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
                rows.extend(batch);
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

/// Static phone page: system fonts, no external assets, one polling fetch
/// with the bearer token taken from the URL fragment (never sent to us).
const DASHBOARD_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Getrix</title>
<style>
  :root { color-scheme: dark; }
  * { box-sizing: border-box; margin: 0; }
  body { background: #0e1013; color: #e8eaed; font: 15px/1.45 system-ui, -apple-system, "Segoe UI", sans-serif; min-height: 100vh; padding: 20px 16px 32px; }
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
</style>
</head>
<body>
<header><span class="mark">GETRIX</span><span class="live">Live</span></header>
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
<footer><span id="seen"></span> · updates every 2s</footer>
<script>
(function () {
  var token = null;
  try { token = new URLSearchParams(location.hash.slice(1)).get("t"); } catch (e) {}
  var msg = document.getElementById("msg");
  function bytes(n) {
    if (n == null) return "—";
    var u = ["B","KB","MB","GB","TB"], i = 0, v = n;
    while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
    return (v >= 100 || i === 0 ? Math.round(v) : v.toFixed(1)) + " " + u[i];
  }
  function set(id, value) { document.getElementById(id).textContent = value; }
  async function tick() {
    if (!token) { msg.textContent = "Open this link from Getrix → Settings → Phone dashboard."; return; }
    var r;
    try {
      r = await fetch("/api/summary", { headers: { Authorization: "Bearer " + token } });
    } catch (e) {
      msg.textContent = "Cannot reach Getrix — is it running on the computer?";
      return;
    }
    if (r.status === 403) { msg.textContent = "Access token rejected — copy the URL again from Getrix."; return; }
    if (!r.ok) { msg.textContent = "Dashboard unavailable (" + r.status + ")."; return; }
    var s = await r.json();
    msg.textContent = "";
    set("active", s.active); set("queued", s.queued); set("paused", s.paused);
    set("completed", s.completed); set("failed", s.failed); set("cancelled", s.cancelled);
    set("transfer", bytes(s.downloaded_bytes) + " of " + bytes(s.known_size_bytes));
    var pct = s.known_size_bytes > 0 ? Math.min(100, Math.round(1000 * s.downloaded_bytes / s.known_size_bytes) / 10) : 0;
    document.getElementById("bar").style.width = pct + "%";
    set("seen", s.observed + " item" + (s.observed === 1 ? "" : "s") + " tracked");
  }
  tick();
  setInterval(tick, 2000);
})();
</script>
</body>
</html>
"#;
