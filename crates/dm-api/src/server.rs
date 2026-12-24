//! Hardened loopback HTTP server (docs/02 sections 7–8).
//!
//! Binds `127.0.0.1` on a random port, writes a per-install token to a
//! 0600 discovery file, and gates every request:
//! 1. `Host` must be `127.0.0.1:<port>` or `localhost:<port>`
//!    (DNS-rebinding protection), else 403 `bad_host`.
//! 2. A browser `Origin` is rejected (403 `web_origin_rejected`)
//!    except allow-listed extension origins
//!    (`chrome-extension://`, `moz-extension://`).
//! 3. `Authorization: Bearer <token>` (or `X-Getrix-Token`) must match,
//!    else 401 `unauthorized`.
//!
//! Commands arrive as JSON envelopes (`POST /command`), replies are
//! envelopes with typed errors `{code, message, retryable, hint}`.
//! `GET /snapshot` serves the batched state view (docs/02 section 7
//! `snapshot` event, ≤10 Hz polling — see DECISIONS D017).

use crate::manager::{AddParams, DownloadManager};
use crate::{Envelope, MAX_MESSAGE_BYTES, PROTOCOL_VERSION};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use dm_core::{DmError, DownloadState, PatternType};
use dm_engine::probe::{
    probe, probe_client_with_proxy_guarded, send_following_redirects, url_needs_ssrf_guard,
};
use dm_store::{ListFilter, Store};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

// --- app → extension pushes (docs/05 §6, audit G6) ----------------------
//
// The native host long-polls `GET /pushes?since=<seq>&wait=<ms>` and
// writes every new envelope to the extension port. The ring holds a
// bounded backlog so a briefly disconnected host still catches up.

struct PushState {
    seq: u64,
    items: VecDeque<(u64, Value)>,
}

fn push_state() -> &'static Mutex<PushState> {
    static STATE: OnceLock<Mutex<PushState>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(PushState {
            seq: 0,
            items: VecDeque::new(),
        })
    })
}

fn push_cv() -> &'static Condvar {
    static CV: OnceLock<Condvar> = OnceLock::new();
    CV.get_or_init(Condvar::new)
}

/// Queues one app→extension push envelope for every connected host.
pub fn broadcast_push(msg_type: &str, payload: Value) {
    let mut st = push_state().lock().unwrap_or_else(|e| e.into_inner());
    st.seq += 1;
    let seq = st.seq;
    st.items.push_back((
        seq,
        json!({
            "v": PROTOCOL_VERSION,
            "id": "",
            "type": msg_type,
            "payload": payload,
        }),
    ));
    while st.items.len() > 256 {
        st.items.pop_front();
    }
    drop(st);
    push_cv().notify_all();
}

/// Long-poll read: waits up to `wait` for anything newer than `since`.
fn read_pushes(since: u64, wait: Duration) -> (u64, Vec<Value>) {
    let mut st = push_state().lock().unwrap_or_else(|e| e.into_inner());
    if !wait.is_zero() && st.seq <= since {
        st = push_cv()
            .wait_timeout(st, wait)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    let items = st
        .items
        .iter()
        .filter(|(s, _)| *s > since)
        .map(|(_, e)| e.clone())
        .collect();
    (st.seq, items)
}

/// The native host's `GET /pushes` long-poll doubles as its heartbeat:
/// the browser keeps dm-nmhost alive only while the extension holds its
/// messaging port, so a recent poll means an extension is connected.
///
/// Per-browser last-seen (P0): Chromium-family browsers share one
/// extension ID/manifest, so the host alone cannot tell them apart —
/// the extension self-identifies and dm-nmhost forwards it as
/// `X-Getrix-Browser`. Contact without an identity (older extension)
/// still counts toward the aggregate, which the UI labels honestly
/// instead of attributing it to a specific browser.
const KNOWN_BROWSERS: &[&str] = &[
    "chrome", "firefox", "brave", "edge", "opera", "vivaldi", "chromium",
];

struct HostContact {
    aggregate: Option<Instant>,
    per_browser: HashMap<&'static str, Instant>,
}

fn host_contact() -> &'static Mutex<HostContact> {
    static CONTACT: OnceLock<Mutex<HostContact>> = OnceLock::new();
    CONTACT.get_or_init(|| {
        Mutex::new(HostContact {
            aggregate: None,
            per_browser: HashMap::new(),
        })
    })
}

fn known_browser(value: Option<&String>) -> Option<&'static str> {
    let name = value.map(|v| v.trim())?;
    KNOWN_BROWSERS.iter().copied().find(|b| *b == name)
}

fn note_host_poll(browser: Option<&'static str>) {
    let mut guard = host_contact().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    guard.aggregate = Some(now);
    if let Some(browser) = browser {
        guard.per_browser.insert(browser, now);
    }
}

/// Live extension-connection facts for Settings → Browsers.
pub fn extension_connection_json() -> Value {
    // A connected host polls every ≤25 s (long-poll timeout); 35 s
    // leaves scheduling slack before the row reports idle.
    fn facts(at: Option<Instant>) -> (bool, Option<u64>) {
        let secs = at.map(|t| t.elapsed().as_secs());
        (secs.is_some_and(|s| s <= 35), secs)
    }
    let (connected, secs, browsers) = {
        let guard = host_contact().lock().unwrap_or_else(|e| e.into_inner());
        {
            let (connected, secs) = facts(guard.aggregate);
            let browsers: serde_json::Map<String, Value> = guard
                .per_browser
                .iter()
                .map(|(name, at)| {
                    let (connected, secs) = facts(Some(*at));
                    (
                        (*name).to_owned(),
                        json!({ "connected": connected, "last_seen_secs": secs }),
                    )
                })
                .collect();
            (connected, secs, browsers)
        }
    };
    json!({
        "connected": connected,
        "last_seen_secs": secs,
        // Only browsers that have actually identified themselves; an
        // absent key means "no identified contact", not "disconnected".
        "browsers": browsers,
    })
}

// --- extension-triggered repair (docs/05 §5, audit G5) ------------------
//
// The manifest writer lives in the Tauri shell, so the app registers a
// hook at startup; outside the app (tests, bare dm-api) the command
// answers with a typed error instead of panicking.

type RepairHook = Box<dyn Fn() -> Value + Send + Sync>;

fn repair_hook() -> &'static OnceLock<RepairHook> {
    static HOOK: OnceLock<RepairHook> = OnceLock::new();
    &HOOK
}

/// Registers the manifest-rewrite callback (called once by the app).
pub fn set_repair_hook(hook: impl Fn() -> Value + Send + Sync + 'static) {
    let _ = repair_hook().set(Box::new(hook));
}

/// Loopback API server. See module docs for the security gates.
pub struct ApiServer {
    addr: SocketAddr,
    token: String,
    manager: Arc<DownloadManager>,
    shutdown: Arc<AtomicBool>,
    accept_handle: Option<std::thread::JoinHandle<()>>,
    discovery_path: Option<std::path::PathBuf>,
}

impl ApiServer {
    /// Binds the loopback port, writes the discovery file (when given),
    /// restores interrupted downloads and starts serving.
    pub fn start(store: Store, discovery_path: Option<&Path>) -> io::Result<Self> {
        let manager = DownloadManager::shared(store);
        manager.restore().map_err(|e| io::Error::other(e.message))?;
        Self::start_with_manager(manager, discovery_path)
    }

    /// Starts serving with an existing manager (the Tauri shell shares
    /// one manager between IPC commands and the loopback server).
    /// The caller is responsible for `restore()` before calling.
    pub fn start_with_manager(
        manager: Arc<DownloadManager>,
        discovery_path: Option<&Path>,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let token = generate_token()?;
        if let Some(p) = discovery_path {
            write_discovery(p, addr.port(), &token)?;
        }
        listener.set_nonblocking(true)?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = shutdown.clone();
        let mgr = manager.clone();
        let tok = token.clone();
        let port = addr.port();
        let accept_handle = std::thread::spawn(move || {
            accept_loop(listener, mgr, tok, port, flag);
        });
        // G6: push `download_state` whenever the queue's states change.
        {
            let flag = shutdown.clone();
            let mgr = manager.clone();
            std::thread::spawn(move || {
                let mut last: Vec<(String, String)> = Vec::new();
                while !flag.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_secs(2));
                    if flag.load(Ordering::SeqCst) {
                        break;
                    }
                    let rows = {
                        let store = mgr.store().lock().unwrap_or_else(|e| e.into_inner());
                        store
                            .list_downloads(&ListFilter::default())
                            .unwrap_or_default()
                    };
                    // Private-mode downloads never reach extension hosts.
                    let rows: Vec<_> = rows.into_iter().filter(|r| !r.private).collect();
                    let now: Vec<(String, String)> = rows
                        .iter()
                        .map(|r| (r.id.clone(), r.state.as_str().to_owned()))
                        .collect();
                    if now != last {
                        last = now;
                        let states: Vec<Value> = rows
                            .iter()
                            .map(|r| {
                                json!({
                                    "id": r.id,
                                    "state": r.state.as_str(),
                                    "name": r.filename.clone().unwrap_or_default(),
                                })
                            })
                            .collect();
                        broadcast_push("download_state", json!({ "states": states }));
                    }
                }
            });
        }
        // Phone dashboard: restart a previously enabled LAN listener before
        // the UI asks for status (best effort; never blocks startup).
        crate::remote_listener::register_manager(&manager);
        crate::remote_listener::autostart(&manager);
        Ok(Self {
            addr,
            token,
            manager,
            shutdown,
            accept_handle: Some(accept_handle),
            discovery_path: discovery_path.map(Path::to_path_buf),
        })
    }

    /// Bound loopback address.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Per-install token (also in the discovery file).
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Queue manager handle.
    pub fn manager(&self) -> Arc<DownloadManager> {
        self.manager.clone()
    }

    /// Stops accepting, pauses running downloads and joins monitors.
    pub fn shutdown(mut self) {
        // A09: do not leave a stale port/token for a squatter to
        // inherit — but only remove the file if it is still ours. A
        // second instance may have overwritten it since we started;
        // deleting that instance's discovery would orphan it.
        if let Some(path) = &self.discovery_path {
            remove_discovery_if_ours(path, self.addr.port(), &self.token);
        }
        crate::remote_listener::shutdown();
        self.shutdown.store(true, Ordering::SeqCst);
        if let Some(h) = self.accept_handle.take() {
            let _ = h.join();
        }
        self.manager.shutdown();
    }
}

fn accept_loop(
    listener: TcpListener,
    manager: Arc<DownloadManager>,
    token: String,
    port: u16,
    shutdown: Arc<AtomicBool>,
) {
    // A14: bounded connection threads; excess connections are dropped
    // immediately instead of spawning unbounded threads.
    static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    const MAX_CONNECTIONS: usize = 64;
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            ACTIVE.fetch_sub(1, Ordering::SeqCst);
        }
    }
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if ACTIVE.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    ACTIVE.fetch_sub(1, Ordering::SeqCst);
                    drop(stream);
                    continue;
                }
                let mgr = manager.clone();
                let tok = token.clone();
                let spawned = std::thread::Builder::new().spawn(move || {
                    let _guard = Guard;
                    let _ = handle_connection(stream, mgr, tok, port);
                });
                if spawned.is_err() {
                    ACTIVE.fetch_sub(1, Ordering::SeqCst);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// Generate an unpredictable session token from the operating system's
/// cryptographic random source. Never serve the API with a time/PID fallback.
fn generate_token() -> io::Result<String> {
    token_with(|buf| {
        getrandom::fill(buf).map_err(|_| io::Error::other("OS random source unavailable"))
    })
}
fn token_with(fill: impl FnOnce(&mut [u8]) -> io::Result<()>) -> io::Result<String> {
    let mut buf = [0u8; 16];
    fill(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Writes `{port, token, pid, version}` JSON atomically with mode 0600.
fn write_discovery(path: &Path, port: u16, token: &str) -> io::Result<()> {
    let json = json!({
        "port": port,
        "token": token,
        "pid": std::process::id(),
        "version": PROTOCOL_VERSION,
    })
    .to_string();
    // A12: unique temp name (no predictable `.tmp` a symlink can be
    // pre-planted at), created exclusively, mode forced to 0600.
    let mut tmp_os = path.as_os_str().to_owned();
    tmp_os.push(format!(
        ".tmp-{}-{}",
        std::process::id(),
        &token[..8.min(token.len())]
    ));
    let tmp = std::path::PathBuf::from(tmp_os);
    let write_tmp = |tmp: &Path| -> io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc_o_nofollow())
                .open(tmp)?;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            f.write_all(json.as_bytes())?;
            f.sync_all()?;
        }
        #[cfg(not(unix))]
        {
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(tmp)?;
            f.write_all(json.as_bytes())?;
            f.sync_all()?;
        }
        Ok(())
    };
    if let Err(e) = write_tmp(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Removes the discovery file only when it still names this
/// instance (same port, token and pid).
fn remove_discovery_if_ours(path: &Path, port: u16, token: &str) {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else {
        return;
    };
    let mut bytes = Vec::new();
    if file.take(4096).read_to_end(&mut bytes).is_err() {
        return;
    }
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return;
    };
    let ours = value.get("port").and_then(Value::as_u64) == Some(u64::from(port))
        && value.get("token").and_then(Value::as_str) == Some(token)
        && value.get("pid").and_then(Value::as_u64) == Some(u64::from(std::process::id()));
    if ours {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(unix)]
fn libc_o_nofollow() -> i32 {
    // O_NOFOLLOW values: Linux/Android 0o400000, macOS/BSD 0x0100.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        0o400000
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        0x0100
    }
}

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    // A14: total deadline, not just a per-read timeout a drip can reset.
    let deadline = Instant::now() + Duration::from_secs(10);
    let arm_timeout = |stream: &TcpStream| -> Option<()> {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        if remaining.is_zero() {
            return None;
        }
        stream
            .set_read_timeout(Some(remaining.min(Duration::from_secs(5))))
            .ok()
    };
    arm_timeout(stream)?;
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_subsequence(&buf, b"\r\n\r\n") {
            if pos + 4 > 16 * 1024 {
                return None;
            }
            break pos + 4;
        }
        if buf.len() > 16 * 1024 {
            return None;
        }
        arm_timeout(stream)?;
        match stream.read(&mut chunk) {
            Ok(0) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            // A non-blocking accepted socket (Windows inherits the
            // listener's FIONBIO state; see handle_connection) reports
            // WouldBlock when the request bytes have not landed yet.
            // That is "not yet", not "malformed": wait within the
            // total deadline instead of aborting the connection.
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return None,
        }
    };
    let head = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    if !matches!(parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) || parts.next().is_some() {
        return None;
    }
    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines.filter(|line| !line.is_empty()) {
        let (name, value) = line.split_once(':')?;
        // Avoid ambiguous framing and conflicting security headers. No
        // header folding, whitespace in names, or duplicate fields.
        if !valid_header_name(name)
            || name.trim() != name
            || headers
                .insert(name.to_ascii_lowercase(), value.trim().to_owned())
                .is_some()
        {
            return None;
        }
    }
    if headers.contains_key("transfer-encoding") {
        return None;
    }
    let content_length: usize = match headers.get("content-length") {
        Some(value) if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
            value.parse().ok()?
        }
        Some(_) => return None,
        None => 0,
    };
    if content_length > MAX_MESSAGE_BYTES {
        return None;
    }
    let mut body = buf[header_end..].to_vec();
    if body.len() > content_length {
        return None;
    }
    while body.len() < content_length {
        arm_timeout(stream)?;
        match stream.read(&mut chunk[..(content_length - body.len()).min(4096)]) {
            Ok(0) => return None,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            // Headers and body often arrive as separate writes; on a
            // non-blocking socket the body read can race the client's
            // second write. Wait within the deadline (see above).
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return None,
        }
    }
    Some(Request {
        method,
        path,
        headers,
        body,
    })
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn write_response(stream: &mut TcpStream, status: u16, body: &Value) -> io::Result<()> {
    let text = serde_json::to_string(body).unwrap_or_else(|_| "{}".into());
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        _ => "Internal Server Error",
    };
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        text.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(text.as_bytes())?;
    stream.flush()?;
    Ok(())
}

fn error_envelope(id: &str, e: &DmError) -> Value {
    json!({
        "v": PROTOCOL_VERSION,
        "id": id,
        "type": "error",
        "payload": e,
    })
}

fn ok_envelope(id: &str, msg_type: &str, payload: Value) -> Value {
    json!({
        "v": PROTOCOL_VERSION,
        "id": id,
        "type": format!("{msg_type}_result"),
        "payload": payload,
    })
}

/// Graceful close after an error response to a request that was not
/// fully read (oversized body, oversized/duplicate headers, ...).
/// Dropping the socket with unread bytes in the receive buffer makes
/// the kernel send RST, which can discard the response just written
/// (clients see a connection abort instead of the 400). Half-close
/// the write side, then drain briefly so the peer can finish sending
/// and actually read the response. Bounded in bytes and time.
fn drain_unread(stream: &mut TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut remaining = 2 * MAX_MESSAGE_BYTES;
    let mut buf = [0u8; 8192];
    while remaining > 0 && Instant::now() < deadline {
        let cap = remaining.min(buf.len());
        match stream.read(&mut buf[..cap]) {
            Ok(0) | Err(_) => break,
            Ok(n) => remaining -= n,
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    manager: Arc<DownloadManager>,
    token: String,
    port: u16,
) -> io::Result<()> {
    // The listener is non-blocking so the accept loop can poll the
    // shutdown flag. On Windows an accepted socket inherits the
    // listener's non-blocking (FIONBIO) state and std does not reset
    // it (on Unix the accepted socket is blocking), so without this
    // every connection handler ran non-blocking on Windows: reads
    // that raced the client's writes returned WouldBlock, which
    // read_request treated as a malformed request, and closing with
    // the request unread turned the 400 into a RST — clients saw
    // intermittent WinError 10053 aborts, and the read/write
    // timeouts below were meaningless. Force blocking mode; the
    // per-connection deadlines in read_request/write_response apply.
    let _ = stream.set_nonblocking(false);
    let req = match read_request(&mut stream) {
        Some(r) => r,
        None => {
            let e = DmError::new("bad_request", "malformed or oversized request");
            let result = write_response(&mut stream, 400, &error_envelope("", &e));
            drain_unread(&mut stream);
            return result;
        }
    };

    // Gate 1: Host (DNS-rebinding protection).
    if let Err(e) = check_host(&req.headers, port) {
        return write_response(&mut stream, 403, &error_envelope("", &e));
    }
    // Gate 2: browser Origin (extension origins allow-listed).
    if let Err(e) = check_origin(&req.headers) {
        return write_response(&mut stream, 403, &error_envelope("", &e));
    }
    // Gate 3: token on every request.
    if !token_matches(&req.headers, &token) {
        let e = DmError::new("unauthorized", "missing or wrong token");
        return write_response(&mut stream, 401, &error_envelope("", &e));
    }

    // A panicking command handler must answer with a typed 500, not
    // drop the connection and leave the client hanging to timeout.
    let routed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        route(&manager, &req, port, caller_from_headers(&req.headers))
    }));
    let (status, body) = match routed {
        Ok(pair) => pair,
        Err(_) => (
            500,
            error_envelope(
                "",
                &DmError::retryable(
                    "internal_error",
                    "Getrix hit an internal error handling this request",
                    "retry; if it persists, restart Getrix",
                ),
            ),
        ),
    };
    write_response(&mut stream, status, &body)
}

fn check_host(headers: &HashMap<String, String>, bound_port: u16) -> Result<(), DmError> {
    let host = headers.get("host").cloned().unwrap_or_default();
    let lower = host.to_ascii_lowercase();
    let (name, p) = match lower.split_once(':') {
        Some((n, p)) => (
            n,
            Some(
                p.parse::<u16>()
                    .map_err(|_| DmError::new("bad_host", "invalid Host port"))?,
            ),
        ),
        None => (lower.as_str(), None),
    };
    let name_ok = name == "127.0.0.1" || name == "localhost";
    let port_ok = p.is_none() || p == Some(bound_port);
    if name_ok && port_ok {
        Ok(())
    } else {
        Err(
            DmError::new("bad_host", format!("unexpected Host header: {host}"))
                .with_hint("the loopback API only answers to 127.0.0.1/localhost"),
        )
    }
}

fn check_origin(headers: &HashMap<String, String>) -> Result<(), DmError> {
    match headers.get("origin") {
        None => Ok(()),
        Some(origin) => {
            let o = origin.to_ascii_lowercase();
            if o.starts_with("chrome-extension://") || o.starts_with("moz-extension://") {
                Ok(())
            } else {
                Err(DmError::new(
                    "web_origin_rejected",
                    format!("browser Origin not allowed: {origin}"),
                )
                .with_hint("web pages cannot drive the local API; use the extension or CLI"))
            }
        }
    }
}

fn token_matches(headers: &HashMap<String, String>, token: &str) -> bool {
    let presented = headers
        .get("authorization")
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .or_else(|| headers.get("x-getrix-token").map(String::as_str));
    match presented {
        Some(p) => constant_time_eq(p.trim().as_bytes(), token.as_bytes()),
        None => false,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Who is driving the loopback API. The header can only *narrow*
/// authority: `extension` gets the extension allowlist, anything else
/// (including a forged `desktop`) gets the CLI/token subset. Full
/// desktop authority exists only on the in-process Tauri IPC path
/// (`dispatch_command`), never over HTTP (A01).
fn caller_from_headers(headers: &HashMap<String, String>) -> Caller {
    match headers.get("x-getrix-caller").map(|v| v.trim()) {
        Some("extension") => Caller::Extension,
        _ => Caller::Cli,
    }
}

fn route(manager: &DownloadManager, req: &Request, port: u16, caller: Caller) -> (u16, Value) {
    let (path, query) = match req.path.split_once('?') {
        Some((p, q)) => (p, q),
        None => (req.path.as_str(), ""),
    };
    if path.starts_with("/v1/") {
        return rest_route(manager, req, path, query, caller);
    }
    if req.method == "GET" && !req.body.is_empty() {
        let e = DmError::new("bad_request", "GET requests must not carry a body");
        return (400, error_envelope("", &e));
    }
    match (req.method.as_str(), path) {
        ("GET", "/health") => (
            200,
            ok_envelope(
                "",
                "health",
                json!({"status": "ok", "version": dm_core::VERSION, "port": port}),
            ),
        ),
        ("GET", "/snapshot") => {
            let id = query_param(query, "id");
            (200, snapshot_payload(manager, id.as_deref(), caller))
        }
        ("GET", "/pushes") => {
            note_host_poll(known_browser(req.headers.get("x-getrix-browser")));
            let since = query_param(query, "since")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let wait_ms = query_param(query, "wait")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0)
                .min(25_000);
            let (seq, pushes) = read_pushes(since, Duration::from_millis(wait_ms));
            (
                200,
                ok_envelope("", "pushes", json!({ "seq": seq, "pushes": pushes })),
            )
        }
        ("POST", "/command") => {
            if matches!(caller, Caller::Extension) {
                note_host_poll(known_browser(req.headers.get("x-getrix-browser")));
            }
            if !is_json_content_type(&req.headers) {
                let dm = DmError::new("bad_request", "Content-Type must be application/json");
                return (400, error_envelope("", &dm));
            }
            let env: Envelope = match serde_json::from_slice(&req.body) {
                Ok(e) => e,
                Err(e) => {
                    let dm = DmError::new("bad_request", format!("invalid envelope: {e}"));
                    return (400, error_envelope("", &dm));
                }
            };
            if env.v != PROTOCOL_VERSION {
                let dm = DmError::new(
                    "unsupported_version",
                    format!("protocol v{} is not supported", env.v),
                )
                .with_hint("update the client to protocol v1");
                return (400, error_envelope(&env.id, &dm));
            }
            if env.id.len() > 128 || env.msg_type.len() > 64 || !env.payload.is_object() {
                let dm = DmError::new(
                    "bad_request",
                    "envelope id/type too long or payload not an object",
                );
                return (400, error_envelope("", &dm));
            }
            match dispatch_command_for_caller(manager, caller, &env.msg_type, &env.payload) {
                Ok(payload) => (200, ok_envelope(&env.id, &env.msg_type, payload)),
                Err(e) => (200, error_envelope(&env.id, &e)),
            }
        }
        _ => {
            let e = DmError::new("not_found", format!("no such route: {} {path}", req.method));
            (404, error_envelope("", &e))
        }
    }
}

/// Small resource-oriented HTTP surface, deliberately mapped to the same
/// manager commands and authority gates as the envelope API. It does not
/// expose generic commands or dangerous desktop-only settings.
fn is_json_content_type(headers: &HashMap<String, String>) -> bool {
    headers.get("content-type").is_some_and(|v| {
        v.split(';')
            .next()
            .map(str::trim)
            .is_some_and(|t| t.eq_ignore_ascii_case("application/json"))
    })
}

fn rest_route(
    manager: &DownloadManager,
    req: &Request,
    path: &str,
    query: &str,
    caller: Caller,
) -> (u16, Value) {
    fn err(status: u16, code: &str, message: &str) -> (u16, Value) {
        (status, error_envelope("", &DmError::new(code, message)))
    }
    fn object(body: &[u8]) -> Result<Value, ()> {
        let value: Value = serde_json::from_slice(body).map_err(|_| ())?;
        if value.is_object() {
            Ok(value)
        } else {
            Err(())
        }
    }
    fn id_ok(id: &str) -> bool {
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    }
    let parts: Vec<&str> = path.split('/').collect();
    let result: Result<(&str, Value), (u16, Value)> =
        (|| match (req.method.as_str(), parts.as_slice()) {
            ("GET", ["", "v1", "downloads"]) => {
                // Optional limit/offset/search/status query, strictly parsed.
                let mut payload = json!({});
                if !query.is_empty() {
                    for pair in query.split('&') {
                        let (key, value) = pair
                            .split_once('=')
                            .ok_or_else(|| err(400, "bad_request", "invalid query"))?;
                        match key {
                            "limit" | "offset" => {
                                let n: i64 = value.parse().map_err(|_| {
                                    err(400, "bad_request", "limit/offset must be integers")
                                })?;
                                payload[key] = json!(n);
                            }
                            "search" | "status" => {
                                if value.is_empty() || value.len() > 512 {
                                    return Err(err(400, "bad_request", "invalid query value"));
                                }
                                // list handler names the filter "state".
                                payload[if key == "status" { "state" } else { key }] = json!(value);
                            }
                            _ => return Err(err(400, "bad_request", "unknown query parameter")),
                        }
                    }
                }
                Ok(("list", payload))
            }
            ("POST", ["", "v1", "downloads"]) if query.is_empty() => Ok((
                "add_download",
                object(&req.body).map_err(|_| err(400, "bad_request", "expected a JSON object"))?,
            )),
            ("GET", ["", "v1", "queues"]) if query.is_empty() => Ok(("queue_list", json!({}))),
            ("GET", ["", "v1", "limits"]) if query.is_empty() => Ok(("get_settings", json!({}))),
            ("PATCH", ["", "v1", "limits"]) if query.is_empty() => {
                let body = object(&req.body)
                    .map_err(|_| err(400, "bad_request", "expected a JSON object"))?;
                let Some(values) = body.as_object() else {
                    return Err(err(400, "bad_request", "expected a JSON object"));
                };
                if values.len() != 1 || !values.contains_key("global_speed_limit_bps") {
                    return Err(err(
                        400,
                        "bad_request",
                        "only global_speed_limit_bps may be changed here",
                    ));
                }
                Ok(("set_settings", json!({"values":body})))
            }
            ("GET", ["", "v1", "downloads", id]) if query.is_empty() && id_ok(id) => {
                Ok(("get_details", json!({"id":id})))
            }
            ("DELETE", ["", "v1", "downloads", id]) if id_ok(id) => {
                let delete = match query {
                    "" | "delete_file=false" => false,
                    "delete_file=true" => true,
                    _ => return Err(err(400, "bad_request", "invalid delete_file query")),
                };
                Ok(("remove", json!({"id":id,"delete_file":delete})))
            }
            ("POST", ["", "v1", "downloads", id, "pause"]) if query.is_empty() && id_ok(id) => {
                Ok(("pause", json!({"id":id})))
            }
            ("POST", ["", "v1", "downloads", id, "resume"]) if query.is_empty() && id_ok(id) => {
                Ok(("resume", json!({"id":id})))
            }
            _ => Err(err(404, "not_found", "no such local resource")),
        })();
    // A27: JSON content type when a body is present; bodyless routes
    // (pause/resume/delete/GET) reject bodies outright.
    let body_expected = matches!(
        (req.method.as_str(), parts.as_slice()),
        ("POST", ["", "v1", "downloads"]) | ("PATCH", ["", "v1", "limits"])
    );
    if body_expected && !is_json_content_type(&req.headers) {
        return err(400, "bad_request", "Content-Type must be application/json");
    }
    if !body_expected && !req.body.is_empty() {
        return err(400, "bad_request", "this route does not accept a body");
    }
    match result {
        Err(error) => error,
        Ok((command, payload)) => {
            match dispatch_command_for_caller(manager, caller, command, &payload) {
                Ok(body) => (200, ok_envelope("", command, body)),
                Err(error) => {
                    let status = match error.code.as_str() {
                        "not_found" => 404,
                        "stop_pending" => 409,
                        _ => 400,
                    };
                    (status, error_envelope("", &error))
                }
            }
        }
    }
}

fn query_param(query: &str, key: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v.to_owned());
            }
        }
    }
    None
}

fn snapshot_payload(manager: &DownloadManager, selected_id: Option<&str>, caller: Caller) -> Value {
    let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
    let rows: Vec<_> = store
        .list_downloads(&ListFilter {
            limit: 1000,
            ..Default::default()
        })
        .unwrap_or_default()
        .into_iter()
        // Private-mode rows are desktop-only.
        .filter(|r| caller == Caller::Desktop || !r.private)
        .collect();
    let downloads = manager.snapshot_downloads(&rows);
    let mut payload = json!({
        "downloads": downloads,
        "total": rows.len(),
    });
    if let Some(id) = selected_id {
        let segments = store.list_segments(id).unwrap_or_default();
        payload["segments"] = json!(segments);
        payload["selected_id"] = json!(id);
    }
    redact_secrets(&mut payload, caller);
    ok_envelope("", "snapshot", payload)
}

// Read-only preview performs no filesystem or network access and creates no job.
const MAX_TORRENT_PREVIEW_BYTES: usize = 512 * 1024;
const MAX_PREVIEW_FILES: usize = 1000;
const MAX_PREVIEW_PATH_BYTES: usize = 64 * 1024;
fn inspect_torrent(p: &Value) -> Result<Value, DmError> {
    let object = p
        .as_object()
        .ok_or_else(|| invalid("payload must be an object"))?;
    let source_magnet = object.contains_key("magnet");
    let source_meta = object.contains_key("metainfo_base64");
    if source_magnet == source_meta {
        return Err(invalid("provide exactly one torrent source"));
    }
    if source_magnet {
        let uri = req_str(p, "magnet")?;
        let hash = dm_torrent::magnet::v1_infohash(&uri)
            .map_err(|e| DmError::new("invalid_torrent", e.to_string()))?;
        return Ok(
            json!({"kind":"magnet", "infohash_v1":hex_hash(&hash), "metadata_available":false, "downloads_enabled":cfg!(any(target_os = "linux", target_os = "macos", target_os = "android", windows))}),
        );
    }
    let encoded = p
        .get("metainfo_base64")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("metainfo_base64 must be a string"))?;
    if encoded.len() > MAX_TORRENT_PREVIEW_BYTES.div_ceil(3) * 4 {
        return Err(invalid("torrent preview exceeds 512 KiB"));
    }
    let data = STANDARD
        .decode(encoded)
        .map_err(|_| invalid("invalid base64 metainfo"))?;
    if data.len() > MAX_TORRENT_PREVIEW_BYTES {
        return Err(invalid("torrent preview exceeds 512 KiB"));
    }
    let (meta, hash) = dm_torrent::metainfo::validate_with_infohash(&data)
        .map_err(|e| DmError::new("invalid_torrent", e.to_string()))?;
    let mut used = 0usize;
    let mut files = Vec::new();
    for (index, file) in meta.files.iter().enumerate() {
        let path_bytes: usize = file.path.iter().map(String::len).sum();
        if files.len() == MAX_PREVIEW_FILES
            || used.saturating_add(path_bytes) > MAX_PREVIEW_PATH_BYTES
        {
            break;
        }
        used += path_bytes;
        files.push(json!({"index":index,"path":file.path,"length":file.length.to_string()}));
    }
    Ok(
        json!({"kind":"metainfo","infohash_v1":hex_hash(&hash),"metadata_available":true,
        "downloads_enabled":cfg!(any(target_os = "linux", target_os = "macos", target_os = "android", windows)),"name":meta.name,"total_size":meta.total_size.to_string(),
        "piece_length":meta.piece_length.to_string(),"piece_count":meta.pieces.len(),
        "file_count":meta.files.len(),"files_truncated":files.len()!=meta.files.len(),"files":files}),
    )
}
fn hex_hash(hash: &[u8; 20]) -> String {
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

// ---- command dispatch --------------------------------------------------

fn invalid(message: impl Into<String>) -> DmError {
    DmError::new("invalid", message)
}

fn req_str(p: &Value, key: &str) -> Result<String, DmError> {
    p.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| invalid(format!("missing or non-string field: {key}")))
}

fn opt_str(p: &Value, key: &str) -> Option<String> {
    p.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn opt_i64(p: &Value, key: &str) -> Option<i64> {
    p.get(key).and_then(Value::as_i64)
}

fn opt_bool(p: &Value, key: &str) -> Option<bool> {
    p.get(key).and_then(Value::as_bool)
}

fn parse_state_filter(s: &str) -> Result<DownloadState, DmError> {
    Ok(match s {
        "queued" => DownloadState::Queued,
        "probing" => DownloadState::Probing,
        "downloading" => DownloadState::Downloading,
        "paused" => DownloadState::Paused,
        "merging" => DownloadState::Merging,
        "verifying" => DownloadState::Verifying,
        "completed" => DownloadState::Completed,
        "failed" => DownloadState::Failed,
        "cancelled" => DownloadState::Cancelled,
        other => return Err(invalid(format!("unknown state filter: {other}"))),
    })
}

fn unsupported_command(cmd: &str) -> DmError {
    let hint = match cmd {
        "media_probe" | "media_download" | "components_status" | "components_update" => {
            "media support is not built into this build"
        }
        _ if cmd.starts_with("schedule_") => "the scheduler is not built into this build",
        _ => "this command is not available in this build",
    };
    DmError::new(
        "unsupported_command",
        format!("command not available yet: {cmd}"),
    )
    .with_hint(hint)
}

/// Executes one envelope command with full desktop authority.
/// Tauri IPC only — never call this for network/extension input.
pub fn dispatch_command(manager: &DownloadManager, cmd: &str, p: &Value) -> Result<Value, DmError> {
    dispatch_command_for_caller(manager, Caller::Desktop, cmd, p)
}

/// Executes one envelope command under `caller`'s capability allowlist
/// (A01), with credential redaction on the reply (A06).
pub fn dispatch_command_for_caller(
    manager: &DownloadManager,
    caller: Caller,
    cmd: &str,
    p: &Value,
) -> Result<Value, DmError> {
    authorize(caller, cmd, p)?;
    let mut result = dispatch_inner(manager, caller, cmd, p)?;
    redact_secrets(&mut result, caller);
    Ok(result)
}

/// Non-desktop callers must not see or act on private rows.
/// Unknown and private ids are indistinguishable (no oracle).
fn ensure_row_visible(manager: &DownloadManager, caller: Caller, id: &str) -> Result<(), DmError> {
    if caller == Caller::Desktop {
        return Ok(());
    }
    match manager.get_row(id) {
        Ok(row) if !row.private => Ok(()),
        _ => Err(DmError::new("not_found", "download not found")),
    }
}

/// Duplicate-add oracle: a non-desktop caller probing a URL that
/// is already downloading privately must learn neither that it
/// exists nor its row id. Public duplicates keep the useful
/// duplicate signal (the row is visible to that caller anyway).
fn scrub_duplicate(manager: &DownloadManager, caller: Caller, e: DmError) -> DmError {
    if caller == Caller::Desktop || e.code != "duplicate" {
        return e;
    }
    let private_hit = e
        .hint
        .as_deref()
        .and_then(|id| manager.get_row(id).ok())
        .is_some_and(|row| row.private);
    if private_hit {
        DmError::new("invalid", "This link could not be added.")
    } else {
        e
    }
}

/// Auxiliary windows may only save into folders the user already
/// configured in the main window (default folder or a category
/// folder, or a subfolder of one) — never an arbitrary path a
/// compromised tray/add-dialog webview invents.
fn validate_aux_save_path(
    manager: &DownloadManager,
    caller: Caller,
    p: &Value,
) -> Result<(), DmError> {
    if caller != Caller::Auxiliary {
        return Ok(());
    }
    let Some(raw) = p.get("save_path").and_then(Value::as_str) else {
        return Ok(());
    };
    if raw.is_empty() {
        return Ok(());
    }
    let wanted = Path::new(raw);
    let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    if let Some(default) = crate::normalize_save_path(store.default_save_path().ok()) {
        roots.push(std::path::PathBuf::from(default));
    } else {
        roots.push(std::path::PathBuf::from(crate::default_download_dir()));
    }
    if let Ok(cats) = store.list_categories() {
        for cat in cats {
            if let Some(path) = cat.save_path.filter(|s| !s.is_empty()) {
                roots.push(std::path::PathBuf::from(path));
            }
        }
    }
    if roots.iter().any(|root| wanted.starts_with(root)) {
        Ok(())
    } else {
        Err(DmError::new(
            "forbidden",
            "save folder is not one of the configured download folders",
        )
        .with_hint("choose the folder in the main Getrix window"))
    }
}

fn dispatch_inner(
    manager: &DownloadManager,
    caller: Caller,
    cmd: &str,
    p: &Value,
) -> Result<Value, DmError> {
    // iOS App Store flavor (5.2.3/4.2): LAN remote, site grabber and
    // proxy are removed features, not just hidden UI — reject at the
    // command boundary so no caller can reach them.
    #[cfg(feature = "ios-safe")]
    {
        if cmd == "site_grab" || cmd.starts_with("remote_") || cmd.starts_with("proxy_") {
            return Err(DmError::new(
                "unsupported",
                "This feature is not available in the App Store version of Getrix.",
            ));
        }
        if cmd == "set_settings"
            && p.get("values")
                .and_then(Value::as_object)
                .is_some_and(|v| v.contains_key("proxy_url"))
        {
            return Err(DmError::new(
                "unsupported",
                "Proxy settings are not available in the App Store version of Getrix.",
            ));
        }
    }
    // Media/component commands are served by the dm-media manager
    // (docs/06); they do not touch the download queue manager.
    if cmd.starts_with("media_") || cmd.starts_with("components_") {
        // Global defaults: configured proxy + Android in-app-login
        // cookies file. Explicit per-request fields still win inside
        // dispatch_media; extension callers cannot set those fields
        // (authorize allowlist) but their probes/downloads do use
        // the user's own proxy/login, which is the point of both.
        let (proxy, media_speed_limit_bps, ui_private_mode) = {
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(feature = "ios-safe")]
            let proxy = None;
            #[cfg(not(feature = "ios-safe"))]
            let proxy = crate::configured_proxy(&store).map_err(|e| {
                DmError::new("invalid_proxy", format!("invalid proxy setting: {e}"))
            })?;
            let limit = store
                .get_setting("media_speed_limit_bps")
                .ok()
                .flatten()
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|n| *n <= 1_000_000_000_000)
                .unwrap_or(0);
            let private_mode = matches!(
                store
                    .get_setting("ui_private_mode")
                    .ok()
                    .flatten()
                    .as_deref(),
                Some("1")
            );
            (proxy, limit, private_mode)
        };
        let defaults = crate::media::MediaDefaults {
            proxy,
            speed_limit_bps: media_speed_limit_bps,
            // Extension-triggered media never inherits private mode;
            // only the desktop UI's own adds do.
            private_mode: ui_private_mode && caller == Caller::Desktop,
            #[cfg(target_os = "android")]
            cookies_file: crate::login_cookies_file(),
            #[cfg(not(target_os = "android"))]
            cookies_file: None,
        };
        return crate::media::dispatch_media(cmd, p, &defaults);
    }
    match cmd {
        "torrent_inspect" => inspect_torrent(p),
        "torrent_resolve_magnet" => {
            let _guard = acquire_concurrency(&TORRENT_RESOLVE_IN_FLIGHT, 2, "torrent resolve")?;
            let magnet = req_str(p, "magnet")?;
            if magnet.len() > 65_536 {
                return Err(invalid("magnet is too long"));
            }
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            {
                let meta = manager.resolve_magnet_preview(&magnet)?;
                let mut used = 0usize;
                let mut files = Vec::new();
                for file in &meta.files {
                    let path_bytes: usize = file.path.iter().map(String::len).sum();
                    if files.len() == MAX_PREVIEW_FILES
                        || used.saturating_add(path_bytes) > MAX_PREVIEW_PATH_BYTES
                    {
                        break;
                    }
                    used += path_bytes;
                    files.push(json!({"index":file.index,"path":file.path,"length":file.length.to_string()}));
                }
                Ok(
                    json!({"kind":"magnet","infohash_v1":hex_hash(&meta.infohash_v1),
                    "metadata_available":true,"downloads_enabled":true,"name":meta.name,
                    "total_size":meta.total_size.to_string(),"piece_length":meta.piece_length.to_string(),
                    "piece_count":if meta.piece_length == 0 { 0 } else { meta.total_size.div_ceil(meta.piece_length) },"file_count":meta.files.len(),
                    "files_truncated":files.len()!=meta.files.len(),"files":files}),
                )
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
            {
                let _ = magnet;
                Err(DmError::new(
                    "torrent_unavailable",
                    "Torrent backend unsupported on this platform",
                ))
            }
        }
        "torrent_add_magnet" => {
            validate_aux_save_path(manager, caller, p)?;
            let magnet = req_str(p, "magnet")?;
            let mut payload = p.clone();
            payload["url"] = json!(magnet);
            let mut params = parse_add_params(&payload)?;
            apply_private_default(manager, caller, p, &mut params);
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            return Ok(json!(manager.add_torrent(
                dm_torrent::TorrentSource::Magnet(params.url.clone()),
                &params
            )?));
            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
            return Err(DmError::new(
                "torrent_unavailable",
                "Torrent backend unsupported on this platform",
            ));
        }
        "torrent_add_file" => {
            validate_aux_save_path(manager, caller, p)?;
            let encoded = req_str(p, "metainfo_base64")?;
            if encoded.len() > MAX_TORRENT_PREVIEW_BYTES.div_ceil(3) * 4 {
                return Err(invalid("torrent file exceeds 512 KiB"));
            }
            let raw = STANDARD
                .decode(encoded)
                .map_err(|_| invalid("invalid base64 metainfo"))?;
            if raw.len() > MAX_TORRENT_PREVIEW_BYTES {
                return Err(invalid("torrent file exceeds 512 KiB"));
            }
            let mut payload = p.clone();
            payload["url"] = json!("torrent:file");
            let mut params = parse_add_params(&payload)?;
            apply_private_default(manager, caller, p, &mut params);
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            return Ok(json!(
                manager.add_torrent(dm_torrent::TorrentSource::Metainfo(raw), &params)?
            ));
            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
            return Err(DmError::new(
                "torrent_unavailable",
                "Torrent backend unsupported on this platform",
            ));
        }
        "torrent_add_url" => {
            // Pasted .torrent link from the smart Add sheet: fetch the
            // metainfo (size-capped, private hosts refused, configured
            // proxy honoured) and add it like an uploaded file.
            let url = req_str(p, "url")?;
            if url.len() > 16_384 {
                return Err(invalid("url is too long"));
            }
            let lower = url.to_ascii_lowercase();
            if !(lower.starts_with("http://") || lower.starts_with("https://")) {
                return Err(invalid("torrent url must start with http:// or https://"));
            }
            check_not_private_host(&url)?;
            let proxy = {
                let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
                crate::configured_proxy(&store).map_err(|e| {
                    DmError::new("invalid_proxy", format!("invalid proxy setting: {e}"))
                })?
            };
            let client = probe_client_with_proxy_guarded(proxy.as_deref(), true)
                .map_err(|e| e.to_dm_error())?;
            let mut resp = send_following_redirects(
                &client,
                reqwest::Method::GET,
                &url,
                &[],
                &[],
                true,
            )
            .and_then(|r| {
                r.error_for_status()
                    .map_err(|e| dm_engine::EngineError::Probe(e.without_url().to_string()))
            })
            .map_err(|e| {
                DmError::new(
                    "fetch_failed",
                    format!("could not fetch .torrent file: {e}"),
                )
            })?;
            check_not_private_host(resp.url().as_str())?;
            let mut raw = Vec::new();
            resp.by_ref()
                .take((MAX_TORRENT_PREVIEW_BYTES + 1) as u64)
                .read_to_end(&mut raw)
                .map_err(|e| DmError::new("fetch_failed", format!("could not read .torrent file: {e}")))?;
            if raw.len() > MAX_TORRENT_PREVIEW_BYTES {
                return Err(invalid("torrent file exceeds 512 KiB"));
            }
            let mut payload = p.clone();
            payload["url"] = json!(url);
            let mut params = parse_add_params(&payload)?;
            apply_private_default(manager, caller, p, &mut params);
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            return Ok(json!(
                manager.add_torrent(dm_torrent::TorrentSource::Metainfo(raw), &params)?
            ));
            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
            return Err(DmError::new(
                "torrent_unavailable",
                "Torrent backend unsupported on this platform",
            ));
        }
        "add_download" => {
            validate_aux_save_path(manager, caller, p)?;
            let mut params = parse_add_params(p)?;
            apply_private_default(manager, caller, p, &mut params);
            let row = manager
                .add_download(&params)
                .map_err(|e| scrub_duplicate(manager, caller, e))?;
            Ok(json!(row))
        }
        "add_batch" => {
            let urls = p
                .get("urls")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid("missing or non-array field: urls"))?;
            if urls.is_empty() || urls.len() > MAX_BATCH_URLS {
                return Err(invalid(format!(
                    "urls must contain 1..={MAX_BATCH_URLS} entries"
                )));
            }
            validate_aux_save_path(manager, caller, p)?;
            let mut added = Vec::new();
            let mut failed = Vec::new();
            for u in urls {
                let url = match u.as_str() {
                    Some(u) if !u.is_empty() && u.len() <= 65_536 => u.to_owned(),
                    _ => return Err(invalid("every url must be a non-empty string")),
                };
                let mut params = parse_add_params(p)?;
                apply_private_default(manager, caller, p, &mut params);
                params.url = url.clone();
                match manager.add_download(&params) {
                    Ok(row) => added.push(json!(row)),
                    Err(e) => {
                        let e = scrub_duplicate(manager, caller, e);
                        // Duplicates carry the existing row id so the dialog
                        // can focus it instead of treating it as a failure.
                        let is_dup = e.code == "duplicate";
                        let existing = e.hint.clone().unwrap_or_default();
                        let mut entry = json!({"url": url, "code": e.code, "message": e.message});
                        if is_dup && !existing.is_empty() {
                            entry["existing_id"] = json!(existing);
                        }
                        failed.push(entry);
                    }
                }
            }
            Ok(json!({"added": added, "failed": failed}))
        }
        // Desktop-only by allowlist construction (extension/CLI deny
        // unnamed commands): refresh-address, checksum and site-grab
        // touch local files / fetch arbitrary pages.
        "download_refresh_address" => {
            let id = req_str(p, "id")?;
            let url = req_str(p, "url")?;
            if url.len() > 16_384 {
                return Err(invalid("url is too long"));
            }
            Ok(json!(manager.refresh_address(&id, &url)?))
        }
        "checksum_verify" => checksum_verify(manager, p),
        "download_set_checksum" => download_set_checksum(manager, p),
        "site_grab" => site_grab(manager, p),
        "torrent_metadata"
        | "torrent_peers"
        | "torrent_trackers"
        | "torrent_pieces"
        | "torrent_recheck"
        | "torrent_reannounce"
        | "torrent_add_tracker"
        | "torrent_remove_tracker"
        | "torrent_set_files"
        | "torrent_set_limits"
        | "torrent_set_sequential"
        // Desktop-only by construction: the extension/CLI allowlists
        // in authorize() do not name these, so only the desktop UI
        // can mint stream capability URLs or launch a player.
        | "torrent_play"
        | "torrent_stream_stop" => {
            #[cfg(any(target_os = "linux", target_os = "macos", target_os = "android", windows))]
            return manager.torrent_command(&req_str(p, "id")?, cmd, p);
            #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "android", windows)))]
            return Err(DmError::new(
                "torrent_unavailable",
                "Torrent backend unsupported on this platform",
            ));
        }
        "torrent_remove" => {
            let id = req_str(p, "id")?;
            ensure_row_visible(manager, caller, &id)?;
            manager.remove(&id, strict_opt_bool(p, "delete_files")?.unwrap_or(false))?;
            Ok(json!({"removed":true,"id":id}))
        }
        "pause" => {
            let id = req_str(p, "id")?;
            ensure_row_visible(manager, caller, &id)?;
            Ok(json!(manager.pause(&id)?))
        }
        "resume" | "retry" => {
            let id = req_str(p, "id")?;
            ensure_row_visible(manager, caller, &id)?;
            Ok(json!(manager.resume(&id)?))
        }
        "cancel" => {
            let id = req_str(p, "id")?;
            ensure_row_visible(manager, caller, &id)?;
            Ok(json!(manager.cancel(&id)?))
        }
        "remove" => {
            let id = req_str(p, "id")?;
            ensure_row_visible(manager, caller, &id)?;
            manager.remove(&id, strict_opt_bool(p, "delete_file")?.unwrap_or(false))?;
            Ok(json!({"removed": true, "id": id}))
        }
        "set_priority" => {
            let id = req_str(p, "id")?;
            let priority = p
                .get("priority")
                .and_then(Value::as_i64)
                .filter(|n| (-100_000..=100_000).contains(n))
                .ok_or_else(|| invalid("priority must be an integer in -100000..=100000"))?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            store
                .set_priority(&id, priority)
                .map_err(|e| e.to_dm_error())?;
            let row = store
                .get_download(&id)
                .map_err(|e| e.to_dm_error())?
                .ok_or_else(|| DmError::new("not_found", format!("download not found: {id}")))?;
            Ok(json!(row))
        }
        "set_speed_limit" => {
            let id = req_str(p, "id")?;
            let bps = p
                .get("speed_limit_bps")
                .and_then(Value::as_i64)
                .filter(|n| (0..=1_000_000_000_000).contains(n))
                .ok_or_else(|| {
                    invalid("speed_limit_bps must be an integer in 0..=1000000000000")
                })?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let row = store
                .get_download(&id)
                .map_err(|e| e.to_dm_error())?
                .ok_or_else(|| DmError::new("not_found", format!("download not found: {id}")))?;
            if row.source == "torrent" {
                return Err(DmError::new(
                    "torrent_unsupported",
                    "Use torrent_set_limits for torrent speed limits",
                ));
            }
            store
                .set_transfer_options(&id, None, Some(bps))
                .map_err(|e| e.to_dm_error())?;
            let row = store
                .get_download(&id)
                .map_err(|e| e.to_dm_error())?
                .ok_or_else(|| DmError::new("not_found", format!("download not found: {id}")))?;
            Ok(json!(row))
        }
        "move_to_queue" => {
            let id = req_str(p, "id")?;
            let queue_id = req_str(p, "queue_id")?;
            Ok(json!(manager.move_to_queue(
                &id,
                &queue_id,
                opt_i64(p, "position")
            )?))
        }
        // IDM-style drag-to-category: move a download into a category
        // (or clear it with category_id = null).
        "download_set_category" => {
            let id = req_str(p, "id")?;
            let category_id = opt_str(p, "category_id");
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cid) = &category_id {
                let cats = store.list_categories().map_err(|e| e.to_dm_error())?;
                if !cats.iter().any(|c| &c.id == cid) {
                    return Err(invalid("unknown category"));
                }
            }
            store
                .get_download(&id)
                .map_err(|e| e.to_dm_error())?
                .ok_or_else(|| invalid("unknown download"))?;
            store
                .set_download_category(&id, category_id.as_deref())
                .map_err(|e| e.to_dm_error())?;
            Ok(json!({ "id": id, "category_id": category_id }))
        }
        "list" => {
            let filter = ListFilter {
                state: match opt_str(p, "state") {
                    Some(s) => Some(parse_state_filter(&s)?),
                    None => None,
                },
                queue_id: opt_str(p, "queue_id"),
                category_id: opt_str(p, "category_id"),
                search: opt_str(p, "search"),
                offset: strict_opt_i64(p, "offset")?
                    .unwrap_or(0)
                    .clamp(0, 10_000_000),
                limit: strict_opt_i64(p, "limit")?.unwrap_or(100).clamp(1, 1000),
            };
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let total = store
                .count_downloads(&filter)
                .map_err(|e| e.to_dm_error())?;
            let rows = store.list_downloads(&filter).map_err(|e| e.to_dm_error())?;
            let rows: Vec<_> = rows
                .into_iter()
                .filter(|r| caller == Caller::Desktop || !r.private)
                .collect();
            let total = if caller == Caller::Desktop {
                total
            } else {
                rows.len() as i64
            };
            let items = manager.snapshot_downloads(&rows);
            Ok(
                json!({"items": items, "total": total, "offset": filter.offset, "limit": filter.limit}),
            )
        }
        "get_details" => {
            let id = req_str(p, "id")?;
            ensure_row_visible(manager, caller, &id)?;
            let row = manager.get_row(&id)?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let segments = store.list_segments(&id).map_err(|e| e.to_dm_error())?;
            let mut rows = manager.snapshot_downloads(&[row]);
            Ok(json!({"download": rows.remove(0), "segments": segments}))
        }
        "probe_url" => {
            let _guard = acquire_concurrency(&PROBE_IN_FLIGHT, 4, "probe")?;
            let url = req_str(p, "url")?;
            if url.len() > 16_384 {
                return Err(invalid("url is too long"));
            }
            let lower = url.to_ascii_lowercase();
            if !(lower.starts_with("http://") || lower.starts_with("https://")) {
                return Err(DmError::new(
                    "unsupported_scheme",
                    format!("probe supports http/https only: {url}"),
                ));
            }
            let proxy = {
                let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
                crate::configured_proxy(&store).map_err(|e| {
                    DmError::new("invalid_proxy", format!("invalid proxy setting: {e}"))
                })?
            };
            let client = probe_client_with_proxy_guarded(
                proxy.as_deref(),
                url_needs_ssrf_guard(&url),
            )
            .map_err(|e| e.to_dm_error())?;
            let probed = probe(&url, &client).map_err(|e| e.to_dm_error())?;
            Ok(json!({
                "final_url": probed.final_url,
                "total": probed.total,
                "accepts_ranges": probed.accepts_ranges,
                "etag": probed.etag,
                "last_modified": probed.last_modified,
                "filename_hint": probed.filename_hint,
                "content_type": probed.content_type,
            }))
        }
        "get_settings" => {
            let full = settings_payload(manager)?;
            Ok(if matches!(caller, Caller::Extension | Caller::Auxiliary) {
                extension_settings_subset(&full)
            } else {
                full
            })
        }
        "set_settings" => {
            let values = p
                .get("values")
                .and_then(Value::as_object)
                .ok_or_else(|| invalid("missing or non-object field: values"))?;
            apply_settings(manager, values)?;
            let payload = settings_payload(manager)?;
            // Pushes go to extension hosts: subset only.
            broadcast_push("settings_changed", extension_settings_subset(&payload));
            Ok(payload)
        }
        "repair" => match repair_hook().get() {
            Some(hook) => Ok(hook()),
            None => Err(DmError::new(
                "unsupported",
                "repair is only available while the Getrix app is running",
            )),
        },
        "bandwidth_profile_list" => {
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            Ok(json!({"items": store.list_bandwidth_profiles().map_err(|e| e.to_dm_error())?}))
        }
        "bandwidth_profile_create" => {
            let name = req_str(p, "name")?;
            let rate = p
                .get("speed_limit_bps")
                .and_then(Value::as_i64)
                .filter(|n| (0..=1_000_000_000_000).contains(n))
                .ok_or_else(|| {
                    invalid("speed_limit_bps must be an integer in 0..=1000000000000")
                })?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            Ok(json!(store
                .create_bandwidth_profile(&name, rate)
                .map_err(|e| e.to_dm_error())?))
        }
        "bandwidth_profile_delete" => {
            let id = req_str(p, "id")?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            store
                .delete_bandwidth_profile(&id)
                .map_err(|e| e.to_dm_error())?;
            Ok(json!({"id":id,"deleted":true}))
        }
        "bandwidth_window_list" => {
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            Ok(json!({"items": store.list_bandwidth_windows().map_err(|e| e.to_dm_error())?}))
        }
        "bandwidth_window_create" => {
            let start = p
                .get("start")
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| invalid("start must be a minute of week"))?;
            let duration = p
                .get("duration")
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| invalid("duration must be a number of minutes"))?;
            let window = dm_core::schedule::WeeklyWindow::new(start, duration)
                .map_err(|e| invalid(e.to_string()))?;
            let queue_id = match p.get("queue_id") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.as_str()),
                _ => return Err(invalid("queue_id must be a string or null")),
            };
            let profile_id = req_str(p, "profile_id")?;
            let enabled = match p.get("enabled") {
                None => true,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| invalid("enabled must be a boolean"))?,
            };
            let row = {
                let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
                store
                    .create_bandwidth_window(queue_id, &profile_id, window, enabled)
                    .map_err(|e| e.to_dm_error())?
            };
            manager.pump();
            Ok(json!(row))
        }
        "bandwidth_window_set_enabled" => {
            let id = req_str(p, "id")?;
            let enabled =
                opt_bool(p, "enabled").ok_or_else(|| invalid("enabled must be a boolean"))?;
            {
                let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
                store
                    .set_bandwidth_window_enabled(&id, enabled)
                    .map_err(|e| e.to_dm_error())?;
            }
            manager.pump();
            Ok(json!({"id":id,"enabled":enabled}))
        }
        "bandwidth_window_delete" => {
            let id = req_str(p, "id")?;
            {
                let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
                store
                    .delete_bandwidth_window(&id)
                    .map_err(|e| e.to_dm_error())?;
            }
            manager.pump();
            Ok(json!({"id":id,"deleted":true}))
        }
        "schedule_list" => {
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let items = store.list_schedule_windows().map_err(|e| e.to_dm_error())?;
            Ok(json!({"items": items}))
        }
        "schedule_create" => {
            let start = p
                .get("start")
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| invalid("start must be a minute of week"))?;
            let duration = p
                .get("duration")
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
                .ok_or_else(|| invalid("duration must be a number of minutes"))?;
            let window = dm_core::schedule::WeeklyWindow::new(start, duration)
                .map_err(|e| invalid(e.to_string()))?;
            let queue_id = match p.get("queue_id") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.as_str()),
                _ => return Err(invalid("queue_id must be a string or null")),
            };
            let enabled = match p.get("enabled") {
                None => true,
                Some(v) => v
                    .as_bool()
                    .ok_or_else(|| invalid("enabled must be a boolean"))?,
            };
            let row = {
                let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
                store
                    .create_schedule_window(queue_id, window, enabled)
                    .map_err(|e| e.to_dm_error())?
            };
            manager.pump();
            Ok(json!(row))
        }
        "schedule_set_enabled" => {
            let id = req_str(p, "id")?;
            let enabled =
                opt_bool(p, "enabled").ok_or_else(|| invalid("enabled must be a boolean"))?;
            {
                let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
                store
                    .set_schedule_window_enabled(&id, enabled)
                    .map_err(|e| e.to_dm_error())?;
            }
            manager.pump();
            Ok(json!({"id": id, "enabled": enabled}))
        }
        "schedule_delete" => {
            let id = req_str(p, "id")?;
            {
                let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
                store
                    .delete_schedule_window(&id)
                    .map_err(|e| e.to_dm_error())?;
            }
            manager.pump();
            Ok(json!({"id": id, "deleted": true}))
        }
        "queue_create" => {
            let name = req_str(p, "name")?;
            if name.trim().is_empty() || name.len() > 128 {
                return Err(invalid("queue name must be 1..=128 characters"));
            }
            let parallel = strict_opt_i64(p, "parallel_limit")?.unwrap_or(0);
            if !(0..=64).contains(&parallel) {
                return Err(invalid("parallel_limit must be 0..=64 (0 = unlimited)"));
            }
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let row = store
                .create_queue(&name, parallel)
                .map_err(|e| e.to_dm_error())?;
            Ok(json!(row))
        }
        "queue_list" => {
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let items = store.list_queues().map_err(|e| e.to_dm_error())?;
            Ok(json!({"items": items}))
        }
        "queue_set_parallel" => {
            let id = req_str(p, "id")?;
            let limit = p
                .get("parallel_limit")
                .and_then(Value::as_i64)
                .filter(|n| (0..=64).contains(n))
                .ok_or_else(|| invalid("parallel_limit must be an integer in 0..=64"))?;
            {
                let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
                store
                    .set_queue_parallel(&id, limit)
                    .map_err(|e| e.to_dm_error())?;
            }
            manager.pump();
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let row = store
                .get_queue(&id)
                .map_err(|e| e.to_dm_error())?
                .ok_or_else(|| DmError::new("not_found", format!("queue not found: {id}")))?;
            Ok(json!(row))
        }
        "queue_set_speed_limit" => {
            let id = req_str(p, "id")?;
            let limit = p
                .get("speed_limit_bps")
                .and_then(Value::as_i64)
                .ok_or_else(|| invalid("speed_limit_bps must be an integer"))?;
            Ok(json!(manager.set_queue_speed_limit(&id, limit)?))
        }
        "queue_delete" => {
            let id = req_str(p, "id")?;
            manager.delete_queue(&id)?;
            Ok(json!({"deleted": true, "id": id}))
        }
        "category_create" => {
            let name = req_str(p, "name")?;
            if name.trim().is_empty() || name.len() > 128 {
                return Err(invalid("category name must be 1..=128 characters"));
            }
            if let Some(path) = strict_opt_str(p, "save_path")? {
                if path.len() > 4096 || path.chars().any(|c| c.is_control()) {
                    return Err(invalid("save_path is invalid"));
                }
            }
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let row = store
                .create_category(&name, opt_str(p, "save_path").as_deref())
                .map_err(|e| e.to_dm_error())?;
            Ok(json!(row))
        }
        // Inline edit of a category: absent fields keep their value;
        // `save_path: ""` clears the folder (back to the default
        // `<download folder>/<name>` subfolder).
        "category_update" => {
            let id = req_str(p, "id")?;
            let name = opt_str(p, "name");
            let save_path = match p.get("save_path") {
                Some(Value::String(s)) => Some(Some(s.as_str())),
                _ => None,
            };
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let row = store
                .update_category(&id, name.as_deref(), save_path)
                .map_err(|e| e.to_dm_error())?;
            Ok(json!(row))
        }
        "category_list" => {
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let items = store.list_categories().map_err(|e| e.to_dm_error())?;
            Ok(json!({"items": items}))
        }
        "category_delete" => {
            let id = req_str(p, "id")?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            store.delete_category(&id).map_err(|e| e.to_dm_error())?;
            Ok(json!({"deleted": true, "id": id}))
        }
        "rule_create" => {
            let name = req_str(p, "name")?;
            let pattern_type_raw = req_str(p, "pattern_type")?;
            let pattern_type = PatternType::parse(&pattern_type_raw)
                .ok_or_else(|| invalid(format!("unknown pattern_type: {pattern_type_raw}")))?;
            let pattern = req_str(p, "pattern")?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let row = store
                .create_rule(
                    &name,
                    pattern_type,
                    &pattern,
                    opt_str(p, "category_id").as_deref(),
                    opt_str(p, "queue_id").as_deref(),
                    opt_i64(p, "connections"),
                    opt_i64(p, "speed_limit_bps"),
                    opt_bool(p, "enabled").unwrap_or(true),
                )
                .map_err(|e| e.to_dm_error())?;
            Ok(json!(row))
        }
        "rule_list" => {
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let items = store.list_rules().map_err(|e| e.to_dm_error())?;
            Ok(json!({"items": items}))
        }
        "rule_delete" => {
            let id = req_str(p, "id")?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            store.delete_rule(&id).map_err(|e| e.to_dm_error())?;
            Ok(json!({"deleted": true, "id": id}))
        }
        "rule_set_enabled" => {
            let id = req_str(p, "id")?;
            let enabled =
                opt_bool(p, "enabled").ok_or_else(|| invalid("missing field: enabled"))?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            store
                .set_rule_enabled(&id, enabled)
                .map_err(|e| e.to_dm_error())?;
            Ok(json!({"id": id, "enabled": enabled}))
        }
        "site_upsert" => {
            let host = req_str(p, "host")?;
            if host.is_empty()
                || host.len() > 255
                || host
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace() || c == '/')
            {
                return Err(invalid("site host is invalid"));
            }
            for key in ["referer", "user_agent"] {
                if let Some(v) = strict_opt_str(p, key)? {
                    validate_header_value(key, &v)?;
                }
            }
            if let Some(n) = strict_opt_i64(p, "connections")? {
                if !(1..=32).contains(&n) {
                    return Err(invalid("connections must be 1..=32"));
                }
            }
            if let Some(n) = strict_opt_i64(p, "speed_limit_bps")? {
                if !(0..=1_000_000_000_000).contains(&n) {
                    return Err(invalid("speed_limit_bps out of range"));
                }
            }
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let row = store
                .upsert_site(
                    &host,
                    opt_str(p, "category_id").as_deref(),
                    opt_str(p, "queue_id").as_deref(),
                    opt_str(p, "referer").as_deref(),
                    opt_str(p, "user_agent").as_deref(),
                    opt_str(p, "proxy_id").as_deref(),
                    opt_i64(p, "connections"),
                    opt_i64(p, "speed_limit_bps"),
                )
                .map_err(|e| e.to_dm_error())?;
            Ok(json!(row))
        }
        "site_list" => {
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let items = store.list_sites().map_err(|e| e.to_dm_error())?;
            Ok(json!({"items": items}))
        }
        "site_delete" => {
            let host = req_str(p, "host")?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            store.delete_site(&host).map_err(|e| e.to_dm_error())?;
            Ok(json!({"deleted": true, "host": host}))
        }
        "proxy_create" => {
            let name = req_str(p, "name")?;
            let scheme = req_str(p, "scheme")?;
            if scheme != "http" && scheme != "socks5" {
                return Err(invalid(format!("unsupported proxy scheme: {scheme}")));
            }
            let host = req_str(p, "host")?;
            if host.is_empty()
                || host.len() > 255
                || host.chars().any(|c| c.is_control() || c.is_whitespace())
                || host.contains("://")
            {
                return Err(invalid("proxy host is invalid"));
            }
            for key in ["username", "password_ref"] {
                if let Some(v) = strict_opt_str(p, key)? {
                    validate_header_value(key, &v)?;
                }
            }
            let port = p
                .get("port")
                .and_then(Value::as_i64)
                .filter(|n| (1..=65535).contains(n))
                .ok_or_else(|| invalid("port must be an integer in 1..=65535"))?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let row = store
                .create_proxy(
                    &name,
                    &scheme,
                    &host,
                    port,
                    opt_str(p, "username").as_deref(),
                    opt_str(p, "password_ref").as_deref(),
                    opt_bool(p, "enabled").unwrap_or(true),
                )
                .map_err(|e| e.to_dm_error())?;
            Ok(json!(row))
        }
        "proxy_list" => {
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let items = store.list_proxies().map_err(|e| e.to_dm_error())?;
            Ok(json!({"items": items}))
        }
        "proxy_delete" => {
            let id = req_str(p, "id")?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            store.delete_proxy(&id).map_err(|e| e.to_dm_error())?;
            Ok(json!({"deleted": true, "id": id}))
        }
        "remote_status" => Ok(crate::remote_listener::status()),
        "remote_set" => {
            let enable = p
                .get("enabled")
                .and_then(Value::as_bool)
                .ok_or_else(|| invalid("missing or non-boolean field: enabled"))?;
            let store = manager.store();
            match crate::remote_listener::set_enabled(store, enable) {
                Ok(url) => Ok(json!({ "enabled": enable, "url": url })),
                Err(message) => Err(DmError::new("remote_unavailable", message)),
            }
        }
        // Desktop-only by allowlist construction: Extension/Cli
        // authorize() deny every command not explicitly listed, so a
        // loopback token or extension can never mint a pairing code
        // or revoke devices.
        "remote_pair_begin" => crate::remote_listener::begin_pairing()
            .map_err(|message| DmError::new("remote_unavailable", message)),
        "remote_revoke" => {
            let id = req_str(p, "id")?;
            Ok(crate::remote_listener::revoke_device(&id))
        }
        "lookup_source" => {
            // Exact stored-URL match across the full database (used by the
            // add dialog's duplicate prompt before anything is created).
            let url = req_str(p, "url")?;
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let items = store
                .list_downloads(&ListFilter {
                    search: Some(url.clone()),
                    limit: 0,
                    ..Default::default()
                })
                .map_err(|e| e.to_dm_error())?
                .into_iter()
                .filter(|r| r.url == url && (caller == Caller::Desktop || !r.private))
                .map(|r| json!(r))
                .collect::<Vec<_>>();
            Ok(json!({ "items": items }))
        }
        "history_search" => {
            let q = strict_opt_str(p, "q")?.unwrap_or_default();
            if q.len() > 512 {
                return Err(invalid("q is too long"));
            }
            let limit = strict_opt_i64(p, "limit")?.unwrap_or(50).clamp(1, 1000);
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let items = store
                .search_history(&q, limit)
                .map_err(|e| e.to_dm_error())?;
            Ok(json!({"items": items}))
        }
        // Absent or non-positive cutoff_unix clears everything; a positive
        // value (unix seconds) keeps only rows completed after it.
        "history_clear" => {
            let cutoff = opt_i64(p, "cutoff_unix").filter(|c| *c > 0);
            let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
            let removed = store.clear_history(cutoff).map_err(|e| e.to_dm_error())?;
            Ok(json!({ "ok": true, "removed": removed }))
        }
        "open_file" | "reveal_in_folder" | "media_probe" | "media_download"
        | "components_status" | "components_update" => Err(unsupported_command(cmd)),
        _ if cmd.starts_with("schedule_") => Err(unsupported_command(cmd)),
        _ => Err(DmError::new(
            "unknown_command",
            format!("unknown command: {cmd}"),
        )),
    }
}

/// When the request carries no explicit `private` field, desktop
/// adds inherit the `ui_private_mode` setting. Extension/CLI adds
/// never inherit it (their allowlists also reject the field).
fn apply_private_default(
    manager: &DownloadManager,
    caller: Caller,
    p: &Value,
    params: &mut AddParams,
) {
    if caller == Caller::Desktop && p.get("private").is_none() {
        let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
        params.private = matches!(
            store
                .get_setting("ui_private_mode")
                .ok()
                .flatten()
                .as_deref(),
            Some("1")
        );
    }
}

// ---- checksum -----------------------------------------------------------

/// Normalises an expected checksum to `sha256:<64 lowercase hex>`.
/// Accepts the prefixed form or a bare 64-char hex digest.
fn normalize_checksum(raw: &str) -> Result<String, DmError> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed);
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid(
            "expected checksum must be sha256:<64 hex> or a bare 64-char hex digest",
        ));
    }
    Ok(format!("sha256:{}", hex.to_ascii_lowercase()))
}

fn checksum_payload(id: &str, actual: Option<String>, expected: Option<String>) -> Value {
    let matched = match (&actual, &expected) {
        (Some(a), Some(e)) => json!(a == e),
        _ => Value::Null,
    };
    json!({
        "id": id,
        "algorithm": "sha256",
        "actual": actual,
        "expected": expected,
        "match": matched,
    })
}

/// `checksum_verify {id, expected?}`: SHA-256 of the completed file,
/// stored as `checksum_actual` (`sha256:<hex>`). A provided
/// `expected` is validated, stored, and compared; without one the
/// previously stored expectation (if any) is compared.
fn checksum_verify(manager: &DownloadManager, p: &Value) -> Result<Value, DmError> {
    use sha2::Digest as _;
    let id = req_str(p, "id")?;
    let provided = match p.get("expected") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(normalize_checksum(raw)?),
        _ => return Err(invalid("expected must be a string")),
    };
    let row = manager.get_row(&id)?;
    if row.state != DownloadState::Completed {
        return Err(DmError::new(
            "invalid_transition",
            format!(
                "checksum can only be verified for a completed download (state: {})",
                row.state.as_str()
            ),
        ));
    }
    let filename = row
        .filename
        .clone()
        .filter(|n| !n.is_empty())
        .ok_or_else(|| invalid("download has no filename"))?;
    crate::manager::validate_filename_component(&filename)?;
    let path = Path::new(&row.save_path).join(&filename);
    let mut file = std::fs::File::open(&path).map_err(|_| {
        DmError::new(
            "not_found",
            format!("downloaded file not found: {filename}"),
        )
    })?;
    let mut hasher = sha2::Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| DmError::new("io_error", format!("could not read file: {e}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let actual = format!(
        "sha256:{}",
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let expected = {
        let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(expected) = &provided {
            store
                .set_checksum_expected(&id, Some(expected))
                .map_err(|e| e.to_dm_error())?;
        }
        store
            .set_checksum_actual(&id, Some(&actual))
            .map_err(|e| e.to_dm_error())?;
        provided.or_else(|| row.checksum_expected.clone())
    };
    let mut payload = checksum_payload(&id, Some(actual), expected);
    payload["filename"] = json!(filename);
    Ok(payload)
}

/// `download_set_checksum {id, expected|null}`: set/clear the stored
/// expectation without hashing. Returns the same shape as verify,
/// with `actual`/`match` reflecting any previously computed hash.
fn download_set_checksum(manager: &DownloadManager, p: &Value) -> Result<Value, DmError> {
    let id = req_str(p, "id")?;
    let expected = match p.get("expected") {
        Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(normalize_checksum(raw)?),
        Some(_) => return Err(invalid("expected must be a string or null")),
        None => return Err(invalid("missing field: expected (string or null)")),
    };
    let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
    let row = store
        .get_download(&id)
        .map_err(|e| e.to_dm_error())?
        .ok_or_else(|| DmError::new("not_found", format!("download not found: {id}")))?;
    store
        .set_checksum_expected(&id, expected.as_deref())
        .map_err(|e| e.to_dm_error())?;
    Ok(checksum_payload(&id, row.checksum_actual, expected))
}

// ---- site grab ------------------------------------------------------------

static SITE_GRAB_IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const SITE_GRAB_MAX_BYTES: usize = 2 * 1024 * 1024;
const SITE_GRAB_MAX_ITEMS: usize = 200;

/// `site_grab {url}`: fetch one HTML page (configured proxy,
/// private-host guard on the URL and every redirect target the
/// client lands on, 2 MiB read cap, probe-client 30 s timeout),
/// extract href/src links, absolutize + dedupe + classify.
/// No JavaScript execution; a `<base href>` is honoured.
fn site_grab(manager: &DownloadManager, p: &Value) -> Result<Value, DmError> {
    let _guard = acquire_concurrency(&SITE_GRAB_IN_FLIGHT, 2, "site grab")?;
    let url = req_str(p, "url")?;
    if url.len() > 16_384 {
        return Err(invalid("url is too long"));
    }
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(DmError::new(
            "unsupported_scheme",
            "site_grab supports http/https only",
        ));
    }
    check_not_private_host(&url)?;
    let proxy = {
        let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
        crate::configured_proxy(&store)
            .map_err(|e| DmError::new("invalid_proxy", format!("invalid proxy setting: {e}")))?
    };
    let client =
        probe_client_with_proxy_guarded(proxy.as_deref(), true).map_err(|e| e.to_dm_error())?;
    // Known file hosts (MediaFire, Drive, Dropbox, GoFile, ...):
    // resolve the share link to direct file(s). Scraping the share
    // page only ever yielded navigation links / HTML.
    if let Ok(parsed) = url::Url::parse(&url) {
        if let Some(resolved) = crate::site_grab_hosts::resolve_host_link(&client, &parsed) {
            let files = resolved?;
            return Ok(json!({
                "url": url,
                "count": files.len(),
                "host": files.first().map(|f| f.host),
                "items": files.iter().map(resolved_item_json).collect::<Vec<_>>(),
            }));
        }
    }
    let mut resp = send_following_redirects(
        &client,
        reqwest::Method::GET,
        &url,
        &[("Accept".into(), "text/html,application/xhtml+xml".into())],
        &[],
        true,
    )
    .and_then(|r| {
        r.error_for_status()
            .map_err(|e| dm_engine::EngineError::Probe(e.without_url().to_string()))
    })
    .map_err(|e| DmError::new("fetch_failed", format!("could not fetch page: {e}")))?;
    let final_url = resp.url().as_str().to_owned();
    check_not_private_host(&final_url)?;
    if let Some(ct) = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
    {
        let ct = ct.to_ascii_lowercase();
        if !(ct.starts_with("text/") || ct.contains("html") || ct.contains("xml")) {
            return Err(invalid(format!("not an HTML page (content-type: {ct})")));
        }
    }
    let mut body = Vec::new();
    resp.by_ref()
        .take(SITE_GRAB_MAX_BYTES as u64)
        .read_to_end(&mut body)
        .map_err(|e| DmError::new("fetch_failed", format!("could not read page: {e}")))?;
    let html = String::from_utf8_lossy(&body);
    // Generic page: downloadable a[href] file links first (the old
    // all-links scrape buried them in navigation). Only when a page
    // has no file links at all do we fall back to listing every link.
    if let Ok(page) = url::Url::parse(&final_url) {
        let files = dm_grabber::resolvers::generic_file_links(&html, &page);
        if !files.is_empty() {
            return Ok(json!({
                "url": final_url,
                "count": files.len(),
                "items": files.iter().map(resolved_item_json).collect::<Vec<_>>(),
            }));
        }
    }
    let items = parse_site_links(&html, &final_url);
    Ok(json!({
        "url": final_url,
        "count": items.len(),
        "items": items
            .into_iter()
            .map(|(url, kind, ext, name)| json!({
                "url": url, "kind": kind, "ext": ext, "name": name,
                "size": Value::Null, "host": Value::Null, "headers": json!({}),
            }))
            .collect::<Vec<_>>(),
    }))
}

/// One resolved file as a site_grab item. `headers` carries what
/// the direct URL needs (e.g. GoFile's accountToken cookie); the UI
/// passes it (and `name` as filename) to add_download.
fn resolved_item_json(f: &dm_grabber::resolvers::ResolvedFile) -> Value {
    let name = f.name.clone().unwrap_or_else(|| {
        url::Url::parse(&f.url)
            .ok()
            .and_then(|u| {
                u.path_segments()
                    .and_then(|seg| seg.filter(|s| !s.is_empty()).next_back().map(str::to_owned))
            })
            .map(|seg| percent_decode(&seg))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| f.host.to_owned())
    });
    let ext = name
        .rsplit_once('.')
        .filter(|(stem, ext)| {
            !stem.is_empty() && ext.len() <= 10 && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default();
    let headers: serde_json::Map<String, Value> = f
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    json!({
        "url": f.url,
        "kind": classify_ext(&ext),
        "ext": ext,
        "name": name,
        "size": f.size,
        "host": f.host,
        "headers": headers,
    })
}

fn classify_ext(ext: &str) -> &'static str {
    match ext {
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "wmv" | "flv" | "ts" | "m3u8" | "mpd" => {
            "media"
        }
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" | "avif" | "bmp" | "ico" | "tiff" => {
            "image"
        }
        "mp3" | "flac" | "wav" | "ogg" | "oga" | "m4a" | "opus" | "aac" | "wma" => "audio",
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "iso" => "archive",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "csv" | "epub"
        | "exe" | "msi" | "dmg" | "pkg" | "apk" | "deb" | "rpm" | "bin" | "torrent" => "file",
        _ => "other",
    }
}

fn decode_entities(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(idx) = rest.find('&') {
        out.push_str(&rest[..idx]);
        let tail = &rest[idx..];
        let Some(semi) = tail.find(';').filter(|n| *n <= 10) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let entity = &tail[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "lt" => Some('<'),
            "gt" => Some('>'),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|h| u32::from_str_radix(h, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse::<u32>().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(n) = u8::from_str_radix(&raw[i + 1..i + 3], 16) {
                out.push(n);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Extracts raw href/src attribute values (simple scanner, no DOM):
/// quoted, single-quoted and unquoted forms, case-insensitive.
fn extract_link_attrs(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let attr_len = if lower[i..].starts_with("href") {
            4
        } else if lower[i..].starts_with("src") {
            3
        } else {
            i += 1;
            continue;
        };
        // Attribute name must follow whitespace (not e.g. data-href,
        // xlink:href is preceded by ':' and skipped by this rule).
        if i == 0 || !bytes[i - 1].is_ascii_whitespace() {
            i += attr_len;
            continue;
        }
        let mut j = i + attr_len;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= bytes.len() || bytes[j] != b'=' {
            i += attr_len;
            continue;
        }
        j += 1;
        while j < bytes.len() && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j >= bytes.len() {
            break;
        }
        let (value, next) = match bytes[j] {
            b'"' | b'\'' => {
                let quote = bytes[j];
                let start = j + 1;
                let mut end = start;
                while end < bytes.len() && bytes[end] != quote {
                    end += 1;
                }
                (&html[start..end], (end + 1).min(bytes.len()))
            }
            _ => {
                let start = j;
                let mut end = start;
                while end < bytes.len() && !bytes[end].is_ascii_whitespace() && bytes[end] != b'>' {
                    end += 1;
                }
                (&html[start..end], end)
            }
        };
        if !value.is_empty() && value.len() <= 8192 {
            out.push(decode_entities(value.trim()));
        }
        i = next.max(i + attr_len);
    }
    out
}

/// Pure link extraction/classification for `site_grab`:
/// (url, kind, ext, name), absolutized against `page_url`
/// (honouring `<base href>`), deduped, capped at 200.
fn parse_site_links(html: &str, page_url: &str) -> Vec<(String, &'static str, String, String)> {
    let Ok(page) = url::Url::parse(page_url) else {
        return Vec::new();
    };
    // <base href> applies document-wide (first one wins).
    let lower = html.to_ascii_lowercase();
    let base = lower
        .find("<base")
        .and_then(|start| {
            let tag_end = lower[start..].find('>').map(|n| start + n)?;
            extract_link_attrs(&html[start..tag_end]).into_iter().next()
        })
        .and_then(|href| page.join(&href).ok())
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .unwrap_or_else(|| page.clone());
    // The <base> href itself is not a downloadable link.
    let html_owned;
    let html = match lower.find("<base") {
        Some(start) => match lower[start..].find('>') {
            Some(end) => {
                html_owned = format!("{}{}", &html[..start], &html[start + end + 1..]);
                &html_owned
            }
            None => html,
        },
        None => html,
    };
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    for raw in extract_link_attrs(html) {
        let raw_lower = raw.to_ascii_lowercase();
        if raw.starts_with('#')
            || ["javascript:", "data:", "mailto:", "tel:", "blob:", "about:"]
                .iter()
                .any(|scheme| raw_lower.starts_with(scheme))
        {
            continue;
        }
        let Ok(mut target) = base.join(&raw) else {
            continue;
        };
        if !matches!(target.scheme(), "http" | "https") || target.host().is_none() {
            continue;
        }
        target.set_fragment(None);
        if !seen.insert(target.as_str().to_owned()) {
            continue;
        }
        let segment = target
            .path_segments()
            .and_then(|mut seg| seg.next_back())
            .unwrap_or("")
            .to_owned();
        let name = if segment.is_empty() {
            target.host_str().unwrap_or("").to_owned()
        } else {
            percent_decode(&segment)
        };
        let ext = segment
            .rsplit_once('.')
            .filter(|(stem, ext)| {
                !stem.is_empty()
                    && !ext.is_empty()
                    && ext.len() <= 10
                    && ext.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .unwrap_or_default();
        let kind = classify_ext(&ext);
        items.push((target.to_string(), kind, ext, name));
        if items.len() >= SITE_GRAB_MAX_ITEMS {
            break;
        }
    }
    items
}

fn parse_add_params(p: &Value) -> Result<AddParams, DmError> {
    if !p.is_object() {
        return Err(invalid("payload must be an object"));
    }
    let url = strict_opt_str(p, "url")?.unwrap_or_default();
    if url.len() > 65_536 {
        return Err(invalid("url is too long"));
    }
    let save_path = strict_opt_str(p, "save_path")?;
    if let Some(path) = &save_path {
        if path.is_empty() || path.len() > 4096 || path.chars().any(|c| c.is_control()) {
            return Err(invalid("save_path must be a non-empty folder path"));
        }
    }
    let filename = strict_opt_str(p, "filename")?;
    if let Some(name) = &filename {
        if !name.is_empty() {
            crate::manager::validate_filename_component(name)?;
        }
    }
    let filename = filename.filter(|n| !n.is_empty());
    for key in ["category_id", "queue_id"] {
        if let Some(id) = strict_opt_str(p, key)? {
            if id.is_empty()
                || id.len() > 128
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                return Err(invalid(format!("{key} is not a valid id")));
            }
        }
    }
    let connections = strict_opt_i64(p, "connections")?;
    if let Some(n) = connections {
        if !(1..=32).contains(&n) {
            return Err(invalid("connections must be an integer in 1..=32"));
        }
    }
    let speed_limit_bps = strict_opt_i64(p, "speed_limit_bps")?;
    if let Some(n) = speed_limit_bps {
        if !(0..=1_000_000_000_000).contains(&n) {
            return Err(invalid(
                "speed_limit_bps must be an integer in 0..=1000000000000",
            ));
        }
    }
    let priority = strict_opt_i64(p, "priority")?;
    if let Some(n) = priority {
        if !(-100_000..=100_000).contains(&n) {
            return Err(invalid("priority must be an integer in -100000..=100000"));
        }
    }
    let referer = strict_opt_str(p, "referer")?;
    if let Some(r) = &referer {
        validate_header_value("referer", r)?;
    }
    Ok(AddParams {
        url,
        save_path,
        filename,
        category_id: strict_opt_str(p, "category_id")?,
        queue_id: strict_opt_str(p, "queue_id")?,
        connections,
        speed_limit_bps,
        priority,
        torrent_file_priorities: match p.get("torrent_file_priorities") {
            None | Some(Value::Null) => None,
            Some(value) => Some(serde_json::from_value(value.clone()).map_err(|_| {
                invalid("torrent_file_priorities must be an array of skip, normal, or high")
            })?),
        },
        torrent_limits: match p.get("torrent_limits") {
            None | Some(Value::Null) => None,
            Some(value) => Some(serde_json::from_value(value.clone()).map_err(|_| {
                invalid("torrent_limits must contain unsigned download_bps and upload_bps")
            })?),
        },
        torrent_sequential: strict_opt_bool(p, "torrent_sequential")?.unwrap_or(false),
        torrent_start_paused: strict_opt_bool(p, "torrent_start_paused")?.unwrap_or(false),
        referer,
        headers: parse_headers(p)?,
        private: strict_opt_bool(p, "private")?.unwrap_or(false),
    })
}

/// Parses an optional `headers` object (string values only, max 32
/// entries). Range/If-Range are engine-managed and dropped silently.
fn parse_headers(p: &Value) -> Result<Option<Vec<(String, String)>>, DmError> {
    let Some(value) = p.get("headers") else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let Some(obj) = value.as_object() else {
        return Err(invalid("headers must be an object of strings"));
    };
    if obj.len() > 32 {
        return Err(invalid("too many headers (max 32)"));
    }
    // Framing/host headers are engine-managed; forwarding them invites
    // request smuggling / desync between probe and engine (A18).
    const DENIED: &[&str] = &[
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "keep-alive",
        "proxy-connection",
        "te",
        "trailer",
        "upgrade",
        "expect",
    ];
    let mut out: Vec<(String, String)> = Vec::new();
    let mut total = 0usize;
    for (name, value) in obj {
        let Some(value) = value.as_str() else {
            return Err(invalid(format!("header {name} must be a string")));
        };
        if !valid_header_name(name) {
            return Err(invalid(format!("invalid header name: {name}")));
        }
        let lower = name.to_ascii_lowercase();
        if lower == "range" || lower == "if-range" {
            continue; // engine-managed, dropped silently
        }
        if DENIED.contains(&lower.as_str()) {
            return Err(invalid(format!("header not allowed: {name}")));
        }
        if out.iter().any(|(k, _)| k.eq_ignore_ascii_case(name)) {
            return Err(invalid(format!("duplicate header: {name}")));
        }
        validate_header_value(name, value)?;
        total += name.len() + value.len();
        if total > 65_536 {
            return Err(invalid("headers are too large in total"));
        }
        out.push((name.clone(), value.to_owned()));
    }
    Ok(if out.is_empty() { None } else { Some(out) })
}

/// A18: no CTL (incl. CR/LF) or DEL in a header value; bounded length.
fn validate_header_value(name: &str, value: &str) -> Result<(), DmError> {
    if value.len() > 16_384 || value.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f) {
        return Err(invalid(format!("invalid header value for {name}")));
    }
    Ok(())
}

/// RFC 9110 token characters only.
fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn settings_payload(manager: &DownloadManager) -> Result<Value, DmError> {
    // A24: one corrupt stored value must not brick the whole payload;
    // each key falls back to its default independently.
    let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
    let read = |key: &str| store.get_setting(key).ok().flatten();
    let nonnegative = |key: &str, default: u64, max: u64| -> u64 {
        read(key)
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|n| *n <= max)
            .unwrap_or(default)
    };
    let auto_resume = match read("auto_resume").as_deref() {
        Some("0") => false,
        Some(v) if v.eq_ignore_ascii_case("false") => false,
        _ => true,
    };
    let dht = read("torrent_dht_enabled").as_deref() != Some("0");
    let mut connections = nonnegative("default_connections", 4, 32);
    if connections == 0 {
        connections = 4;
    }
    let on_complete = match read("on_complete").as_deref() {
        Some("notify") => "notify",
        _ => "none",
    };
    Ok(json!({
        "auto_resume": auto_resume,
        "max_parallel": nonnegative("max_parallel", 4, 64),
        "default_connections": connections,
        "torrent_listen_port": nonnegative("torrent_listen_port", 0, u16::MAX as u64),
        "torrent_dht_enabled": dht,
        "global_speed_limit_bps": nonnegative("global_speed_limit_bps", 0, 1_000_000_000_000),
        "media_speed_limit_bps": nonnegative("media_speed_limit_bps", 0, 1_000_000_000_000),
        "ui_private_mode": matches!(read("ui_private_mode").as_deref(), Some("1")),
        "default_save_path": crate::normalize_save_path(read("default_save_path"))
            .unwrap_or_else(crate::default_download_dir),
        "on_complete": on_complete,
        "auto_extract": matches!(read("auto_extract").as_deref(), Some("1")),
        "history_retention_days": read("history_retention_days")
            .and_then(|s| s.parse::<i64>().ok())
            .filter(|n| (0..=36_500).contains(n))
            .unwrap_or(0),
        "ui_language": read("ui_language").unwrap_or_default(),
        // Managed-component (yt-dlp/deno/ffmpeg) background
        // auto-update opt-out; default on (existing behaviour),
        // manual install/check always remain available.
        "components_auto_update": read("components_auto_update").as_deref() != Some("0"),
        // Validated at save time; a corrupt stored value reads as
        // off here but fails closed at dispatch (configured_proxy).
        "proxy_url": dm_core::proxy::proxy_setting(read("proxy_url").as_deref())
            .ok()
            .flatten()
            .map(|p| p.url)
            .unwrap_or_default(),
    }))
}

fn apply_settings(
    manager: &DownloadManager,
    values: &serde_json::Map<String, Value>,
) -> Result<(), DmError> {
    // A24: validate every key first; only then write, so a mixed
    // valid/invalid map changes nothing.
    let mut writes: Vec<(&'static str, String)> = Vec::new();
    for (key, value) in values {
        match key.as_str() {
            "auto_resume" => {
                let b = value
                    .as_bool()
                    .ok_or_else(|| invalid("auto_resume must be a boolean"))?;
                writes.push(("auto_resume", if b { "1".into() } else { "0".into() }));
            }
            "max_parallel" => {
                let n = value
                    .as_i64()
                    .filter(|n| (0..=64).contains(n))
                    .ok_or_else(|| {
                        invalid("max_parallel must be an integer in 0..=64 (0 = unlimited)")
                    })?;
                writes.push(("max_parallel", n.to_string()));
            }
            "global_speed_limit_bps" => {
                let n = value
                    .as_u64()
                    .filter(|n| *n <= 1_000_000_000_000)
                    .ok_or_else(|| {
                        invalid("global_speed_limit_bps must be an integer in 0..=1000000000000")
                    })?;
                writes.push(("global_speed_limit_bps", n.to_string()));
            }
            "media_speed_limit_bps" => {
                let n = value
                    .as_u64()
                    .filter(|n| *n <= 1_000_000_000_000)
                    .ok_or_else(|| {
                        invalid("media_speed_limit_bps must be an integer in 0..=1000000000000")
                    })?;
                writes.push(("media_speed_limit_bps", n.to_string()));
            }
            "ui_private_mode" => {
                let b = value
                    .as_bool()
                    .ok_or_else(|| invalid("ui_private_mode must be a boolean"))?;
                writes.push(("ui_private_mode", if b { "1".into() } else { "0".into() }));
            }
            "torrent_listen_port" => {
                let n = value
                    .as_u64()
                    .filter(|n| *n <= 65535)
                    .ok_or_else(|| invalid("torrent_listen_port must be 0..=65535"))?;
                writes.push(("torrent_listen_port", n.to_string()));
            }
            "torrent_dht_enabled" => {
                let enabled = value
                    .as_bool()
                    .ok_or_else(|| invalid("torrent_dht_enabled must be boolean"))?;
                writes.push((
                    "torrent_dht_enabled",
                    if enabled { "1".into() } else { "0".into() },
                ));
            }
            "default_connections" => {
                let n = value
                    .as_i64()
                    .filter(|n| (1..=32).contains(n))
                    .ok_or_else(|| invalid("default_connections must be 1..=32"))?;
                writes.push(("default_connections", n.to_string()));
            }
            "default_save_path" => {
                let s = value
                    .as_str()
                    .ok_or_else(|| invalid("default_save_path must be a string"))?;
                let t = s.trim();
                if t.is_empty() || t == "." || t.len() > 4096 || t.chars().any(|c| c.is_control()) {
                    return Err(invalid(
                        "default_save_path must be a folder path (not '.' or empty)",
                    ));
                }
                writes.push(("default_save_path", t.to_owned()));
            }
            "on_complete" => {
                let s = value
                    .as_str()
                    .ok_or_else(|| invalid("on_complete must be a string"))?;
                if s != "none" && s != "notify" {
                    return Err(invalid("on_complete must be \"none\" or \"notify\""));
                }
                writes.push(("on_complete", s.to_owned()));
            }
            "auto_extract" => {
                let b = value
                    .as_bool()
                    .ok_or_else(|| invalid("auto_extract must be a boolean"))?;
                writes.push(("auto_extract", if b { "1".into() } else { "0".into() }));
            }
            "components_auto_update" => {
                let b = value
                    .as_bool()
                    .ok_or_else(|| invalid("components_auto_update must be a boolean"))?;
                writes.push((
                    "components_auto_update",
                    if b { "1".into() } else { "0".into() },
                ));
            }
            "history_retention_days" => {
                let n = value
                    .as_i64()
                    .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()))
                    .filter(|n| (0..=36_500).contains(n))
                    .ok_or_else(|| {
                        invalid("history_retention_days must be an integer in 0..=36500 (0 = keep forever)")
                    })?;
                writes.push(("history_retention_days", n.to_string()));
            }
            "proxy_url" => {
                let s = value
                    .as_str()
                    .ok_or_else(|| invalid("proxy_url must be a string"))?;
                // Empty = off. Anything else must validate now, so a
                // typo can never silently mean "direct connection".
                let normalized = dm_core::proxy::proxy_setting(Some(s))
                    .map_err(|e| invalid(format!("proxy_url: {e}")))?
                    .map(|p| p.url)
                    .unwrap_or_default();
                writes.push(("proxy_url", normalized));
            }
            "ui_language" => {
                let s = value
                    .as_str()
                    .filter(|s| {
                        s.len() <= 35 && s.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-')
                    })
                    .ok_or_else(|| invalid("ui_language must be a language tag"))?;
                writes.push(("ui_language", s.to_owned()));
            }
            other => {
                return Err(invalid(format!("unknown setting: {other}"))
                    .with_hint("supported: auto_resume, max_parallel, global_speed_limit_bps, media_speed_limit_bps, ui_private_mode, default_connections, default_save_path, on_complete, auto_extract, history_retention_days, torrent_listen_port, torrent_dht_enabled, ui_language, proxy_url, components_auto_update"));
            }
        }
    }
    {
        let store = manager.store().lock().unwrap_or_else(|e| e.into_inner());
        for (key, value) in &writes {
            store.set_setting(key, value).map_err(|e| e.to_dm_error())?;
        }
    }
    manager.pump();
    Ok(())
}

// DmError builder convenience (hint is a pub field).
trait WithHint {
    fn with_hint(self, hint: &str) -> DmError;
}

impl WithHint for DmError {
    fn with_hint(mut self, hint: &str) -> DmError {
        self.hint = Some(hint.to_owned());
        self
    }
}

// ---- caller capability model (A01) ------------------------------------
//
// Three callers share the dispatch table but not authority:
// - `Desktop`: in-process Tauri IPC only (`dispatch_command`). Full.
// - `Extension`: browser extension via dm-nmhost. Only the commands
//   extensions/src actually sends (verified: hello/ping/open_app are
//   answered by the host itself; the rest are add_download, add_batch,
//   list, get_settings, media_supported, media_probe, probe_url,
//   repair), with field-level constraints (no save_path, no media
//   cookie/proxy/output fields, preset-only media).
// - `Cli`: loopback token holders (dm-cli + REST). The documented CLI
//   subset only; a token is no longer full admin.
// HTTP can never claim Desktop (see `caller_from_headers`).

/// Who is invoking a command; determines the capability allowlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// Tauri IPC inside the desktop app process. Full authority.
    Desktop,
    /// Browser extension relayed by dm-nmhost.
    Extension,
    /// Loopback token client (dm-cli / REST).
    Cli,
    /// Auxiliary Tauri windows (tray popup, add dialog). These run
    /// web content that is not the main window; they get only the
    /// commands their UI needs, never full Desktop authority
    /// (no private rows, no proxy credentials, no arbitrary
    /// save_path, no settings writes).
    Auxiliary,
}

fn forbidden(cmd: &str) -> DmError {
    DmError::new(
        "forbidden",
        format!("command not available to this caller: {cmd}"),
    )
}

fn keys_subset(p: &Value, allowed: &[&str], cmd: &str) -> Result<(), DmError> {
    let obj = p
        .as_object()
        .ok_or_else(|| invalid("payload must be an object"))?;
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(DmError::new(
                "forbidden",
                format!("field not available to this caller: {cmd}.{key}"),
            ));
        }
    }
    Ok(())
}

fn check_url_field(p: &Value, key: &str, max: usize) -> Result<(), DmError> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(u)) if !u.is_empty() && u.len() <= max => Ok(()),
        _ => Err(invalid(format!("{key} must be a non-empty string"))),
    }
}

fn check_http_url(p: &Value, key: &str) -> Result<(), DmError> {
    check_url_field(p, key, 16_384)?;
    if let Some(u) = p.get(key).and_then(Value::as_str) {
        let lower = u.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            return Err(DmError::new(
                "unsupported_scheme",
                format!("{key} must be an http/https URL"),
            ));
        }
        check_not_private_host(u)?;
    }
    Ok(())
}

/// A05 (partial): the extension may not silently fetch loopback /
/// private / link-local / metadata destinations, especially with
/// forwarded cookies. Literal-IP and localhost forms are blocked
/// here; DNS names that resolve privately and redirect-to-private
/// need engine-level pinned resolution (other area). Desktop-typed
/// LAN URLs remain allowed (Desktop caller skips authorize()).
pub(crate) fn check_not_private_host(url: &str) -> Result<(), DmError> {
    let parsed = url::Url::parse(url).map_err(|_| invalid("url is not a valid URL"))?;
    let Some(host) = parsed.host_str() else {
        return Err(invalid("url has no host"));
    };
    let host_lower = host.to_ascii_lowercase();
    let blocked_name = host_lower == "localhost"
        || !host_lower.contains('.')
        || [
            ".localhost",
            ".local",
            ".internal",
            ".intranet",
            ".corp",
            ".home",
            ".lan",
            ".home.arpa",
        ]
        .iter()
        .any(|suffix| host_lower.ends_with(suffix));
    let blocked_ip = host
        .trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| match ip {
            std::net::IpAddr::V4(v4) => {
                let o = v4.octets();
                v4.is_private()
                    || v4.is_loopback()
                    || v4.is_link_local()
                    || v4.is_multicast()
                    || v4.is_broadcast()
                    || v4.is_unspecified()
                    || v4.is_documentation()
                    || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT
                    || (o[0] == 192 && o[1] == 0) // 192.0.0.0/24 + TEST-NET-1-ish
                    || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmarking
                    || o[0] >= 240
            }
            std::net::IpAddr::V6(v6) => {
                let seg = v6.segments();
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || (seg[0] & 0xfe00) == 0xfc00 // unique local
                    || (seg[0] & 0xffc0) == 0xfe80 // link local
                    || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation
                    || v6
                        .to_ipv4_mapped()
                        .is_some_and(|v4| v4.is_private() || v4.is_loopback() || v4.is_link_local())
            }
        });
    if blocked_name || blocked_ip {
        return Err(DmError::new(
            "forbidden",
            "extension downloads to local/private network addresses are not allowed",
        )
        .with_hint("add this link from the Getrix desktop app instead"));
    }
    // Embedded credentials in extension URLs are a phishing/SSRF smell.
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(invalid("url must not contain embedded credentials"));
    }
    Ok(())
}

fn authorize(caller: Caller, cmd: &str, p: &Value) -> Result<(), DmError> {
    match caller {
        Caller::Desktop => Ok(()),
        Caller::Extension => {
            match cmd {
                "add_download" => {
                    // A03: no save_path/category/queue/connections/
                    // torrent fields — default folder + inferred
                    // category only. Filename must be one component.
                    keys_subset(p, &["url", "filename", "referer", "headers"], cmd)?;
                    check_url_field(p, "url", 65_536)?;
                    if let Some(u) = p.get("url").and_then(Value::as_str) {
                        let lower = u.to_ascii_lowercase();
                        if lower.starts_with("http://")
                            || lower.starts_with("https://")
                            || lower.starts_with("ftp://")
                        {
                            check_not_private_host(u)?;
                        }
                    }
                    if let Some(name) = p.get("filename") {
                        if !name.is_null() {
                            let name = name
                                .as_str()
                                .ok_or_else(|| invalid("filename must be a string"))?;
                            crate::manager::validate_filename_component(name)?;
                        }
                    }
                }
                "add_batch" => {
                    keys_subset(p, &["urls", "filename", "referer", "headers"], cmd)?;
                    let urls = p
                        .get("urls")
                        .and_then(Value::as_array)
                        .ok_or_else(|| invalid("urls must be an array"))?;
                    if urls.is_empty() || urls.len() > MAX_BATCH_URLS {
                        return Err(invalid(format!(
                            "urls must contain 1..={MAX_BATCH_URLS} entries"
                        )));
                    }
                    for u in urls {
                        match u.as_str() {
                            Some(u) if !u.is_empty() && u.len() <= 16_384 => {
                                let lower = u.to_ascii_lowercase();
                                if lower.starts_with("http://")
                                    || lower.starts_with("https://")
                                    || lower.starts_with("ftp://")
                                {
                                    check_not_private_host(u)?;
                                }
                            }
                            _ => return Err(invalid("every url must be a non-empty string")),
                        }
                    }
                    if let Some(name) = p.get("filename").and_then(Value::as_str) {
                        crate::manager::validate_filename_component(name)?;
                    }
                }
                "list" => {
                    keys_subset(p, &["state", "limit", "offset"], cmd)?;
                    if let Some(limit) = p.get("limit") {
                        match limit.as_i64() {
                            Some(n) if (1..=500).contains(&n) => {}
                            _ => return Err(invalid("limit must be an integer in 1..=500")),
                        }
                    }
                    if let Some(offset) = p.get("offset") {
                        match offset.as_i64() {
                            Some(n) if (0..=1_000_000).contains(&n) => {}
                            _ => return Err(invalid("offset must be an integer in 0..=1000000")),
                        }
                    }
                }
                "get_settings" | "repair" => keys_subset(p, &[], cmd)?,
                "media_supported" => {
                    keys_subset(p, &["url", "live"], cmd)?;
                    check_http_url(p, "url")?;
                    if let Some(live) = p.get("live") {
                        if !live.is_boolean() {
                            return Err(invalid("live must be a boolean"));
                        }
                    }
                }
                "media_probe" => {
                    // A07: preset-only; no cookie_header/cookies_file/
                    // cookies_mode/browser/proxy/output_dir/format ids.
                    // Sole exception: `browser_cookies` is a bare browser
                    // NAME (enum below), sent only when the user enabled
                    // "Send cookies" in the extension; the app uses it
                    // for yt-dlp --cookies-from-browser as a local,
                    // last-resort YouTube bot-check fallback. No cookie
                    // values cross this boundary.
                    keys_subset(p, &["url", "preset", "open_picker", "browser_cookies"], cmd)?;
                    if let Some(browser) = p.get("browser_cookies") {
                        match browser.as_str() {
                            Some(
                                "brave" | "chrome" | "chromium" | "edge" | "firefox" | "opera"
                                | "vivaldi",
                            ) => {}
                            _ => return Err(invalid("unknown browser_cookies")),
                        }
                    }
                    check_http_url(p, "url")?;
                    if let Some(preset) = p.get("preset") {
                        match preset.as_str() {
                            Some(
                                "best" | "1080p" | "720p" | "audio" | "mp3" | "m4a" | "opus"
                                | "more",
                            ) => {}
                            _ => return Err(invalid("unknown media preset")),
                        }
                    }
                    if let Some(open) = p.get("open_picker") {
                        if !open.is_boolean() {
                            return Err(invalid("open_picker must be a boolean"));
                        }
                    }
                }
                "probe_url" => {
                    keys_subset(p, &["url"], cmd)?;
                    check_http_url(p, "url")?;
                }
                // Answered by dm-nmhost itself; never forwarded. Listed
                // so the allowlist is the complete extension surface.
                "hello" | "ping" | "open_app" => {}
                _ => return Err(forbidden(cmd)),
            }
            Ok(())
        }
        Caller::Auxiliary => {
            // Tray popup + add dialog surface only. save_path is
            // field-allowed here but value-checked in dispatch
            // against configured folders (authorize has no store).
            const ADD_FIELDS: &[&str] = &[
                "url",
                "save_path",
                "filename",
                "category_id",
                "queue_id",
                "connections",
                "speed_limit_bps",
                "priority",
                "referer",
                "headers",
                "private",
            ];
            match cmd {
                "add_download" => {
                    keys_subset(p, ADD_FIELDS, cmd)?;
                    check_url_field(p, "url", 65_536)?;
                }
                "add_batch" => {
                    let mut fields = ADD_FIELDS.to_vec();
                    fields.push("urls");
                    keys_subset(p, &fields, cmd)?;
                    let urls = p
                        .get("urls")
                        .and_then(Value::as_array)
                        .ok_or_else(|| invalid("urls must be an array"))?;
                    if urls.is_empty() || urls.len() > MAX_BATCH_URLS {
                        return Err(invalid(format!(
                            "urls must contain 1..={MAX_BATCH_URLS} entries"
                        )));
                    }
                }
                "torrent_add_magnet" => {
                    let mut fields = ADD_FIELDS.to_vec();
                    fields.extend([
                        "magnet",
                        "torrent_file_priorities",
                        "torrent_limits",
                        "torrent_sequential",
                        "torrent_start_paused",
                    ]);
                    keys_subset(p, &fields, cmd)?;
                    check_url_field(p, "magnet", 65_536)?;
                }
                "torrent_add_file" => {
                    let mut fields = ADD_FIELDS.to_vec();
                    fields.extend([
                        "metainfo_base64",
                        "torrent_file_priorities",
                        "torrent_limits",
                        "torrent_sequential",
                        "torrent_start_paused",
                    ]);
                    keys_subset(p, &fields, cmd)?;
                }
                "pause" | "resume" => keys_subset(p, &["id"], cmd)?,
                "probe_url" | "lookup_source" => {
                    keys_subset(p, &["url"], cmd)?;
                    check_http_url(p, "url")?;
                }
                "media_supported" => {
                    keys_subset(p, &["url", "live"], cmd)?;
                    check_http_url(p, "url")?;
                }
                "get_settings" | "queue_list" | "category_list" | "rule_list" => {
                    keys_subset(p, &[], cmd)?
                }
                _ => return Err(forbidden(cmd)),
            }
            Ok(())
        }
        Caller::Cli => {
            match cmd {
                "add_download" => {
                    // CLI --dest/--queue are explicit terminal-user
                    // choices, so save_path/queue_id stay available;
                    // torrent tuning and media/settings do not.
                    keys_subset(
                        p,
                        &[
                            "url",
                            "save_path",
                            "filename",
                            "category_id",
                            "queue_id",
                            "connections",
                            "speed_limit_bps",
                            "priority",
                            "referer",
                            "headers",
                        ],
                        cmd,
                    )?;
                    check_url_field(p, "url", 65_536)?;
                }
                "list" | "get_details" | "pause" | "resume" | "retry" | "cancel" | "remove"
                | "queue_list" | "get_settings" => {}
                "set_settings" => {
                    // Only the documented `limits --global` knob.
                    let values = p
                        .get("values")
                        .and_then(Value::as_object)
                        .ok_or_else(|| invalid("values must be an object"))?;
                    if values.len() != 1 || !values.contains_key("global_speed_limit_bps") {
                        return Err(forbidden(cmd));
                    }
                }
                _ => return Err(forbidden(cmd)),
            }
            Ok(())
        }
    }
}

/// A16: bounded batch size (picker selections stay usable; a 1 MiB
/// frame can no longer fan out into tens of thousands of inserts).
const MAX_BATCH_URLS: usize = 500;

/// Settings fields the extension legitimately reads (AppSettings in
/// extensions/src/shared/protocol.ts; popup shows default_save_path,
/// background syncs ui_language).
fn extension_settings_subset(full: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for key in [
        "auto_resume",
        "max_parallel",
        "default_connections",
        "default_save_path",
        "on_complete",
        "ui_language",
    ] {
        if let Some(v) = full.get(key) {
            out.insert(key.to_owned(), v.clone());
        }
    }
    Value::Object(out)
}

/// A06: strip credential material from wire payloads. Non-desktop
/// callers lose `headers_json`/`cookies_ref` entirely; the desktop UI
/// keeps header *names* (DetailsPanel) with values redacted. Any
/// cookie/authorization-shaped key at any depth is removed.
fn redact_secrets(value: &mut Value, caller: Caller) {
    match value {
        Value::Object(map) => {
            let mut remove = Vec::new();
            for (key, v) in map.iter_mut() {
                match key.to_ascii_lowercase().as_str() {
                    "headers_json" => {
                        if caller == Caller::Desktop {
                            *v = match v.as_str() {
                                Some(raw) => {
                                    let names: serde_json::Map<String, Value> =
                                        serde_json::from_str::<serde_json::Map<String, Value>>(raw)
                                            .map(|m| {
                                                m.into_iter()
                                                    .map(|(k, _)| k)
                                                    .map(|k| (k, json!("[redacted]")))
                                                    .collect()
                                            })
                                            .unwrap_or_default();
                                    json!(Value::Object(names).to_string())
                                }
                                None => Value::Null,
                            };
                        } else {
                            remove.push(key.clone());
                        }
                    }
                    "cookies_ref" => {
                        if caller == Caller::Desktop {
                            if v.is_string() {
                                *v = json!("[present]");
                            }
                        } else {
                            remove.push(key.clone());
                        }
                    }
                    "proxy_url" => {
                        if caller != Caller::Desktop {
                            if let Some(raw) = v.as_str() {
                                *v = json!(dm_core::proxy::parse_proxy_url(raw)
                                    .map(|p| p.redacted())
                                    .unwrap_or_default());
                            }
                        }
                    }
                    "cookie"
                    | "authorization"
                    | "proxy-authorization"
                    | "set-cookie"
                    | "cookie_header" => {
                        remove.push(key.clone());
                    }
                    _ => redact_secrets(v, caller),
                }
            }
            for key in remove {
                map.remove(&key);
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_secrets(item, caller);
            }
        }
        _ => {}
    }
}

/// Bounded-concurrency guard for network-probing commands (A16).
struct ConcurrencyGuard(&'static std::sync::atomic::AtomicUsize);
impl Drop for ConcurrencyGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
fn acquire_concurrency(
    counter: &'static std::sync::atomic::AtomicUsize,
    max: usize,
    what: &str,
) -> Result<ConcurrencyGuard, DmError> {
    if counter.fetch_add(1, Ordering::SeqCst) >= max {
        counter.fetch_sub(1, Ordering::SeqCst);
        return Err(DmError::retryable(
            "busy",
            format!("too many concurrent {what} requests"),
            "retry in a few seconds",
        ));
    }
    Ok(ConcurrencyGuard(counter))
}
static PROBE_IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static TORRENT_RESOLVE_IN_FLIGHT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Strict optional-field parsing (A17): a present, non-null field of
/// the wrong type is an error, never silently treated as absent.
fn strict_opt_str(p: &Value, key: &str) -> Result<Option<String>, DmError> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        _ => Err(invalid(format!("{key} must be a string"))),
    }
}
fn strict_opt_i64(p: &Value, key: &str) -> Result<Option<i64>, DmError> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .map(Some)
            .ok_or_else(|| invalid(format!("{key} must be an integer"))),
    }
}
fn strict_opt_bool(p: &Value, key: &str) -> Result<Option<bool>, DmError> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| invalid(format!("{key} must be a boolean"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manager() -> Arc<DownloadManager> {
        DownloadManager::shared(Store::open_in_memory().unwrap())
    }

    #[test]
    fn discovery_removal_only_removes_own_file() {
        let dir = std::env::temp_dir().join(format!(
            "getrix-discovery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("discovery.json");
        write_discovery(&path, 4242, "token-ours").unwrap();
        // Another instance's shutdown must not delete our file.
        remove_discovery_if_ours(&path, 4242, "token-theirs");
        assert!(path.exists());
        remove_discovery_if_ours(&path, 9999, "token-ours");
        assert!(path.exists());
        remove_discovery_if_ours(&path, 4242, "token-ours");
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn browser_identity_header_is_allowlisted() {
        for known in KNOWN_BROWSERS {
            assert_eq!(known_browser(Some(&known.to_string())), Some(*known));
        }
        // Unknown/forged identities fall back to aggregate-only contact.
        assert_eq!(known_browser(Some(&"safari".to_string())), None);
        assert_eq!(known_browser(Some(&"chrome\r\nX: y".to_string())), None);
        assert_eq!(known_browser(None), None);
    }

    #[test]
    fn extension_allowlist_blocks_privileged_commands() {
        let mgr = manager();
        for cmd in [
            "remove",
            "torrent_remove",
            "set_settings",
            "history_clear",
            "history_search",
            "remote_set",
            "remote_status",
            "remote_pair_begin",
            "remote_revoke",
            "components_install",
            "components_rollback",
            "media_download",
            "media_cancel",
            "pause",
            "resume",
            "queue_create",
            "category_create",
            "rule_create",
            "site_upsert",
            "proxy_create",
            "get_details",
            "lookup_source",
            "torrent_add_magnet",
            "torrent_add_url",
            // Stream capability URLs / player launch are desktop-only.
            "torrent_play",
            "torrent_stream_stop",
        ] {
            let err =
                dispatch_command_for_caller(&mgr, Caller::Extension, cmd, &json!({})).unwrap_err();
            assert_eq!(err.code, "forbidden", "{cmd}");
        }
    }

    #[test]
    fn auxiliary_windows_get_no_desktop_authority() {
        let mgr = manager();
        // Privileged commands are forbidden outright.
        for cmd in [
            "remove",
            "set_settings",
            "get_details",
            "list",
            "site_grab",
            "components_install",
            "media_download",
            "history_search",
            "remote_pair_begin",
        ] {
            let err =
                dispatch_command_for_caller(&mgr, Caller::Auxiliary, cmd, &json!({})).unwrap_err();
            assert_eq!(err.code, "forbidden", "{cmd}");
        }
        // Settings are the redacted subset (no proxy credentials).
        dispatch_command(
            &mgr,
            "set_settings",
            &json!({"values": {"proxy_url": "socks5h://user:SECRET@127.0.0.1:1080"}}),
        )
        .unwrap();
        let settings =
            dispatch_command_for_caller(&mgr, Caller::Auxiliary, "get_settings", &json!({}))
                .unwrap();
        assert!(settings.get("proxy_url").is_none(), "{settings}");
        assert!(settings.get("default_save_path").is_some());
        // Arbitrary save_path is refused; configured default is fine
        // (authorize-level only here, no download is started).
        let err = dispatch_command_for_caller(
            &mgr,
            Caller::Auxiliary,
            "add_download",
            &json!({"url": "https://example.com/f.zip", "save_path": "/etc/cron.d"}),
        )
        .unwrap_err();
        assert_eq!(err.code, "forbidden");
        // Private rows: invisible and unactionable, and duplicate
        // adds do not reveal existence or id.
        let private_id = {
            let store = mgr.store().lock().unwrap_or_else(|e| e.into_inner());
            let mut nd = dm_store::NewDownload::direct("https://example.com/secret.zip", "/tmp");
            nd.private = true;
            store.insert_download(&nd).unwrap().id
        };
        for cmd in ["pause", "resume"] {
            let err = dispatch_command_for_caller(
                &mgr,
                Caller::Auxiliary,
                cmd,
                &json!({"id": private_id}),
            )
            .unwrap_err();
            assert_eq!(err.code, "not_found", "{cmd}");
        }
        let lookup = dispatch_command_for_caller(
            &mgr,
            Caller::Auxiliary,
            "lookup_source",
            &json!({"url": "https://example.com/secret.zip"}),
        )
        .unwrap();
        assert_eq!(lookup["items"].as_array().unwrap().len(), 0);
        let err = dispatch_command_for_caller(
            &mgr,
            Caller::Extension,
            "add_download",
            &json!({"url": "https://example.com/secret.zip"}),
        )
        .unwrap_err();
        assert_ne!(err.code, "duplicate");
        assert!(err.hint.is_none());
        assert!(!err.message.contains(&private_id));
    }

    #[test]
    fn extension_add_rejects_save_path_and_traversal_filename() {
        let mgr = manager();
        for payload in [
            json!({"url": "https://example.com/f.zip", "save_path": "/tmp/evil"}),
            json!({"url": "https://example.com/f.zip", "filename": "../../victim"}),
            json!({"url": "https://example.com/f.zip", "filename": "/etc/passwd"}),
            json!({"url": "https://example.com/f.zip", "category_id": "cat_1"}),
            json!({"url": "https://example.com/f.zip", "queue_id": "queue_1"}),
        ] {
            let err =
                dispatch_command_for_caller(&mgr, Caller::Extension, "add_download", &payload)
                    .unwrap_err();
            assert!(
                matches!(err.code.as_str(), "forbidden" | "invalid"),
                "{payload}: {err:?}"
            );
        }
    }

    #[test]
    fn extension_media_probe_is_preset_only() {
        let mgr = manager();
        for payload in [
            json!({"url": "https://example.com/v", "cookies_mode": "browser", "browser": "chrome"}),
            json!({"url": "https://example.com/v", "cookies_file": "/etc/passwd"}),
            json!({"url": "https://example.com/v", "proxy": "http://127.0.0.1:1"}),
            json!({"url": "https://example.com/v", "output_dir": "/tmp/evil"}),
            json!({"url": "https://example.com/v", "preset": "evil"}),
            json!({"url": "file:///etc/passwd", "preset": "best"}),
        ] {
            assert!(
                dispatch_command_for_caller(&mgr, Caller::Extension, "media_probe", &payload)
                    .is_err(),
                "{payload}"
            );
        }
    }

    #[test]
    fn cli_token_is_not_full_admin() {
        let mgr = manager();
        for cmd in [
            "remote_set",
            "remote_status",
            "remote_pair_begin",
            "remote_revoke",
            "components_install",
            "history_clear",
            "queue_create",
            "torrent_play",
            "torrent_stream_stop",
        ] {
            let err = dispatch_command_for_caller(&mgr, Caller::Cli, cmd, &json!({})).unwrap_err();
            assert_eq!(err.code, "forbidden", "{cmd}");
        }
        // set_settings: only the global speed limit knob.
        let err = dispatch_command_for_caller(
            &mgr,
            Caller::Cli,
            "set_settings",
            &json!({"values": {"default_save_path": "/tmp/evil"}}),
        )
        .unwrap_err();
        assert_eq!(err.code, "forbidden");
        assert!(dispatch_command_for_caller(
            &mgr,
            Caller::Cli,
            "set_settings",
            &json!({"values": {"global_speed_limit_bps": 1024}}),
        )
        .is_ok());
    }

    /// Regression (Windows WinError 10053 aborts): the listener is
    /// non-blocking for the accept poll and Windows accepted sockets
    /// inherit that state. Force the accepted socket non-blocking
    /// (the Windows shape) and delay the client's writes so the
    /// handler's first read races them; the request must still be
    /// served, not aborted as malformed. Also covers a body sent in
    /// a second write after the headers.
    #[test]
    fn nonblocking_accepted_socket_still_serves_delayed_request() {
        let mgr = manager();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        accepted.set_nonblocking(true).unwrap();
        let server =
            std::thread::spawn(move || handle_connection(accepted, mgr, "tok".to_owned(), port));
        std::thread::sleep(Duration::from_millis(50));
        let body = r#"{"v":1,"id":"t","type":"queue_list","payload":{}}"#;
        write!(
            client,
            "POST /command HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer tok\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        client.flush().unwrap();
        std::thread::sleep(Duration::from_millis(50));
        client.write_all(body.as_bytes()).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        server.join().unwrap().unwrap();
        assert!(response.contains("200"), "{response}");
        assert!(response.contains("queue_list_result"), "{response}");
    }

    /// Regression: an oversized request is rejected before its body
    /// is read; closing with the body unread would RST and discard
    /// the 400. The client must receive the typed rejection.
    #[test]
    fn oversized_request_still_receives_400() {
        let mgr = manager();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        let server =
            std::thread::spawn(move || handle_connection(accepted, mgr, "tok".to_owned(), port));
        let body_len = MAX_MESSAGE_BYTES + 10;
        write!(
            client,
            "POST /command HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: Bearer tok\r\nContent-Type: application/json\r\nContent-Length: {body_len}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        client.write_all(&vec![b'x'; body_len]).unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        server.join().unwrap().unwrap();
        assert!(response.contains("400"), "{response}");
        assert!(response.contains("bad_request"), "{response}");
    }

    #[test]
    fn site_grab_parse_classifies_dedupes_and_absolutizes() {
        let html = r##"<html><head><base href="/files/"></head><body>
            <a href="movie.MP4?dl=1">m</a>
            <a href='movie.MP4?dl=1'>dup</a>
            <img src="../img/pic%20one.png">
            <a href="https://cdn.example.com/song.flac">s</a>
            <a href="pack.zip">z</a>
            <a href="doc.pdf">d</a>
            <a href="/about">a</a>
            <a href="javascript:void(0)">j</a>
            <a href="#frag">f</a>
            <script src=app.js></script>
            <a href="a&amp;b.txt">t</a>
            </body></html>"##;
        let items = parse_site_links(html, "https://example.com/page/index.html");
        let by_name: std::collections::HashMap<_, _> =
            items.iter().map(|i| (i.3.as_str(), i)).collect();
        assert_eq!(items.len(), 8, "{items:?}");
        assert_eq!(by_name["movie.MP4"].1, "media");
        assert_eq!(by_name["movie.MP4"].2, "mp4");
        assert_eq!(
            by_name["movie.MP4"].0,
            "https://example.com/files/movie.MP4?dl=1"
        );
        assert_eq!(by_name["pic one.png"].1, "image");
        assert_eq!(by_name["song.flac"].1, "audio");
        assert_eq!(by_name["pack.zip"].1, "archive");
        assert_eq!(by_name["doc.pdf"].1, "file");
        assert_eq!(by_name["about"].1, "other");
        assert_eq!(by_name["about"].2, "");
        assert_eq!(by_name["a&b.txt"].1, "file");
    }

    #[test]
    fn checksum_and_refresh_and_private_via_dispatch() {
        let mgr = manager();
        // Settings round-trip for the new keys.
        let settings = dispatch_command(
            &mgr,
            "set_settings",
            &json!({"values": {"media_speed_limit_bps": 12345, "ui_private_mode": true}}),
        )
        .unwrap();
        assert_eq!(settings["media_speed_limit_bps"], 12345);
        assert_eq!(settings["ui_private_mode"], true);
        // Desktop adds inherit private mode; explicit false wins;
        // extension adds never inherit.
        let mut params = parse_add_params(&json!({"url": "https://example.com/f.bin"})).unwrap();
        apply_private_default(&mgr, Caller::Desktop, &json!({}), &mut params);
        assert!(params.private);
        let mut params =
            parse_add_params(&json!({"url": "https://example.com/f.bin", "private": false}))
                .unwrap();
        apply_private_default(
            &mgr,
            Caller::Desktop,
            &json!({"private": false}),
            &mut params,
        );
        assert!(!params.private);
        let mut params = parse_add_params(&json!({"url": "https://example.com/f.bin"})).unwrap();
        apply_private_default(&mgr, Caller::Extension, &json!({}), &mut params);
        assert!(!params.private);

        // Insert a private completed row directly (no live download).
        let dir = std::env::temp_dir().join(format!("getrix-checksum-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f.bin"), b"hello").unwrap();
        let id = {
            let store = mgr.store().lock().unwrap();
            let mut nd = dm_store::NewDownload::direct(
                "https://example.com/f.bin",
                dir.to_string_lossy().into_owned(),
            );
            nd.filename = Some("f.bin".into());
            nd.private = true;
            let row = store.insert_download(&nd).unwrap();
            let begun = store
                .begin_download_run(&row.id, row.generation)
                .unwrap()
                .unwrap();
            let run_id = begun.run_id.clone().unwrap();
            store
                .commit_published_completion(&row.id, begun.generation, &run_id, 5)
                .unwrap()
                .unwrap();
            row.id
        };
        // Private completion wrote no history; extension list hides it.
        let history = dispatch_command(&mgr, "history_search", &json!({"q": "f.bin"})).unwrap();
        assert_eq!(history["items"].as_array().unwrap().len(), 0);
        let listed =
            dispatch_command_for_caller(&mgr, Caller::Extension, "list", &json!({})).unwrap();
        assert_eq!(listed["total"], 0);
        let listed = dispatch_command(&mgr, "list", &json!({})).unwrap();
        assert_eq!(listed["items"][0]["private"], true);
        // Completed rows refuse refresh-address.
        assert!(dispatch_command(
            &mgr,
            "download_refresh_address",
            &json!({"id": id, "url": "https://example.com/f.bin?sig=2"}),
        )
        .is_err());
        // sha256("hello") with bare-hex expected, normalised + stored.
        let verified = dispatch_command(
            &mgr,
            "checksum_verify",
            &json!({"id": id, "expected": "2CF24DBA5FB0A30E26E83B2AC5B9E29E1B161E5C1FA7425E73043362938B9824"}),
        )
        .unwrap();
        assert_eq!(verified["algorithm"], "sha256");
        assert_eq!(
            verified["actual"],
            "sha256:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(verified["match"], true);
        // Mismatch reports match:false; bad expected is invalid.
        let mismatch = dispatch_command(
            &mgr,
            "checksum_verify",
            &json!({"id": id, "expected": format!("sha256:{}", "0".repeat(64))}),
        )
        .unwrap();
        assert_eq!(mismatch["match"], false);
        assert!(dispatch_command(
            &mgr,
            "download_set_checksum",
            &json!({"id": id, "expected": "nope"}),
        )
        .is_err());
        let cleared = dispatch_command(
            &mgr,
            "download_set_checksum",
            &json!({"id": id, "expected": null}),
        )
        .unwrap();
        assert_eq!(cleared["expected"], Value::Null);
        assert_eq!(cleared["match"], Value::Null);
        // Refresh a queued direct row: URL swaps (state may advance
        // once pumped, so only the URL/validators are asserted).
        let queued_id = {
            let store = mgr.store().lock().unwrap();
            store
                .insert_download(&dm_store::NewDownload::direct(
                    "https://example.com/g.bin?sig=1",
                    dir.to_string_lossy().into_owned(),
                ))
                .unwrap()
                .id
        };
        let refreshed = dispatch_command(
            &mgr,
            "download_refresh_address",
            &json!({"id": queued_id, "url": "https://example.com/g.bin?sig=2"}),
        )
        .unwrap();
        assert_eq!(refreshed["url"], "https://example.com/g.bin?sig=2");
        assert_eq!(refreshed["final_url"], Value::Null);
        assert!(dispatch_command(
            &mgr,
            "download_refresh_address",
            &json!({"id": queued_id, "url": "magnet:?xt=urn:btih:abc"}),
        )
        .is_err());
        // New commands are desktop-only.
        for cmd in [
            "download_refresh_address",
            "checksum_verify",
            "download_set_checksum",
            "site_grab",
        ] {
            let err =
                dispatch_command_for_caller(&mgr, Caller::Extension, cmd, &json!({})).unwrap_err();
            assert_eq!(err.code, "forbidden", "{cmd}");
            let err = dispatch_command_for_caller(&mgr, Caller::Cli, cmd, &json!({})).unwrap_err();
            assert_eq!(err.code, "forbidden", "{cmd}");
        }
        // Remote status carries host/port/devices even when off.
        let remote = dispatch_command(&mgr, "remote_status", &json!({})).unwrap();
        assert!(remote.get("host").is_some() && remote.get("port").is_some());
        assert!(remote["devices"].is_array());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn header_validation_rejects_crlf_host_and_duplicates() {
        for headers in [
            json!({"Cookie": "a=b\r\nInjected: x"}),
            json!({"Host": "evil.example"}),
            json!({"Content-Length": "5"}),
            json!({"Transfer-Encoding": "chunked"}),
            json!({"cookie": "a=b", "Cookie": "c=d"}),
            json!({"Bad Name": "x"}),
            json!({"X-Test": "ok\u{7f}"}),
        ] {
            assert!(
                parse_headers(&json!({"headers": headers})).is_err(),
                "{headers}"
            );
        }
        // Legit extension forwarding still works; Range is dropped.
        let ok = parse_headers(&json!({"headers": {
            "Cookie": "session=abc", "User-Agent": "UA", "Range": "bytes=0-"
        }}))
        .unwrap()
        .unwrap();
        assert_eq!(ok.len(), 2);
    }

    #[test]
    fn row_payloads_never_echo_cookie_or_authorization() {
        let mgr = manager();
        // Insert a row carrying credentials, as add_download would.
        let id = {
            let store = mgr.store().lock().unwrap_or_else(|e| e.into_inner());
            let mut nd = dm_store::NewDownload::direct("https://example.com/f.zip", "/tmp");
            nd.headers_json = Some(
                json!({"Cookie": "session=SECRET", "Authorization": "Bearer SECRET2"}).to_string(),
            );
            nd.cookies_ref = Some("keychain-ref".into());
            store.insert_download(&nd).unwrap().id
        };
        for caller in [Caller::Extension, Caller::Cli] {
            let list = dispatch_command_for_caller(&mgr, caller, "list", &json!({})).unwrap();
            let text = list.to_string();
            assert!(!text.contains("SECRET"), "{caller:?} list leaked: {text}");
            assert!(!text.contains("headers_json"), "{caller:?}");
            assert!(!text.contains("cookies_ref"), "{caller:?}");
        }
        // Desktop keeps header names, values redacted.
        let details = dispatch_command(&mgr, "get_details", &json!({"id": id})).unwrap();
        let text = details.to_string();
        assert!(!text.contains("SECRET"), "desktop leaked: {text}");
        assert!(text.contains("Cookie"), "desktop lost header names: {text}");
    }

    #[test]
    fn extension_get_settings_is_subset() {
        let mgr = manager();
        let settings =
            dispatch_command_for_caller(&mgr, Caller::Extension, "get_settings", &json!({}))
                .unwrap();
        assert!(settings.get("ui_language").is_some());
        assert!(settings.get("default_save_path").is_some());
        assert!(settings.get("torrent_listen_port").is_none());
        assert!(settings.get("auto_extract").is_none());
    }

    #[test]
    fn proxy_setting_validated_and_redacted_for_non_desktop() {
        let mgr = manager();
        // Invalid proxy is rejected at save time, changing nothing.
        assert!(dispatch_command(
            &mgr,
            "set_settings",
            &json!({"values": {"proxy_url": "socks5://127.0.0.1"}}),
        )
        .is_err());
        assert!(dispatch_command(
            &mgr,
            "set_settings",
            &json!({"values": {"proxy_url": "gopher://127.0.0.1:70"}}),
        )
        .is_err());
        let saved = dispatch_command(
            &mgr,
            "set_settings",
            &json!({"values": {"proxy_url": "socks5h://user:SECRET@127.0.0.1:1080"}}),
        )
        .unwrap();
        assert_eq!(saved["proxy_url"], "socks5h://user:SECRET@127.0.0.1:1080");
        // CLI/extension callers never see proxy credentials.
        for caller in [Caller::Cli, Caller::Extension] {
            let settings =
                dispatch_command_for_caller(&mgr, caller, "get_settings", &json!({})).unwrap();
            assert!(
                !settings.to_string().contains("SECRET"),
                "{caller:?} leaked proxy credentials: {settings}"
            );
        }
        // Empty turns it off.
        let cleared =
            dispatch_command(&mgr, "set_settings", &json!({"values": {"proxy_url": ""}})).unwrap();
        assert_eq!(cleared["proxy_url"], "");
    }

    #[test]
    fn batch_and_list_bounds() {
        let mgr = manager();
        let urls: Vec<String> = (0..501)
            .map(|i| format!("https://example.com/{i}"))
            .collect();
        assert!(dispatch_command_for_caller(
            &mgr,
            Caller::Extension,
            "add_batch",
            &json!({"urls": urls}),
        )
        .is_err());
        assert!(dispatch_command_for_caller(
            &mgr,
            Caller::Extension,
            "list",
            &json!({"limit": 100000}),
        )
        .is_err());
        let list = dispatch_command(&mgr, "list", &json!({"limit": 1000000000})).unwrap();
        assert_eq!(list["limit"], 1000);
    }

    #[test]
    fn strict_types_and_settings_transaction() {
        let mgr = manager();
        // Wrong-typed delete_file is an error, not silently false.
        assert!(dispatch_command(
            &mgr,
            "remove",
            &json!({"id": "dl_x", "delete_file": "true"}),
        )
        .is_err());
        // Mixed valid/invalid set_settings changes nothing.
        let before = dispatch_command(&mgr, "get_settings", &json!({})).unwrap();
        assert!(dispatch_command(
            &mgr,
            "set_settings",
            &json!({"values": {"max_parallel": 7, "bogus_key": 1}}),
        )
        .is_err());
        let after = dispatch_command(&mgr, "get_settings", &json!({})).unwrap();
        assert_eq!(before["max_parallel"], after["max_parallel"]);
        // ui_language is writable now.
        assert!(dispatch_command(
            &mgr,
            "set_settings",
            &json!({"values": {"ui_language": "de"}}),
        )
        .is_ok());
    }

    #[test]
    fn extension_cannot_fetch_private_hosts() {
        let mgr = manager();
        for url in [
            "http://127.0.0.1:8080/admin",
            "http://[::1]/admin",
            "http://10.0.0.5/file",
            "http://192.168.1.1/file",
            "http://169.254.169.254/latest/meta-data/",
            "http://localhost:3000/file",
            "https://user:pass@example.com/file",
        ] {
            let err = dispatch_command_for_caller(
                &mgr,
                Caller::Extension,
                "add_download",
                &json!({"url": url}),
            )
            .unwrap_err();
            assert!(
                matches!(err.code.as_str(), "forbidden" | "invalid"),
                "{url}: {err:?}"
            );
        }
    }

    #[test]
    fn add_params_reject_traversal_and_bad_ranges() {
        for payload in [
            json!({"url": "https://e.com/f", "filename": "../victim"}),
            json!({"url": "https://e.com/f", "filename": "a/b"}),
            json!({"url": "https://e.com/f", "filename": "C:\\victim"}),
            json!({"url": "https://e.com/f", "connections": 0}),
            json!({"url": "https://e.com/f", "speed_limit_bps": -5}),
            json!({"url": "https://e.com/f", "save_path": 123}),
            json!({"url": "https://e.com/f", "referer": "https://e.com/\r\nX: y"}),
        ] {
            assert!(parse_add_params(&payload).is_err(), "{payload}");
        }
        assert!(parse_add_params(&json!({
            "url": "https://e.com/f.zip", "filename": "f.zip"
        }))
        .is_ok());
    }
}
