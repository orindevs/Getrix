//! Error taxonomy (docs/06 section 8): every yt-dlp failure maps to a
//! kind with a guided-fix message — never a raw traceback.

use serde::Serialize;

/// Guided-fix error kinds (docs/06 section 8 table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// No JS runtime available for a site that needs one (YouTube).
    NoJsRuntime,
    /// Extractor broke or the site returned 403.
    ExtractorBroken,
    /// Login / age gate / membership required.
    LoginRequired,
    /// Geo-blocked content.
    GeoBlocked,
    /// Rate limited by the site.
    RateLimited,
    /// ffmpeg/ffprobe missing for merge/post-processing.
    FfmpegMissing,
    /// Unsupported URL or DRM-protected stream.
    Unsupported,
    /// Disk full or permission problem at the destination.
    DiskOrPermission,
    /// Network unavailable.
    Offline,
    /// Probe or process exceeded its deadline.
    Timeout,
    /// Too many simultaneous media jobs (max 2).
    Busy,
    /// yt-dlp (or another component) binary not found.
    NoBinary,
    /// Downloaded component failed checksum verification.
    ChecksumMismatch,
    /// Downloaded component archive is corrupt/unreadable.
    Corrupt,
    /// Job was cancelled by the user.
    Cancelled,
    /// Anything else.
    Generic,
}

impl ErrorKind {
    /// Stable machine-readable code (extension + UI surface).
    pub fn code(&self) -> &'static str {
        match self {
            ErrorKind::NoJsRuntime => "no_js_runtime",
            ErrorKind::ExtractorBroken => "extractor_broken",
            ErrorKind::LoginRequired => "login_required",
            ErrorKind::GeoBlocked => "geo_blocked",
            ErrorKind::RateLimited => "rate_limited",
            ErrorKind::FfmpegMissing => "ffmpeg_missing",
            ErrorKind::Unsupported => "unsupported",
            ErrorKind::DiskOrPermission => "disk_or_permission",
            ErrorKind::Offline => "offline",
            ErrorKind::Timeout => "timeout",
            ErrorKind::Busy => "busy",
            ErrorKind::NoBinary => "no_binary",
            ErrorKind::ChecksumMismatch => "checksum_mismatch",
            ErrorKind::Corrupt => "corrupt",
            ErrorKind::Cancelled => "cancelled",
            ErrorKind::Generic => "generic",
        }
    }

    /// Parses a wire code back into a kind (fallback mirroring).
    pub fn from_code(code: &str) -> Option<ErrorKind> {
        Some(match code {
            "no_js_runtime" => ErrorKind::NoJsRuntime,
            "extractor_broken" => ErrorKind::ExtractorBroken,
            "login_required" => ErrorKind::LoginRequired,
            "geo_blocked" => ErrorKind::GeoBlocked,
            "rate_limited" => ErrorKind::RateLimited,
            "ffmpeg_missing" => ErrorKind::FfmpegMissing,
            "unsupported" => ErrorKind::Unsupported,
            "disk_or_permission" => ErrorKind::DiskOrPermission,
            "offline" => ErrorKind::Offline,
            "timeout" => ErrorKind::Timeout,
            "busy" => ErrorKind::Busy,
            "no_binary" => ErrorKind::NoBinary,
            "checksum_mismatch" => ErrorKind::ChecksumMismatch,
            "corrupt" => ErrorKind::Corrupt,
            "cancelled" => ErrorKind::Cancelled,
            "generic" => ErrorKind::Generic,
            _ => return None,
        })
    }

    /// User-facing message (docs/06 section 8, wording kept close).
    pub fn message(&self) -> &'static str {
        match self {
            ErrorKind::NoJsRuntime => "YouTube needs a helper to read this video.",
            ErrorKind::ExtractorBroken => "The site changed; an update usually fixes it.",
            ErrorKind::LoginRequired => "This video needs you to be signed in.",
            ErrorKind::GeoBlocked => "Not available in your region.",
            ErrorKind::RateLimited => "The site asked us to slow down.",
            ErrorKind::FfmpegMissing => "Merging needs ffmpeg.",
            ErrorKind::Unsupported => "This site or stream can't be downloaded.",
            ErrorKind::DiskOrPermission => "Check the destination folder and available space.",
            ErrorKind::Offline => "Network is unavailable.",
            ErrorKind::Timeout => "Timed out reading this page.",
            ErrorKind::Busy => "Two video downloads are already running.",
            ErrorKind::NoBinary => "Video tools are not installed yet.",
            ErrorKind::ChecksumMismatch => "A downloaded component failed verification.",
            ErrorKind::Corrupt => "A downloaded component is corrupt.",
            ErrorKind::Cancelled => "Download cancelled.",
            ErrorKind::Generic => "The download failed.",
        }
    }

    /// Primary guided action (docs/06 section 8).
    pub fn action(&self) -> &'static str {
        match self {
            ErrorKind::NoJsRuntime => "Install helper (Deno)",
            ErrorKind::ExtractorBroken => "Update yt-dlp and retry",
            ErrorKind::LoginRequired => "Use browser cookies or extension cookies",
            ErrorKind::GeoBlocked => "Open proxy settings",
            ErrorKind::RateLimited => "Retry later (auto-backoff), lower concurrency",
            ErrorKind::FfmpegMissing => "Install ffmpeg",
            ErrorKind::Unsupported => "Copy details",
            ErrorKind::DiskOrPermission => "Choose another folder",
            ErrorKind::Offline => "Auto-retry on reconnect",
            ErrorKind::Timeout => "Retry",
            ErrorKind::Busy => "Wait for a running download to finish",
            ErrorKind::NoBinary => "Install video tools",
            ErrorKind::ChecksumMismatch => "Reinstall the component",
            ErrorKind::Corrupt => "Reinstall the component",
            ErrorKind::Cancelled => "",
            ErrorKind::Generic => "Copy details",
        }
    }

    /// Whether retrying may succeed without user changes.
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            ErrorKind::RateLimited
                | ErrorKind::Offline
                | ErrorKind::Timeout
                | ErrorKind::ExtractorBroken
                | ErrorKind::Busy
        )
    }
}

/// Errors from the media engine.
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    /// Spawning or running yt-dlp failed.
    #[error("yt-dlp failed to run: {0}")]
    Spawn(String),
    /// yt-dlp exited non-zero; classified into the guided-fix taxonomy.
    #[error("yt-dlp exited with status {status}: {stderr}")]
    Exit {
        /// Process exit status code, if any.
        status: String,
        /// Captured stderr (redacted before it reaches logs/UI, docs/06).
        stderr: String,
        /// Guided-fix classification of the failure.
        kind: ErrorKind,
    },
    /// Probe output was not the expected JSON shape.
    #[error("bad yt-dlp probe output: {0}")]
    BadProbe(String),
    /// Probe/process exceeded its deadline; the process tree was killed.
    #[error("timed out after {seconds}s")]
    Timeout {
        /// Deadline that was exceeded, in seconds.
        seconds: u64,
    },
    /// Max simultaneous media jobs (2) already running.
    #[error("too many simultaneous media jobs")]
    Busy,
    /// Android pause/cancel detached the in-process Python writer and
    /// it is still writing the partial file; resuming now would put
    /// two writers on one file (audit §6.2). Retry once it exits.
    #[error("the previous download is still finishing in the background; wait for it to stop before resuming")]
    WriterStillRunning,
    /// Required binary (yt-dlp/deno/ffmpeg) not found anywhere.
    #[error("component binary not found: {0}")]
    NoBinary(String),
    /// Downloaded component bytes did not match the published checksum.
    #[error("checksum mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch {
        /// Checksum published with the release.
        expected: String,
        /// Checksum of the downloaded bytes.
        actual: String,
    },
    /// Downloaded component archive could not be read/extracted.
    #[error("corrupt component download: {0}")]
    Corrupt(String),
    /// Component download (network) failed.
    #[error("component download failed: {0}")]
    Http(String),
    /// Filesystem failure in the component manager or job runner.
    #[error("io error: {0}")]
    Io(String),
    /// Referenced media job does not exist.
    #[error("unknown media job: {0}")]
    NotFound(String),
    /// Invalid job specification.
    #[error("invalid media job: {0}")]
    InvalidSpec(String),
}

impl MediaError {
    /// Build a classified `Exit` error from captured process output.
    pub fn from_exit(status: String, stderr: String) -> Self {
        let kind = classify(&stderr);
        // Never store raw stderr: it can carry signed URLs / cookie
        // material, and Display prints this field (C14). Redact and cap.
        let mut stderr = redact(&stderr);
        const MAX_STDERR: usize = 8 * 1024;
        if stderr.len() > MAX_STDERR {
            let mut cut = MAX_STDERR;
            while !stderr.is_char_boundary(cut) {
                cut -= 1;
            }
            stderr.truncate(cut);
            stderr.push_str("…[truncated]");
        }
        MediaError::Exit {
            status,
            stderr,
            kind,
        }
    }

    /// Guided-fix kind, when this error has one.
    pub fn kind(&self) -> Option<ErrorKind> {
        match self {
            MediaError::Exit { kind, .. } => Some(*kind),
            MediaError::Timeout { .. } => Some(ErrorKind::Timeout),
            MediaError::Busy | MediaError::WriterStillRunning => Some(ErrorKind::Busy),
            MediaError::NoBinary(_) => Some(ErrorKind::NoBinary),
            MediaError::ChecksumMismatch { .. } => Some(ErrorKind::ChecksumMismatch),
            MediaError::Corrupt(_) => Some(ErrorKind::Corrupt),
            _ => None,
        }
    }
}

/// Classify yt-dlp output (stderr tail or full log) into the docs/06
/// section 8 taxonomy. Order matters: specific phrases (JS runtime,
/// ffmpeg, login, geo) win over generic markers like `403`.
pub fn classify(text: &str) -> ErrorKind {
    let t = text.to_lowercase();
    let has = |s: &str| t.contains(s);

    // JS runtime (YouTube challenge solver helper).
    if has("javascript runtime")
        || has("no js runtime")
        || has("js-runtimes")
        || has("requires a javascript")
        || (has("deno")
            && (has("not found") || has("missing") || has("required") || has("install")))
    {
        return ErrorKind::NoJsRuntime;
    }
    // ffmpeg / ffprobe missing.
    if (has("ffmpeg") || has("ffprobe"))
        && (has("not found") || has("missing") || has("not installed") || has("no such file"))
    {
        return ErrorKind::FfmpegMissing;
    }
    // DRM (word-boundary: titles/ids containing "drm" must not match).
    if has_word(&t, "drm") || has("widevine") {
        return ErrorKind::Unsupported;
    }
    // Login / age / membership.
    if has("sign in to confirm")
        || has("please sign in")
        || has("login required")
        || has("log in required")
        || has("requires login")
        || has("authentication required")
        || has("age restricted")
        || has("age-restricted")
        || has("members-only")
        || has("members only")
        || has("join this channel")
        || has("this video is private")
        || (has("cookie") && (has("sign in") || has("login") || has("required")))
    {
        return ErrorKind::LoginRequired;
    }
    // Geo-blocked.
    if has("not available in your country")
        || has("not available in your region")
        || has("available only in")
        || has("geo-restricted")
        || has("geo restricted")
        || has("region locked")
    {
        return ErrorKind::GeoBlocked;
    }
    // Rate limited.
    if has_http_status(&t, "429") || has("too many requests") || has("rate limit") {
        return ErrorKind::RateLimited;
    }
    // Disk / permission.
    if has("no space left")
        || has("disk full")
        || has("not enough space")
        || has("permission denied")
    {
        return ErrorKind::DiskOrPermission;
    }
    // Network down.
    if has("network is unreachable")
        || has("network unreachable")
        || has("no route to host")
        || has("name or service not known")
        || has("temporary failure in name resolution")
        || has("nodename nor servname")
        || has("failed to resolve")
        || has("could not resolve host")
    {
        return ErrorKind::Offline;
    }
    // No extractor matches this URL at all.
    if has("unsupported url") {
        return ErrorKind::Unsupported;
    }
    // Extractor broke / site changed.
    if has_http_status(&t, "403") || has("unable to extract") || (has("extractor") && has("error"))
    {
        return ErrorKind::ExtractorBroken;
    }
    ErrorKind::Generic
}

/// True when `word` occurs in `t` (already lowercased) delimited by
/// non-alphanumeric boundaries, so titles/ids do not false-match.
fn has_word(t: &str, word: &str) -> bool {
    t.match_indices(word).any(|(i, _)| {
        let before_ok = i == 0 || !t.as_bytes()[i - 1].is_ascii_alphanumeric();
        let after = i + word.len();
        let after_ok = after >= t.len() || !t.as_bytes()[after].is_ascii_alphanumeric();
        before_ok && after_ok
    })
}

/// True for an HTTP status mention (`403`, `HTTP Error 403`, `: 403`)
/// but not for the digits inside a title/id/byte count.
fn has_http_status(t: &str, code: &str) -> bool {
    t.match_indices(code).any(|(i, _)| {
        let before_ok = i == 0 || !t.as_bytes()[i - 1].is_ascii_alphanumeric();
        let after = i + code.len();
        let after_ok = after >= t.len() || !t.as_bytes()[after].is_ascii_alphanumeric();
        if !before_ok || !after_ok {
            return false;
        }
        // Require an HTTP-ish context nearby, or the code standing
        // alone at a line start/end, to avoid matching e.g. a
        // duration "403" in a title echoed to stderr.
        let window_start = i.saturating_sub(24);
        let window = &t[window_start..i];
        window.contains("http")
            || window.contains("error")
            || window.contains("status")
            || window.trim_end().ends_with(':')
            || window.trim().is_empty()
            || t[after..].starts_with(" forbidden")
            || t[after..].starts_with(" too many")
    })
}

/// Redact secrets from a yt-dlp output line before it is stored in a
/// job log or shown in diagnostics (docs/06: never log cookies).
/// Masks `Cookie:` header values, `key=value` secrets in URLs, and
/// URL userinfo passwords.
pub fn redact(line: &str) -> String {
    // All searching is done on an ASCII-lowercased copy, whose byte
    // length and ASCII byte positions are identical to the original
    // (unlike full Unicode lowercasing, where e.g. 'İ' grows). Every
    // index found therefore slices `out` on a char boundary, and the
    // cursor is always recomputed from the replacement length, so
    // attacker-controlled output cannot panic here (C4).
    let mut out = line.to_owned();

    // Cookie / Authorization header values: mask to end of line or
    // closing quote, whichever comes first. `set-cookie:` contains
    // `cookie:`, so it is covered too.
    for header in [
        "cookie:",
        "authorization:",
        "x-api-key:",
        "cookie\":",
        "authorization\":",
        "x-api-key\":",
    ] {
        let mut cursor = 0usize;
        loop {
            let lower = out.to_ascii_lowercase();
            let Some(rel) = lower[cursor..].find(header) else {
                break;
            };
            let mut start = cursor + rel + header.len();
            // JSON dumps look like `"Cookie": "sid=..."`: skip the
            // separator whitespace and opening quote so the value
            // itself is masked, not just the space before it.
            while out[start..].starts_with([' ', '\t']) {
                start += 1;
            }
            if out[start..].starts_with('"') {
                start += 1;
            }
            let end = out[start..]
                .find(['"', '\n', '\r'])
                .map(|i| start + i)
                .unwrap_or(out.len());
            if end > start {
                out.replace_range(start..end, " [redacted]");
            }
            cursor = start + " [redacted]".len();
            if cursor >= out.len() {
                break;
            }
        }
    }

    // key=value secrets. Require a non-name boundary before the key so
    // ordinary words (`monkey=`, `author=`) are not mangled.
    for key in [
        "access_token=",
        "refresh_token=",
        "api_key=",
        "apikey=",
        "private_key=",
        "token=",
        "x-amz-signature=",
        "x-goog-signature=",
        "x-amz-credential=",
        "x-goog-credential=",
        "awsaccesskeyid=",
        "credential=",
        "signature=",
        "sig=",
        "sign=",
        "password=",
        "passwd=",
        "secret=",
        "session=",
        "auth=",
        "key=",
    ] {
        let mut cursor = 0usize;
        loop {
            let lower = out.to_ascii_lowercase();
            let Some(rel) = lower[cursor..].find(key) else {
                break;
            };
            let kstart = cursor + rel;
            // '-'/'_' before the key still counts as a boundary so
            // `x-amz-signature=` / `csrf_token=` are masked; a letter
            // or digit does not (`monkey=`, `author=` stay intact).
            let boundary_ok = kstart == 0
                || !matches!(out.as_bytes()[kstart - 1], b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9');
            let vstart = kstart + key.len();
            if !boundary_ok {
                cursor = vstart;
                if cursor >= out.len() {
                    break;
                }
                continue;
            }
            let vend = out[vstart..]
                .find(|c: char| {
                    c.is_whitespace() || c == '&' || c == '"' || c == ',' || c == '\'' || c == ';'
                })
                .map(|i| vstart + i)
                .unwrap_or(out.len());
            if vend > vstart {
                out.replace_range(vstart..vend, "[redacted]");
            }
            cursor = vstart + "[redacted]".len();
            if cursor >= out.len() {
                break;
            }
        }
    }

    // URL userinfo: scheme://user:pass@host -> scheme://[redacted]@host
    let mut i = 0usize;
    while i < out.len() {
        let Some(rel) = out[i..].find("://") else {
            break;
        };
        let auth_start = i + rel + 3;
        let tail = &out[auth_start..];
        let host_end = tail
            .find(|c: char| c == '/' || c == '?' || c == '#' || c.is_whitespace())
            .map(|x| auth_start + x)
            .unwrap_or(out.len());
        if let Some(at_rel) = out[auth_start..host_end].rfind('@') {
            let at = auth_start + at_rel;
            if out[auth_start..at].contains(':') {
                out.replace_range(auth_start..at, "[redacted]");
                // Cursor from the replacement, not the stale offset.
                i = auth_start + "[redacted]".len() + 1;
                continue;
            }
            i = at + 1;
        } else {
            i = host_end.max(auth_start);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_long_userinfo_does_not_panic() {
        let out = redact("https://aaaaaaaaaaaaaaaaaaaa:p@host/path x");
        assert_eq!(out, "https://[redacted]@host/path x");
    }

    #[test]
    fn redact_unicode_before_cookie_does_not_panic() {
        // 'İ' lowercases to two chars; indices must stay valid.
        let out = redact("İİİ cookie: session=secret-value");
        assert!(!out.contains("secret-value"), "{out}");
        assert!(out.contains("[redacted]"));
    }

    #[test]
    fn redact_key_values_and_headers() {
        let out = redact("GET https://h/v?token=abc123&x=1 Cookie: sid=zzz");
        assert!(!out.contains("abc123"), "{out}");
        assert!(!out.contains("zzz"), "{out}");
        let out = redact("Authorization: Bearer abc123");
        assert!(!out.contains("abc123"), "{out}");
    }

    #[test]
    fn redact_signed_url_and_json_cookie() {
        let out = redact(
            "GET https://b.s3.amazonaws.com/k?X-Amz-Credential=AKIASECRET&X-Amz-Signature=deadbeef&sig=cafe123",
        );
        assert!(!out.contains("AKIASECRET"), "{out}");
        assert!(!out.contains("deadbeef"), "{out}");
        assert!(!out.contains("cafe123"), "{out}");
        let out = redact(r#"{"Cookie": "sid=topsecret", "X-Api-Key": "keysecret"}"#);
        assert!(!out.contains("topsecret"), "{out}");
        assert!(!out.contains("keysecret"), "{out}");
        let out = redact("X-Api-Key: keysecret");
        assert!(!out.contains("keysecret"), "{out}");
        let out = redact("https://h/v?csrf_token=toksecret");
        assert!(!out.contains("toksecret"), "{out}");
    }

    #[test]
    fn redact_does_not_mangle_ordinary_words() {
        assert_eq!(redact("monkey=banana author=me"), "monkey=banana author=me");
    }

    #[test]
    fn redact_never_panics_on_hostile_input() {
        for s in [
            "://:@",
            "https://a:b@c https://dddddddddddddddddddd:e@f",
            "İ token=İİİ cookie:",
            "cookie:\"x\" token=",
            "https://user:pass@host",
            "",
            "İ",
        ] {
            let _ = redact(s);
        }
    }

    #[test]
    fn from_exit_redacts_and_caps_stderr() {
        let err = MediaError::from_exit(
            "exit status: 1".into(),
            format!("Cookie: session=topsecret {}", "x".repeat(20_000)),
        );
        let text = err.to_string();
        assert!(!text.contains("topsecret"), "{text}");
        assert!(text.len() < 9_000);
    }

    #[test]
    fn classify_ignores_digits_in_titles() {
        assert_eq!(classify("Downloading: Top 403 Songs"), ErrorKind::Generic);
        assert_eq!(
            classify("ERROR: HTTP Error 403: Forbidden"),
            ErrorKind::ExtractorBroken
        );
        assert_eq!(classify("my drm-free mix"), ErrorKind::Unsupported);
        assert_eq!(classify("adrmb title"), ErrorKind::Generic);
    }
}
