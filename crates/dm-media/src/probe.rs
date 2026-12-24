//! Probing (`yt-dlp -J`, docs/06 section 4): fixed argument arrays,
//! scrubbed environment, hard timeout with process-tree kill.

use crate::error::{ErrorKind, MediaError};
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
    /// Materialized into a domain-scoped Netscape cookies file for
    /// the page host (see `scoped_for`); NEVER passed as
    /// `--add-header`, which yt-dlp sends to every host it touches,
    /// and NEVER logged (redacted everywhere).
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
            // Fail closed: a raw header has no domain scope, so it
            // must never reach argv directly. Spawn paths call
            // `scoped_for(url)` first and pass the resulting
            // cookies-file mode here instead.
            CookiesMode::Header(_) => Vec::new(),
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

/// A cookies mode resolved for one page URL. For `Header` mode this
/// owns a private temp directory holding a Netscape cookies file
/// scoped to the page host (and its subdomains), so yt-dlp's cookie
/// jar only sends the values to that site — never to redirect,
/// embed or CDN hosts. The directory is removed on drop; keep the
/// guard alive for the whole yt-dlp run.
pub struct ScopedCookies {
    mode: CookiesMode,
    temp_dir: Option<PathBuf>,
}

impl ScopedCookies {
    /// The mode to pass to yt-dlp (never `Header`).
    pub fn mode(&self) -> &CookiesMode {
        &self.mode
    }
}

impl Drop for ScopedCookies {
    fn drop(&mut self) {
        if let Some(dir) = &self.temp_dir {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl CookiesMode {
    /// Resolve this mode for `url`: `Header` becomes a domain-scoped
    /// cookies file; other modes pass through unchanged.
    pub fn scoped_for(&self, url: &str) -> Result<ScopedCookies, MediaError> {
        let CookiesMode::Header(value) = self else {
            return Ok(ScopedCookies {
                mode: self.clone(),
                temp_dir: None,
            });
        };
        let host = url_host(url)
            .ok_or_else(|| MediaError::InvalidSpec("cookie scope needs a page host".into()))?;
        // Scope to the registrable-ish site: strip a leading `www.`
        // so api./m. subdomains of the same site still receive the
        // cookies the browser held for it, but no other site does.
        let base = host.strip_prefix("www.").unwrap_or(&host);
        let secure = url
            .split("://")
            .next()
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https"));
        let expiry = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() + 86_400)
            .unwrap_or(4_102_444_800);
        let mut lines = String::from("# Netscape HTTP Cookie File\n");
        let mut count = 0usize;
        for pair in value.split(';') {
            let pair = pair.trim();
            if pair.is_empty() {
                continue;
            }
            let Some((name, val)) = pair.split_once('=') else {
                continue;
            };
            let name = name.trim();
            let val = val.trim();
            // Cookie names are RFC 6265 tokens; values must not break
            // the tab-separated file format.
            if name.is_empty()
                || name.len() > 256
                || !name.bytes().all(|b| {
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
                || val.chars().any(|c| c.is_control() || c == '\t')
            {
                continue;
            }
            lines.push_str(&format!(
                ".{base}\tTRUE\t/\t{}\t{expiry}\t{name}\t{val}\n",
                if secure { "TRUE" } else { "FALSE" }
            ));
            count += 1;
            if count >= 200 {
                break;
            }
        }
        if count == 0 {
            return Err(MediaError::InvalidSpec(
                "cookie header contained no usable cookies".into(),
            ));
        }
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "getrix-cookies-{}-{}-{}",
            std::process::id(),
            nanos,
            SEQ.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir(&dir)
            .map_err(|e| MediaError::Io(format!("cannot stage scoped cookies: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        let file = dir.join("cookies.txt");
        let write_result = (|| -> std::io::Result<()> {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            use std::io::Write;
            let mut f = opts.open(&file)?;
            f.write_all(lines.as_bytes())
        })();
        if let Err(e) = write_result {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(MediaError::Io(format!("cannot stage scoped cookies: {e}")));
        }
        Ok(ScopedCookies {
            mode: CookiesMode::File(file),
            temp_dir: Some(dir),
        })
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

/// Registrable YouTube hosts blocked in the `play-safe` flavor.
/// Subdomains (www./m./music./…) match by suffix. `googlevideo.com`
/// is included so a direct stream URL cannot bypass the extractor
/// block. This list is only consulted under `feature = "play-safe"`;
/// the `full` flavor (desktop / GitHub APK) is unaffected.
pub const PLAY_SAFE_BLOCKED_HOSTS: &[&str] = &[
    "youtube.com",
    "youtu.be",
    "youtube-nocookie.com",
    "youtubekids.com",
    "youtubeeducation.com",
    "googlevideo.com",
];

/// True when `host` is a YouTube host (exact or subdomain), under the
/// same normalization as [`url_host`]. Pure; flavor-independent so it
/// can be unit-tested in either build.
pub fn is_youtube_host(host: &str) -> bool {
    host_matches(host, PLAY_SAFE_BLOCKED_HOSTS)
}

fn host_matches(host: &str, domains: &[&str]) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    domains
        .iter()
        .any(|d| host == *d || host.ends_with(&format!(".{d}")))
}

/// Play flavor media allowlist (fail-closed): social/creator platforms
/// where saving publicly shared media is the common use case. Vimeo is
/// included as a creator-owned platform. Everything else — YouTube,
/// Netflix/Disney/Prime/Hulu/Spotify/Twitch/SoundCloud/DRM streaming
/// and any unlisted site — is rejected in play-safe builds. Direct
/// file downloads and torrents do not pass through here and are
/// unaffected. Full flavor ignores this list.
pub const PLAY_SAFE_ALLOWED_HOSTS: &[&str] = &[
    // Social / creator platforms (original Play list).
    "facebook.com",
    "fb.watch",
    "fb.com",
    "instagram.com",
    "threads.net",
    "threads.com",
    "tiktok.com",
    "vm.tiktok.com",
    "x.com",
    "twitter.com",
    "t.co",
    "reddit.com",
    "redd.it",
    "pinterest.com",
    "pinterest.co.uk",
    "pinterest.ca",
    "pinterest.de",
    "pinterest.fr",
    "pinterest.es",
    "pinterest.it",
    "pinterest.com.au",
    "pin.it",
    "vimeo.com",
    // Social / user-uploaded / open-content additions.
    "tumblr.com",
    "imgur.com",
    "flickr.com",
    "flic.kr",
    "streamable.com",
    "archive.org",
    "wikimedia.org", // incl. commons.wikimedia.org / upload.wikimedia.org
    // PeerTube is federated: only named public instances are allowed,
    // never an open pattern — an unlisted instance stays blocked.
    "peertube.social",
    "tilvids.com",
    "diode.zone",
    "makertube.net",
    "spectra.video",
    "tube.tchncs.de",
    "video.blender.org",
    "peertube.wtf",
    "video.hardlimit.com",
    // More social / creator platforms.
    "rumble.com",
    "odysee.com",
    "lbry.tv",
    "linkedin.com",
    "lnkd.in",
    "snapchat.com",
    // Batch 2 (2026-12-22): safe social/user-content platforms with a
    // yt-dlp extractor or reliable generic og:video handling.
    // Dropped (no extractor): VSCO, 500px, DeviantArt, Behance,
    // SnackVideo, Kuaishou, Lemon8, Clapper, Triller.
    "bsky.app",
    // Mastodon/Pixelfed are federated: named public instances only.
    "mastodon.social",
    "mastodon.online",
    "mstdn.social",
    "fosstodon.org",
    "hachyderm.io",
    "pixelfed.social",
    "pixelfed.de",
    "pixelfed.art",
    "pixelfed.online",
    "giphy.com",
    "tenor.com",
    "9gag.com",
    "ifunny.co",
    "coub.com",
    "likee.video",
    "vk.com",
    "vkvideo.ru",
    "weibo.com",
    "douyin.com",
    "audius.co",
];

pub fn is_play_safe_allowed_host(host: &str) -> bool {
    host_matches(host, PLAY_SAFE_ALLOWED_HOSTS)
}

/// yt-dlp extractor names matching [`PLAY_SAFE_ALLOWED_HOSTS`], as a
/// `--use-extractors` regex (yt-dlp's extractor allowlist; there is
/// no `--allowed-extractors` flag). Anchored, with an optional
/// `:sub-extractor` suffix. Names that do not exist in a given
/// yt-dlp build simply never match. `generic` is included because
/// several allowlisted platforms (Mastodon/Pixelfed/PeerTube
/// instances, Wikimedia) resolve through it; the generic extractor
/// can only return embeds, and re-extraction of an embed URL is
/// still bound by this same list, so a Reddit/t.co link to YouTube
/// cannot reach the YouTube extractor in a play-safe build.
pub const PLAY_SAFE_EXTRACTOR_PATTERN: &str = "^(facebook|instagram|threads|twitter|x|reddit|pinterest|vimeo|tiktok|douyin|tumblr|imgur|flickr|streamable|archiveorg|wikimedia|peertube|rumble|lbry|odysee|linkedin|snapchat|bluesky|mastodon|pixelfed|giphy|tenor|9gag|ifunny|coub|likee|vk|weibo|audius|generic)(:.*)?$";

/// Normalized extractor names accepted in a play-safe probe result
/// (lowercase, alphanumeric only: `ArchiveOrg` -> `archiveorg`).
const PLAY_SAFE_EXTRACTORS: &[&str] = &[
    "facebook",
    "instagram",
    "threads",
    "twitter",
    "x",
    "reddit",
    "pinterest",
    "vimeo",
    "tiktok",
    "douyin",
    "tumblr",
    "imgur",
    "flickr",
    "streamable",
    "archiveorg",
    "wikimedia",
    "peertube",
    "rumble",
    "lbry",
    "odysee",
    "linkedin",
    "snapchat",
    "bluesky",
    "mastodon",
    "pixelfed",
    "giphy",
    "tenor",
    "9gag",
    "ifunny",
    "coub",
    "likee",
    "vk",
    "weibo",
    "audius",
    "generic",
    "nativeopengraph",
];

fn normalize_extractor(name: &str) -> String {
    name.split(':')
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// Play-safe final-result validation (High-2): the initial URL
/// allowlist is not enough, because yt-dlp follows redirects and
/// re-extracts embed/link-post URLs. A probe result is only
/// accepted when the extractor that produced it is allowlisted,
/// the canonical page host is allowlisted, every playlist entry
/// points at an allowlisted host, and no format URL is on a
/// blocked (YouTube/googlevideo) or non-public host. Format CDN
/// hosts are otherwise unrestricted — they are where allowlisted
/// platforms serve their media. Pure; flavor-independent so the
/// repro logic is unit-testable in either build.
pub fn validate_play_safe_result(
    info: &crate::model::MediaInfo,
    initial_url: &str,
) -> Result<(), MediaError> {
    let reject = || {
        MediaError::InvalidSpec(
            "this link leads to a site that is not supported in this build. Direct file links and torrents still work.".into(),
        )
    };
    if let Some(extractor) = info
        .extractor_key
        .as_deref()
        .or(info.extractor.as_deref())
        .filter(|e| !e.trim().is_empty())
    {
        if !PLAY_SAFE_EXTRACTORS.contains(&normalize_extractor(extractor).as_str()) {
            return Err(reject());
        }
    }
    // Canonical page host: the extractor's own webpage_url when it
    // reports one, else the (already allowlisted) initial URL.
    let page_url = info.webpage_url.as_deref().unwrap_or(initial_url);
    match url_host(page_url) {
        Some(host) if is_play_safe_allowed_host(&host) => {}
        _ => return Err(reject()),
    }
    for entry in &info.entries {
        if let Some(entry_url) = entry.url.as_deref() {
            if let Some(host) = url_host(entry_url) {
                if !is_play_safe_allowed_host(&host) {
                    return Err(reject());
                }
            }
        }
        if let Some(webpage) = entry.extra.get("webpage_url").and_then(|v| v.as_str()) {
            match url_host(webpage) {
                Some(host) if is_play_safe_allowed_host(&host) => {}
                _ => return Err(reject()),
            }
        }
        if let Some(extractor) = entry
            .extra
            .get("extractor_key")
            .or_else(|| entry.extra.get("extractor"))
            .and_then(|v| v.as_str())
            .filter(|e| !e.trim().is_empty())
        {
            if !PLAY_SAFE_EXTRACTORS.contains(&normalize_extractor(extractor).as_str()) {
                return Err(reject());
            }
        }
    }
    for format in &info.formats {
        if let Some(format_url) = format.url.as_deref() {
            if let Some(host) = url_host(format_url) {
                if is_youtube_host(&host) || validate_public_host(&host).is_err() {
                    return Err(reject());
                }
            }
        }
    }
    Ok(())
}

/// Sanitize an extractor-controlled format extension: a short
/// alphanumeric token only, so `mp4.exe`-style spoofing (or path
/// separators) can never reach a filename. `None` when unusable.
pub fn sanitize_media_ext(ext: Option<&str>) -> Option<String> {
    let ext = ext?.trim().trim_start_matches('.').to_ascii_lowercase();
    if ext.is_empty() || ext.len() > 10 || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    Some(ext)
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
    // Play-safe flavor: hard-reject YouTube at the single entry every
    // probe and download job passes through (run_probe and the
    // delegate JobSpec both call this). Compile-time gate — no
    // runtime setting can re-enable it in a store build.
    #[cfg(feature = "play-safe")]
    if !is_play_safe_allowed_host(&host) {
        return Err(MediaError::InvalidSpec(
            "this site is not supported in this build. See Supported platforms in the Add sheet for the full list. Direct file links and torrents still work.".into(),
        ));
    }
    validate_public_host(&host)
}

/// Reject localhost names and non-public IP literals.
pub fn validate_public_host(host: &str) -> Result<(), MediaError> {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    // Intranet names (Medium-10): single-label hosts and private
    // suffixes resolve inside the LAN through yt-dlp, which cannot
    // pin DNS. Public media hosts are always FQDNs.
    if !lower.contains('.')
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
        .any(|suffix| lower.ends_with(suffix))
    {
        return Err(MediaError::InvalidSpec(
            "local media URLs are not supported".into(),
        ));
    }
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

/// JavaScript runtime yt-dlp uses for YouTube's JS challenges
/// (`--js-runtimes <name>:<path>`). Desktop ships managed Deno;
/// Android (full flavor) ships QuickJS as `libqjs.so` in
/// nativeLibraryDir — Deno has no Android build. Play flavor has
/// neither (YouTube is hard-rejected there).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsRuntime {
    /// Managed Deno binary (desktop).
    Deno(PathBuf),
    /// Bundled QuickJS binary (Android full flavor, `libqjs.so`).
    QuickJs(PathBuf),
}

impl JsRuntime {
    /// Path to the runtime binary.
    pub fn path(&self) -> &Path {
        match self {
            JsRuntime::Deno(path) | JsRuntime::QuickJs(path) => path,
        }
    }

    /// `--js-runtimes` value, e.g. `quickjs:/data/.../libqjs.so`.
    pub fn arg(&self) -> String {
        match self {
            JsRuntime::Deno(path) => format!("deno:{}", path.display()),
            JsRuntime::QuickJs(path) => format!("quickjs:{}", path.display()),
        }
    }

    /// Whether yt-dlp still needs `--remote-components ejs:github`
    /// for the EJS challenge scripts. The Android zipapp bundles
    /// `yt_dlp_ejs` (verified in the shipped asset), so QuickJS
    /// needs no runtime download — important for Play policy and
    /// offline use. The desktop Deno path keeps the remote
    /// component, as before.
    pub fn needs_remote_ejs(&self) -> bool {
        matches!(self, JsRuntime::Deno(_))
    }
}

/// Options for one probe run.
#[derive(Debug, Clone)]
pub struct ProbeOptions {
    /// Hard deadline (docs/06: 30 s). The process tree is killed after.
    pub timeout: Duration,
    /// JS runtime for YouTube challenges (Deno desktop / QuickJS Android).
    pub js_runtime: Option<JsRuntime>,
    /// Authentication mode.
    pub cookies: CookiesMode,
    /// Proxy URL (`http://…` / `socks5://…`), when configured.
    pub proxy: Option<String>,
    /// Flat playlist probe (`--flat-playlist -J`) instead of single video.
    pub flat_playlist: bool,
    /// Internal yt-dlp `--extractor-args` value (YouTube fallback chain
    /// only; never caller-supplied).
    pub extractor_args: Option<String>,
    /// Browser whose signed-in session yt-dlp may use
    /// (`--cookies-from-browser`) as the LAST YouTube bot-check
    /// fallback. Set only with user consent (extension "Send cookies"
    /// setting); cookies stay on this machine, read by yt-dlp locally.
    pub fallback_browser: Option<String>,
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
            extractor_args: None,
            fallback_browser: None,
            env_extra: Vec::new(),
        }
    }
}

/// Fixed argument array for probing one URL (docs/06 section 4).
/// Never build shell strings from user input (AGENTS.md golden rule 6).
pub fn probe_args(url: &str) -> Vec<String> {
    #[allow(unused_mut)]
    let mut args = vec![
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
    ];
    #[cfg(feature = "play-safe")]
    {
        // High-2: bind re-extraction/redirects to allowlisted
        // extractors, not just the initial URL host.
        let pos = args.len() - 2;
        args.splice(
            pos..pos,
            [
                "--use-extractors".to_string(),
                PLAY_SAFE_EXTRACTOR_PATTERN.to_string(),
            ],
        );
    }
    args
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
    #[cfg(feature = "play-safe")]
    {
        args.push("--use-extractors".into());
        args.push(PLAY_SAFE_EXTRACTOR_PATTERN.into());
    }
    args.extend(opts.cookies.args());
    if let Some(proxy) = &opts.proxy {
        args.push("--proxy".into());
        args.push(proxy.clone());
    }
    if let Some(runtime) = &opts.js_runtime {
        args.push("--js-runtimes".into());
        args.push(runtime.arg());
        // EJS challenge scripts: remote component on the desktop
        // Deno path; bundled in the Android zipapp for QuickJS, so
        // no download there. YouTube-only either way.
        if runtime.needs_remote_ejs() && url_host(url).is_some_and(|h| is_youtube_host(&h)) {
            args.push("--remote-components".into());
            args.push("ejs:github".into());
        }
    }
    if let Some(extractor_args) = &opts.extractor_args {
        args.push("--extractor-args".into());
        args.push(extractor_args.clone());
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
            for format in &mut info.formats {
                format.ext = sanitize_media_ext(format.ext.as_deref());
            }
            info.format_count = info.formats.len();
            info.annotate_formats();
            Ok(info)
        }
        Err(first) => {
            // Retry on the outermost {...} span (banner lines before JSON).
            if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
                if end > start {
                    if let Ok(mut info) = serde_json::from_str::<MediaInfo>(&trimmed[start..=end]) {
                        for format in &mut info.formats {
                            format.ext = sanitize_media_ext(format.ext.as_deref());
                        }
                        info.format_count = info.formats.len();
                        info.annotate_formats();
                        return Ok(info);
                    }
                }
            }
            Err(MediaError::BadProbe(first.to_string()))
        }
    }
}

/// YouTube player clients tried, in order, when the default client
/// hits a bot-check / sign-in wall. `tv` and `web_safari` rarely get
/// PO-token challenged; `android_vr` is a last anonymous resort
/// (limited formats). This restores the resilience the extension had
/// before cookie forwarding was removed by the preset-only allowlist.
pub const YOUTUBE_FALLBACK_CLIENTS: &[&str] = &["tv", "web_safari", "android_vr"];

fn is_bot_wall(err: &MediaError) -> bool {
    if matches!(
        err.kind(),
        Some(ErrorKind::LoginRequired | ErrorKind::ExtractorBroken)
    ) {
        return true;
    }
    // Some clients answer a bot-wall as "no formats" instead of a
    // sign-in error (observed: tv/web_safari) — keep walking.
    match err {
        MediaError::Exit { stderr, .. } => {
            let t = stderr.to_ascii_lowercase();
            t.contains("requested format is not available")
                || t.contains("only images are available")
                || t.contains("confirm you")
        }
        _ => false,
    }
}

/// Runs a probe; for YouTube bot-walls, walks the fallback chain:
/// default client -> alternate player clients -> (consented)
/// `--cookies-from-browser <browser>` signed-in session. Non-YouTube
/// URLs and non-bot errors return immediately, unchanged.
pub fn run_probe(ytdlp: &Path, url: &str, opts: &ProbeOptions) -> Result<MediaInfo, MediaError> {
    let first = run_probe_once(ytdlp, url, opts);
    let is_youtube = url_host(url).is_some_and(|h| is_youtube_host(&h));
    if !is_youtube || opts.flat_playlist {
        return first;
    }
    let mut last_err = match first {
        Ok(mut info) => {
            // Remember the winning client so the download does not
            // re-extract on a client that bot-walls (audit §2). A
            // caller-pinned extractor_args client wins as-is.
            info.probe_player_client = Some(
                opts.extractor_args
                    .as_deref()
                    .and_then(|a| a.strip_prefix("youtube:player_client="))
                    .map(|c| c.split(',').next().unwrap_or("default").to_owned())
                    .unwrap_or_else(|| "default".into()),
            );
            return Ok(info);
        }
        Err(e) if is_bot_wall(&e) => e,
        Err(e) => return Err(e),
    };
    // Each fallback gets a bounded slice so the whole chain stays
    // inside the caller's patience (extension probe timeout 90 s).
    let attempt_timeout = opts.timeout.min(Duration::from_secs(15));
    for client in YOUTUBE_FALLBACK_CLIENTS {
        let mut attempt = opts.clone();
        attempt.timeout = attempt_timeout;
        attempt.extractor_args = Some(format!("youtube:player_client={client}"));
        match run_probe_once(ytdlp, url, &attempt) {
            Ok(mut info) => {
                info.probe_player_client = Some((*client).to_owned());
                return Ok(info);
            }
            Err(e) if is_bot_wall(&e) => last_err = e,
            Err(e) => return Err(e),
        }
    }
    // Last resort: the user's own signed-in browser session. Only
    // when consent was given (fallback_browser set) and no explicit
    // cookie mode already ran.
    if opts.cookies == CookiesMode::None && !cfg!(target_os = "android") {
        if let Some(browser) = &opts.fallback_browser {
            if SUPPORTED_BROWSERS.contains(&browser.to_ascii_lowercase().as_str()) {
                let mut attempt = opts.clone();
                attempt.timeout = attempt_timeout.max(Duration::from_secs(20));
                attempt.extractor_args = None;
                attempt.cookies = CookiesMode::Browser(browser.clone());
                match run_probe_once(ytdlp, url, &attempt) {
                    Ok(info) => return Ok(info),
                    Err(e) => last_err = e,
                }
            }
        }
    }
    Err(last_err)
}

/// Runs one probe attempt with a fixed argument array, scrubbed
/// environment and a hard timeout. On timeout the whole process
/// tree is killed. No shell is involved.
#[cfg(target_os = "android")]
fn run_probe_once(_ytdlp: &Path, url: &str, opts: &ProbeOptions) -> Result<MediaInfo, MediaError> {
    validate_media_url(url)?;
    validate_cookies(&opts.cookies)?;
    if let Some(proxy) = &opts.proxy {
        validate_proxy(proxy)?;
    }
    let scoped = opts.cookies.scoped_for(url)?;
    let mut opts = opts.clone();
    opts.cookies = scoped.mode().clone();
    let args = build_probe_args(url, &opts);
    let (code, output) = crate::android::run_ytdlp(&args, "", Some(opts.timeout))?;
    if code != 0 {
        return Err(MediaError::from_exit(
            format!("exit status: {code}"),
            output.trim().to_owned(),
        ));
    }
    let info = parse_probe(&output)?;
    #[cfg(feature = "play-safe")]
    validate_play_safe_result(&info, url)?;
    Ok(info)
}

#[cfg(target_os = "ios")]
fn run_probe_once(_ytdlp: &Path, url: &str, opts: &ProbeOptions) -> Result<MediaInfo, MediaError> {
    // iOS: no yt-dlp/Python (App Store 2.5.2/5.2.3). Native
    // OpenGraph extractor, public-archive hosts only.
    validate_media_url(url)?;
    let info = crate::native_extract::probe_native(url, opts.timeout)?;
    #[cfg(feature = "play-safe")]
    validate_play_safe_result(&info, url)?;
    Ok(info)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn run_probe_once(ytdlp: &Path, url: &str, opts: &ProbeOptions) -> Result<MediaInfo, MediaError> {
    validate_media_url(url)?;
    validate_cookies(&opts.cookies)?;
    if let Some(proxy) = &opts.proxy {
        validate_proxy(proxy)?;
    }
    let scoped = opts.cookies.scoped_for(url)?;
    let mut scoped_opts = opts.clone();
    scoped_opts.cookies = scoped.mode().clone();
    let args = build_probe_args(url, &scoped_opts);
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
    let info = parse_probe(&String::from_utf8_lossy(&stdout))?;
    #[cfg(feature = "play-safe")]
    validate_play_safe_result(&info, url)?;
    Ok(info)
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
            "https://vimeo.com/12345",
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
        let result = run_probe(&script, "https://vimeo.com/12345", &opts);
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
    fn play_safe_result_rejects_reextracted_youtube() {
        // High-2 repro logic: a Reddit link post / t.co shortener
        // that yt-dlp re-extracts as YouTube must be rejected even
        // though the initial host is allowlisted.
        let yt = parse_probe(
            r#"{"id":"x","extractor":"youtube","extractor_key":"Youtube","webpage_url":"https://www.youtube.com/watch?v=x","formats":[{"ext":"mp4","url":"https://rr1---sn-x.googlevideo.com/videoplayback"}]}"#,
        )
        .unwrap();
        assert!(validate_play_safe_result(&yt, "https://www.reddit.com/r/a/comments/1").is_err());
        assert!(validate_play_safe_result(&yt, "https://t.co/abc").is_err());
        // Twitch via shortener: extractor + page host both unlisted.
        let tw = parse_probe(
            r#"{"id":"x","extractor_key":"TwitchVod","webpage_url":"https://www.twitch.tv/videos/1","formats":[]}"#,
        )
        .unwrap();
        assert!(validate_play_safe_result(&tw, "https://t.co/abc").is_err());
        // Allowlisted extractor + page, CDN format host: accepted.
        let ig = parse_probe(
            r#"{"id":"x","extractor_key":"Instagram","webpage_url":"https://www.instagram.com/reel/abc/","formats":[{"ext":"mp4","url":"https://scontent.cdninstagram.com/v.mp4"}]}"#,
        )
        .unwrap();
        assert!(validate_play_safe_result(&ig, "https://www.instagram.com/reel/abc/").is_ok());
        // Generic on an allowlisted page (Mastodon) is accepted;
        // generic that landed on YouTube is not.
        let generic_ok = parse_probe(
            r#"{"id":"x","extractor_key":"Generic","webpage_url":"https://mastodon.social/@a/1","formats":[{"ext":"mp4","url":"https://files.mastodon.social/v.mp4"}]}"#,
        )
        .unwrap();
        assert!(validate_play_safe_result(&generic_ok, "https://mastodon.social/@a/1").is_ok());
        let generic_yt = parse_probe(
            r#"{"id":"x","extractor_key":"Generic","webpage_url":"https://www.youtube.com/watch?v=x","formats":[]}"#,
        )
        .unwrap();
        assert!(validate_play_safe_result(&generic_yt, "https://mastodon.social/@a/1").is_err());
        // Playlist entry pointing off-allowlist rejects the probe.
        let playlist = parse_probe(
            r#"{"id":"x","extractor_key":"Reddit","webpage_url":"https://www.reddit.com/r/a","entries":[{"url":"https://www.youtube.com/watch?v=x"}]}"#,
        )
        .unwrap();
        assert!(validate_play_safe_result(&playlist, "https://www.reddit.com/r/a").is_err());
        // Private format host rejects (SSRF via extractor result).
        let ssrf = parse_probe(
            r#"{"id":"x","extractor_key":"Instagram","webpage_url":"https://www.instagram.com/reel/abc/","formats":[{"ext":"mp4","url":"http://169.254.169.254/latest/meta-data"}]}"#,
        )
        .unwrap();
        assert!(validate_play_safe_result(&ssrf, "https://www.instagram.com/reel/abc/").is_err());
    }

    #[test]
    fn header_cookies_are_domain_scoped_never_add_header() {
        let mode = CookiesMode::Header("sid=secret; theme=dark".into());
        // Raw mode emits no argv at all (fail closed).
        assert!(mode.args().is_empty());
        let scoped = mode
            .scoped_for("https://www.instagram.com/reel/abc/")
            .unwrap();
        let args = scoped.mode().args();
        assert_eq!(args[0], "--cookies");
        assert!(!args.iter().any(|a| a.contains("secret")));
        let text = std::fs::read_to_string(&args[1]).unwrap();
        assert!(text.contains(".instagram.com\tTRUE\t/\tTRUE\t"));
        assert!(text.contains("\tsid\tsecret"));
        let path = PathBuf::from(&args[1]);
        drop(scoped);
        assert!(!path.exists(), "scoped cookie file removed on drop");
    }

    #[test]
    fn intranet_media_hosts_rejected() {
        for bad in [
            "https://nas/video",
            "https://router.local/video",
            "https://wiki.internal/video",
            "https://host.home.arpa/video",
            "https://server.lan/video",
        ] {
            assert!(validate_media_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn extractor_ext_sanitized() {
        assert_eq!(sanitize_media_ext(Some("mp4")).as_deref(), Some("mp4"));
        assert_eq!(sanitize_media_ext(Some("MP4")).as_deref(), Some("mp4"));
        assert_eq!(sanitize_media_ext(Some("mp4.exe")), None);
        assert_eq!(sanitize_media_ext(Some("../../exe")), None);
        assert_eq!(sanitize_media_ext(Some("")), None);
        let info = parse_probe(
            r#"{"id":"x","formats":[{"ext":"mp4.exe","url":"https://cdn.example.com/v"}]}"#,
        )
        .unwrap();
        assert_eq!(info.formats[0].ext, None);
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

    #[test]
    fn youtube_args_include_ejs_and_client_fallback() {
        let opts = ProbeOptions {
            js_runtime: Some(JsRuntime::Deno(PathBuf::from("/opt/deno"))),
            extractor_args: Some("youtube:player_client=tv".into()),
            ..ProbeOptions::default()
        };
        let args = build_probe_args("https://www.youtube.com/watch?v=x", &opts);
        assert!(args
            .windows(2)
            .any(|w| w == ["--remote-components", "ejs:github"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--extractor-args", "youtube:player_client=tv"]));
        // Non-YouTube never fetches the remote component.
        let args = build_probe_args("https://www.dailymotion.com/video/x", &opts);
        assert!(!args.iter().any(|a| a == "--remote-components"));
    }

    #[test]
    fn quickjs_args_use_quickjs_prefix_and_no_remote_ejs() {
        // Android full flavor: libqjs.so in nativeLibraryDir. The
        // zipapp bundles yt_dlp_ejs, so no --remote-components
        // download (Play policy / offline), unlike desktop Deno.
        let opts = ProbeOptions {
            js_runtime: Some(JsRuntime::QuickJs(PathBuf::from(
                "/data/app/com.getrix.orin/lib/arm64/libqjs.so",
            ))),
            ..ProbeOptions::default()
        };
        let args = build_probe_args("https://www.youtube.com/watch?v=x", &opts);
        assert!(args.windows(2).any(|w| w
            == [
                "--js-runtimes",
                "quickjs:/data/app/com.getrix.orin/lib/arm64/libqjs.so"
            ]));
        assert!(!args.iter().any(|a| a == "--remote-components"));
        assert!(!JsRuntime::QuickJs(PathBuf::from("/x")).needs_remote_ejs());
        assert!(JsRuntime::Deno(PathBuf::from("/x")).needs_remote_ejs());
    }

    #[cfg(unix)]
    #[test]
    fn youtube_bot_wall_walks_fallback_chain_to_cookies() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("getrix-yt-fallback-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-yt-dlp");
        // Bot-wall unless cookies-from-browser is present.
        std::fs::write(&script, "#!/bin/sh\ncase \"$*\" in *cookies-from-browser*) echo '{\"id\":\"ok\",\"formats\":[]}';; *) echo 'ERROR: Sign in to confirm you are not a bot' >&2; exit 1;; esac\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let opts = ProbeOptions {
            timeout: Duration::from_secs(10),
            fallback_browser: Some("brave".into()),
            ..ProbeOptions::default()
        };
        let info = run_probe(&script, "https://www.youtube.com/watch?v=x", &opts)
            .expect("cookie fallback succeeds");
        assert_eq!(info.id.as_deref(), Some("ok"));
        // Without consent, the chain ends at the bot-wall error.
        let opts = ProbeOptions {
            timeout: Duration::from_secs(10),
            ..ProbeOptions::default()
        };
        let err = run_probe(&script, "https://www.youtube.com/watch?v=x", &opts).unwrap_err();
        assert_eq!(err.kind(), Some(ErrorKind::LoginRequired));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The client that wins the fallback chain is remembered on the
    /// probe result so the download reuses it (audit §2).
    #[cfg(unix)]
    #[test]
    fn probe_remembers_winning_player_client() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("getrix-yt-client-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("fake-yt-dlp");
        // Bot-wall unless the tv client is requested.
        std::fs::write(&script, "#!/bin/sh\ncase \"$*\" in *player_client=tv*) echo '{\"id\":\"ok\",\"formats\":[]}';; *) echo 'ERROR: Sign in to confirm you are not a bot' >&2; exit 1;; esac\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let opts = ProbeOptions {
            timeout: Duration::from_secs(10),
            ..ProbeOptions::default()
        };
        let info = run_probe(&script, "https://www.youtube.com/watch?v=x", &opts)
            .expect("tv fallback succeeds");
        assert_eq!(info.probe_player_client.as_deref(), Some("tv"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn youtube_host_matching_is_suffix_exact() {
        for host in [
            "youtube.com",
            "www.youtube.com",
            "m.youtube.com",
            "music.youtube.com",
            "youtu.be",
            "www.youtube-nocookie.com",
            "youtubekids.com",
            "rr1---sn-x.googlevideo.com",
            "YouTube.COM.",
        ] {
            assert!(is_youtube_host(host), "{host}");
        }
        for host in [
            "notyoutube.com",
            "youtube.com.evil.example",
            "evil-youtube.com",
            "vimeo.com",
            "pwnyoutube.com",
        ] {
            assert!(!is_youtube_host(host), "{host}");
        }
    }

    #[test]
    fn play_safe_gate_matches_flavor() {
        // The same URL is accepted in `full` and hard-rejected in
        // `play-safe`; whichever flavor this test binary was built
        // with, the entry point must agree with it.
        let result = validate_media_url("https://www.youtube.com/watch?v=abc");
        #[cfg(feature = "play-safe")]
        assert!(result.is_err(), "play-safe must reject YouTube");
        #[cfg(not(feature = "play-safe"))]
        assert!(result.is_ok(), "full must accept YouTube: {result:?}");
        // Allowlisted social media accepted in both flavors — one
        // sample per supported platform, incl. every Play addition.
        for u in [
            "https://vimeo.com/12345",
            "https://www.tiktok.com/@a/video/1",
            "https://www.facebook.com/watch?v=1",
            "https://x.com/a/status/1",
            "https://www.instagram.com/reel/abc/",
            "https://www.threads.net/@a/post/1",
            "https://www.threads.com/@a/post/1",
            "https://www.reddit.com/r/a/comments/1",
            "https://www.pinterest.com/pin/1/",
            "https://www.pinterest.co.uk/pin/1/",
            "https://a.tumblr.com/post/1",
            "https://imgur.com/gallery/abc",
            "https://www.flickr.com/photos/a/1",
            "https://streamable.com/abc",
            "https://archive.org/details/item",
            "https://commons.wikimedia.org/wiki/File:A.webm",
            "https://peertube.social/w/abc",
            "https://tilvids.com/w/abc",
            "https://rumble.com/vabc.html",
            "https://odysee.com/@a/video",
            "https://www.linkedin.com/posts/a",
            "https://www.snapchat.com/add/a",
            "https://bsky.app/profile/a/post/1",
            "https://mastodon.social/@a/1",
            "https://mastodon.online/@a/1",
            "https://mstdn.social/@a/1",
            "https://fosstodon.org/@a/1",
            "https://hachyderm.io/@a/1",
            "https://pixelfed.social/p/a/1",
            "https://pixelfed.de/p/a/1",
            "https://giphy.com/gifs/abc",
            "https://tenor.com/view/abc",
            "https://9gag.com/gag/abc",
            "https://ifunny.co/video/abc",
            "https://coub.com/view/abc",
            "https://likee.video/@a/video/1",
            "https://vk.com/video1_2",
            "https://weibo.com/123/abc",
            "https://www.douyin.com/video/1",
            "https://audius.co/a/track",
        ] {
            assert!(validate_media_url(u).is_ok(), "{u}");
        }
        #[cfg(feature = "play-safe")]
        for u in [
            "https://www.netflix.com/watch/1",
            "https://open.spotify.com/track/1",
            "https://www.twitch.tv/a",
            "https://example.com/video",
            "https://music.youtube.com/watch?v=1",
            "https://www.youtube.com/watch?v=1",
            "https://www.dailymotion.com/video/x1",
            "https://soundcloud.com/a/b",
            "https://www.disneyplus.com/video/1",
            "https://unknown-peertube.example/w/abc",
            "https://facebook.com.evil.example/watch",
            "https://notimgur.com/gallery/abc",
            "https://unknown-mastodon.example/@a/1",
            "https://bsky.app.evil.example/post/1",
            "https://www.bilibili.com/video/1",
            "https://kick.com/a",
            "https://bandcamp.com/track/a",
            "https://vsco.co/a/media/1",
        ] {
            assert!(validate_media_url(u).is_err(), "play-safe must reject {u}");
        }
    }
}
