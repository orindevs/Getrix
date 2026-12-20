//! Native-messaging framing (docs/05 section 1).
//!
//! Wire format: 4-byte little-endian length prefix + UTF-8 JSON, the
//! format Chrome/Firefox native messaging uses on stdio. Messages are
//! capped at 1 MiB (docs/05 section 6).

use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};
use std::thread;

/// Maximum native-messaging frame size in bytes.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// One browser's Windows native-messaging registration.
///
/// This table is the single source of truth shared by manifest repair
/// (which writes `HKCU\<registry_subkey>` pointing at `manifest_file`)
/// and browser-status reporting (which reads the same key back). They
/// used to keep separate lists, and the status list only had Chrome and
/// Firefox — so Brave/Vivaldi/Edge/Opera/Chromium were registered by
/// Repair yet permanently reported "Not reported" in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsBrowserRegistration {
    /// Status/UI key, e.g. `"brave"`.
    pub browser: &'static str,
    /// Registry subkey under `HKCU` whose default value holds the
    /// manifest path.
    pub registry_subkey: &'static str,
    /// Manifest file name under `%LOCALAPPDATA%\Getrix\NativeMessagingHosts`.
    /// Chromium-family browsers share the Chrome manifest; Firefox needs
    /// its own (`allowed_extensions` instead of `allowed_origins`).
    pub manifest_file: &'static str,
    /// Browser executable paths relative to an install root
    /// (`%ProgramFiles%`, `%ProgramFiles(x86)%` or `%LOCALAPPDATA%`),
    /// used only to tell "registered" from "browser not installed".
    pub exe_candidates: &'static [&'static str],
}

/// Every browser Getrix registers on Windows: the six supported
/// browsers plus Chromium.
pub const WINDOWS_BROWSER_REGISTRATIONS: &[WindowsBrowserRegistration] = &[
    WindowsBrowserRegistration {
        browser: "chrome",
        registry_subkey: r"Software\Google\Chrome\NativeMessagingHosts\com.getrix.host",
        manifest_file: "com.getrix.host.chrome.json",
        exe_candidates: &["Google/Chrome/Application/chrome.exe"],
    },
    WindowsBrowserRegistration {
        browser: "firefox",
        registry_subkey: r"Software\Mozilla\NativeMessagingHosts\com.getrix.host",
        manifest_file: "com.getrix.host.firefox.json",
        exe_candidates: &["Mozilla Firefox/firefox.exe"],
    },
    WindowsBrowserRegistration {
        browser: "brave",
        registry_subkey: r"Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\com.getrix.host",
        manifest_file: "com.getrix.host.chrome.json",
        exe_candidates: &["BraveSoftware/Brave-Browser/Application/brave.exe"],
    },
    WindowsBrowserRegistration {
        browser: "vivaldi",
        registry_subkey: r"Software\Vivaldi\NativeMessagingHosts\com.getrix.host",
        manifest_file: "com.getrix.host.chrome.json",
        exe_candidates: &["Vivaldi/Application/vivaldi.exe"],
    },
    WindowsBrowserRegistration {
        browser: "edge",
        registry_subkey: r"Software\Microsoft\Edge\NativeMessagingHosts\com.getrix.host",
        manifest_file: "com.getrix.host.chrome.json",
        exe_candidates: &["Microsoft/Edge/Application/msedge.exe"],
    },
    WindowsBrowserRegistration {
        browser: "opera",
        registry_subkey: r"Software\Opera Software\Opera Stable\NativeMessagingHosts\com.getrix.host",
        manifest_file: "com.getrix.host.chrome.json",
        // Per-user Opera installs under %LOCALAPPDATA%\Programs\Opera;
        // all-users installs under %ProgramFiles%\Opera.
        exe_candidates: &["Programs/Opera/opera.exe", "Opera/opera.exe"],
    },
    WindowsBrowserRegistration {
        browser: "chromium",
        registry_subkey: r"Software\Chromium\NativeMessagingHosts\com.getrix.host",
        manifest_file: "com.getrix.host.chrome.json",
        exe_candidates: &["Chromium/Application/chrome.exe"],
    },
];

/// Looks up a browser's Windows registration by its status/UI key.
pub fn windows_registration(browser: &str) -> Option<&'static WindowsBrowserRegistration> {
    WINDOWS_BROWSER_REGISTRATIONS
        .iter()
        .find(|r| r.browser == browser)
}

/// Whether a registry default value points at the expected manifest.
/// Windows paths are case-insensitive and `/`/`\` are interchangeable
/// (the manifest path is built with a mix of both), so compare after
/// normalising separators and case rather than byte-for-byte.
pub fn windows_registry_value_matches(value: &str, expected: &Path) -> bool {
    fn normalise(s: &str) -> String {
        s.trim()
            .trim_matches('"')
            .replace('/', "\\")
            .to_ascii_lowercase()
    }
    normalise(value) == normalise(&expected.to_string_lossy())
}

/// Reads one framed message. Returns `Ok(None)` on clean EOF at a
/// frame boundary (the browser closed the pipe).
pub fn read_frame<R: Read>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    // Clean EOF only at a frame boundary; a partial header is an error.
    match reader.read(&mut len_buf[..1]) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(e) => return Err(e),
    }
    reader.read_exact(&mut len_buf[1..])?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame too large: {len} > {MAX_FRAME_BYTES}"),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    Ok(Some(buf))
}

/// Writes one framed message.
pub fn write_frame<W: Write>(writer: &mut W, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame too large: {} > {MAX_FRAME_BYTES}", payload.len()),
        ));
    }
    writer.write_all(&(payload.len() as u32).to_le_bytes())?;
    writer.write_all(payload)?;
    writer.flush()
}

// ---- relay (moved from main.rs so the app binary can run it too) ----
// dm-nmhost: the native-messaging relay between browser extensions and
// the Getrix app (docs/05 sections 1, 4 and 6).
//
// Reads framed JSON envelopes on stdin and forwards them to the app's
// loopback API (`POST /command`, Bearer token from `discovery.json` in
// the shared data dir). The app is auto-started when unreachable
// (bounded ~2.2s poll, inside the extension's 3s takeover budget);
// if it still cannot be reached the extension gets a typed
// `app_unreachable` retryable error instead of a hang, so it can
// resume the browser download. `hello`/`ping`/`open_app` are answered
// by the host itself after ensuring the app is up.
//
// Spike B compatibility: when `GETRIX_STUB_ADDR` is set, messages are
// forwarded verbatim to that stub (one JSON line in, one line out) —
// the legacy harness still runs against this binary.
//
// stdout carries ONLY framed replies. Diagnostics go to stderr and
// never include message payloads (they may carry cookies).

use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long to wait for an auto-started app to publish discovery and
/// answer /health. The extension's takeover fallback fires at 3s, so
/// stay comfortably under that.
const START_WAIT: Duration = Duration::from_millis(2200);
const START_POLL: Duration = Duration::from_millis(100);
const HEALTH_TIMEOUT: Duration = Duration::from_millis(400);

/// A01: the complete extension surface. Anything else is rejected in
/// the host and never forwarded, even if the app would accept it.
/// (The app re-checks with its own Caller::Extension allowlist.)
const EXTENSION_COMMANDS: &[&str] = &[
    "hello",
    "ping",
    "open_app",
    "add_download",
    "add_batch",
    "list",
    "get_settings",
    "media_supported",
    "media_probe",
    "probe_url",
    "repair",
];

/// Commands safe to retry after an ambiguous transport failure.
/// `media_probe` is NOT here: a preset starts a download job.
/// `repair` rewrites manifests; treat as non-idempotent.
fn is_idempotent(cmd: &str) -> bool {
    matches!(
        cmd,
        "list" | "get_settings" | "media_supported" | "probe_url"
    )
}

/// C-01: per-command relay timeout, aligned above the app's own
/// budgets (yt-dlp probe, magnet resolve, large batches) instead of
/// the old flat 5 s that silently capped every long request.
fn command_timeout(cmd: &str, payload: &serde_json::Value) -> Duration {
    match cmd {
        "media_probe" => Duration::from_secs(45),
        "add_batch" => Duration::from_secs(35),
        "media_supported" => Duration::from_secs(20),
        "repair" => Duration::from_secs(20),
        "probe_url" => Duration::from_secs(15),
        "add_download"
            if payload
                .get("url")
                .and_then(|u| u.as_str())
                .is_some_and(|u| u.to_ascii_lowercase().starts_with("magnet:")) =>
        {
            Duration::from_secs(70)
        }
        _ => Duration::from_secs(10),
    }
}

struct Discovery {
    port: u16,
    token: String,
}

fn discovery_path() -> PathBuf {
    dm_api::default_data_dir().join("discovery.json")
}

fn read_discovery() -> Option<Discovery> {
    // A20: strict parsing, mirroring dm-cli — bounded size, port in
    // range (no `as u16` truncation), token exactly 32 hex chars (no
    // CRLF header injection), protocol version and pid present.
    use std::io::Read as _;
    let file = std::fs::File::open(discovery_path()).ok()?;
    let mut bytes = Vec::new();
    file.take(4097).read_to_end(&mut bytes).ok()?;
    parse_discovery(&bytes)
}

fn parse_discovery(bytes: &[u8]) -> Option<Discovery> {
    if bytes.len() > 4096 {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    if v.get("version")?.as_u64()? != u64::from(dm_api::PROTOCOL_VERSION) {
        return None;
    }
    if v.get("pid")?.as_u64().is_none_or(|pid| pid == 0) {
        return None;
    }
    let port = u16::try_from(v.get("port")?.as_u64()?)
        .ok()
        .filter(|p| *p != 0)?;
    let token = v.get("token")?.as_str()?;
    if token.len() != 32 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(Discovery {
        port,
        token: token.to_owned(),
    })
}

/// Why an exchange failed — decides whether a retry can duplicate a
/// command (A19/C-01).
#[derive(Debug)]
enum ExchangeError {
    /// Never connected: request bytes were not sent. Safe to retry
    /// after auto-starting the app, for any command.
    NotSent,
    /// Connected and (maybe) sent, then timeout/EOF/garbage: the app
    /// may already have executed the command. Never retry a
    /// non-idempotent command after this.
    Ambiguous,
    /// A complete HTTP response was received. 401/403 mean the auth
    /// gate rejected it before dispatch (safe to retry once with
    /// fresh discovery); other statuses carry a typed error body.
    Http(u16, String),
    /// Response exceeded the frame cap.
    TooLarge,
}

/// One minimal HTTP/1.1 exchange over loopback with a total deadline
/// and bounded response (A20). The dm-api server replies
/// `Content-Length` + `Connection: close`.
fn http_exchange(
    port: u16,
    request: &[u8],
    timeout: Duration,
) -> Result<(u16, String), ExchangeError> {
    let deadline = Instant::now() + timeout;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, timeout.min(Duration::from_secs(2)))
        .map_err(|_| ExchangeError::NotSent)?;
    let arm = |stream: &TcpStream| -> Result<(), ExchangeError> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or(ExchangeError::Ambiguous)?;
        stream
            .set_read_timeout(Some(remaining))
            .and_then(|()| stream.set_write_timeout(Some(remaining)))
            .map_err(|_| ExchangeError::Ambiguous)
    };
    arm(&stream)?;
    // A write failure may still have delivered the request.
    stream
        .write_all(request)
        .map_err(|_| ExchangeError::Ambiguous)?;
    const MAX_RAW: usize = MAX_FRAME_BYTES + 16 * 1024;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        arm(&stream)?;
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if raw.len() > MAX_RAW {
                    return Err(ExchangeError::TooLarge);
                }
            }
            Err(_) => return Err(ExchangeError::Ambiguous),
        }
    }
    let text = String::from_utf8(raw).map_err(|_| ExchangeError::Ambiguous)?;
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or(ExchangeError::Ambiguous)?;
    if head.len() > 16 * 1024 {
        return Err(ExchangeError::TooLarge);
    }
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or(ExchangeError::Ambiguous)?;
    let mut parts = status_line.split_whitespace();
    if !matches!(parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(ExchangeError::Ambiguous);
    }
    let status: u16 = parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or(ExchangeError::Ambiguous)?;
    let mut content_length: Option<usize> = None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(ExchangeError::Ambiguous)?;
        if name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(ExchangeError::Ambiguous);
            }
            content_length = Some(value.trim().parse().map_err(|_| ExchangeError::Ambiguous)?);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(ExchangeError::Ambiguous);
        }
    }
    if content_length != Some(body.len()) {
        return Err(ExchangeError::Ambiguous);
    }
    if status == 200 {
        Ok((status, body.to_owned()))
    } else {
        Err(ExchangeError::Http(status, body.to_owned()))
    }
}

fn health_ok(d: &Discovery) -> bool {
    let req = format!(
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
        d.port, d.token
    );
    // Verify the responder is the app on the expected port, not just
    // anything returning 200 (A09, partial: full HMAC challenge is a
    // protocol change).
    match http_exchange(d.port, req.as_bytes(), HEALTH_TIMEOUT) {
        Ok((200, body)) => serde_json::from_str::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| {
                let payload = v.get("payload")?;
                let ok = payload.get("status")?.as_str()? == "ok";
                let port_ok = payload.get("port")?.as_u64()? == u64::from(d.port);
                Some(ok && port_ok)
            })
            .unwrap_or(false),
        _ => false,
    }
}

/// Browsers the extension may identify as (P0 per-browser heartbeat).
/// Chromium-family browsers share one extension ID/manifest, so the
/// host cannot tell them apart; the extension self-identifies on each
/// envelope and we forward it as a header. Anything off-list is dropped
/// (the app then reports aggregate contact, labelled honestly).
const KNOWN_BROWSERS: &[&str] = &[
    "chrome", "firefox", "brave", "edge", "opera", "vivaldi", "chromium",
];

fn sanitized_browser(value: Option<&serde_json::Value>) -> Option<&'static str> {
    let name = value.and_then(|v| v.as_str())?;
    KNOWN_BROWSERS.iter().copied().find(|b| *b == name)
}

/// Browser identity learned from the extension's envelopes. One host
/// process serves one browser port, so this is per-browser by
/// construction once known.
fn browser_identity() -> &'static Mutex<Option<&'static str>> {
    static IDENTITY: std::sync::OnceLock<Mutex<Option<&'static str>>> = std::sync::OnceLock::new();
    IDENTITY.get_or_init(|| Mutex::new(None))
}

fn note_browser_identity(env: &serde_json::Value) {
    if let Some(browser) = sanitized_browser(env.get("browser")) {
        if let Ok(mut guard) = browser_identity().lock() {
            *guard = Some(browser);
        }
    }
}

fn browser_header() -> String {
    match browser_identity().lock().ok().and_then(|g| *g) {
        Some(browser) => format!("X-Getrix-Browser: {browser}\r\n"),
        None => String::new(),
    }
}

/// Best-effort immediate heartbeat for hello/ping/open_app, which the
/// host answers itself: a zero-wait push poll notes contact (with
/// browser identity) in the app right away instead of at the next
/// long-poll. Failures are ignored; the long-poll remains the truth.
fn note_contact() {
    if let Some(d) = read_discovery() {
        let req = format!(
            "GET /pushes?since={}&wait=0 HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nX-Getrix-Caller: extension\r\n{}Connection: close\r\n\r\n",
            u64::MAX,
            d.port,
            d.token,
            browser_header()
        );
        let _ = http_exchange(d.port, req.as_bytes(), Duration::from_millis(600));
    }
}

/// POSTs one envelope to the app. Caller header narrows authority to
/// the extension allowlist server-side (A01).
fn app_command(d: &Discovery, envelope: &[u8], timeout: Duration) -> Result<String, ExchangeError> {
    let head = format!(
        "POST /command HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nX-Getrix-Caller: extension\r\n{}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        d.port,
        d.token,
        browser_header(),
        envelope.len()
    );
    let mut req = head.into_bytes();
    req.extend_from_slice(envelope);
    http_exchange(d.port, &req, timeout).map(|(_, body)| body)
}

#[derive(PartialEq, Debug)]
enum Ensure {
    /// App was already reachable.
    Running,
    /// We spawned the app and it came up.
    Started,
    /// No binary found, or it did not come up in time.
    Failed,
}

fn ensure_app() -> Ensure {
    // A19: one spawn attempt at a time across request threads, with a
    // cooldown so a dead app is not respawned on every message.
    static ENSURE_LOCK: Mutex<()> = Mutex::new(());
    static LAST_SPAWN: Mutex<Option<Instant>> = Mutex::new(None);
    let _guard = ENSURE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(d) = read_discovery() {
        if health_ok(&d) {
            return Ensure::Running;
        }
    }
    let recently_spawned = LAST_SPAWN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|at| at.elapsed() < Duration::from_secs(5));
    if !recently_spawned {
        let Some(bin) = find_app_binary() else {
            eprintln!("dm-nmhost: Getrix binary not found; cannot auto-start");
            return Ensure::Failed;
        };
        if !spawn_app(&bin) {
            eprintln!("dm-nmhost: failed to spawn {}", bin.display());
            return Ensure::Failed;
        }
        *LAST_SPAWN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }
    let deadline = Instant::now() + START_WAIT;
    while Instant::now() < deadline {
        std::thread::sleep(START_POLL);
        if let Some(d) = read_discovery() {
            if health_ok(&d) {
                return Ensure::Started;
            }
        }
    }
    eprintln!("dm-nmhost: Getrix started but did not answer in time");
    Ensure::Failed
}

fn spawn_app(bin: &Path) -> bool {
    let mut cmd = std::process::Command::new(bin);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: keep the detached GUI app console-free.
        cmd.creation_flags(0x0800_0000);
    }
    cmd.spawn().is_ok()
}

fn is_executable_file(p: &Path) -> bool {
    if !p.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Locates the Getrix app binary (A13): sibling of this host and
/// known install locations first, PATH last. `GETRIX_APP_BIN` is a
/// dev-only override, ignored in release builds.
fn find_app_binary() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Ok(b) = std::env::var("GETRIX_APP_BIN") {
        let p = PathBuf::from(&b);
        if is_executable_file(&p) {
            return Some(p);
        }
    }
    let exe_name = if cfg!(windows) {
        "getrix.exe"
    } else {
        "getrix"
    };
    if let Ok(me) = std::env::current_exe() {
        if let Some(dir) = me.parent() {
            let cand = dir.join(exe_name);
            if is_executable_file(&cand) {
                return Some(cand);
            }
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    #[cfg(target_os = "macos")]
    {
        candidates.push(PathBuf::from(
            "/Applications/Getrix.app/Contents/MacOS/getrix",
        ));
        if let Some(home) = std::env::var_os("HOME") {
            candidates
                .push(PathBuf::from(home).join("Applications/Getrix.app/Contents/MacOS/getrix"));
        }
    }
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            candidates.push(PathBuf::from(local).join("Programs/Getrix/getrix.exe"));
        }
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            candidates.push(PathBuf::from(pf).join("Getrix/getrix.exe"));
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        candidates.push(PathBuf::from("/usr/bin/getrix"));
        if let Some(home) = std::env::var_os("HOME") {
            candidates.push(PathBuf::from(home).join(".local/bin/getrix"));
        }
    }
    if let Some(found) = candidates.into_iter().find(|p| is_executable_file(p)) {
        return Some(found);
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            // Skip empty/relative PATH entries (cwd hijack).
            if !dir.is_absolute() {
                continue;
            }
            let cand = dir.join(exe_name);
            if is_executable_file(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

fn error_reply(id: &str, code: &str, message: &str, retryable: bool) -> Vec<u8> {
    serde_json::json!({
        "v": dm_api::PROTOCOL_VERSION,
        "id": id,
        "type": "error",
        "payload": {
            "code": code,
            "message": message,
            "retryable": retryable,
            "hint": "Start Getrix, then retry"
        }
    })
    .to_string()
    .into_bytes()
}

fn stub_addr() -> Option<String> {
    // A13: the stub relay forwards envelopes (incl. cookies) to an
    // arbitrary address; it must not exist in release builds.
    #[cfg(debug_assertions)]
    {
        std::env::var("GETRIX_STUB_ADDR")
            .ok()
            .filter(|s| !s.is_empty())
    }
    #[cfg(not(debug_assertions))]
    {
        None
    }
}

/// Spike B stub relay (one JSON line in, one line out). Kept so the
/// The legacy harness can drive this binary without the full app.
fn forward_to_stub(payload: &[u8], addr: &str) -> Option<Vec<u8>> {
    use std::io::BufRead;
    let socket: std::net::SocketAddr = addr.parse().ok()?;
    let mut stream = TcpStream::connect_timeout(&socket, Duration::from_secs(2)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .ok()?;
    stream.write_all(payload).ok()?;
    stream.write_all(b"\n").ok()?;
    let mut reader = io::BufReader::new(stream.take((MAX_FRAME_BYTES + 1) as u64));
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    if line.len() > MAX_FRAME_BYTES {
        return None;
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.as_bytes().to_vec())
    }
}

fn handle(payload: &[u8]) -> Vec<u8> {
    let env: serde_json::Value = match serde_json::from_slice(payload) {
        Ok(v) => v,
        Err(_) => return error_reply("", "bad_envelope", "malformed protocol message", false),
    };
    let id = env
        .get("id")
        .and_then(|i| i.as_str())
        .unwrap_or("")
        .to_owned();
    if env.get("v").and_then(|x| x.as_u64()) != Some(dm_api::PROTOCOL_VERSION as u64) {
        return error_reply(
            &id,
            "unsupported_version",
            "extension protocol is newer than this app; update Getrix",
            false,
        );
    }
    let msg_type = env.get("type").and_then(|x| x.as_str()).unwrap_or("");
    if id.len() > 128 || msg_type.len() > 64 {
        return error_reply("", "bad_envelope", "envelope id/type too long", false);
    }
    // A01: capability allowlist in the host itself.
    if !EXTENSION_COMMANDS.contains(&msg_type) {
        return error_reply(
            &id,
            "forbidden",
            "command not available to the extension",
            false,
        );
    }

    note_browser_identity(&env);

    // Spike B stub mode: forward everything verbatim.
    if let Some(addr) = stub_addr() {
        return match forward_to_stub(payload, &addr) {
            Some(reply) => reply,
            None => error_reply(&id, "app_unreachable", "app stub did not answer", true),
        };
    }

    match msg_type {
        "hello" => match ensure_app() {
            Ensure::Failed => error_reply(
                &id,
                "app_unreachable",
                "Getrix is not running and could not be started",
                true,
            ),
            _ => {
                note_contact();
                serde_json::json!({
                "v": dm_api::PROTOCOL_VERSION,
                "id": id,
                "type": "hello_ack",
                "payload": {
                    "protocol": dm_api::PROTOCOL_VERSION,
                    "features": ["takeover", "context_menus", "download_all", "media_detect", "in_page_pill"],
                    "app": "getrix"
                }
            })
                .to_string()
                .into_bytes()
            }
        },
        "ping" => match ensure_app() {
            Ensure::Failed => error_reply(&id, "app_unreachable", "Getrix is not running", true),
            _ => {
                note_contact();
                serde_json::json!({
                    "v": dm_api::PROTOCOL_VERSION,
                    "id": id,
                    "type": "pong",
                    "payload": {}
                })
                .to_string()
                .into_bytes()
            }
        },
        "open_app" => match ensure_app() {
            Ensure::Failed => {
                error_reply(&id, "app_unreachable", "Getrix could not be started", true)
            }
            state => {
                note_contact();
                serde_json::json!({
                    "v": dm_api::PROTOCOL_VERSION,
                    "id": id,
                    "type": "open_app_result",
                    "payload": { "started": state == Ensure::Started }
                })
                .to_string()
                .into_bytes()
            }
        },
        _ => {
            let payload_value = env.get("payload").cloned().unwrap_or(serde_json::json!({}));
            if !payload_value.is_object() {
                return error_reply(&id, "bad_envelope", "payload must be an object", false);
            }
            forward_to_app(payload, &id, msg_type, &payload_value)
        }
    }
}

/// Forwards an envelope to the app's loopback API.
///
/// Retry policy (A19/C-01): retry once after auto-start only when the
/// request provably did not execute — connect failure before sending,
/// or an auth-gate rejection (401/403) with stale discovery. After an
/// ambiguous failure (timeout/EOF after sending) a non-idempotent
/// command is NEVER replayed; the extension gets a typed,
/// non-retryable error instead of a duplicate download/job.
fn forward_to_app(
    payload: &[u8],
    id: &str,
    cmd: &str,
    payload_value: &serde_json::Value,
) -> Vec<u8> {
    let timeout = command_timeout(cmd, payload_value);
    for attempt in 0..2 {
        if let Some(d) = read_discovery() {
            match app_command(&d, payload, timeout) {
                Ok(body) => return body.into_bytes(),
                Err(ExchangeError::Http(status, body)) => {
                    // Typed app errors are surfaced, not masked as
                    // unreachable (A19). Auth-gate rejections happen
                    // before dispatch, so one retry with fresh
                    // discovery after auto-start is safe.
                    let typed = serde_json::from_str::<serde_json::Value>(&body)
                        .ok()
                        .is_some_and(|v| v.get("type").and_then(|t| t.as_str()) == Some("error"));
                    if attempt == 0 && matches!(status, 401 | 403) {
                        if ensure_app() == Ensure::Failed {
                            break;
                        }
                        continue;
                    }
                    if typed {
                        return body.into_bytes();
                    }
                    return error_reply(
                        id,
                        "app_unreachable",
                        "Getrix returned an unexpected response",
                        true,
                    );
                }
                Err(ExchangeError::TooLarge) => {
                    return error_reply(
                        id,
                        "response_too_large",
                        "Getrix reply exceeded the message size limit",
                        false,
                    );
                }
                Err(ExchangeError::Ambiguous) => {
                    if attempt == 0 && is_idempotent(cmd) {
                        // Read-only: one retry is safe.
                        if ensure_app() == Ensure::Failed {
                            break;
                        }
                        continue;
                    }
                    return error_reply(
                        id,
                        "timeout",
                        "Getrix did not answer in time; the request may already have been processed and was not retried",
                        false,
                    );
                }
                Err(ExchangeError::NotSent) => {
                    // Fall through to auto-start + one retry.
                }
            }
        }
        if attempt == 0 && ensure_app() == Ensure::Failed {
            break;
        }
    }
    error_reply(
        id,
        "app_unreachable",
        "Getrix is not running and could not be started",
        true,
    )
}

/// Per-connection token bucket (docs/05 §6 "rate-limit bursts",
/// audit G8). The browser spawns one host process per extension port,
/// so a bucket here is exactly a per-tab limit.
struct RateLimiter {
    tokens: f64,
    rate: f64,
    burst: f64,
    last: Instant,
}

impl RateLimiter {
    fn new(burst: f64, rate: f64) -> Self {
        Self {
            tokens: burst,
            rate,
            burst,
            last: Instant::now(),
        }
    }

    /// Consumes one token at `now`. `Err(id)` when the bucket is dry —
    /// the id is echoed in the `rate_limited` error reply.
    fn check(&mut self, frame: &[u8], now: Instant) -> Result<(), String> {
        let elapsed = now.duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.rate).min(self.burst);
        let parsed = serde_json::from_slice::<serde_json::Value>(frame).ok();
        let id = parsed
            .as_ref()
            .and_then(|v| v.get("id").and_then(|i| i.as_str()).map(String::from))
            .unwrap_or_default();
        // A16: a batch costs proportionally to its size.
        let batch = parsed
            .as_ref()
            .and_then(|v| v.get("payload"))
            .and_then(|p| p.get("urls"))
            .and_then(|u| u.as_array())
            .map_or(0, |a| a.len());
        let cost = 1.0 + (batch / 50) as f64;
        if self.tokens >= cost.min(self.burst) {
            self.tokens -= cost;
            Ok(())
        } else {
            Err(id)
        }
    }
}

/// Long-polls the app for push envelopes and writes them to the
/// browser un-solicited (docs/05 §6 app→extension messages, audit G6).
fn push_loop(out: Arc<Mutex<io::Stdout>>) {
    // Start at the current sequence: no replay of stale pushes to
    // every newly spawned host (C-19).
    let mut since: u64 = u64::MAX;
    loop {
        let Some(d) = read_discovery() else {
            thread::sleep(Duration::from_secs(2));
            continue;
        };
        let req = format!(
            "GET /pushes?since={}&wait=20000 HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nX-Getrix-Caller: extension\r\n{}Connection: close\r\n\r\n",
            since,
            d.port,
            d.token,
            browser_header()
        );
        match http_exchange(d.port, req.as_bytes(), Duration::from_millis(25_000)) {
            Ok((200, body)) => {
                let mut advanced = false;
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
                    let payload = v.get("payload");
                    if let Some(seq) = payload.and_then(|p| p.get("seq")).and_then(|x| x.as_u64()) {
                        if let Some(arr) = payload
                            .and_then(|p| p.get("pushes"))
                            .and_then(|x| x.as_array())
                        {
                            for env in arr {
                                if let Ok(bytes) = serde_json::to_vec(env) {
                                    if bytes.len() > MAX_FRAME_BYTES {
                                        continue; // skip oversize push, stay alive
                                    }
                                    let mut guard = out.lock().unwrap_or_else(|e| e.into_inner());
                                    if crate::write_frame(&mut *guard, &bytes).is_err() {
                                        return; // browser closed the pipe
                                    }
                                }
                            }
                        }
                        since = seq;
                        advanced = true;
                    }
                }
                if !advanced {
                    thread::sleep(Duration::from_secs(2));
                }
            }
            _ => thread::sleep(Duration::from_secs(2)),
        }
    }
}

pub fn run_host() -> io::Result<()> {
    let mut stdin = io::stdin().lock();
    let out: Arc<Mutex<io::Stdout>> = Arc::new(Mutex::new(io::stdout()));
    // G6: keep pumping app→extension pushes while idle on stdin.
    {
        let out = out.clone();
        let _ = thread::Builder::new().spawn(move || push_loop(out));
    }
    // G8: per-tab burst guard before any envelope reaches the app.
    let mut limiter = RateLimiter::new(20.0, 10.0);
    let mut handlers: Vec<thread::JoinHandle<()>> = Vec::new();
    let read_result = loop {
        let frame = match crate::read_frame(&mut stdin) {
            Ok(Some(frame)) => frame,
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        };
        // C-19: one slow command (media_probe) must not block a
        // takeover on the same port; replies correlate by id.
        let out_thread = out.clone();
        let limited = limiter.check(&frame, Instant::now());
        let spawned = thread::Builder::new().spawn(move || {
            let reply = match limited {
                // A panicking handler must still answer the extension
                // with a framed error instead of silence to timeout.
                Ok(()) => {
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle(&frame)))
                    {
                        Ok(reply) => reply,
                        Err(_) => {
                            let id = serde_json::from_slice::<serde_json::Value>(&frame)
                                .ok()
                                .and_then(|v| {
                                    v.get("id").and_then(|i| i.as_str()).map(String::from)
                                })
                                .unwrap_or_default();
                            error_reply(&id, "internal_error", "Getrix hit an internal error", true)
                        }
                    }
                }
                Err(id) => error_reply(&id, "rate_limited", "too many messages; slow down", true),
            };
            // A21: an oversize reply becomes a framed typed error;
            // the host stays alive.
            let reply = if reply.len() > MAX_FRAME_BYTES {
                let id = serde_json::from_slice::<serde_json::Value>(&frame)
                    .ok()
                    .and_then(|v| v.get("id").and_then(|i| i.as_str()).map(String::from))
                    .unwrap_or_default();
                error_reply(
                    &id,
                    "response_too_large",
                    "Getrix reply exceeded the message size limit",
                    false,
                )
            } else {
                reply
            };
            let mut guard = out_thread.lock().unwrap_or_else(|e| e.into_inner());
            let _ = crate::write_frame(&mut *guard, &reply);
        });
        match spawned {
            Ok(handle) => handlers.push(handle),
            Err(_) => {
                // Thread spawn failure: answer inline rather than dying.
                let reply = error_reply("", "app_unreachable", "host is overloaded", true);
                let mut guard = out.lock().unwrap_or_else(|e| e.into_inner());
                let _ = crate::write_frame(&mut *guard, &reply);
            }
        }
        // Reap finished handlers so the vec cannot grow without bound.
        handlers.retain(|h| !h.is_finished());
    };
    // EOF (or a framing error) must not drop in-flight replies: a
    // one-shot caller that closes stdin after one frame still gets
    // its answer. Join every handler before returning.
    for handle in handlers {
        let _ = handle.join();
    }
    if let Err(e) = &read_result {
        // Oversize/malformed framing gets a framed typed error, not
        // silence on stdout (the stream is unusable afterwards).
        let reply = error_reply("", "bad_frame", &e.to_string(), false);
        let mut guard = out.lock().unwrap_or_else(|e| e.into_inner());
        let _ = crate::write_frame(&mut *guard, &reply);
    }
    read_result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_blocks_privileged_commands_without_forwarding() {
        for cmd in [
            "remove",
            "set_settings",
            "history_clear",
            "remote_set",
            "components_install",
            "media_download",
            "pause",
            "torrent_remove",
        ] {
            let frame =
                serde_json::json!({"v": 1, "id": "x1", "type": cmd, "payload": {}}).to_string();
            let reply: serde_json::Value =
                serde_json::from_slice(&handle(frame.as_bytes())).unwrap();
            assert_eq!(reply["type"], "error", "{cmd}");
            assert_eq!(reply["payload"]["code"], "forbidden", "{cmd}");
            assert_eq!(reply["id"], "x1", "{cmd}");
        }
    }

    #[test]
    fn browser_identity_is_allowlisted() {
        for known in KNOWN_BROWSERS {
            assert_eq!(
                sanitized_browser(Some(&serde_json::json!(known))),
                Some(*known)
            );
        }
        // Header-injection / unknown values never reach the app.
        for bad in ["chrome\r\nX-Evil: 1", "safari", "", "CHROME"] {
            assert_eq!(sanitized_browser(Some(&serde_json::json!(bad))), None);
        }
        assert_eq!(sanitized_browser(None), None);
        assert_eq!(sanitized_browser(Some(&serde_json::json!(42))), None);
    }

    #[test]
    fn per_command_timeouts_cover_long_requests() {
        let empty = serde_json::json!({});
        assert!(command_timeout("media_probe", &empty) >= Duration::from_secs(40));
        assert!(command_timeout("add_batch", &empty) >= Duration::from_secs(35));
        assert!(command_timeout("repair", &empty) >= Duration::from_secs(15));
        assert!(command_timeout("media_supported", &empty) >= Duration::from_secs(15));
        let magnet = serde_json::json!({"url": "magnet:?xt=urn:btih:abc"});
        assert!(command_timeout("add_download", &magnet) >= Duration::from_secs(60));
    }

    #[test]
    fn non_idempotent_commands_are_never_retried() {
        for cmd in ["add_download", "add_batch", "media_probe", "repair"] {
            assert!(!is_idempotent(cmd), "{cmd}");
        }
        for cmd in ["list", "get_settings", "media_supported", "probe_url"] {
            assert!(is_idempotent(cmd), "{cmd}");
        }
    }

    #[test]
    fn discovery_parsing_is_strict() {
        let good = serde_json::json!({
            "port": 12345, "token": "0123456789abcdef0123456789abcdef",
            "pid": 42, "version": 1
        })
        .to_string();
        assert!(parse_discovery(good.as_bytes()).is_some());
        for bad in [
            // Port truncation (70000 as u16) must not happen.
            serde_json::json!({"port": 70000, "token": "0123456789abcdef0123456789abcdef", "pid": 42, "version": 1}),
            // CRLF token = header injection.
            serde_json::json!({"port": 12345, "token": "abc\r\nInjected: x", "pid": 42, "version": 1}),
            serde_json::json!({"port": 0, "token": "0123456789abcdef0123456789abcdef", "pid": 42, "version": 1}),
            serde_json::json!({"port": 12345, "token": "0123456789abcdef0123456789abcdef", "pid": 42, "version": 2}),
            serde_json::json!({"port": 12345, "token": "short", "pid": 42, "version": 1}),
        ] {
            assert!(
                parse_discovery(bad.to_string().as_bytes()).is_none(),
                "{bad}"
            );
        }
        assert!(parse_discovery(&vec![b'x'; 5000]).is_none());
    }

    #[test]
    fn windows_registrations_cover_all_browsers_with_expected_keys() {
        // Regression: repair wrote all seven HKCU keys, but status only
        // knew Chrome/Firefox, so the other five showed "Not reported".
        // Repair and status now share this table; pin every key.
        let expected: &[(&str, &str, &str)] = &[
            (
                "chrome",
                r"HKCU\Software\Google\Chrome\NativeMessagingHosts\com.getrix.host",
                "com.getrix.host.chrome.json",
            ),
            (
                "firefox",
                r"HKCU\Software\Mozilla\NativeMessagingHosts\com.getrix.host",
                "com.getrix.host.firefox.json",
            ),
            (
                "brave",
                r"HKCU\Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\com.getrix.host",
                "com.getrix.host.chrome.json",
            ),
            (
                "vivaldi",
                r"HKCU\Software\Vivaldi\NativeMessagingHosts\com.getrix.host",
                "com.getrix.host.chrome.json",
            ),
            (
                "edge",
                r"HKCU\Software\Microsoft\Edge\NativeMessagingHosts\com.getrix.host",
                "com.getrix.host.chrome.json",
            ),
            (
                "opera",
                r"HKCU\Software\Opera Software\Opera Stable\NativeMessagingHosts\com.getrix.host",
                "com.getrix.host.chrome.json",
            ),
            (
                "chromium",
                r"HKCU\Software\Chromium\NativeMessagingHosts\com.getrix.host",
                "com.getrix.host.chrome.json",
            ),
        ];
        assert_eq!(WINDOWS_BROWSER_REGISTRATIONS.len(), expected.len());
        for (browser, key, manifest) in expected {
            let reg = windows_registration(browser)
                .unwrap_or_else(|| panic!("no Windows registration for {browser}"));
            assert_eq!(format!(r"HKCU\{}", reg.registry_subkey), *key, "{browser}");
            assert_eq!(reg.manifest_file, *manifest, "{browser}");
            assert!(
                !reg.exe_candidates.is_empty(),
                "{browser} needs exe candidates so status can tell \
                 \"registered\" from \"not installed\""
            );
            assert!(
                reg.exe_candidates.iter().all(|c| c.ends_with(".exe")),
                "{browser}: {:?}",
                reg.exe_candidates
            );
        }
        // No duplicate browser keys or registry keys.
        let mut browsers: Vec<_> = WINDOWS_BROWSER_REGISTRATIONS
            .iter()
            .map(|r| r.browser)
            .collect();
        browsers.sort_unstable();
        browsers.dedup();
        assert_eq!(browsers.len(), expected.len());
        let mut keys: Vec<_> = WINDOWS_BROWSER_REGISTRATIONS
            .iter()
            .map(|r| r.registry_subkey)
            .collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), expected.len());
        assert!(windows_registration("safari").is_none());
        assert!(windows_registration("firefox_flatpak").is_none());
    }

    #[test]
    fn windows_registry_value_matching_normalises_case_and_separators() {
        let expected = Path::new(
            r"C:\Users\q\AppData\Local\Getrix/NativeMessagingHosts\com.getrix.host.chrome.json",
        );
        assert!(windows_registry_value_matches(
            r"c:\users\q\appdata\local\getrix\nativemessaginghosts\com.getrix.host.chrome.json",
            expected
        ));
        assert!(windows_registry_value_matches(
            &expected.to_string_lossy(),
            expected
        ));
        // A stale/other manifest must not count as registered.
        assert!(!windows_registry_value_matches(
            r"C:\Users\q\AppData\Local\Getrix\NativeMessagingHosts\com.getrix.host.firefox.json",
            expected
        ));
        assert!(!windows_registry_value_matches("", expected));
    }

    #[test]
    fn frame_partial_header_is_error_not_eof() {
        let mut cursor = io::Cursor::new(vec![5u8, 0]);
        assert!(read_frame(&mut cursor).is_err());
        let mut empty = io::Cursor::new(Vec::new());
        assert!(read_frame(&mut empty).unwrap().is_none());
    }

    #[test]
    fn ambiguous_failure_executes_exactly_once() {
        // Stub app: accepts, reads the request, then drops the
        // connection without replying (timeout-after-process shape).
        // forward_to_app must not replay a non-idempotent command.
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits2 = hits.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                hits2.fetch_add(1, AtomicOrdering::SeqCst);
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                drop(stream); // close without a response
            }
        });
        // Point discovery at the stub via a temp data dir.
        let dir = std::env::temp_dir().join(format!("getrix-nmhost-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("discovery.json"),
            serde_json::json!({
                "port": port, "token": "0123456789abcdef0123456789abcdef",
                "pid": 42, "version": 1
            })
            .to_string(),
        )
        .unwrap();
        std::env::set_var("GETRIX_DATA_DIR", &dir);
        let frame = serde_json::json!({
            "v": 1, "id": "a1", "type": "add_download",
            "payload": {"url": "https://example.com/f.zip"}
        })
        .to_string();
        let reply: serde_json::Value = serde_json::from_slice(&handle(frame.as_bytes())).unwrap();
        std::env::remove_var("GETRIX_DATA_DIR");
        assert_eq!(reply["payload"]["code"], "timeout");
        assert_eq!(reply["payload"]["retryable"], false);
        assert_eq!(
            hits.load(AtomicOrdering::SeqCst),
            1,
            "non-idempotent command was replayed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
