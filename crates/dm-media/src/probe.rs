//! Probing (`yt-dlp -J`, docs/06 section 4): fixed argument arrays,
//! scrubbed environment, hard timeout with process-tree kill.

use crate::error::MediaError;
use crate::model::MediaInfo;
use crate::proc::{scrubbed_command, signal_tree};
use std::io::Read;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

/// Authentication mode for probe/download (docs/06 section 7).
/// The app never asks for a password; cookies come from the browser,
/// the extension (consented), or a Netscape cookies file.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum CookiesMode {
    /// No authentication.
    #[default]
    None,
    /// Import from a locally installed browser (`chrome`, `firefox`, …)
    /// via yt-dlp's `--cookies-from-browser`.
    Browser(String),
    /// Netscape cookies.txt file via `--cookies`.
    File(PathBuf),
    /// Raw `Cookie:` header forwarded by the extension (consented).
    /// Passed as `--add-header`; NEVER logged (redacted everywhere).
    Header(String),
}

// Manual Debug: the Header variant carries a secret and must never
// print it (job specs get Debug-formatted into logs/diagnostics).
impl std::fmt::Debug for CookiesMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CookiesMode::None => write!(f, "CookiesMode::None"),
            CookiesMode::Browser(name) => write!(f, "CookiesMode::Browser({name:?})"),
            CookiesMode::File(path) => write!(f, "CookiesMode::File({path:?})"),
            CookiesMode::Header(_) => write!(f, "CookiesMode::Header([redacted])"),
        }
    }
}

impl CookiesMode {
    /// yt-dlp arguments for this mode. Callers must never log the
    /// returned vector when it contains a `Header` value.
    pub fn args(&self) -> Vec<String> {
        match self {
            CookiesMode::None => Vec::new(),
            CookiesMode::Browser(name) => {
                vec!["--cookies-from-browser".into(), name.to_ascii_lowercase()]
            }
            CookiesMode::File(path) => {
                vec!["--cookies".into(), path.display().to_string()]
            }
            CookiesMode::Header(value) => {
                vec!["--add-header".into(), format!("Cookie: {value}")]
            }
        }
    }

    /// Redacted Debug-safe description for logs/UI.
    pub fn describe(&self) -> String {
        match self {
            CookiesMode::None => "none".into(),
            CookiesMode::Browser(name) => format!("browser:{name}"),
            CookiesMode::File(_) => "cookies-file".into(),
            CookiesMode::Header(_) => "extension-header".into(),
        }
    }
}

/// Maximum accepted media URL length.
pub const MAX_MEDIA_URL_LEN: usize = 8192;

/// True for an IP literal that is not a public unicast address
/// (loopback/private/link-local/reserved/multicast/documentation).
/// Hostnames are not resolved here; yt-dlp resolves them itself, so
/// this only stops literal-address SSRF (C1).
pub fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            x == 0
                || x == 10
                || x == 127
                || x >= 224
                || (x == 100 && (64..=127).contains(&y))
                || (x == 169 && y == 254)
                || (x == 172 && (16..=31).contains(&y))
                || (x == 192 && y == 168)
                || (x == 192 && y == 0 && (z == 0 || z == 2))
                || (x == 192 && y == 88 && z == 99)
                || (x == 198 && (y == 18 || y == 19))
                || (x == 198 && y == 51 && z == 100)
                || (x == 203 && y == 0 && z == 113)
        }
        IpAddr::V6(a) => {
            let seg = a.segments();
            // Only global unicast 2000::/3, minus special-use ranges;
            // IPv4-mapped/NAT64/ULA/link-local/loopback fail closed.
            !((seg[0] & 0xe000) == 0x2000
                && !(seg[0] == 0x2001 && seg[1] < 0x0200)
                && !(seg[0] == 0x2001 && seg[1] == 0x0db8)
                && seg[0] != 0x2002
                && !(seg[0] == 0x3fff && (seg[1] & 0xf000) == 0))
        }
    }
}

/// Split `scheme://authority/rest`; returns (scheme, authority).
fn split_authority(url: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    Some((scheme, authority))
}

/// Host part of an authority, validating port syntax. Returns the
/// host without brackets/port, lowercased for names.
fn authority_host(authority: &str, allow_userinfo: bool) -> Result<String, MediaError> {
    let invalid = || MediaError::InvalidSpec("invalid URL authority".into());
    let hostport = match authority.rsplit_once('@') {
        Some((userinfo, hostport)) => {
            if !allow_userinfo || userinfo.is_empty() {
                return Err(MediaError::InvalidSpec(
                    "URL credentials are not supported".into(),
                ));
            }
            hostport
        }
        None => authority,
    };
    let (host, port) = if let Some(rest) = hostport.strip_prefix('[') {
        let (host, tail) = rest.split_once(']').ok_or_else(invalid)?;
        let port = match tail.strip_prefix(':') {
            Some(p) => Some(p),
            None if tail.is_empty() => None,
            None => return Err(invalid()),
        };
        (host.to_string(), port)
    } else {
        match hostport.rsplit_once(':') {
            Some((host, port)) => (host.to_string(), Some(port)),
            None => (hostport.to_string(), None),
        }
    };
    if let Some(port) = port {
        if port.is_empty()
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u32>().map_or(true, |p| p == 0 || p > 65535)
        {
            return Err(invalid());
        }
    }
    if host.is_empty() || host.len() > 253 {
        return Err(invalid());
    }
    Ok(host)
}

/// Validate a user/extension-supplied media URL before it reaches
/// yt-dlp (C1): http/https only, real host, no credentials, no
/// control/space characters, bounded length, and no loopback /
/// private / reserved IP-literal or localhost hosts. Callers must
/// still place `--` before the URL in argv as defence in depth.
pub fn validate_media_url(url: &str) -> Result<(), MediaError> {
    if url.is_empty() || url.len() > MAX_MEDIA_URL_LEN {
        return Err(MediaError::InvalidSpec(
            "media URL length out of range".into(),
        ));
    }
    if url.chars().any(|c| c.is_control() || c == ' ') {
        return Err(MediaError::InvalidSpec(
            "media URL contains whitespace/control characters".into(),
        ));
    }
    let (scheme, authority) = split_authority(url)
        .ok_or_else(|| MediaError::InvalidSpec("media URL must be http(s)://…".into()))?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(MediaError::InvalidSpec(
            "only http/https media URLs are supported".into(),
        ));
    }
    let host = authority_host(authority, false)?;
    validate_public_host(&host)
}

/// Reject localhost names and non-public IP literals.
pub fn validate_public_host(host: &str) -> Result<(), MediaError> {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return Err(MediaError::InvalidSpec(
            "local media URLs are not supported".into(),
        ));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_non_public_ip(ip) {
            return Err(MediaError::InvalidSpec(
                "non-public media URL host is not supported".into(),
            ));
        }
        return Ok(());
    }
    // Hostname: labels of letters/digits/hyphens (punycode included),
    // at least one dot is not required (intranet names still resolve
    // through yt-dlp), but underscores/other punctuation are rejected.
    if !lower
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        || lower.starts_with(['-', '.'])
        || lower.ends_with(['-', '.'])
        || lower.contains("..")
    {
        return Err(MediaError::InvalidSpec("invalid media URL host".into()));
    }
    Ok(())
}

/// Host of an http/https URL, when it parses under the same rules as
/// [`validate_media_url`] (but without the public-host policy).
pub fn url_host(url: &str) -> Option<String> {
    let (scheme, authority) = split_authority(url)?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    authority_host(authority, false)
        .ok()
        .map(|h| h.trim_end_matches('.').to_ascii_lowercase())
}

/// Browsers yt-dlp can import cookies from. Anything else — notably
/// the `browser:profile::container` grammar — is rejected so a spec
/// cannot point yt-dlp at an arbitrary profile directory (C12).
pub const SUPPORTED_BROWSERS: &[&str] = &[
    "brave", "chrome", "chromium", "edge", "firefox", "opera", "safari", "vivaldi", "whale",
];

/// Validate authentication options before spawn (C12).
pub fn validate_cookies(cookies: &CookiesMode) -> Result<(), MediaError> {
    match cookies {
        CookiesMode::None => Ok(()),
        CookiesMode::Browser(name) => {
            if SUPPORTED_BROWSERS.contains(&name.to_ascii_lowercase().as_str()) {
                Ok(())
            } else {
                Err(MediaError::InvalidSpec(format!(
                    "unsupported cookies browser: {name}"
                )))
            }
        }
        CookiesMode::File(path) => {
            // yt-dlp reads and writes this file back. Require an
            // existing regular `.txt` file at an absolute path so the
            // write-back target cannot be an arbitrary system file.
            let ok = path.is_absolute()
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("txt"))
                && std::fs::symlink_metadata(path)
                    .map(|m| m.file_type().is_file())
                    .unwrap_or(false);
            if ok {
                Ok(())
            } else {
                Err(MediaError::InvalidSpec(
                    "cookies file must be an existing absolute .txt file".into(),
                ))
            }
        }
        CookiesMode::Header(value) => {
            if value.is_empty() || value.len() > 16 * 1024 || value.chars().any(|c| c.is_control())
            {
                Err(MediaError::InvalidSpec(
                    "cookie header is empty, oversized, or contains control characters".into(),
                ))
            } else {
                Ok(())
            }
        }
    }
}

/// Validate a proxy URL (C12): known scheme, real host, no fragment
/// or path beyond `/`, bounded, no whitespace/control characters.
/// Credentials in the authority are allowed (proxy auth).
pub fn validate_proxy(proxy: &str) -> Result<(), MediaError> {
    if proxy.is_empty()
        || proxy.len() > 2048
        || proxy.chars().any(|c| c.is_control() || c == ' ')
        || proxy.contains('#')
    {
        return Err(MediaError::InvalidSpec("invalid proxy URL".into()));
    }
    let (scheme, authority) = split_authority(proxy)
        .ok_or_else(|| MediaError::InvalidSpec("invalid proxy URL".into()))?;
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "socks4" | "socks4a" | "socks5" | "socks5h"
    ) {
        return Err(MediaError::InvalidSpec("unsupported proxy scheme".into()));
    }
    let rest = &proxy[scheme.len() + 3 + authority.len()..];
    if !rest.is_empty() && rest != "/" {
        return Err(MediaError::InvalidSpec(
            "proxy URL must not contain a path".into(),
        ));
    }
    authority_host(authority, true)?;
    Ok(())
}

/// Options for one probe run.
#[derive(Debug, Clone)]
pub struct ProbeOptions {
    /// Hard deadline (docs/06: 30 s). The process tree is killed after.
    pub timeout: Duration,
    /// Managed JS runtime (Deno) passed as `--js-runtimes deno:<path>`.
    pub js_runtime: Option<PathBuf>,
    /// Authentication mode.
    pub cookies: CookiesMode,
    /// Proxy URL (`http://…` / `socks5://…`), when configured.
    pub proxy: Option<String>,
    /// Flat playlist probe (`--flat-playlist -J`) instead of single video.
    pub flat_playlist: bool,
    /// Extra environment for the child (tests only; production empty).
    pub env_extra: Vec<(String, String)>,
}

impl Default for ProbeOptions {
    fn default() -> Self {
        ProbeOptions {
            timeout: Duration::from_secs(30),
            js_runtime: None,
            cookies: CookiesMode::None,
            proxy: None,
            flat_playlist: false,
            env_extra: Vec::new(),
        }
    }
}

/// Fixed argument array for probing one URL (docs/06 section 4).
/// Never build shell strings from user input (AGENTS.md golden rule 6).
pub fn probe_args(url: &str) -> Vec<String> {
    vec![
        "-J".into(),
        "--ignore-config".into(),
        "--no-playlist".into(),
        "--no-warnings".into(),
        // Bound yt-dlp's own retry loops inside the 30 s probe
        // deadline: defaults (10 retries, 20 s socket timeout,
        // extractor retries) run for minutes on a stalled network,
        // so the hard kill was the only outcome and its generic
        // timeout hid yt-dlp's specific error.
        "--socket-timeout".into(),
        "10".into(),
        "--retries".into(),
        "2".into(),
        "--extractor-retries".into(),
        "1".into(),
        // Defence in depth (C1): even a validated URL is positional.
        "--".into(),
        url.into(),
    ]
}

/// Full argument array for a probe with options.
pub fn build_probe_args(url: &str, opts: &ProbeOptions) -> Vec<String> {
    let mut args = vec!["-J".to_string(), "--ignore-config".into()];
    args.push(if opts.flat_playlist {
        "--flat-playlist".into()
    } else {
        "--no-playlist".into()
    });
    args.push("--no-warnings".into());
    // Same in-deadline retry bounds as `probe_args` (see there).
    args.push("--socket-timeout".into());
    args.push("10".into());
    args.push("--retries".into());
    args.push("2".into());
    args.push("--extractor-retries".into());
    args.push("1".into());
    args.extend(opts.cookies.args());
    if let Some(proxy) = &opts.proxy {
        args.push("--proxy".into());
        args.push(proxy.clone());
    }
    if let Some(runtime) = &opts.js_runtime {
        args.push("--js-runtimes".into());
        args.push(format!("deno:{}", runtime.display()));
    }
    args.push("--".into());
    args.push(url.into());
    args
}

/// Parses `yt-dlp -J` JSON output into the typed model. Tolerates a
/// stray warning line before the JSON object.
pub fn parse_probe(json: &str) -> Result<MediaInfo, MediaError> {
    let trimmed = json.trim();
    match serde_json::from_str::<MediaInfo>(trimmed) {
        Ok(mut info) => {
            info.format_count = info.formats.len();
            Ok(info)
        }
        Err(first) => {
            // Retry on the outermost {...} span (banner lines before JSON).
            if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
                if end > start {
                    if let Ok(mut info) = serde_json::from_str::<MediaInfo>(&trimmed[start..=end]) {
                        info.format_count = info.formats.len();
                        return Ok(info);
                    }
                }
            }
            Err(MediaError::BadProbe(first.to_string()))
        }
    }
}

/// Runs a probe with a fixed argument array, scrubbed environment and
/// a hard timeout. On timeout the whole process tree is killed.
/// No shell is involved.
pub fn run_probe(ytdlp: &Path, url: &str, opts: &ProbeOptions) -> Result<MediaInfo, MediaError> {
    validate_media_url(url)?;
    validate_cookies(&opts.cookies)?;
    if let Some(proxy) = &opts.proxy {
        validate_proxy(proxy)?;
    }
    let args = build_probe_args(url, opts);
    let mut child = scrubbed_command(ytdlp, &opts.env_extra)
        .args(&args)
        .spawn()
        .map_err(|e| MediaError::Spawn(e.to_string()))?;

    // Drain both pipes concurrently, chunk by chunk: -J output can
    // be megabytes and a full pipe would deadlock a wait-then-read
    // parent. Chunks arrive over channels and are collected here so
    // collection can be *bounded* and partial output kept: a
    // grandchild (deno/ffmpeg spawned by yt-dlp) inherits the pipe
    // write ends, so if it outlives yt-dlp — or survives the timeout
    // kill on Windows, where tree-kill is best-effort — waiting for
    // pipe EOF (the old unbounded join()) hangs forever and the
    // caller never sees formats or an error (the Windows Media-view
    // silent failure). Detached drain threads end when the pipes
    // finally close or the receiver is dropped.
    fn spawn_drain(pipe: Option<impl Read + Send + 'static>) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new().spawn(move || {
            let Some(mut pipe) = pipe else { return };
            let mut chunk = [0u8; 16 * 1024];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.send(chunk[..n].to_vec()).is_err() {
                            break; // collector gone (bounded return)
                        }
                    }
                }
            }
        });
        rx
    }
    let out_rx = spawn_drain(child.stdout.take());
    let err_rx = spawn_drain(child.stderr.take());
    let mut stdout: Vec<u8> = Vec::new();
    let mut stdout_overflow = false;
    let mut stderr: Vec<u8> = Vec::new();
    let mut out_open = true;
    let mut err_open = true;
    // Collect whatever chunks are available right now (non-blocking).
    macro_rules! collect {
        () => {{
            while out_open {
                match out_rx.try_recv() {
                    Ok(data) => {
                        if stdout.len() < MAX_PROBE_STDOUT {
                            let take = (MAX_PROBE_STDOUT - stdout.len()).min(data.len());
                            stdout.extend_from_slice(&data[..take]);
                            stdout_overflow |= take < data.len();
                        } else {
                            stdout_overflow = true;
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => out_open = false,
                }
            }
            while err_open {
                match err_rx.try_recv() {
                    Ok(data) => {
                        stderr.extend_from_slice(&data);
                        if stderr.len() > MAX_PROBE_STDERR {
                            let excess = stderr.len() - MAX_PROBE_STDERR;
                            stderr.drain(..excess);
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => err_open = false,
                }
            }
        }};
    }
    // After the child exits (or is killed), give the pipes one short
    // shared grace period to reach EOF; a lingering grandchild must
    // not extend it, and output already received is kept.
    macro_rules! drain_grace {
        ($secs:expr) => {{
            let grace_end = Instant::now() + Duration::from_secs($secs);
            while (out_open || err_open) && Instant::now() < grace_end {
                collect!();
                if out_open || err_open {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            collect!();
        }};
    }

    let deadline = Instant::now() + opts.timeout;
    let status = loop {
        collect!();
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    signal_tree(&child, true);
                    // Bounded reap + drain: never let a surviving
                    // grandchild holding the pipes wedge the probe
                    // past its deadline.
                    let _ = wait_with_deadline(&mut child, Instant::now() + Duration::from_secs(5));
                    drain_grace!(1);
                    let _ = stdout_overflow;
                    return Err(MediaError::Timeout {
                        seconds: opts.timeout.as_secs(),
                    });
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => return Err(MediaError::Spawn(e.to_string())),
        }
    };
    drain_grace!(2);
    if stdout_overflow {
        return Err(MediaError::BadProbe(
            "probe output exceeds size limit".into(),
        ));
    }
    if !status.success() {
        return Err(MediaError::from_exit(
            status.to_string(),
            String::from_utf8_lossy(&stderr).trim().to_owned(),
        ));
    }
    parse_probe(&String::from_utf8_lossy(&stdout))
}

/// Probe stdout cap: `-J` for large playlists is a few MiB; 32 MiB is
/// generous while bounding a hostile/broken extractor (C6).
pub const MAX_PROBE_STDOUT: usize = 32 * 1024 * 1024;
/// Probe stderr retained (tail).
pub const MAX_PROBE_STDERR: usize = 64 * 1024;

/// Read to EOF keeping at most `cap` bytes (head, or tail when
/// `keep_tail`), discarding overflow. Returns (bytes, overflowed).
pub(crate) fn read_capped(reader: &mut impl Read, cap: usize, keep_tail: bool) -> (Vec<u8>, bool) {
    let mut kept: Vec<u8> = Vec::new();
    let mut overflow = false;
    let mut chunk = [0u8; 16 * 1024];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                let data = &chunk[..n];
                if keep_tail {
                    kept.extend_from_slice(data);
                    if kept.len() > cap {
                        overflow = true;
                        let excess = kept.len() - cap;
                        kept.drain(..excess);
                    }
                } else if kept.len() < cap {
                    let take = (cap - kept.len()).min(n);
                    kept.extend_from_slice(&data[..take]);
                    if take < n {
                        overflow = true;
                    }
                } else {
                    overflow = true;
                }
            }
            Err(_) => break,
        }
    }
    (kept, overflow)
}

/// Wait helper for a child with a deadline (probe timeout path and
/// pause grace share the shape). Returns `Some(status)` if exited.
pub fn wait_with_deadline(
    child: &mut Child,
    deadline: Instant,
) -> Option<std::process::ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_rejects_option_injection_and_local() {
        for bad in [
            "--exec=touch /tmp/pwn",
            "-o/tmp/x",
            "file:///etc/passwd",
            "ytsearch:hello",
            "http://127.0.0.1:8080/admin",
            "http://[::1]/",
            "https://10.0.0.5/v",
            "https://user:pass@example.com/v",
            "https://localhost/v",
            "https://exa mple.com/v",
            "https:///v",
            "https://example.com:99999/v",
            "",
        ] {
            assert!(validate_media_url(bad).is_err(), "{bad}");
        }
        for good in [
            "https://www.youtube.com/watch?v=abc",
            "http://example.com:8080/v?x=1",
            "https://8.8.8.8/v",
        ] {
            assert!(validate_media_url(good).is_ok(), "{good}");
        }
    }

    #[test]
    fn argv_places_url_after_double_dash() {
        let args = probe_args("https://example.com/v");
        assert_eq!(args[args.len() - 2], "--");
        assert_eq!(args[args.len() - 1], "https://example.com/v");
        let args = build_probe_args("https://example.com/v", &ProbeOptions::default());
        assert_eq!(args[args.len() - 2], "--");
        assert!(args.iter().any(|a| a == "--ignore-config"));
        // Retry loops are bounded inside the probe deadline, for
        // every site (YouTube, Dailymotion, …) sharing this path.
        for flag in ["--socket-timeout", "--retries", "--extractor-retries"] {
            assert!(args.iter().any(|a| a == flag), "{flag}");
        }
    }

    #[test]
    fn cookies_and_proxy_validation() {
        assert!(validate_cookies(&CookiesMode::Browser("chrome".into())).is_ok());
        assert!(validate_cookies(&CookiesMode::Browser("chrome:/etc/profile".into())).is_err());
        assert!(validate_cookies(&CookiesMode::Browser("chrome::container".into())).is_err());
        assert!(validate_cookies(&CookiesMode::Header("a=b; c=d".into())).is_ok());
        assert!(validate_cookies(&CookiesMode::Header("a=b\r\nInjected: x".into())).is_err());
        assert!(validate_cookies(&CookiesMode::File(PathBuf::from("/etc/passwd"))).is_err());
        assert!(validate_proxy("socks5://127.0.0.1:1080").is_ok());
        assert!(validate_proxy("http://user:pass@proxy.example:8080").is_ok());
        assert!(validate_proxy("file:///etc/passwd").is_err());
        assert!(validate_proxy("http://proxy.example/path").is_err());
        assert!(validate_proxy("--exec=x").is_err());
    }

    /// Regression (Windows Media view silent failure): yt-dlp exits
    /// but a grandchild (deno/ffmpeg) keeps the inherited stdout
    /// pipe open. `run_probe` must still return promptly with the
    /// parsed probe or an error — never hang on the drain.
    #[cfg(unix)]
    #[test]
    fn probe_returns_when_grandchild_holds_pipe_open() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("getrix-probe-pipe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-yt-dlp");
        // Grandchild inherits stdout and sleeps; parent prints a
        // minimal probe JSON and exits successfully at once.
        std::fs::write(
            &script,
            "#!/bin/sh\nsleep 30 &\necho '{\"id\":\"x\",\"title\":\"t\",\"formats\":[]}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let opts = ProbeOptions {
            timeout: Duration::from_secs(10),
            ..ProbeOptions::default()
        };
        let started = Instant::now();
        let result = run_probe(&script, "https://www.youtube.com/watch?v=x", &opts);
        let elapsed = started.elapsed();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            elapsed < Duration::from_secs(9),
            "probe wedged on pipe drain for {elapsed:?}"
        );
        // Output received before the pipe wedged is kept.
        let info = result.expect("probe JSON collected despite wedged pipe");
        assert_eq!(info.id.as_deref(), Some("x"));
    }

    /// A probe that overruns its deadline returns Timeout promptly,
    /// even when the child ignores the graceful path.
    #[cfg(unix)]
    #[test]
    fn probe_timeout_returns_promptly() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("getrix-probe-timeout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-yt-dlp");
        std::fs::write(&script, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let opts = ProbeOptions {
            timeout: Duration::from_secs(1),
            ..ProbeOptions::default()
        };
        let started = Instant::now();
        let result = run_probe(&script, "https://www.dailymotion.com/video/x", &opts);
        let elapsed = started.elapsed();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            matches!(result, Err(MediaError::Timeout { .. })),
            "{result:?}"
        );
        assert!(elapsed < Duration::from_secs(8), "took {elapsed:?}");
    }

    /// Regression W14 (Windows GUI, Dailymotion x84sh87): yt-dlp
    /// emits `"is_live": null` for some extractors, which failed the
    /// whole probe with "invalid type: null, expected a boolean".
    /// Nulls in boolean/number/string/collection fields must parse
    /// as false/None/empty; real values around them are kept.
    #[test]
    fn parse_probe_tolerates_null_scalars_dailymotion() {
        let json = r#"{
            "id": "x84sh87",
            "title": "Example",
            "uploader": null,
            "channel": null,
            "duration": null,
            "thumbnail": null,
            "webpage_url": "https://www.dailymotion.com/video/x84sh87",
            "extractor": "dailymotion",
            "extractor_key": null,
            "is_live": null,
            "was_live": null,
            "age_limit": null,
            "_type": "video",
            "format_count": null,
            "formats": [{
                "format_id": null,
                "ext": "mp4",
                "width": null,
                "height": 720,
                "fps": null,
                "resolution": null,
                "vcodec": null,
                "acodec": null,
                "tbr": null,
                "abr": null,
                "vbr": null,
                "filesize": null,
                "filesize_approx": null,
                "protocol": null,
                "format_note": null,
                "language": null,
                "url": null
            }],
            "subtitles": null,
            "automatic_captions": null,
            "chapters": null,
            "entries": null
        }"#;
        let info = parse_probe(json).expect("null scalars must not fail the probe");
        assert_eq!(info.id.as_deref(), Some("x84sh87"));
        assert!(!info.is_live);
        assert_eq!(info.duration, None);
        assert_eq!(info.age_limit, None);
        assert_eq!(info.format_count, 1);
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].height, Some(720));
        assert_eq!(info.formats[0].width, None);
        assert!(info.chapters.is_empty());
        assert!(info.entries.is_empty());

        // A real boolean still parses, and a wrong-typed value is
        // still an error (null tolerance must not mask bad data).
        let live = parse_probe(r#"{"id":"x","is_live":true,"formats":[]}"#).expect("live");
        assert!(live.is_live);
        assert!(parse_probe(r#"{"id":"x","is_live":"yes","formats":[]}"#).is_err());
    }

    #[test]
    fn read_capped_bounds_and_keeps_tail() {
        let data = vec![b'x'; 100_000];
        let (kept, overflow) = read_capped(&mut &data[..], 1024, false);
        assert_eq!(kept.len(), 1024);
        assert!(overflow);
        let mut tail_data = vec![b'a'; 2000];
        tail_data.extend_from_slice(b"END");
        let (kept, overflow) = read_capped(&mut &tail_data[..], 100, true);
        assert_eq!(kept.len(), 100);
        assert!(kept.ends_with(b"END"));
        assert!(overflow);
    }
}
