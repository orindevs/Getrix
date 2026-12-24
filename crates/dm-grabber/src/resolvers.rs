//! File-host share-link resolvers for the site grabber.
//!
//! A share page (MediaFire, Drive, GoFile, ...) is not a downloadable
//! file: the old grabber scraped its navigation links and the user
//! got HTML or nothing. Each host here turns a *public* share link
//! into direct download URL(s) + filename/size where the host exposes
//! them without an account. Pure parsing/planning - no network - so
//! every host is unit-tested against mocked HTML/JSON fixtures. The
//! caller (dm-api `site_grab`) performs the bounded fetches, through
//! the configured proxy and the private-host guard.
//!
//! Honest limits, surfaced as plain errors rather than fake results:
//! MEGA is AES-encrypted end to end (key in the link fragment, the
//! direct engine cannot decrypt chunks) and is reported unsupported;
//! password/premium/captcha/wait-walled/expired links fail with the
//! reason the host gave.

use serde_json::Value;
use url::Url;

/// Browser-ish UA for resolver fetches; several hosts serve a bot
/// wall to non-browser agents. GoFile's website token hashes the UA,
/// so the same string must be sent with that token.
pub const RESOLVER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
    AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFile {
    pub url: String,
    pub name: Option<String>,
    pub size: Option<u64>,
    pub host: &'static str,
    /// Extra headers the direct URL needs (GoFile accountToken cookie).
    pub headers: Vec<(String, String)>,
}

impl ResolvedFile {
    pub fn new(url: String, host: &'static str) -> Self {
        Self {
            url,
            name: None,
            size: None,
            host,
            headers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    Blocked(String),
    NotFound(String),
    Unrecognized(String),
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Blocked(m) | Self::NotFound(m) | Self::Unrecognized(m) => write!(f, "{m}"),
        }
    }
}
impl std::error::Error for ResolveError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    MediaFire,
    Dropbox,
    GoogleDrive,
    GoFile,
    Pixeldrain,
    Catbox,
    Mega,
    WeTransfer,
    OneFichier,
    Uptobox,
}

impl Host {
    pub fn label(self) -> &'static str {
        match self {
            Host::MediaFire => "MediaFire",
            Host::Dropbox => "Dropbox",
            Host::GoogleDrive => "Google Drive",
            Host::GoFile => "GoFile",
            Host::Pixeldrain => "Pixeldrain",
            Host::Catbox => "Catbox",
            Host::Mega => "MEGA",
            Host::WeTransfer => "WeTransfer",
            Host::OneFichier => "1fichier",
            Host::Uptobox => "Uptobox",
        }
    }
}

fn host_of(url: &Url) -> String {
    url.host_str().unwrap_or("").to_ascii_lowercase()
}

fn host_is(url: &Url, domain: &str) -> bool {
    let h = host_of(url);
    h == domain || h.ends_with(&format!(".{domain}"))
}

/// Resolver IDs are interpolated into API/download URLs; only the
/// charset real hosts use is accepted, so an ID can never inject
/// path segments, query parameters or a different endpoint.
pub fn valid_resolver_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn host_is_non_public(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).trim_end_matches('.');
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(a) => {
                let [x, y, _, _] = a.octets();
                x == 0
                    || x == 10
                    || x == 127
                    || x >= 224
                    || (x == 100 && (64..=127).contains(&y))
                    || (x == 169 && y == 254)
                    || (x == 172 && (16..=31).contains(&y))
                    || (x == 192 && y == 168)
            }
            std::net::IpAddr::V6(a) => {
                let seg = a.segments();
                (seg[0] & 0xe000) != 0x2000
            }
        };
    }
    let lower = host.to_ascii_lowercase();
    !lower.contains('.')
        || lower == "localhost"
        || [".localhost", ".local", ".internal", ".lan", ".home.arpa"]
            .iter()
            .any(|suffix| lower.ends_with(suffix))
}

/// Validate a resolver-produced direct URL (Medium-11): known hosts
/// must stay on their own https hosts (a compromised/spoofed host
/// answer cannot aim the engine — or an attached token header — at
/// an arbitrary or private URL). Generic page links may be http
/// but never private/intranet or credentialed.
pub fn validate_resolved_url(url: &str, host_label: &str) -> Result<(), ResolveError> {
    let parsed = Url::parse(url).map_err(|_| {
        ResolveError::Unrecognized("The file host returned an invalid download link.".into())
    })?;
    let host = host_of(&parsed);
    let reject = || {
        ResolveError::Unrecognized(
            "The file host returned a download link on an unexpected site, so Getrix refused it."
                .into(),
        )
    };
    if host.is_empty()
        || host_is_non_public(&host)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(reject());
    }
    let on = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    let ok = match host_label {
        "MediaFire" => parsed.scheme() == "https" && on("mediafire.com"),
        "Dropbox" => {
            parsed.scheme() == "https" && (on("dropbox.com") || on("dropboxusercontent.com"))
        }
        "Google Drive" => {
            parsed.scheme() == "https"
                && (host == "drive.google.com"
                    || host == "drive.usercontent.google.com"
                    || host == "docs.google.com"
                    || on("googleusercontent.com"))
        }
        "GoFile" => parsed.scheme() == "https" && on("gofile.io"),
        "Pixeldrain" => parsed.scheme() == "https" && on("pixeldrain.com"),
        "Catbox" => {
            parsed.scheme() == "https"
                && matches!(host.as_str(), "files.catbox.moe" | "litterbox.catbox.moe")
        }
        "WeTransfer" => parsed.scheme() == "https" && on("wetransfer.com"),
        "1fichier" => parsed.scheme() == "https" && on("1fichier.com"),
        "Uptobox" => parsed.scheme() == "https" && (on("uptobox.com") || on("uptob-stream.com")),
        // Generic page links and anything else: http(s) public only.
        _ => matches!(parsed.scheme(), "http" | "https"),
    };
    if ok {
        Ok(())
    } else {
        Err(reject())
    }
}

/// Validate one resolved file, including that credential headers
/// (GoFile accountToken) only travel to that host's own URLs.
pub fn validate_resolved_file(file: &ResolvedFile) -> Result<(), ResolveError> {
    validate_resolved_url(&file.url, file.host)?;
    if !file.headers.is_empty() && file.host != "GoFile" {
        // Only GoFile needs an attached credential, and only to
        // gofile.io hosts (checked above). Anything else is refused
        // rather than replayed to an unexpected origin.
        return Err(ResolveError::Unrecognized(
            "Refusing to attach credentials to an unexpected download link.".into(),
        ));
    }
    Ok(())
}

/// Which file host a pasted link belongs to. Direct CDN URLs on a
/// host also match; their resolvers pass them through unchanged.
pub fn detect(url: &Url) -> Option<Host> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let h = host_of(url);
    if host_is(url, "mediafire.com") {
        Some(Host::MediaFire)
    } else if host_is(url, "dropbox.com") || host_is(url, "dropboxusercontent.com") {
        Some(Host::Dropbox)
    } else if h == "drive.google.com"
        || h == "drive.usercontent.google.com"
        || h == "docs.google.com"
    {
        Some(Host::GoogleDrive)
    } else if host_is(url, "gofile.io") {
        Some(Host::GoFile)
    } else if host_is(url, "pixeldrain.com") {
        Some(Host::Pixeldrain)
    } else if host_is(url, "catbox.moe") {
        Some(Host::Catbox)
    } else if host_is(url, concat!("mega", ".nz")) || host_is(url, concat!("mega", ".co.nz")) {
        Some(Host::Mega)
    } else if host_is(url, "wetransfer.com") || h == concat!("we", ".tl") {
        Some(Host::WeTransfer)
    } else if host_is(url, "1fichier.com") {
        Some(Host::OneFichier)
    } else if host_is(url, "uptobox.com") || host_is(url, "uptob-stream.com") {
        Some(Host::Uptobox)
    } else {
        None
    }
}

// ---- small shared helpers -------------------------------------------

pub fn sanitize_name(raw: &str) -> Option<String> {
    let name: String = raw
        .trim()
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{feff}'
                )
                && !matches!(c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        })
        .collect();
    let name = name
        .trim()
        .trim_matches('.')
        .trim()
        .trim_end_matches([' ', '.'])
        .to_owned();
    // Windows reserved device names must not survive as-is.
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_ascii_uppercase();
    let device = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    let name = if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CLOCK$")
        || matches!(
            device,
            Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9")
        ) {
        format!("_{name}")
    } else {
        name
    };
    if name.is_empty() {
        return None;
    }
    if name.len() > 200 {
        let mut cut = 200;
        while !name.is_char_boundary(cut) {
            cut -= 1;
        }
        let truncated = name[..cut].trim_end().to_owned();
        return (!truncated.is_empty()).then_some(truncated);
    }
    Some(name)
}

pub fn percent_decode(raw: &str) -> String {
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

pub fn decode_entities(raw: &str) -> String {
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
            "apos" | "#39" => Some('\''),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "nbsp" => Some(' '),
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

/// "12.34 MB" / "1.2 GB" / "345 KB" -> bytes (decimal, as displayed).
pub fn parse_human_size(raw: &str) -> Option<u64> {
    let raw = raw.trim().replace(',', "");
    let (num, unit) = raw.split_at(raw.find(|c: char| c.is_ascii_alphabetic())?);
    let value: f64 = num.trim().parse().ok()?;
    let mult: f64 = match unit.trim().to_ascii_uppercase().as_str() {
        "B" => 1.0,
        "KB" | "KIB" => 1_000.0,
        "MB" | "MIB" => 1_000_000.0,
        "GB" | "GIB" => 1_000_000_000.0,
        "TB" | "TIB" => 1_000_000_000_000.0,
        _ => return None,
    };
    (value >= 0.0).then_some((value * mult) as u64)
}

fn tag_attr(tag: &str, attr: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(attr) {
        let start = from + pos;
        let before_ok = start == 0 || lower.as_bytes()[start - 1].is_ascii_whitespace();
        let mut j = start + attr.len();
        while j < tag.len() && tag.as_bytes()[j].is_ascii_whitespace() {
            j += 1;
        }
        if before_ok && j < tag.len() && tag.as_bytes()[j] == b'=' {
            j += 1;
            while j < tag.len() && tag.as_bytes()[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < tag.len() && matches!(tag.as_bytes()[j], b'"' | b'\'') {
                let quote = tag.as_bytes()[j];
                let vstart = j + 1;
                let vend = tag[vstart..]
                    .find(quote as char)
                    .map(|n| vstart + n)
                    .unwrap_or(tag.len());
                return Some(decode_entities(&tag[vstart..vend]));
            }
            let vend = tag[j..]
                .find(|c: char| c.is_ascii_whitespace() || c == '>')
                .map(|n| j + n)
                .unwrap_or(tag.len());
            return Some(decode_entities(&tag[j..vend]));
        }
        from = start + attr.len();
    }
    None
}

/// All `<a ...>` tags as (tag, href, inner text with tags stripped).
pub fn anchors(html: &str) -> Vec<(String, String, String)> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(pos) = lower[i..].find("<a") {
        let start = i + pos;
        let after = lower.as_bytes().get(start + 2).copied();
        if !matches!(after, Some(b) if b.is_ascii_whitespace() || b == b'>') {
            i = start + 2;
            continue;
        }
        let Some(tag_end) = lower[start..].find('>').map(|n| start + n) else {
            break;
        };
        let tag = &html[start..=tag_end];
        if let Some(href) = tag_attr(tag, "href") {
            let text_end = lower[tag_end..]
                .find("</a>")
                .map(|n| tag_end + n)
                .unwrap_or(tag_end + 1);
            let text = strip_tags(&html[tag_end + 1..text_end]);
            out.push((tag.to_owned(), href, text.trim().to_owned()));
        }
        i = tag_end + 1;
        if out.len() >= 4096 {
            break;
        }
    }
    out
}

pub fn strip_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for c in raw.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    decode_entities(&out)
}

fn element_text_with(html: &str, marker: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let pos = lower.find(&marker.to_ascii_lowercase())?;
    let tag_end = lower[pos..].find('>').map(|n| pos + n)?;
    let close = lower[tag_end..].find('<').map(|n| tag_end + n)?;
    let text = strip_tags(&html[tag_end + 1..close]);
    let text = text.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn title_text(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let tag_end = lower[start..].find('>').map(|n| start + n)?;
    let close = lower[tag_end..].find("</title>").map(|n| tag_end + n)?;
    let text = strip_tags(&html[tag_end + 1..close]).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn last_segment_name(url: &Url) -> Option<String> {
    let seg = url.path_segments()?.filter(|s| !s.is_empty()).next_back()?;
    sanitize_name(&percent_decode(seg))
}

fn has_file_ext(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && (1..=10).contains(&ext.len())
            && ext.bytes().all(|b| b.is_ascii_alphanumeric())
            && !matches!(
                ext.to_ascii_lowercase().as_str(),
                "html" | "htm" | "php" | "asp" | "aspx" | "jsp" | "shtml"
            )
    })
}

// ---- Dropbox --------------------------------------------------------

/// Share link -> direct download: `dl=1` forces the file (or a zip
/// for a shared folder) instead of the preview page. No fetch needed.
pub fn dropbox_direct(url: &Url) -> Result<ResolvedFile, ResolveError> {
    if host_is(url, "dropboxusercontent.com") {
        let mut f = ResolvedFile::new(url.to_string(), "Dropbox");
        f.name = last_segment_name(url).filter(|n| has_file_ext(n));
        return Ok(f);
    }
    let path = url.path();
    let is_share = ["/scl/fi/", "/scl/fo/", "/s/", "/sh/"]
        .iter()
        .any(|p| path.starts_with(p));
    if !is_share {
        return Err(ResolveError::NotFound(
            "That Dropbox link is not a shared-file link. Copy the link from Share, then Copy link."
                .into(),
        ));
    }
    let is_folder = path.starts_with("/scl/fo/") || path.starts_with("/sh/");
    let mut direct = url.clone();
    let _ = direct.set_scheme("https");
    let _ = direct.set_host(Some("www.dropbox.com"));
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| !matches!(k.as_ref(), "dl" | "raw" | "st"))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut q = direct.query_pairs_mut();
        q.clear();
        for (k, v) in &kept {
            q.append_pair(k, v);
        }
        q.append_pair("dl", "1");
    }
    direct.set_fragment(None);
    let mut f = ResolvedFile::new(direct.to_string(), "Dropbox");
    f.name = last_segment_name(url).filter(|n| has_file_ext(n));
    if is_folder && f.name.is_none() {
        f.name = Some("dropbox-folder.zip".into());
    }
    Ok(f)
}

// ---- Google Drive ---------------------------------------------------

pub fn drive_file_id(url: &Url) -> Option<String> {
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    for pair in segments.windows(2) {
        if pair[0] == "d" && pair[1].len() >= 10 && valid_resolver_id(pair[1]) {
            return Some(pair[1].to_owned());
        }
    }
    url.query_pairs()
        .find(|(k, v)| k == "id" && v.len() >= 10 && valid_resolver_id(v))
        .map(|(_, v)| v.into_owned())
}

pub fn drive_is_folder(url: &Url) -> bool {
    url.path().contains("/folders/")
}

/// Direct download URL. `confirm=t` skips the virus-scan interstitial
/// Drive shows for large files; without it the engine would save
/// that HTML page as the file.
pub fn drive_direct(url: &Url) -> Result<ResolvedFile, ResolveError> {
    if drive_is_folder(url) {
        return Err(ResolveError::Blocked(
            "Google Drive folder links can't be downloaded as one file without signing in. \
             Open the folder and paste a link to a single file inside it."
                .into(),
        ));
    }
    let id = drive_file_id(url).ok_or_else(|| {
        ResolveError::NotFound(
            "Couldn't find a file id in that Google Drive link. Use Share, then Copy link on the file."
                .into(),
        )
    })?;
    Ok(ResolvedFile::new(
        format!("https://drive.usercontent.google.com/download?id={id}&export=download&confirm=t"),
        "Google Drive",
    ))
}

/// Filename from the Drive preview page title ("name.ext - Google
/// Drive"). Best-effort; Content-Disposition wins when unknown.
pub fn drive_name_from_page(html: &str) -> Option<String> {
    let title = title_text(html)?;
    let name = title
        .strip_suffix(" - Google Drive")
        .or_else(|| title.strip_suffix(" - Google Docs"))
        .unwrap_or(&title);
    sanitize_name(name).filter(|n| !n.eq_ignore_ascii_case("google drive"))
}

/// The interstitial confirm form (older Drive flow): build the real
/// download URL from its action + hidden fields.
pub fn drive_confirm_form(html: &str, page: &Url) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let pos = lower.find("download-form")?;
    let form_start = lower[..pos].rfind("<form")?;
    let form_end = lower[pos..].find("</form>").map(|n| pos + n)?;
    let form = &html[form_start..form_end];
    let tag_end = form.find('>')?;
    let action = tag_attr(&form[..tag_end], "action")?;
    let mut target = page.join(&action).ok()?;
    let form_lower = form.to_ascii_lowercase();
    let mut i = 0;
    let mut pairs = Vec::new();
    while let Some(p) = form_lower[i..].find("<input") {
        let start = i + p;
        let end = form_lower[start..].find('>').map(|n| start + n)?;
        let tag = &form[start..end];
        if let (Some(name), Some(value)) = (tag_attr(tag, "name"), tag_attr(tag, "value")) {
            pairs.push((name, value));
        }
        i = end + 1;
    }
    {
        let mut q = target.query_pairs_mut();
        for (k, v) in &pairs {
            q.append_pair(k, v);
        }
    }
    validate_resolved_url(target.as_str(), "Google Drive").ok()?;
    Some(target.to_string())
}

// ---- MediaFire ------------------------------------------------------

pub fn mediafire_folder_key(url: &Url) -> Option<String> {
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segments.first().is_some_and(|s| *s == "folder") {
        return segments
            .get(1)
            .filter(|s| valid_resolver_id(s))
            .map(|s| s.to_string());
    }
    None
}

/// Public folder listing API (no key needed for public folders).
pub fn mediafire_folder_api_url(folder_key: &str) -> String {
    format!(
        "https://www.mediafire.com/api/1.5/folder/get_content.php?folder_key={folder_key}\
         &content_type=files&chunk=1&chunk_size=100&response_format=json"
    )
}

/// (file pages with names/sizes, subfolder keys) from folder API
/// JSON. Each file page still needs `parse_mediafire_page`.
pub fn parse_mediafire_folder(
    json: &Value,
) -> Result<(Vec<ResolvedFile>, Vec<String>), ResolveError> {
    let content = &json["response"]["folder_content"];
    if content.is_null() {
        let msg = json["response"]["message"].as_str().unwrap_or("");
        return Err(if msg.to_ascii_lowercase().contains("private") {
            ResolveError::Blocked("That MediaFire folder is private.".into())
        } else {
            ResolveError::NotFound(
                "That MediaFire folder was not found or is no longer shared.".into(),
            )
        });
    }
    let mut files = Vec::new();
    if let Some(list) = content["files"].as_array() {
        for item in list {
            let Some(page) = item["links"]["normal_download"].as_str() else {
                continue;
            };
            if validate_resolved_url(page, "MediaFire").is_err() {
                continue;
            }
            let mut f = ResolvedFile::new(page.to_owned(), "MediaFire");
            f.name = item["filename"].as_str().and_then(sanitize_name);
            f.size = item["size"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .or_else(|| item["size"].as_u64());
            files.push(f);
        }
    }
    let folders = content["folders"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|f| {
                    f["folderkey"]
                        .as_str()
                        .filter(|k| valid_resolver_id(k))
                        .map(str::to_owned)
                })
                .collect()
        })
        .unwrap_or_default();
    Ok((files, folders))
}

/// The file page's download button carries the direct
/// downloadXXXX.mediafire.com URL.
pub fn parse_mediafire_page(html: &str, page: &Url) -> Result<ResolvedFile, ResolveError> {
    let lower = html.to_ascii_lowercase();
    if lower.contains("enter password")
        || lower.contains("password protected")
        || lower.contains("name=\"downloadp\"")
    {
        return Err(ResolveError::Blocked(
            "That MediaFire file is password-protected. Open it in a browser and enter the password there."
                .into(),
        ));
    }
    if lower.contains("file has been removed")
        || lower.contains("invalid or deleted file")
        || lower.contains("this file is no longer available")
    {
        return Err(ResolveError::NotFound(
            "That MediaFire file has been removed or the link has expired.".into(),
        ));
    }
    let mut direct: Option<String> = None;
    for (tag, href, _text) in anchors(html) {
        let tag_lower = tag.to_ascii_lowercase();
        let is_button = tag_lower.contains("downloadbutton") || tag_lower.contains("id=\"download");
        if is_button && href.starts_with("http") {
            direct = Some(href);
            break;
        }
        if direct.is_none() {
            if let Ok(u) = Url::parse(&href) {
                if host_of(&u).starts_with("download") && host_is(&u, "mediafire.com") {
                    direct = Some(href);
                }
            }
        }
    }
    let direct = direct.ok_or_else(|| {
        ResolveError::Unrecognized(
            "Couldn't find a download button on that MediaFire page. It may need a captcha or sign-in in a browser."
                .into(),
        )
    })?;
    validate_resolved_url(&direct, "MediaFire")?;
    let mut f = ResolvedFile::new(direct, "MediaFire");
    f.name = element_text_with(html, "class=\"filename\"")
        .and_then(|n| sanitize_name(&n))
        .or_else(|| last_segment_name(page).filter(|n| has_file_ext(n)))
        .or_else(|| {
            title_text(html).and_then(|t| {
                let t = t.trim_end_matches(" - MediaFire").trim();
                sanitize_name(t).filter(|n| has_file_ext(n))
            })
        });
    f.size = element_text_with(html, "class=\"file-size\"")
        .and_then(|s| parse_human_size(&s))
        .or_else(|| {
            let pos = lower.find("download (")?;
            let rest = &html[pos + "download (".len()..];
            let end = rest.find(')')?;
            parse_human_size(&rest[..end])
        });
    Ok(f)
}

// ---- GoFile ---------------------------------------------------------

pub fn gofile_content_id(url: &Url) -> Option<String> {
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segments.first().is_some_and(|s| *s == "d") {
        return segments
            .get(1)
            .filter(|s| valid_resolver_id(s))
            .map(|s| s.to_string());
    }
    None
}

/// Salt for GoFile's website token, scraped from its wt script
/// (gf2026x-shaped). Token = sha256("{ua}::{locale}::{account}::
/// {unix/14400}::{salt}") sent as X-Website-Token; computed by the
/// caller. Fallback is the last known salt; the API answer decides.
pub fn gofile_salt_from_js(js: &str) -> Option<String> {
    let bytes = js.as_bytes();
    let mut i = 0;
    while i + 4 < bytes.len() {
        if &bytes[i..i + 2] == b"gf" && bytes[i + 2].is_ascii_digit() {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'x' && j - i >= 5 {
                return Some(js[i..=j].to_owned());
            }
            i = j;
        } else {
            i += 1;
        }
    }
    None
}

pub const GOFILE_FALLBACK_SALT: &str = "gf2026x";

pub fn gofile_guest_token(json: &Value) -> Option<String> {
    json["data"]["token"].as_str().map(str::to_owned)
}

/// Files (+ subfolder ids needing a follow-up contents call) from
/// GET /contents/{id}. The guest token becomes the cookie the direct
/// store*.gofile.io links require.
pub fn parse_gofile_contents(
    json: &Value,
    account_token: &str,
) -> Result<(Vec<ResolvedFile>, Vec<String>), ResolveError> {
    let status = json["status"].as_str().unwrap_or("");
    if status != "ok" {
        return Err(match status {
            "error-passwordRequired" | "error-passwordWrong" => {
                ResolveError::Blocked("That GoFile link is password-protected.".into())
            }
            "error-notFound" | "error-notPublic" => ResolveError::NotFound(
                "That GoFile link was not found or is no longer public.".into(),
            ),
            _ => ResolveError::Unrecognized(format!(
                "GoFile refused the request ({status}). The link may have expired."
            )),
        });
    }
    let mut files = Vec::new();
    let mut folders = Vec::new();
    fn walk(
        node: &Value,
        token: &str,
        files: &mut Vec<ResolvedFile>,
        folders: &mut Vec<String>,
        depth: usize,
    ) {
        if depth > 8 {
            return;
        }
        match node["children"].as_object() {
            Some(children) => {
                for child in children.values() {
                    walk(child, token, files, folders, depth + 1);
                }
            }
            None => match node["type"].as_str() {
                Some("file") => {
                    if let Some(link) = node["link"]
                        .as_str()
                        .filter(|link| validate_resolved_url(link, "GoFile").is_ok())
                    {
                        let mut f = ResolvedFile::new(link.to_owned(), "GoFile");
                        f.name = node["name"].as_str().and_then(sanitize_name);
                        f.size = node["size"].as_u64();
                        f.headers
                            .push(("Cookie".into(), format!("accountToken={token}")));
                        files.push(f);
                    }
                }
                Some("folder") => {
                    if let Some(id) = node["id"].as_str().filter(|id| valid_resolver_id(id)) {
                        folders.push(id.to_owned());
                    }
                }
                _ => {}
            },
        }
    }
    walk(&json["data"], account_token, &mut files, &mut folders, 0);
    Ok((files, folders))
}

// ---- Pixeldrain -----------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PixeldrainRef {
    File(String),
    List(String),
}

pub fn pixeldrain_ref(url: &Url) -> Option<PixeldrainRef> {
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    match segments.as_slice() {
        ["u", id, ..] | ["api", "file", id, ..] if valid_resolver_id(id) => {
            Some(PixeldrainRef::File((*id).into()))
        }
        ["l", id, ..] if valid_resolver_id(id) => Some(PixeldrainRef::List((*id).into())),
        _ => None,
    }
}

pub fn pixeldrain_direct(id: &str) -> String {
    format!("https://pixeldrain.com/api/file/{id}?download")
}

pub fn parse_pixeldrain_info(json: &Value, id: &str) -> Result<ResolvedFile, ResolveError> {
    if json["success"].as_bool() == Some(false) || json["name"].is_null() {
        let msg = json["message"].as_str().unwrap_or("");
        return Err(if msg.to_ascii_lowercase().contains("not found") {
            ResolveError::NotFound("That Pixeldrain file was not found or has expired.".into())
        } else {
            ResolveError::Unrecognized(format!("Pixeldrain refused the request: {msg}"))
        });
    }
    let mut f = ResolvedFile::new(pixeldrain_direct(id), "Pixeldrain");
    f.name = json["name"].as_str().and_then(sanitize_name);
    f.size = json["size"].as_u64();
    Ok(f)
}

pub fn parse_pixeldrain_list(json: &Value) -> Result<Vec<ResolvedFile>, ResolveError> {
    let Some(list) = json["files"].as_array() else {
        return Err(ResolveError::NotFound(
            "That Pixeldrain list was not found or has expired.".into(),
        ));
    };
    Ok(list
        .iter()
        .filter_map(|item| {
            let id = item["id"].as_str().filter(|id| valid_resolver_id(id))?;
            let mut f = ResolvedFile::new(pixeldrain_direct(id), "Pixeldrain");
            f.name = item["name"].as_str().and_then(sanitize_name);
            f.size = item["size"].as_u64();
            Some(f)
        })
        .collect())
}

// ---- Catbox ---------------------------------------------------------

/// files.catbox.moe / litterbox links are already direct. Album
/// pages (catbox.moe/c/<id>) list files as direct links.
pub fn catbox_direct(url: &Url) -> Option<ResolvedFile> {
    let h = host_of(url);
    if (h == "files.catbox.moe" || h == "litterbox.catbox.moe")
        && validate_resolved_url(url.as_str(), "Catbox").is_ok()
    {
        let mut f = ResolvedFile::new(url.to_string(), "Catbox");
        f.name = last_segment_name(url);
        return Some(f);
    }
    None
}

pub fn parse_catbox_album(html: &str, page: &Url) -> Vec<ResolvedFile> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (_tag, href, _text) in anchors(html) {
        let Ok(target) = page.join(&href) else {
            continue;
        };
        if host_of(&target) == "files.catbox.moe" && seen.insert(target.to_string()) {
            let mut f = ResolvedFile::new(target.to_string(), "Catbox");
            f.name = last_segment_name(&target);
            out.push(f);
        }
    }
    out
}

// ---- MEGA -----------------------------------------------------------

pub fn mega_unsupported() -> ResolveError {
    ResolveError::Blocked(
        "MEGA links are encrypted end to end - the key is in the link itself and Getrix's \
         download engine can't decrypt MEGA files yet. Download it from MEGA in a browser instead."
            .into(),
    )
}

// ---- WeTransfer -----------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeTransferRef {
    pub transfer_id: String,
    pub recipient_id: Option<String>,
    pub security_hash: String,
}

/// /downloads/<id>/<hash> or /downloads/<id>/<recipient>/<hash>
/// (also the /previews/... form). Short links must be followed
/// first; the final URL is parsed here.
pub fn wetransfer_ref(url: &Url) -> Option<WeTransferRef> {
    let segments: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    let rest = match segments.as_slice() {
        ["downloads", rest @ ..] | ["previews", rest @ ..] => rest,
        _ => return None,
    };
    if !rest.iter().all(|part| valid_resolver_id(part)) {
        return None;
    }
    match rest {
        [id, hash] => Some(WeTransferRef {
            transfer_id: (*id).into(),
            recipient_id: None,
            security_hash: (*hash).into(),
        }),
        [id, recipient, hash] => Some(WeTransferRef {
            transfer_id: (*id).into(),
            recipient_id: Some((*recipient).into()),
            security_hash: (*hash).into(),
        }),
        _ => None,
    }
}

pub fn wetransfer_csrf(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let pos = lower.find("csrf-token")?;
    let tag_start = lower[..pos].rfind('<')?;
    let tag_end = lower[pos..].find('>').map(|n| pos + n)?;
    tag_attr(&html[tag_start..=tag_end], "content")
}

pub fn parse_wetransfer_download(json: &Value) -> Result<ResolvedFile, ResolveError> {
    let Some(link) = json["direct_link"].as_str() else {
        let msg = json["message"].as_str().unwrap_or("");
        return Err(
            if msg.to_ascii_lowercase().contains("expired")
                || msg.to_ascii_lowercase().contains("not found")
            {
                ResolveError::NotFound("That WeTransfer link has expired.".into())
            } else {
                ResolveError::Blocked(
                    "WeTransfer wouldn't hand over a direct link for that transfer. \
                     It may have expired or need the browser flow."
                        .into(),
                )
            },
        );
    };
    validate_resolved_url(link, "WeTransfer")?;
    let mut f = ResolvedFile::new(link.to_owned(), "WeTransfer");
    if let Ok(u) = Url::parse(link) {
        f.name = last_segment_name(&u).filter(|n| has_file_ext(n));
    }
    Ok(f)
}

// ---- 1fichier / Uptobox ---------------------------------------------
// Wait/captcha/premium hosts for free users. When the page (or the
// free-form POST answer) already carries a direct link we take it;
// otherwise we say exactly what blocks it.

fn blocked_reason(html: &str, host: &str) -> Option<ResolveError> {
    let lower = html.to_ascii_lowercase();
    if lower.contains("g-recaptcha")
        || lower.contains("h-captcha")
        || lower.contains("please complete the captcha")
    {
        return Some(ResolveError::Blocked(format!(
            "{host} is asking for a captcha on that link. Open it in a browser to download."
        )));
    }
    if lower.contains("file not found")
        || lower.contains("file has been deleted")
        || lower.contains("fichier introuvable")
        || lower.contains("link is dead")
    {
        return Some(ResolveError::NotFound(format!(
            "That {host} file was not found or has been deleted."
        )));
    }
    if lower.contains("premium") && (lower.contains("only") || lower.contains("required")) {
        return Some(ResolveError::Blocked(format!(
            "That {host} download needs a premium account."
        )));
    }
    None
}

/// Hidden fields of the free-download form for the one POST
/// 1fichier expects before revealing the link.
pub fn fichier_form_fields(html: &str) -> Vec<(String, String)> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(p) = lower[i..].find("<input") {
        let start = i + p;
        let Some(end) = lower[start..].find('>').map(|n| start + n) else {
            break;
        };
        let tag = &html[start..end];
        if let Some(name) = tag_attr(tag, "name") {
            let value = tag_attr(tag, "value").unwrap_or_default();
            if matches!(name.as_str(), "adz" | "dl_no_ssl" | "did" | "dlinline") {
                out.push((name, value));
            }
        }
        i = end + 1;
    }
    if !out.iter().any(|(n, _)| n == "adz") {
        out.push(("adz".into(), "1".into()));
    }
    out
}

pub fn parse_1fichier_page(html: &str, page: &Url) -> Result<ResolvedFile, ResolveError> {
    for (_tag, href, text) in anchors(html) {
        let Ok(target) = page.join(&href) else {
            continue;
        };
        let h = host_of(&target);
        // Direct links live on a storage subdomain, never on www.
        if h.ends_with(".1fichier.com")
            && h != "www.1fichier.com"
            && validate_resolved_url(target.as_str(), "1fichier").is_ok()
        {
            let mut f = ResolvedFile::new(target.to_string(), "1fichier");
            f.name = last_segment_name(&target)
                .filter(|n| has_file_ext(n))
                .or_else(|| sanitize_name(&text).filter(|n| has_file_ext(n)));
            return Ok(f);
        }
    }
    if let Some(err) = blocked_reason(html, "1fichier") {
        return Err(err);
    }
    let lower = html.to_ascii_lowercase();
    if lower.contains("you must wait")
        || lower.contains("please wait")
        || lower.contains("attendre")
    {
        return Err(ResolveError::Blocked(
            "1fichier makes free downloads wait before the link appears. \
             Open the link in a browser, wait for the timer, then download."
                .into(),
        ));
    }
    Err(ResolveError::Unrecognized(
        "Couldn't find a direct link on that 1fichier page. It may need the wait timer or a premium account."
            .into(),
    ))
}

pub fn parse_uptobox_page(html: &str, page: &Url) -> Result<ResolvedFile, ResolveError> {
    for (tag, href, _text) in anchors(html) {
        let Ok(target) = page.join(&href) else {
            continue;
        };
        let h = host_of(&target);
        let tag_lower = tag.to_ascii_lowercase();
        let is_direct = (h.ends_with(".uptobox.com") && h != "www.uptobox.com")
            || target.path().starts_with("/dl/");
        if is_direct
            && (tag_lower.contains("download") || has_file_ext(target.path()))
            && validate_resolved_url(target.as_str(), "Uptobox").is_ok()
        {
            let mut f = ResolvedFile::new(target.to_string(), "Uptobox");
            f.name = last_segment_name(&target)
                .filter(|n| has_file_ext(n))
                .or_else(|| {
                    title_text(html).and_then(|t| sanitize_name(&t).filter(|n| has_file_ext(n)))
                });
            return Ok(f);
        }
    }
    if let Some(err) = blocked_reason(html, "Uptobox") {
        return Err(err);
    }
    let lower = html.to_ascii_lowercase();
    if lower.contains("please wait") || lower.contains("waiting") || lower.contains("countdown") {
        return Err(ResolveError::Blocked(
            "Uptobox makes free downloads wait (and often solve a captcha) before the link appears. \
             Open the link in a browser to download."
                .into(),
        ));
    }
    Err(ResolveError::Blocked(
        "Uptobox didn't expose a direct link - free downloads there need its wait/captcha flow or a premium account (its API needs an account token)."
            .into(),
    ))
}

// ---- Generic page fallback ------------------------------------------

const FILE_EXTS: &[&str] = &[
    "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "img", "mp4", "mkv", "webm",
    "mov", "avi", "m4v", "wmv", "flv", "ts", "mp3", "flac", "wav", "ogg", "m4a", "opus", "aac",
    "jpg", "jpeg", "png", "gif", "webp", "svg", "avif", "pdf", "epub", "mobi", "doc", "docx",
    "xls", "xlsx", "ppt", "pptx", "csv", "txt", "exe", "msi", "dmg", "pkg", "apk", "aab", "deb",
    "rpm", "appimage", "bin", "torrent",
];

/// Downloadable `a[href]` links on an ordinary page: file-extension
/// links, explicit `download` attributes, and known-host share links
/// (labelled with their host). Navigation links are excluded - they
/// were the noise that made the old grabber useless.
pub fn generic_file_links(html: &str, page: &Url) -> Vec<ResolvedFile> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for (tag, href, text) in anchors(html) {
        let href_trim = href.trim();
        if href_trim.is_empty() || href_trim.starts_with('#') {
            continue;
        }
        let Ok(mut target) = page.join(href_trim) else {
            continue;
        };
        if !matches!(target.scheme(), "http" | "https")
            || target.host().is_none()
            || host_is_non_public(&host_of(&target))
            || !target.username().is_empty()
            || target.password().is_some()
        {
            continue;
        }
        target.set_fragment(None);
        let name = last_segment_name(&target);
        let ext = name
            .as_deref()
            .and_then(|n| n.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()))
            .unwrap_or_default();
        let has_download_attr = tag.to_ascii_lowercase().contains(" download");
        let known_host = detect(&target);
        if !FILE_EXTS.contains(&ext.as_str()) && !has_download_attr && known_host.is_none() {
            continue;
        }
        if !seen.insert(target.to_string()) {
            continue;
        }
        let mut f = ResolvedFile::new(
            target.to_string(),
            known_host.map(|h| h.label()).unwrap_or("Web page"),
        );
        f.name = name
            .filter(|n| has_file_ext(n))
            .or_else(|| sanitize_name(&text).filter(|n| has_file_ext(n)));
        out.push(f);
        if out.len() >= 200 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn u(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn resolved_url_host_validation() {
        assert!(validate_resolved_url(
            "https://download1234.mediafire.com/abc/file.zip",
            "MediaFire"
        )
        .is_ok());
        for (url, host) in [
            ("https://evil.example.com/file.zip", "MediaFire"),
            ("http://download1234.mediafire.com/file.zip", "MediaFire"),
            ("https://127.0.0.1/file.zip", "GoFile"),
            ("https://store1.gofile.io/download/x", "GoFile"),
            ("https://gofile.io.evil.example.com/x", "GoFile"),
            ("https://download.wetransfer.com/x.zip", "WeTransfer"),
            ("https://evil.example.com/x.zip", "WeTransfer"),
        ] {
            let result = validate_resolved_url(url, host);
            if url.contains("store1.gofile") || url.contains("download.wetransfer") {
                assert!(result.is_ok(), "{url}");
            } else {
                assert!(result.is_err(), "{url} as {host}");
            }
        }
        // GoFile token never attaches off-host.
        let mut f = ResolvedFile::new("https://evil.example.com/x".into(), "GoFile");
        f.headers
            .push(("Cookie".into(), "accountToken=secret".into()));
        assert!(validate_resolved_file(&f).is_err());
    }

    #[test]
    fn resolver_id_injection_rejected() {
        assert!(valid_resolver_id("AbC_123-xyz"));
        assert!(!valid_resolver_id("../../etc"));
        assert!(!valid_resolver_id("abc&export=view"));
        assert!(!valid_resolver_id("abc/def"));
        assert!(drive_file_id(&u(
            "https://drive.google.com/open?id=abc%26export%3Dview12345"
        ))
        .is_none());
        assert!(pixeldrain_ref(&u("https://pixeldrain.com/u/..%2F..%2Fadmin")).is_none());
        assert!(gofile_content_id(&u("https://gofile.io/d/abc%3Ftoken%3Dx")).is_none());
    }

    #[test]
    fn sanitize_name_bidi_and_reserved() {
        assert_eq!(
            sanitize_name("video\u{202e}exe.mp4").as_deref(),
            Some("videoexe.mp4")
        );
        assert_eq!(sanitize_name("CON.txt").as_deref(), Some("_CON.txt"));
        assert_eq!(sanitize_name("aux").as_deref(), Some("_aux"));
    }

    #[test]
    fn detect_hosts() {
        assert_eq!(
            detect(&u("https://www.mediafire.com/file/abc/x.zip/file")),
            Some(Host::MediaFire)
        );
        assert_eq!(
            detect(&u("https://www.dropbox.com/scl/fi/k/x.zip?rlkey=r&dl=0")),
            Some(Host::Dropbox)
        );
        assert_eq!(
            detect(&u("https://drive.google.com/file/d/ABC1234567890/view")),
            Some(Host::GoogleDrive)
        );
        assert_eq!(detect(&u("https://gofile.io/d/AbCdEf")), Some(Host::GoFile));
        assert_eq!(
            detect(&u("https://pixeldrain.com/u/AbCd1234")),
            Some(Host::Pixeldrain)
        );
        assert_eq!(
            detect(&u("https://files.catbox.moe/abc123.zip")),
            Some(Host::Catbox)
        );
        let mega = format!("https://{}/file/AbCd#key", concat!("mega", ".nz"));
        assert_eq!(detect(&u(&mega)), Some(Host::Mega));
        let wet = format!("https://{}/t-AbCd", concat!("we", ".tl"));
        assert_eq!(detect(&u(&wet)), Some(Host::WeTransfer));
        assert_eq!(
            detect(&u("https://1fichier.com/?abc123")),
            Some(Host::OneFichier)
        );
        assert_eq!(
            detect(&u("https://uptobox.com/abc123")),
            Some(Host::Uptobox)
        );
        assert_eq!(detect(&u("https://example.com/file.zip")), None);
        // Lookalike hosts must not match.
        assert_eq!(
            detect(&u("https://mediafire.com.evil.example/file/x")),
            None
        );
        assert_eq!(detect(&u("https://notdropbox.com/s/x")), None);
    }

    #[test]
    fn dropbox_share_becomes_direct() {
        let f = dropbox_direct(&u(
            "https://www.dropbox.com/scl/fi/abc123/My%20File.zip?rlkey=xyz&st=abc&dl=0",
        ))
        .unwrap();
        assert!(f.url.contains("dl=1"), "{}", f.url);
        assert!(f.url.contains("rlkey=xyz"), "{}", f.url);
        assert!(!f.url.contains("st="), "{}", f.url);
        assert_eq!(f.name.as_deref(), Some("My File.zip"));
        let folder =
            dropbox_direct(&u("https://www.dropbox.com/scl/fo/abc123/h?rlkey=r&dl=0")).unwrap();
        assert!(folder.url.contains("dl=1"));
        assert_eq!(folder.name.as_deref(), Some("dropbox-folder.zip"));
        assert!(dropbox_direct(&u("https://www.dropbox.com/home")).is_err());
    }

    #[test]
    fn drive_id_and_direct() {
        let f = drive_direct(&u(
            "https://drive.google.com/file/d/1AbCdEfGhIjKlMnOp/view?usp=sharing",
        ))
        .unwrap();
        assert_eq!(
            f.url,
            "https://drive.usercontent.google.com/download?id=1AbCdEfGhIjKlMnOp&export=download&confirm=t"
        );
        assert!(drive_direct(&u(
            "https://drive.google.com/drive/folders/1AbCdEfGhIjKlMnOp"
        ))
        .is_err());
        assert_eq!(
            drive_name_from_page("<title>report final.pdf - Google Drive</title>").as_deref(),
            Some("report final.pdf")
        );
        let form = r#"<form id="download-form" action="https://drive.usercontent.google.com/download" method="get">
            <input type="hidden" name="id" value="1AbC"><input type="hidden" name="confirm" value="t">
            <input type="hidden" name="uuid" value="u-1"></form>"#;
        let built = drive_confirm_form(form, &u("https://drive.google.com/uc?id=1AbC")).unwrap();
        assert!(
            built.contains("id=1AbC") && built.contains("confirm=t") && built.contains("uuid=u-1"),
            "{built}"
        );
    }

    #[test]
    fn mediafire_page_button() {
        let html = r#"<html><head><title>pack.zip - MediaFire</title></head><body>
            <div class="filename">pack.zip</div>
            <a aria-label="Download file" id="downloadButton" class="input popsok"
               href="https://download1234.mediafire.com/abc123token/xyz789/pack.zip">Download (12.34 MB)</a>
            <a href="https://www.mediafire.com/upgrade/">Upgrade</a></body></html>"#;
        let f = parse_mediafire_page(
            html,
            &u("https://www.mediafire.com/file/xyz789/pack.zip/file"),
        )
        .unwrap();
        assert_eq!(
            f.url,
            "https://download1234.mediafire.com/abc123token/xyz789/pack.zip"
        );
        assert_eq!(f.name.as_deref(), Some("pack.zip"));
        assert_eq!(f.size, Some(12_340_000));
        let pw = parse_mediafire_page(
            "<p>Enter password to download</p>",
            &u("https://www.mediafire.com/file/x/y/file"),
        );
        assert!(matches!(pw, Err(ResolveError::Blocked(_))));
        let dead = parse_mediafire_page(
            "<p>This file has been removed</p>",
            &u("https://www.mediafire.com/file/x/y/file"),
        );
        assert!(matches!(dead, Err(ResolveError::NotFound(_))));
    }

    #[test]
    fn mediafire_folder_json() {
        let json = json!({"response": {"folder_content": {
            "files": [{"filename": "a.zip", "size": "2048",
                       "links": {"normal_download": "https://www.mediafire.com/file/k1/a.zip/file"}}],
            "folders": [{"folderkey": "sub1"}]
        }}});
        let (files, folders) = parse_mediafire_folder(&json).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].size, Some(2048));
        assert_eq!(folders, vec!["sub1".to_string()]);
        assert_eq!(
            mediafire_folder_key(&u("https://www.mediafire.com/folder/abc123/MyFolder")),
            Some("abc123".into())
        );
    }

    #[test]
    fn gofile_contents_and_salt() {
        assert_eq!(
            gofile_content_id(&u("https://gofile.io/d/AbCdEf12")),
            Some("AbCdEf12".into())
        );
        assert_eq!(
            gofile_salt_from_js("var x='gf2026x';generateWT()").as_deref(),
            Some("gf2026x")
        );
        let json = json!({"status": "ok", "data": {"type": "folder", "children": {
            "1": {"type": "file", "name": "movie.mkv", "size": 12345,
                  "link": "https://store9.gofile.io/download/web/id1/movie.mkv"},
            "2": {"type": "folder", "id": "sub-folder-id", "name": "sub"}
        }}});
        let (files, folders) = parse_gofile_contents(&json, "tok123").unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name.as_deref(), Some("movie.mkv"));
        assert_eq!(files[0].size, Some(12345));
        assert_eq!(
            files[0].headers,
            vec![("Cookie".to_string(), "accountToken=tok123".to_string())]
        );
        assert_eq!(folders, vec!["sub-folder-id".to_string()]);
        let pw = parse_gofile_contents(&json!({"status": "error-passwordRequired"}), "t");
        assert!(matches!(pw, Err(ResolveError::Blocked(_))));
    }

    #[test]
    fn pixeldrain_info_and_list() {
        assert_eq!(
            pixeldrain_ref(&u("https://pixeldrain.com/u/AbCd1234")),
            Some(PixeldrainRef::File("AbCd1234".into()))
        );
        let f = parse_pixeldrain_info(
            &json!({"success": true, "name": "song.flac", "size": 999}),
            "AbCd1234",
        )
        .unwrap();
        assert_eq!(f.url, "https://pixeldrain.com/api/file/AbCd1234?download");
        assert_eq!(f.size, Some(999));
        let list = parse_pixeldrain_list(&json!({"files": [
            {"id": "a1", "name": "a.zip", "size": 1},
            {"id": "b2", "name": "b.zip", "size": 2}
        ]}))
        .unwrap();
        assert_eq!(list.len(), 2);
        assert!(parse_pixeldrain_info(
            &json!({"success": false, "message": "file not found"}),
            "x"
        )
        .is_err());
    }

    #[test]
    fn catbox_direct_and_album() {
        let f = catbox_direct(&u("https://files.catbox.moe/abc123.zip")).unwrap();
        assert_eq!(f.name.as_deref(), Some("abc123.zip"));
        let html = r#"<a href="https://files.catbox.moe/one.png">1</a>
                       <a href="//files.catbox.moe/two.mp4">2</a>
                       <a href="https://catbox.moe/">home</a>"#;
        let files = parse_catbox_album(html, &u("https://catbox.moe/c/abcdef"));
        assert_eq!(files.len(), 2);
    }

    #[test]
    fn wetransfer_ref_csrf_and_direct() {
        let r = wetransfer_ref(&u("https://wetransfer.com/downloads/abc123id/hash99")).unwrap();
        assert_eq!(r.transfer_id, "abc123id");
        assert_eq!(r.security_hash, "hash99");
        let r2 = wetransfer_ref(&u(
            "https://wetransfer.com/downloads/abc123id/recip1/hash99",
        ))
        .unwrap();
        assert_eq!(r2.recipient_id.as_deref(), Some("recip1"));
        assert_eq!(
            wetransfer_csrf(r#"<meta name="csrf-token" content="tok-abc">"#).as_deref(),
            Some("tok-abc")
        );
        let f = parse_wetransfer_download(&json!({
            "direct_link": "https://download.wetransfer.com/x/My%20File.zip?sig=1"
        }))
        .unwrap();
        assert_eq!(f.name.as_deref(), Some("My File.zip"));
        assert!(parse_wetransfer_download(&json!({"message": "transfer expired"})).is_err());
    }

    #[test]
    fn fichier_and_uptobox() {
        let html = r#"<form method="post"><input type="hidden" name="adz" value="xyz">
            <input type="hidden" name="dl_no_ssl" value="on"></form>"#;
        assert!(fichier_form_fields(html).contains(&("adz".into(), "xyz".into())));
        let answer = r#"<a class="ok btn-general" href="https://a-1.1fichier.com/tok123/pack.zip">Download</a>"#;
        let f = parse_1fichier_page(answer, &u("https://1fichier.com/?abc")).unwrap();
        assert_eq!(f.name.as_deref(), Some("pack.zip"));
        let wait = parse_1fichier_page(
            "<p>You must wait 60 seconds</p>",
            &u("https://1fichier.com/?abc"),
        );
        assert!(matches!(wait, Err(ResolveError::Blocked(_))));
        let up = parse_uptobox_page(
            r#"<a id="download-button" href="https://dl.uptobox.com/dl/tok/pack.zip">Download</a>"#,
            &u("https://uptobox.com/abc123"),
        )
        .unwrap();
        assert_eq!(up.name.as_deref(), Some("pack.zip"));
        let captcha = parse_uptobox_page(
            "<div class=\"g-recaptcha\"></div>",
            &u("https://uptobox.com/abc123"),
        );
        assert!(matches!(captcha, Err(ResolveError::Blocked(_))));
    }

    #[test]
    fn generic_links_filter_noise() {
        let html = r#"<a href="/about">About</a><a href="/login">Login</a>
            <a href="files/pack.zip">Pack</a>
            <a href="https://cdn.example.com/movie.mp4?x=1">Movie</a>
            <a href="files/pack.zip">dup</a>
            <a href="https://gofile.io/d/AbCdEf">GoFile mirror</a>
            <a href="/get?id=5" download>Download report</a>
            <a href="javascript:void(0)">x</a>"#;
        let files = generic_file_links(html, &u("https://example.com/page/"));
        let urls: Vec<&str> = files.iter().map(|f| f.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://example.com/page/files/pack.zip",
                "https://cdn.example.com/movie.mp4?x=1",
                "https://gofile.io/d/AbCdEf",
                "https://example.com/get?id=5",
            ]
        );
        assert_eq!(files[2].host, "GoFile");
    }

    #[test]
    fn human_sizes() {
        assert_eq!(parse_human_size("12.34 MB"), Some(12_340_000));
        assert_eq!(parse_human_size("1.5 GB"), Some(1_500_000_000));
        assert_eq!(parse_human_size("345 KB"), Some(345_000));
        assert_eq!(parse_human_size("nope"), None);
    }
}
