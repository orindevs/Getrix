//! Filename safety, header parsing, retry backoff, rate limiting and
//! positional file writes (docs/02 §5, docs/10 §6–7).

use std::io::{self, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Makes a file name safe to create on all platforms (docs/02 §5):
/// strips directory components and traversal, control characters and
/// characters illegal on Windows, trailing dots/spaces, and Windows
/// reserved device names. Falls back to `download.bin` when empty.
pub fn sanitize_filename(input: &str) -> String {
    let base = input.rsplit(['/', '\\']).next().unwrap_or("");
    let mut s = String::new();
    for ch in base.chars() {
        // Bidi controls spoof the displayed extension
        // (`video\u{202e}exe.mp4`); strip them like controls.
        if ch.is_control()
            || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' | '\u{feff}')
            || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*')
        {
            continue;
        }
        s.push(ch);
    }
    // Keep a meaningful leading dot (`.bashrc`); only an all-dots name is
    // meaningless. Trailing dots/spaces are illegal on Windows.
    let s = s.trim().trim_end_matches(['.', ' ']);
    if s.is_empty() || s.chars().all(|c| c == '.') {
        return "download.bin".to_owned();
    }
    let stem = s.split('.').next().unwrap_or("");
    let upper = stem.to_ascii_uppercase();
    let superscript_device = {
        let mut chars = stem.chars();
        let head: String = chars
            .by_ref()
            .take(3)
            .collect::<String>()
            .to_ascii_uppercase();
        (head == "COM" || head == "LPT")
            && matches!(chars.next(), Some('\u{00b9}' | '\u{00b2}' | '\u{00b3}'))
            && chars.next().is_none()
    };
    if superscript_device
        || matches!(
            upper.as_str(),
            "CON"
                | "PRN"
                | "AUX"
                | "NUL"
                | "COM0"
                | "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "LPT0"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
        )
    {
        // Prefix rather than collapse to download.bin: distinct reserved
        // names (CON.txt, AUX, ...) must not collide on one destination.
        return format!("_{s}");
    }
    // Truncate to <=180 *bytes* (not chars) so suffixes the engine appends
    // (.part.json.tmp, .getrix-lock) stay within the 255-byte component
    // limit, preserving a short final extension (C21).
    const MAX_BYTES: usize = 180;
    if s.len() <= MAX_BYTES {
        return s.to_owned();
    }
    let ext = match s.rfind('.') {
        Some(idx) if idx > 0 && s.len() - idx <= 17 => &s[idx..],
        _ => "",
    };
    let stem_budget = MAX_BYTES - ext.len();
    let mut cut = stem_budget.min(s.len() - ext.len());
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    let head = s[..cut].trim_end_matches(['.', ' ']);
    if head.is_empty() {
        return "download.bin".to_owned();
    }
    format!("{head}{ext}")
}

/// Percent-decodes a URL component (lossy UTF-8).
pub fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Extracts `filename` from a `Content-Disposition` header value,
/// handling both `filename="..."` and RFC 5987 `filename*=UTF-8''...`.
pub fn filename_from_disposition(value: &str) -> Option<String> {
    // Split parameters on ';' outside quoted strings.
    let mut params: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in value.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
        } else if ch == '\\' && in_quotes {
            cur.push(ch);
            escaped = true;
        } else if ch == '"' {
            in_quotes = !in_quotes;
            cur.push(ch);
        } else if ch == ';' && !in_quotes {
            params.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    params.push(cur);

    let mut plain: Option<String> = None;
    for param in &params[1.min(params.len())..] {
        let Some((name, raw)) = param.split_once('=') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let raw = raw.trim();
        if name == "filename*" {
            // RFC 5987: charset'lang'percent-encoded-value.
            let mut parts = raw.trim_matches('"').splitn(3, '\'');
            let charset = parts.next().unwrap_or("utf-8").to_ascii_lowercase();
            let _lang = parts.next();
            if let Some(encoded) = parts.next() {
                let bytes = percent_decode_bytes(encoded);
                let decoded = decode_charset(&bytes, &charset);
                if !decoded.trim().is_empty() {
                    return Some(decoded);
                }
            }
        } else if name == "filename" && plain.is_none() {
            let decoded = if let Some(quoted) = raw.strip_prefix('"') {
                // Quoted-string with backslash escapes; an unterminated
                // quote takes the rest of the value.
                let mut out = String::new();
                let mut chars = quoted.chars();
                while let Some(ch) = chars.next() {
                    match ch {
                        '\\' => {
                            if let Some(next) = chars.next() {
                                out.push(next);
                            }
                        }
                        '"' => break,
                        _ => out.push(ch),
                    }
                }
                out
            } else {
                raw.to_owned()
            };
            if !decoded.trim().is_empty() {
                plain = Some(decoded);
            }
        }
    }
    plain
}

fn percent_decode_bytes(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16)
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

fn decode_charset(bytes: &[u8], charset: &str) -> String {
    match charset {
        "iso-8859-1" | "latin1" | "windows-1252" | "cp1252" => {
            bytes.iter().map(|&b| b as char).collect()
        }
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Headers the engine manages itself or that must never be replayed from
/// stored extra headers (C27): a stored `Range` corrupts probing, and
/// hop-by-hop / framing headers break request construction.
pub fn is_managed_header(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "range" | "if-range" | "host" | "content-length" | "transfer-encoding" | "connection"
    )
}

/// Redacts a URL for errors/logs: strips userinfo, query and fragment so
/// credentials and signed-URL tokens never leak (C28).
pub fn redact_url(url: &str) -> String {
    let no_fragment = url.split('#').next().unwrap_or(url);
    let no_query = no_fragment.split('?').next().unwrap_or(no_fragment);
    match no_query.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = match rest.find('/') {
                Some(idx) => (&rest[..idx], &rest[idx..]),
                None => (rest, ""),
            };
            let hostport = authority.rsplit('@').next().unwrap_or("");
            format!("{scheme}://{hostport}{path}")
        }
        None => no_query.to_owned(),
    }
}

/// Strips userinfo (`user:pass@`) from a URL for persistence (C28); the
/// query is kept because it may be part of the resource identity.
pub fn strip_url_userinfo(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, tail) = match rest.find(['/', '?', '#']) {
                Some(idx) => (&rest[..idx], &rest[idx..]),
                None => (rest, ""),
            };
            let hostport = authority.rsplit('@').next().unwrap_or("");
            format!("{scheme}://{hostport}{tail}")
        }
        None => url.to_owned(),
    }
}

/// Maximum honored `Retry-After` delay (C13).
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(300);

/// Parses a `Retry-After` header (delta-seconds or HTTP-date), capped at
/// [`MAX_RETRY_AFTER`] so a hostile value cannot park or panic a worker.
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if let Ok(secs) = value.parse::<u64>() {
        return Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER));
    }
    let target = parse_http_date_epoch(value)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let delta = target.saturating_sub(now).max(0) as u64;
    Some(Duration::from_secs(delta).min(MAX_RETRY_AFTER))
}

/// Parses an IMF-fixdate (`Wed, 21 Oct 2015 07:28:00 GMT`) to epoch secs.
fn parse_http_date_epoch(value: &str) -> Option<i64> {
    let rest = value.split_once(", ").map(|(_, r)| r).unwrap_or(value);
    let mut parts = rest.split_whitespace();
    let day: i64 = parts.next()?.parse().ok()?;
    let month = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts.next()?.parse().ok()?;
    let time = parts.next()?;
    let mut t = time.split(':');
    let (h, m, sec): (i64, i64, i64) = (
        t.next()?.parse().ok()?,
        t.next()?.parse().ok()?,
        t.next()?.parse().ok()?,
    );
    if !(1..=31).contains(&day) || h > 23 || m > 59 || sec > 60 {
        return None;
    }
    // Days since epoch (Howard Hinnant's civil-from-days inverse).
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + h * 3600 + m * 60 + sec)
}

/// Derives a file name from a URL's last path segment.
pub fn filename_from_url(url: &str) -> String {
    let no_fragment = url.split('#').next().unwrap_or(url);
    let no_query = no_fragment.split('?').next().unwrap_or(no_fragment);
    let after_scheme = match no_query.split_once("://") {
        Some((_, rest)) => rest,
        None => no_query,
    };
    let path = match after_scheme.find('/') {
        Some(idx) => &after_scheme[idx + 1..],
        None => "",
    };
    let last = path.rsplit('/').next().unwrap_or("");
    if last.is_empty() {
        return "download.bin".to_owned();
    }
    percent_decode(last)
}

/// Parses `bytes <start>-<end>/<total>` (total may be `*`).
/// Returns `(start, end, total)`.
pub fn parse_content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    let spec = value.trim().strip_prefix("bytes")?.trim();
    let (range, total) = spec.split_once('/')?;
    let (s, e) = range.split_once('-')?;
    let start: u64 = s.trim().parse().ok()?;
    let end: u64 = e.trim().parse().ok()?;
    let total = if total.trim() == "*" {
        None
    } else {
        Some(total.trim().parse().ok()?)
    };
    Some((start, end, total))
}

/// Parses just the total from a Content-Range value (`bytes */1234` too).
pub fn parse_content_range_total(value: &str) -> Option<u64> {
    let total = value.trim().split('/').nth(1)?;
    if total.trim() == "*" {
        None
    } else {
        total.trim().parse().ok()
    }
}

/// xorshift64* PRNG step (no extra dependency for jitter, docs/10 §6).
pub fn next_random(state: &AtomicU64) -> u64 {
    loop {
        let mut x = state.load(Ordering::SeqCst);
        if x == 0 {
            x = 0x9E37_79B9_7F4A_7C15;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        if state
            .compare_exchange_weak(
                state.load(Ordering::SeqCst),
                x,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
        {
            return x;
        }
    }
}

/// Seeds a jitter RNG from the clock and a worker id.
pub fn rng_seed(worker_id: usize) -> AtomicU64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x1234_5678);
    AtomicU64::new(
        0x9E37_79B9_7F4A_7C15 ^ nanos ^ (worker_id as u64).wrapping_mul(0x2545_F491_4F6C_DD1D),
    )
}

/// Exponential backoff with jitter (docs/10 §6): 200ms · 2^attempt,
/// capped at 30s, plus up to 25% jitter. `Retry-After` always wins.
pub fn backoff_duration(attempt: u32, retry_after: Option<Duration>, rng: &AtomicU64) -> Duration {
    if let Some(ra) = retry_after {
        return ra.min(MAX_RETRY_AFTER);
    }
    let base_ms = 200u64
        .checked_shl(attempt.min(10))
        .unwrap_or(30_000)
        .min(30_000);
    let jitter = next_random(rng) % (base_ms / 4 + 1);
    Duration::from_millis(base_ms + jitter)
}

/// Token-bucket rate limiter (docs/02 §5): global bytes/sec budget shared
/// by all workers. `consume` blocks the calling worker thread.
pub struct TokenBucket {
    rate_bps: AtomicU64,
    tokens: Mutex<f64>,
    last_refill: Mutex<Instant>,
}

impl TokenBucket {
    /// Creates a limiter; rate 0 means unlimited.
    pub fn new(rate_bps: u64) -> Self {
        Self {
            rate_bps: AtomicU64::new(rate_bps),
            tokens: Mutex::new(0.0),
            last_refill: Mutex::new(Instant::now()),
        }
    }

    /// Updates the rate (0 = unlimited).
    pub fn set_rate(&self, rate_bps: u64) {
        self.rate_bps.store(rate_bps, Ordering::SeqCst);
    }

    /// Blocks until `n` bytes of budget are available, then spends them.
    ///
    /// Debt model: the charge is deducted immediately (the balance may go
    /// negative) and the caller sleeps off the debt. This cannot deadlock
    /// when a single request exceeds the burst cap — with a
    /// wait-for-tokens loop, `consume(256 KiB)` against a 64 KiB cap
    /// would wait forever. Positive credit is capped so a long idle
    /// period cannot turn into an unbounded burst.
    pub fn consume(&self, n: u64) {
        let _ = self.consume_until(n, || false);
    }

    /// Like [`Self::consume`] but wakes promptly when `cancelled` reports
    /// true, returning false (C12). The debt stays deducted, which is
    /// conservative: it can only delay, never burst.
    pub fn consume_until(&self, n: u64, cancelled: impl Fn() -> bool) -> bool {
        let rate = self.rate_bps.load(Ordering::SeqCst);
        if rate == 0 {
            return !cancelled();
        }
        let wait = {
            let mut tokens = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
            let mut last = self.last_refill.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            let elapsed = now.duration_since(*last).as_secs_f64();
            *last = now;
            // Burst cap: at most 64 KiB of positive credit.
            *tokens = (*tokens + elapsed * rate as f64).min(64.0 * 1024.0);
            *tokens -= n as f64;
            if *tokens < 0.0 {
                Duration::from_secs_f64(-*tokens / rate as f64)
            } else {
                Duration::ZERO
            }
        };
        let deadline = Instant::now() + wait;
        loop {
            if cancelled() {
                return false;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return true;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(50)));
        }
    }
}

/// Positional writer: `seek` + `write_all` serialized by a mutex, which is
/// positionally correct on every platform (docs/10 §7). The lock-free
/// Unix `write_at` fast path is a later optimization; writes are
/// chunk-sized (≤256 KiB), so lock hold times are short.
pub struct PositionalWriter {
    file: Mutex<std::fs::File>,
}

impl PositionalWriter {
    /// Wraps a file opened for writing.
    pub fn new(file: std::fs::File) -> Self {
        Self {
            file: Mutex::new(file),
        }
    }

    /// Writes `buf` fully at `offset`.
    pub fn write_all_at(&self, offset: u64, buf: &[u8]) -> io::Result<()> {
        let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
        f.seek(SeekFrom::Start(offset))?;
        f.write_all(buf)
    }

    /// Truncates or extends the file to `len` bytes.
    pub fn set_len(&self, len: u64) -> io::Result<()> {
        self.file
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_len(len)
    }

    /// Run experimental publication with the same file used for writes.
    #[cfg(feature = "experimental-publication-proof")]
    pub(crate) fn with_file<T, E>(
        &self,
        f: impl FnOnce(&std::fs::File) -> Result<T, E>,
    ) -> Result<T, E> {
        let file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        f(&file)
    }

    /// Flushes and syncs the file to disk.
    pub fn sync_all(&self) -> io::Result<()> {
        let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
        f.flush()?;
        f.sync_all()
    }
}

/// Free disk space in bytes for the filesystem containing `dir` (Unix).
/// Returns `None` when unknown (non-Unix or statvfs failure).
#[cfg(unix)]
pub fn free_space_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let cpath = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(cpath.as_ptr(), &mut st) };
    if rc == 0 {
        // statvfs field widths vary by Unix target; retain the widening casts
        // even where they are redundant on 64-bit Linux.
        #[allow(clippy::unnecessary_cast)]
        Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
    } else {
        None
    }
}

/// Free disk space for the volume containing `dir` (Windows).
/// Without this the disk-full precheck never fired on the primary
/// platform and a full disk was only discovered mid-transfer.
#[cfg(windows)]
pub fn free_space_bytes(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut available: u64 = 0;
    // SAFETY: `wide` is NUL-terminated and outlives the call; the
    // out-pointer is writable. Null pointers skip total/free totals.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok != 0 {
        Some(available)
    } else {
        None
    }
}

/// Free disk space unknown on other platforms.
#[cfg(not(any(unix, windows)))]
pub fn free_space_bytes(_dir: &Path) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_byte_limit_and_extension() {
        let name = format!("{}.tar.gz", "é".repeat(200));
        let out = sanitize_filename(&name);
        assert!(out.len() <= 180, "{}", out.len());
        assert!(out.ends_with(".gz"));
        let emoji = sanitize_filename(&"🎉".repeat(100));
        assert!(emoji.len() <= 180);
        assert_eq!(sanitize_filename("COM0.txt"), "_COM0.txt");
        assert_eq!(sanitize_filename("lpt\u{00b9}"), "_lpt\u{00b9}");
        assert_eq!(sanitize_filename(".bashrc"), ".bashrc");
        assert_eq!(sanitize_filename(".."), "download.bin");
        assert_eq!(sanitize_filename("video\u{202e}exe.mp4"), "videoexe.mp4");
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
    }

    #[test]
    fn disposition_variants() {
        assert_eq!(
            filename_from_disposition("attachment; Filename=\"a.zip\"").as_deref(),
            Some("a.zip")
        );
        assert_eq!(
            filename_from_disposition("attachment; filename*=UTF-8'en'%E2%82%AC.txt").as_deref(),
            Some("€.txt")
        );
        assert_eq!(
            filename_from_disposition(r#"attachment; filename="a\"b.zip""#).as_deref(),
            Some("a\"b.zip")
        );
        assert_eq!(filename_from_disposition("attachment; filename=\"\""), None);
        assert_eq!(
            filename_from_disposition("attachment; filename*=ISO-8859-1''caf%E9.txt").as_deref(),
            Some("café.txt")
        );
    }

    #[test]
    fn retry_after_capped_and_http_date() {
        assert_eq!(
            parse_retry_after("18446744073709551615"),
            Some(MAX_RETRY_AFTER)
        );
        assert_eq!(parse_retry_after("999999999"), Some(MAX_RETRY_AFTER));
        assert_eq!(parse_retry_after("5"), Some(Duration::from_secs(5)));
        // A date far in the past means no wait; far future caps.
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(Duration::ZERO)
        );
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2099 07:28:00 GMT"),
            Some(MAX_RETRY_AFTER)
        );
        assert_eq!(
            parse_http_date_epoch("Thu, 01 Jan 1970 00:00:00 GMT"),
            Some(0)
        );
    }

    #[test]
    fn redact_and_strip_userinfo() {
        assert_eq!(
            redact_url("https://user:pass@h.example/f?token=x#y"),
            "https://h.example/f"
        );
        assert_eq!(
            strip_url_userinfo("https://user:pass@h.example/f?token=x"),
            "https://h.example/f?token=x"
        );
        assert!(is_managed_header("Range"));
        assert!(is_managed_header("content-length"));
        assert!(!is_managed_header("Cookie"));
    }

    #[test]
    fn free_space_known_for_temp_dir() {
        let have = free_space_bytes(&std::env::temp_dir());
        #[cfg(any(unix, windows))]
        assert!(have.is_some_and(|b| b > 0), "{have:?}");
        #[cfg(not(any(unix, windows)))]
        assert_eq!(have, None);
    }

    #[test]
    fn token_bucket_cancel_is_prompt() {
        let bucket = TokenBucket::new(1024);
        let start = Instant::now();
        assert!(!bucket.consume_until(256 * 1024, || true));
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
